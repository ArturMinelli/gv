//! Non-interactive CLI for agents: JSON on stdout, JSON errors on stderr, no TUI, no tty.
//!
//! Commands: `list`, `projects`, `resolve`, `exec`, `cp`. Exit codes are documented in [`HELP`].
//! Never prompts; auth failures exit 5. User-supplied vm and project names are validated
//! (`[a-z0-9][a-z0-9._-]*`) and `cp` paths starting with `-` are rejected before gcloud runs.
//! Side effects: reads/writes the cache, spawns gcloud (ssh/scp for `exec`/`cp`).
use crate::{backend, model::Instance, tui};
use anyhow::Result;
use serde_json::{Value, json};
use std::{
    os::unix::process::CommandExt,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

/// Help text for the agent commands.
pub const HELP: &str = "agent commands (no TUI, no tty needed; JSON on stdout):
  gv list [--project P] [--refresh]     JSON array of {name,zone,status,ip,internal_ip,machine_type}
  gv projects [--refresh]               JSON array of {id,name}
  gv resolve <query> [--project P]      JSON object of the one matching VM, plus \"project\"
  gv exec <vm> [--project P] [--timeout SECS] -- <cmd...>
                                        run cmd over non-interactive ssh; remote stdout/stderr pass
                                        through, exit code = remote exit code (255 = ssh failure;
                                        remote codes may collide with gv's own 1-6)
  gv cp <src> <dst> [--project P]       scp (recursive); either side may be <vm>:<path>
P defaults to gcloud's current project. Data is read from the cache unless --refresh or the
cache is missing. <vm>/<query> use the same fuzzy/substring match as `gv ssh`; an exact name wins.
exec/cp re-fetch once if the VM is not found or not RUNNING in the cache. exec joins <cmd...>
with spaces and the remote shell parses it, so pass one quoted string for pipes/redirects.
Errors: one line of JSON on stderr: {\"error\":CODE,\"message\":...,\"candidates\":[...]?}
exit codes: 0 ok | 1 generic (incl. timeout) | 2 usage | 3 not found | 4 ambiguous (see candidates)
            5 auth (run `gcloud auth login`; never reauths interactively) | 6 VM not running
            exec: remote exit codes are passed through unchanged, so they can equal gv's own 1-6";

/// Agent-CLI failure: becomes one JSON line on stderr ([`Err::json`]) and process exit `code`.
#[derive(Debug)]
pub struct Err {
    /// Process exit code (1 generic, 2 usage, 3 not found, 4 ambiguous, 5 auth, 6 not running).
    pub code: i32,
    kind: &'static str,
    msg: String,
    cands: Option<Vec<Instance>>,
}

fn err(code: i32, kind: &'static str, msg: impl Into<String>) -> Err {
    Err {
        code,
        kind,
        msg: msg.into(),
        cands: None,
    }
}

impl Err {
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
fn lift(e: anyhow::Error) -> Err {
    let s = format!("{e:#}");
    if tui::is_auth(&s) {
        err(
            5,
            "auth",
            "gcloud credentials missing or expired; run `gcloud auth login`",
        )
    } else {
        err(1, "error", one_line(&s))
    }
}

fn one_line(s: &str) -> String {
    let f = backend::errors::friendly(s);
    format!("{}: {}", f.title, f.hint)
}

fn auth() -> Result<(), Err> {
    backend::ensure_auth().map_err(|_| {
        err(
            5,
            "auth",
            "gcloud credentials missing or expired; run `gcloud auth login`",
        )
    })
}

/// A parsed agent command; see [`HELP`] for the meaning of each field.
#[derive(Debug, PartialEq)]
pub enum Cmd {
    /// `gv list`
    List {
        /// `--project`
        project: Option<String>,
        /// `--refresh`
        refresh: bool,
    },
    /// `gv projects`
    Projects {
        /// `--refresh`
        refresh: bool,
    },
    /// `gv resolve`
    Resolve {
        /// Fuzzy VM query.
        query: String,
        /// `--project`
        project: Option<String>,
    },
    /// `gv exec`
    Exec {
        /// Fuzzy VM query.
        vm: String,
        /// `--project`
        project: Option<String>,
        /// `--timeout` seconds.
        timeout: Option<u64>,
        /// Remote command words after `--`.
        cmd: Vec<String>,
    },
    /// `gv cp`
    Cp {
        /// Source; `vm:path` for remote.
        src: String,
        /// Destination; `vm:path` for remote.
        dst: String,
        /// `--project`
        project: Option<String>,
    },
}

/// True if `c` is an agent subcommand name.
pub fn is_agent(c: &str) -> bool {
    matches!(c, "list" | "projects" | "resolve" | "exec" | "cp")
}

/// Parse `args` (subcommand first, e.g. `["list", "--refresh"]`; must be non-empty and satisfy
/// [`is_agent`]).
///
/// # Errors
/// An [`Err`] with code 2 on unknown flags, missing values or wrong positional count.
pub fn parse(args: &[String]) -> Result<Cmd, Err> {
    let usage = |m: String| err(2, "usage", m);
    let name = args[0].as_str();
    let (head, cmd) = match args.iter().position(|a| a == "--") {
        Some(i) if name == "exec" => (&args[1..i], args[i + 1..].to_vec()),
        _ => (&args[1..], vec![]),
    };
    let (mut project, mut refresh, mut timeout, mut pos) = (None, false, None, vec![]);
    let mut it = head.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--refresh" => refresh = true,
            "--project" => {
                project = Some(
                    it.next()
                        .ok_or_else(|| usage("--project needs a value".into()))?
                        .clone(),
                )
            }
            "--timeout" => {
                let v = it
                    .next()
                    .ok_or_else(|| usage("--timeout needs a value".into()))?;
                timeout = Some(
                    v.parse()
                        .map_err(|_| usage(format!("bad --timeout '{v}'")))?,
                );
            }
            f if f.starts_with("--") => return Err(usage(format!("unknown flag '{f}'"))),
            _ => pos.push(a.clone()),
        }
    }
    let need = |n: usize| {
        (pos.len() == n).then_some(()).ok_or_else(|| {
            usage(format!(
                "gv {name}: expected {n} argument(s), got {}",
                pos.len()
            ))
        })
    };
    // flags that do not apply to a command are usage errors, not silently ignored
    let bad = |ok: bool, f: &str| {
        (!ok)
            .then(|| usage(format!("gv {name}: {f} not supported")))
            .map_or(Ok(()), Err)
    };
    match name {
        "list" => {
            need(0)?;
            bad(timeout.is_none(), "--timeout")?;
            Ok(Cmd::List { project, refresh })
        }
        "projects" => {
            need(0)?;
            bad(
                project.is_none() && timeout.is_none(),
                "--project/--timeout",
            )?;
            Ok(Cmd::Projects { refresh })
        }
        "resolve" => {
            need(1)?;
            bad(!refresh && timeout.is_none(), "--refresh/--timeout")?;
            Ok(Cmd::Resolve {
                query: pos.remove(0),
                project,
            })
        }
        "exec" => {
            need(1)?;
            bad(!refresh, "--refresh")?;
            if cmd.is_empty() {
                return Err(usage(
                    "gv exec <vm> -- <cmd...>: missing command after --".into(),
                ));
            }
            Ok(Cmd::Exec {
                vm: pos.remove(0),
                project,
                timeout,
                cmd,
            })
        }
        _ => {
            need(2)?;
            bad(!refresh && timeout.is_none(), "--refresh/--timeout")?;
            Ok(Cmd::Cp {
                dst: pos.remove(1),
                src: pos.remove(0),
                project,
            })
        }
    }
}

/// Pick the single VM for `q`: an exact name wins, else fuzzy matches must be unique.
pub fn pick(vms: &[Instance], q: &str) -> Result<Instance, Err> {
    let exact: Vec<_> = vms.iter().filter(|v| v.name == q).collect();
    if let [one] = exact.as_slice() {
        return Ok((*one).clone());
    }
    let mut m = tui::quick_matches(vms, q);
    match m.len() {
        0 => Err(err(3, "not_found", format!("no VM matches '{q}'"))),
        1 => Ok(m.remove(0)),
        n => Err(Err {
            cands: Some(m),
            ..err(4, "ambiguous", format!("{n} VMs match '{q}'"))
        }),
    }
}

fn project_of(p: Option<String>) -> Result<String, Err> {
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

fn fetch(project: &str) -> Result<Vec<Instance>, Err> {
    let vms = backend::fetch_instances(project).map_err(lift)?;
    backend::store_instances(project, &vms);
    Ok(vms)
}

fn vms(project: &str, refresh: bool) -> Result<Vec<Instance>, Err> {
    match backend::cached_instances(project) {
        Some((v, _)) if !refresh => Ok(v),
        _ => fetch(project),
    }
}

/// Resolve from cache; if the hit is missing or (when `need_running`) not RUNNING (miss or stale status), refetch once.
fn resolve_vm(project: &str, q: &str, need_running: bool) -> Result<Instance, Err> {
    let hit = backend::cached_instances(project).and_then(|(v, _)| pick(&v, q).ok());
    match hit {
        Some(i) if !need_running || i.status == "RUNNING" => Ok(i),
        _ => pick(&fetch(project)?, q),
    }
}

fn running(i: &Instance) -> Result<(), Err> {
    (i.status == "RUNNING").then_some(()).ok_or_else(|| {
        err(
            6,
            "not_running",
            format!("VM '{}' is {}, not RUNNING", i.name, i.status),
        )
    })
}

const SSH_FLAGS: [&str; 2] = ["--quiet", "--verbosity=error"];
// Note: gcloud itself emits `-o StrictHostKeyChecking=yes|no` BEFORE `--ssh-flag` values and ssh
// keeps the first value, so this flag is effectively ignored: gcloud's own policy decides (verified
// with `gcloud compute ssh --dry-run`). Kept as a harmless hint; it never weakens `yes`.
const HOST_KEY: &str = "-oStrictHostKeyChecking=accept-new";

/// gcloud gets these as argv: accept only `[a-z0-9][a-z0-9._-]*`.
fn valid_name(s: &str) -> bool {
    let mut cs = s.chars();
    cs.next()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && cs.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'))
}

fn check_name(s: &str, what: &str) -> Result<(), Err> {
    valid_name(s)
        .then_some(())
        .ok_or_else(|| err(2, "usage", format!("invalid {what} '{s}'")))
}

fn exec(
    vm: &str,
    project: Option<String>,
    timeout: Option<u64>,
    cmd: &[String],
) -> Result<i32, Err> {
    let p = project_of(project)?;
    check_name(&p, "project")?;
    auth()?;
    let i = resolve_vm(&p, vm, true)?;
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

fn run_child(mut c: Command, timeout: Option<u64>) -> Result<i32, Err> {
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
            let _ = Command::new("kill")
                .args(["-KILL", "--", &format!("-{}", ch.id())])
                .status();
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

fn cp(src: &str, dst: &str, project: Option<String>) -> Result<i32, Err> {
    let p = project_of(project)?;
    check_name(&p, "project")?;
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
    let i = resolve_vm(&p, vm, true)?;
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

fn dispatch(c: Cmd) -> Result<i32, Err> {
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
            let mut v = json!(resolve_vm(&p, &query, false)?);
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
    }
    Ok(0)
}

/// Entry point; returns the process exit code.
pub fn run(args: &[String]) -> i32 {
    match parse(args).and_then(dispatch) {
        Ok(c) => c,
        Result::Err(e) => {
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
            assert!(valid_name(ok), "{ok}");
        }
        for bad in [
            "", "-x", ".x", "_x", "Web", "a b", "a/b", "a:b", "a;b", "a\nb",
        ] {
            assert!(!valid_name(bad), "{bad:?}");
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
        assert_eq!(pick(&v, "web").unwrap().name, "web"); // exact beats substring
        assert_eq!(pick(&v, "db").unwrap().name, "db-main");
        assert_eq!(pick(&v, "zzzz").unwrap_err().code, 3);
        let w = [vm("app-a"), vm("app-b")];
        let e = pick(&w, "app").unwrap_err();
        assert_eq!(e.code, 4);
        let j = e.json();
        assert_eq!(j["error"], "ambiguous");
        assert_eq!(j["candidates"].as_array().unwrap().len(), 2);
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
