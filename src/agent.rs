//! Non-interactive CLI for agents: JSON on stdout, JSON errors on stderr, no TUI, no tty.
//!
//! Commands: `list`, `projects`, `resolve`, `exec`, `cp`, `tunnel`. Exit codes are documented in [`HELP`].
//! Never prompts, except `tunnel stop VM` with several tunnels when stdin and stdout are terminals;
//! auth failures exit 5. The `tunnel` command lives in the private `tunnel` submodule.
//! User-supplied vm and project names are validated (`[a-z0-9][a-z0-9._-]*`) and `cp` paths
//! starting with `-` are rejected before gcloud runs.
//! Side effects: reads/writes the cache, spawns gcloud (ssh/scp for `exec`/`cp`, ssh -L for `tunnel`).
use crate::{
    backend,
    model::{GvError, Instance},
    search,
};
use anyhow::Result;
use clap::{Parser, Subcommand};
use serde_json::{Value, json};
use std::{
    os::unix::process::CommandExt,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

mod tunnel;

use tunnel::TunnelArgs;

/// Help text for the agent commands.
pub const HELP: &str = "agent commands (no TUI, no tty needed; JSON on stdout):
  gv list [--project P] [--refresh]     JSON array of {name,zone,status,ip,internal_ip,machine_type}
  gv projects [--refresh]               JSON array of {id,name}
  gv resolve <query> [--project P]      JSON object of the one matching VM, plus \"project\"
  gv exec <vm> [--project P] [--timeout SECS (max 86400)] -- <cmd...>
                                        run cmd over non-interactive ssh; remote stdout/stderr pass
                                        through, exit code = remote exit code (255 = ssh failure;
                                        remote codes may collide with gv's own 1-6)
  gv cp <src> <dst> [--project P]       scp (recursive); either side may be <vm>:<path>
  gv tunnel [--iap] [--detach] [--json] [--project P] <vm> [LOCAL:]REMOTE
                                        forward localhost:LOCAL to vm:REMOTE. Attached by default:
                                        stays up until Ctrl-C; --detach (implied by --json) returns and leaves it running
  gv tunnel list [--json]               forwards gv started: LOCAL REMOTE VM STATE AGE (table on a tty)
  gv tunnel stop PORT|VM|--all [--json] stop the forward on a local port, every forward to a VM, or all
  gv tunnel up <vm> <spec>              same as the start form, for VMs named list or stop
P defaults to gcloud's current project. Data is read from the cache unless --refresh or the
cache is missing. resolve/list use fuzzy/substring match like `gv ssh`; an exact name wins.
exec/cp/tunnel start need an exact VM name (fuzzy hits only appear as candidates on not_found)
and re-fetch once if the VM is not found or not RUNNING in the cache. exec joins <cmd...>
with spaces and the remote shell parses it, so pass one quoted string for pipes/redirects.
Errors: one line of JSON on stderr: {\"error\":CODE,\"message\":...,\"candidates\":[...]?}
exit codes: 0 ok | 1 generic (incl. timeout) | 2 usage | 3 not found | 4 ambiguous (see candidates)
            5 auth (run `gcloud auth login`; never reauths interactively) | 6 VM not running
            exec: remote exit codes are passed through unchanged, so they can equal gv's own 1-6
            tunnel: JSON or a plain line on stdout; a non-tty stdout implies --json";

/// Agent-CLI failure: becomes one JSON line on stderr ([`AgentError::json`]) and process exit `code`.
#[derive(Debug)]
pub struct AgentError {
    /// Process exit code (1 generic, 2 usage, 3 not found, 4 ambiguous, 5 auth, 6 not running).
    pub code: i32,
    kind: &'static str,
    msg: String,
    cands: Option<Vec<Instance>>,
}

fn err(code: i32, kind: &'static str, msg: impl Into<String>) -> AgentError {
    AgentError {
        code,
        kind,
        msg: msg.into(),
        cands: None,
    }
}

impl AgentError {
    /// `{"error":KIND,"message":...}`, plus `"candidates"` when ambiguous.
    pub fn json(&self) -> Value {
        let mut v = json!({"error": self.kind, "message": self.msg});
        if let Some(c) = &self.cands {
            v["candidates"] = json!(c);
        }
        v
    }
}

/// Classify an anyhow error from backend code.
fn lift(e: anyhow::Error) -> AgentError {
    let s = format!("{e:#}");
    if backend::errors::is_auth(&s) {
        err(
            5,
            "auth",
            "gcloud credentials missing or expired; run `gcloud auth login`",
        )
    } else if let Some(g) = e.downcast_ref::<GvError>() {
        err(1, "error", g.to_string())
    } else {
        err(1, "error", one_line(&s))
    }
}

fn one_line(s: &str) -> String {
    let f = backend::errors::friendly(s);
    format!("{}: {}", f.title, f.hint)
}

fn auth() -> Result<(), AgentError> {
    backend::ensure_auth(false).map_err(|_| {
        err(
            5,
            "auth",
            "gcloud credentials missing or expired; run `gcloud auth login`",
        )
    })
}

/// A parsed agent command; see [`HELP`] for the meaning of each field.
#[derive(Debug, PartialEq, Subcommand)]
#[command(disable_help_flag = true)]
pub enum Cmd {
    /// `gv list`
    List {
        /// `--project`
        #[arg(long)]
        project: Option<String>,
        /// `--refresh`
        #[arg(long)]
        refresh: bool,
    },
    /// `gv projects`
    Projects {
        /// `--refresh`
        #[arg(long)]
        refresh: bool,
    },
    /// `gv resolve`
    Resolve {
        /// Fuzzy VM query.
        query: String,
        /// `--project`
        #[arg(long)]
        project: Option<String>,
    },
    /// `gv exec`
    Exec {
        /// Fuzzy VM query.
        vm: String,
        /// `--project`
        #[arg(long)]
        project: Option<String>,
        /// `--timeout` seconds.
        #[arg(long)]
        timeout: Option<u64>,
        /// Remote command words after `--`.
        #[arg(last = true, required = true, num_args = 1..)]
        cmd: Vec<String>,
    },
    /// `gv cp`
    Cp {
        /// Source; `vm:path` for remote.
        src: String,
        /// Destination; `vm:path` for remote.
        dst: String,
        /// `--project`
        #[arg(long)]
        project: Option<String>,
    },
    /// `gv tunnel`
    Tunnel {
        /// Flags and positionals.
        #[command(flatten)]
        t: TunnelArgs,
    },
}

/// True if `c` is an agent subcommand name.
pub fn is_agent(c: &str) -> bool {
    matches!(
        c,
        "list" | "projects" | "resolve" | "exec" | "cp" | "tunnel"
    )
}

/// clap mirror of the agent grammar; `parse` returns its subcommand. Help/version flags are
/// disabled so `--help` is a usage error like any other unknown flag.
#[derive(Parser)]
#[command(
    no_binary_name = true,
    disable_help_flag = true,
    disable_version_flag = true
)]
struct Raw {
    #[command(subcommand)]
    cmd: Cmd,
}

/// Parse `args` (subcommand first, e.g. `["list", "--refresh"]`; must be non-empty and satisfy
/// [`is_agent`]).
///
/// # Errors
/// An [`AgentError`] with code 2 on unknown flags, missing values or wrong positional count.
pub fn parse(args: &[String]) -> Result<Cmd, AgentError> {
    match Raw::try_parse_from(args) {
        Ok(raw) => Ok(raw.cmd),
        Err(e) => {
            // clap's message runs to the first blank line; the rest is the Usage block
            let s = e.render().to_string();
            let lines: Vec<&str> = s
                .lines()
                .take_while(|l| !l.trim().is_empty())
                .map(str::trim)
                .collect();
            let msg = lines.join(" ");
            let msg = msg.strip_prefix("error: ").unwrap_or(&msg).to_owned();
            Err(err(2, "usage", msg))
        }
    }
}

/// Pick the single VM for `q`: an exact name wins, else fuzzy matches must be unique.
/// With `exact`, a fuzzy hit is never returned; it only rides along as `candidates` on not_found.
pub fn pick(vms: &[Instance], q: &str, exact: bool) -> Result<Instance, AgentError> {
    let named: Vec<_> = vms.iter().filter(|v| v.name == q).cloned().collect();
    if let [one] = named.as_slice() {
        return Ok(one.clone());
    }
    let mut m = search::matches(vms, q);
    if exact && named.is_empty() {
        let cands = (!m.is_empty()).then_some(m);
        return Err(AgentError {
            cands,
            ..err(3, "not_found", format!("no VM matches '{q}'"))
        });
    }
    match m.len() {
        0 => Err(err(3, "not_found", format!("no VM matches '{q}'"))),
        1 => Ok(m.remove(0)),
        n => Err(AgentError {
            cands: Some(m),
            ..err(4, "ambiguous", format!("{n} VMs match '{q}'"))
        }),
    }
}

fn project_of(p: Option<String>) -> Result<String, AgentError> {
    let p = p.or_else(backend::current_project).ok_or_else(|| {
        err(
            1,
            "no_project",
            "no project: pass --project or run `gcloud config set project ID`",
        )
    })?;
    check_name(&p, "project")?; // rejects `--project=-x` before it can reach gcloud argv
    Ok(p)
}

fn fetch(project: &str) -> Result<Vec<Instance>, AgentError> {
    let vms = backend::fetch_instances(project).map_err(lift)?;
    backend::store_instances(project, &vms);
    Ok(vms)
}

fn vms(project: &str, refresh: bool) -> Result<Vec<Instance>, AgentError> {
    match backend::cached_instances(project) {
        Some((v, _)) if !refresh => Ok(v),
        _ => fetch(project),
    }
}

/// Resolve from cache; if the hit is missing or (when `need_running`) not RUNNING (miss or stale status), refetch once.
fn resolve_vm(
    project: &str,
    q: &str,
    need_running: bool,
    exact: bool,
) -> Result<Instance, AgentError> {
    let hit = backend::cached_instances(project).and_then(|(v, _)| pick(&v, q, exact).ok());
    match hit {
        Some(i) if !need_running || i.status == "RUNNING" => Ok(i),
        _ => pick(&fetch(project)?, q, exact),
    }
}

fn running(i: &Instance) -> Result<(), AgentError> {
    (i.status == "RUNNING").then_some(()).ok_or_else(|| {
        err(
            6,
            "not_running",
            format!("VM '{}' is {}, not RUNNING", i.name, i.status),
        )
    })
}

/// Upper bound for `exec --timeout`; keeps `Instant + Duration` far from overflow.
const MAX_TIMEOUT_SECS: u64 = 86_400;
const SSH_FLAGS: [&str; 2] = ["--quiet", "--verbosity=error"];
// Note: gcloud itself emits `-o StrictHostKeyChecking=yes|no` BEFORE `--ssh-flag` values and ssh
// keeps the first value, so this flag is effectively ignored: gcloud's own policy decides (verified
// with `gcloud compute ssh --dry-run`). Kept as a harmless hint; it never weakens `yes`.
const HOST_KEY: &str = "-oStrictHostKeyChecking=accept-new";

fn check_name(s: &str, what: &str) -> Result<(), AgentError> {
    backend::name_ok(s)
        .then_some(())
        .ok_or_else(|| err(2, "usage", format!("invalid {what} '{s}'")))
}

fn exec(
    vm: &str,
    project: Option<String>,
    timeout: Option<u64>,
    cmd: &[String],
) -> Result<i32, AgentError> {
    if timeout.is_some_and(|s| s > MAX_TIMEOUT_SECS) {
        return Err(err(
            2,
            "usage",
            format!("--timeout must be at most {MAX_TIMEOUT_SECS}s (24h)"),
        ));
    }
    let p = project_of(project)?;
    auth()?;
    let i = resolve_vm(&p, vm, true, true)?;
    check_name(&i.name, "VM name")?;
    check_name(&i.zone, "zone")?;
    running(&i)?;
    let (command, project_flag, host_key) = (
        format!("--command={}", cmd.join(" ")),
        format!("--project={p}"),
        format!("--ssh-flag={HOST_KEY}"),
    );
    let mut c =
        backend::gcloud_command(&["compute", "ssh", &i.name, "--zone", &i.zone, &project_flag]);
    c.args(SSH_FLAGS).args([
        host_key.as_str(),
        command.as_str(),
        "--",
        "-T",
        "-o",
        "BatchMode=yes",
        "-o",
        "ConnectTimeout=20",
    ]);
    run_child(c, timeout)
}

fn run_child(mut c: Command, timeout: Option<u64>) -> Result<i32, AgentError> {
    // own process group so the kill below also reaps gcloud's ssh/scp helpers
    let mut ch = c
        .stdin(Stdio::null())
        .process_group(0)
        .spawn()
        .map_err(|e| err(1, "error", format!("spawn failed: {e}")))?;
    let end = timeout.map(|s| Instant::now() + Duration::from_secs(s));
    loop {
        if let Some(st) = ch.try_wait().map_err(|e| err(1, "error", e.to_string()))? {
            return Ok(st.code().unwrap_or(255));
        }
        if end.is_some_and(|e| Instant::now() > e) {
            backend::kill_group(ch.id());
            let _ = ch.kill();
            let _ = ch.wait();
            return Err(err(
                1,
                "timeout",
                format!("timed out after {}s", timeout.unwrap_or(0)),
            ));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// `vm:path` -> Some((vm, path)); a colon after a slash or a leading `.`/`/` is a local path.
pub fn split_remote(s: &str) -> Option<(&str, &str)> {
    let (h, p) = s.split_once(':')?;
    (!h.is_empty() && !h.contains('/') && !h.starts_with('.')).then_some((h, p))
}

fn cp(src: &str, dst: &str, project: Option<String>) -> Result<i32, AgentError> {
    let p = project_of(project)?;
    let (rs, rd) = (split_remote(src), split_remote(dst));
    let vm = match (rs, rd) {
        (Some(_), Some(_)) => return Err(err(2, "usage", "gv cp: only one side may be remote")),
        (Some((v, _)), None) | (None, Some((v, _))) => v,
        (None, None) => return Err(err(2, "usage", "gv cp: one side must be <vm>:<path>")),
    };
    for (s, r) in [(src, rs), (dst, rd)] {
        if r.is_none() && s.starts_with('-') {
            return Err(err(
                2,
                "usage",
                format!("gv cp: local path '{s}' must not start with '-'"),
            ));
        }
    }
    auth()?;
    let i = resolve_vm(&p, vm, true, true)?;
    check_name(&i.name, "VM name")?;
    check_name(&i.zone, "zone")?;
    running(&i)?;
    // a local `a:b` would be read as host `a`; `./` keeps it local (absolute paths are already safe)
    let fix = |s: &str, r: Option<(&str, &str)>| match r {
        Some((_, path)) => format!("{}:{path}", i.name),
        None if s.contains(':') && !s.starts_with('/') => format!("./{s}"),
        None => s.to_string(),
    };
    let (project_flag, host_key) = (format!("--project={p}"), format!("--scp-flag={HOST_KEY}"));
    let mut c = backend::gcloud_command(&[
        "compute",
        "scp",
        "--recurse",
        "--zone",
        &i.zone,
        &project_flag,
    ]);
    c.args(SSH_FLAGS)
        .args([host_key, fix(src, rs), fix(dst, rd)]);
    run_child(c, None)
}

fn out(v: &Value) {
    println!("{v}");
}

fn dispatch(c: Cmd) -> Result<i32, AgentError> {
    match c {
        Cmd::List { project, refresh } => out(&json!(vms(&project_of(project)?, refresh)?)),
        Cmd::Projects { refresh } => {
            let ps = match backend::cached_projects() {
                Some((p, _)) if !refresh => p,
                _ => {
                    let p = backend::fetch_projects().map_err(lift)?;
                    backend::store_projects(&p);
                    p
                }
            };
            out(&json!(ps))
        }
        Cmd::Resolve { query, project } => {
            let p = project_of(project)?;
            let mut v = json!(resolve_vm(&p, &query, false, false)?);
            v["project"] = json!(p);
            out(&v)
        }
        Cmd::Exec {
            vm,
            project,
            timeout,
            cmd,
        } => return exec(&vm, project, timeout, &cmd),
        Cmd::Cp { src, dst, project } => return cp(&src, &dst, project),
        Cmd::Tunnel { t } => return tunnel::run(&t),
    }
    Ok(0)
}

/// Entry point; returns the process exit code.
pub fn run(args: &[String]) -> i32 {
    match parse(args).and_then(dispatch) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{}", e.json());
            e.code
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(a: &[&str]) -> Vec<String> {
        a.iter().map(|x| x.to_string()).collect()
    }
    fn vm(n: &str) -> Instance {
        Instance {
            name: n.into(),
            zone: "z".into(),
            status: "RUNNING".into(),
            ip: None,
            internal_ip: None,
            machine_type: "e2".into(),
        }
    }

    #[test]
    fn parses() {
        assert_eq!(
            parse(&s(&["list", "--refresh", "--project", "p"])).unwrap(),
            Cmd::List {
                project: Some("p".into()),
                refresh: true
            }
        );
        assert_eq!(
            parse(&s(&[
                "exec",
                "web",
                "--timeout",
                "5",
                "--",
                "ls",
                "-l",
                "--all"
            ]))
            .unwrap(),
            Cmd::Exec {
                vm: "web".into(),
                project: None,
                timeout: Some(5),
                cmd: s(&["ls", "-l", "--all"])
            }
        );
        assert_eq!(
            parse(&s(&["cp", "a", "web:/b"])).unwrap(),
            Cmd::Cp {
                src: "a".into(),
                dst: "web:/b".into(),
                project: None
            }
        );
    }

    #[test]
    fn usage_errors() {
        for a in [
            &["resolve"][..],
            &["list", "--bogus"],
            &["exec", "web"],
            &["exec", "web", "--"],
            &["list", "--project"],
            &["exec", "w", "--timeout", "x", "--", "a"],
            &["cp", "a"],
            &["projects", "--project", "p"],
        ] {
            assert_eq!(parse(&s(a)).unwrap_err().code, 2, "{a:?}");
        }
    }

    #[test]
    fn remote_split() {
        assert_eq!(split_remote("web:/tmp/x"), Some(("web", "/tmp/x")));
        assert_eq!(split_remote("web:"), Some(("web", "")));
        assert_eq!(split_remote("./a:b"), None);
        assert_eq!(split_remote("/a:b"), None);
        assert_eq!(split_remote("plain"), None);
    }

    #[test]
    fn names_and_dash_paths() {
        for ok in ["web", "web-2", "db.main_1", "0a"] {
            assert!(backend::name_ok(ok), "{ok}");
        }
        for bad in [
            "", "-x", ".x", "_x", "Web", "a b", "a/b", "a:b", "a;b", "a\nb",
        ] {
            assert!(!backend::name_ok(bad), "{bad:?}");
        }
        // rejected before any gcloud call
        assert_eq!(cp("-rf", "web:/b", Some("p".into())).unwrap_err().code, 2);
        assert_eq!(cp("web:/b", "--x", Some("p".into())).unwrap_err().code, 2);
        assert_eq!(
            cp("a", "b", Some("bad project".into())).unwrap_err().code,
            2
        );
    }

    #[test]
    fn matching() {
        let v = [vm("web"), vm("web-2"), vm("db-main")];
        assert_eq!(pick(&v, "web", false).unwrap().name, "web"); // exact beats substring
        assert_eq!(pick(&v, "db", false).unwrap().name, "db-main");
        assert_eq!(pick(&v, "zzzz", false).unwrap_err().code, 3);
        let w = [vm("app-a"), vm("app-b")];
        let e = pick(&w, "app", false).unwrap_err();
        assert_eq!(e.code, 4);
        let j = e.json();
        assert_eq!(j["error"], "ambiguous");
        assert_eq!(j["candidates"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn exact_never_takes_a_fuzzy_hit() {
        let stale = [vm("web-old")];
        let e = pick(&stale, "web", true).unwrap_err();
        assert_eq!((e.code, e.json()["error"].clone()), (3, json!("not_found")));
        assert_eq!(e.json()["candidates"][0]["name"], "web-old");
        assert_eq!(pick(&stale, "web-old", true).unwrap().name, "web-old");
        // no fuzzy candidates at all: not_found without a candidates field
        assert!(
            pick(&stale, "zzz", true)
                .unwrap_err()
                .json()
                .get("candidates")
                .is_none()
        );
        // a same-name pair stays ambiguous under exact, never silently picks one
        let dup = [vm("web"), vm("web")];
        assert_eq!(pick(&dup, "web", true).unwrap_err().code, 4);
    }

    #[test]
    fn timeout_is_bounded() {
        let cmd = s(&["true"]);
        let e = exec("w", None, Some(u64::MAX), &cmd).unwrap_err();
        assert_eq!((e.code, e.json()["error"].clone()), (2, json!("usage")));
    }

    #[test]
    fn error_json() {
        let j = err(6, "not_running", "x").json();
        assert_eq!(j, json!({"error": "not_running", "message": "x"}));
        assert_eq!(
            lift(anyhow::anyhow!("invalid_grant: token expired")).code,
            5
        );
        let e = lift(anyhow::anyhow!(
            "gcloud x failed: noise\nERROR: (gcloud.x) quota exceeded\n"
        ));
        assert_eq!(e.code, 1);
        assert!(e.msg.contains("quota") && !e.msg.contains('\n'));
    }
}
