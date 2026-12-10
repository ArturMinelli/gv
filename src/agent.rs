//! Non-interactive CLI for agents: JSON on stdout, JSON errors on stderr, no TUI, no tty.
//!
//! Commands: `list`, `projects`, `resolve`, `exec`, `cp`, `tunnel`. Exit codes are documented in [`HELP`].
//! Never prompts, except `tunnel stop VM` on a tty with several tunnels; auth failures exit 5.
//! User-supplied vm and project names are validated (`[a-z0-9][a-z0-9._-]*`) and `cp` paths
//! starting with `-` are rejected before gcloud runs.
//! Side effects: reads/writes the cache, spawns gcloud (ssh/scp for `exec`/`cp`, ssh -L for `tunnel`).
use crate::{
    backend,
    model::{GvError, Instance},
    search,
};
use anyhow::Result;
use clap::{Args, Parser, Subcommand};
use serde_json::{Value, json};
use std::{
    io::{IsTerminal, Write},
    os::unix::process::CommandExt,
    process::{Command, Stdio},
    sync::atomic::Ordering,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use backend::tunnel::INTERRUPT;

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
  gv tunnel [--iap] [--detach] [--json] [--project P] <vm> [LOCAL:]REMOTE
                                        forward localhost:LOCAL to vm:REMOTE. Attached by default:
                                        stays up until Ctrl-C; --detach returns and leaves it running
  gv tunnel list [--json]               forwards gv started: LOCAL REMOTE VM STATE AGE (table on a tty)
  gv tunnel stop PORT|VM|--all [--json] stop the forward on a local port, every forward to a VM, or all
  gv tunnel up <vm> <spec>              same as the start form, for VMs named list or stop
P defaults to gcloud's current project. Data is read from the cache unless --refresh or the
cache is missing. <vm>/<query> use the same fuzzy/substring match as `gv ssh`; an exact name wins.
exec/cp re-fetch once if the VM is not found or not RUNNING in the cache. exec joins <cmd...>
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
    backend::ensure_auth().map_err(|_| {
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

/// Flags and positionals of `gv tunnel`; see [`tunnel_op`] for how the positionals are read.
#[derive(Debug, PartialEq, Args)]
pub struct TunnelArgs {
    /// `--iap`
    #[arg(long)]
    iap: bool,
    /// `--detach`
    #[arg(long)]
    detach: bool,
    /// `--json`
    #[arg(long)]
    json: bool,
    /// `--all` (with `stop`)
    #[arg(long)]
    all: bool,
    /// `--project`
    #[arg(long)]
    project: Option<String>,
    /// `list`, `stop PORT|VM`, `up VM SPEC` or `VM SPEC`.
    args: Vec<String>,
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
pub fn pick(vms: &[Instance], q: &str) -> Result<Instance, AgentError> {
    let exact: Vec<_> = vms.iter().filter(|v| v.name == q).collect();
    if let [one] = exact.as_slice() {
        return Ok((*one).clone());
    }
    let mut m = search::matches(vms, q);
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
fn resolve_vm(project: &str, q: &str, need_running: bool) -> Result<Instance, AgentError> {
    let hit = backend::cached_instances(project).and_then(|(v, _)| pick(&v, q).ok());
    match hit {
        Some(i) if !need_running || i.status == "RUNNING" => Ok(i),
        _ => pick(&fetch(project)?, q),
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
    let p = project_of(project)?;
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

/// What `gv tunnel` was asked to do.
#[derive(Debug, PartialEq)]
enum TunnelOp {
    Start { vm: String, spec: String },
    List,
    Stop(Target),
}

/// Which tunnels `gv tunnel stop` acts on.
#[derive(Debug, PartialEq)]
enum Target {
    Port(u16),
    Vm(String),
    All,
}

/// Read the positionals: `list`, `stop PORT|VM`, `stop --all`, `up VM SPEC` or `VM SPEC`.
/// `list` and `stop` are reserved as the first word, so a VM with those names needs `up`.
fn tunnel_op(args: &[String], all: bool) -> Result<TunnelOp, AgentError> {
    let usage = || {
        err(
            2,
            "usage",
            "usage: gv tunnel [--iap] [--detach] [--json] <vm> [LOCAL:]REMOTE | list | stop PORT|VM|--all",
        )
    };
    let s: Vec<&str> = args.iter().map(String::as_str).collect();
    let start = |vm: &str, spec: &str| TunnelOp::Start {
        vm: vm.into(),
        spec: spec.into(),
    };
    Ok(match s[..] {
        ["list"] if !all => TunnelOp::List,
        ["stop"] if all => TunnelOp::Stop(Target::All),
        ["stop", t] if !all => TunnelOp::Stop(target(t)?),
        _ if all => return Err(usage()),
        ["up", vm, spec] => start(vm, spec),
        [vm, spec] if !matches!(vm, "list" | "stop") => start(vm, spec),
        _ => return Err(usage()),
    })
}

/// `PORT` (a number) or a VM name for `stop`.
fn target(t: &str) -> Result<Target, AgentError> {
    match t.parse::<u16>() {
        Ok(p) => Ok(Target::Port(p)),
        Err(_) => {
            check_name(t, "VM name")?;
            Ok(Target::Vm(t.into()))
        }
    }
}

/// `5s`, `12m`, `3h`, `2d`: the coarsest unit that fits.
fn age(secs: u64) -> String {
    match secs {
        0..60 => format!("{secs}s"),
        60..3600 => format!("{}m", secs / 60),
        3600..86400 => format!("{}h", secs / 3600),
        _ => format!("{}d", secs / 86400),
    }
}

fn state(alive: bool) -> &'static str {
    if alive { "up" } else { "dead" }
}

/// The tunnel as JSON with its `state`.
fn tunnel_json(t: &backend::tunnel::Tunnel, alive: bool) -> Value {
    let mut v = json!(t);
    v["state"] = json!(state(alive));
    v
}

/// The status line, e.g. `⇄ localhost:5432 → prod-db:5432 · up (Ctrl-C to stop)`.
fn status(t: &backend::tunnel::Tunnel, tail: &str) -> String {
    format!(
        "⇄ localhost:{} → {}:{} · up {tail}",
        t.local, t.vm, t.remote
    )
}

fn tunnel(a: &TunnelArgs) -> Result<i32, AgentError> {
    let json = a.json || !std::io::stdout().is_terminal();
    match tunnel_op(&a.args, a.all)? {
        TunnelOp::Start { vm, spec } => up(&vm, &spec, a, json),
        TunnelOp::List => {
            list(json);
            Ok(0)
        }
        TunnelOp::Stop(t) => stop(t, json),
    }
}

/// Start a forward; attached (the default on a tty) waits until Ctrl-C or until gcloud exits.
fn up(vm: &str, spec: &str, a: &TunnelArgs, json: bool) -> Result<i32, AgentError> {
    let (local, remote) =
        backend::tunnel::parse_ports(spec).map_err(|e| err(2, "usage", e.to_string()))?;
    let p = project_of(a.project.clone())?;
    auth()?;
    let i = resolve_vm(&p, vm, true)?;
    check_name(&i.name, "VM name")?;
    check_name(&i.zone, "zone")?;
    running(&i)?;

    let detach = a.detach || json;
    if !detach {
        ctrlc::set_handler(|| INTERRUPT.store(true, Ordering::SeqCst))
            .map_err(|e| err(1, "error", e.to_string()))?;
    }
    if std::io::stderr().is_terminal() {
        eprintln!("connecting…");
    }
    let (t, mut child) =
        backend::tunnel::start(&p, &i, local, remote, a.iap, detach).map_err(lift)?;
    if json {
        out(&tunnel_json(&t, true));
        return Ok(0);
    }
    if detach {
        let tail = format!("(detached; stop with: gv tunnel stop {local})");
        println!("{}", status(&t, &tail));
        return Ok(0);
    }
    println!("{}", status(&t, "(Ctrl-C to stop)"));
    loop {
        if child
            .try_wait()
            .map_err(|e| err(1, "error", e.to_string()))?
            .is_some()
        {
            let _ = backend::tunnel::stop(local); // drop the dead registry entry
            return Err(err(
                1,
                "error",
                format!("tunnel {local} to {} exited", i.name),
            ));
        }
        if INTERRUPT.load(Ordering::SeqCst) {
            let _ = backend::tunnel::stop(local);
            println!("stopped");
            return Ok(0);
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn list(json: bool) {
    let v = backend::tunnel::list();
    if json {
        out(&json!(
            v.iter()
                .map(|(t, alive)| tunnel_json(t, *alive))
                .collect::<Vec<_>>()
        ));
        return;
    }
    if v.is_empty() {
        println!("no tunnels");
        return;
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    println!("{:<8}{:<8}{:<18}{:<7}AGE", "LOCAL", "REMOTE", "VM", "STATE");
    for (t, alive) in v {
        let a = age(now.saturating_sub(t.started));
        println!(
            "{:<8}{:<8}{:<18}{:<7}{a}",
            t.local,
            t.remote,
            t.vm,
            state(alive)
        );
    }
}

/// Stop the matching tunnels. A `stop VM` with several matches asks on a tty, else stops them all.
fn stop(target: Target, json: bool) -> Result<i32, AgentError> {
    let mut hits: Vec<_> = backend::tunnel::list()
        .into_iter()
        .map(|(t, _)| t)
        .filter(|t| match &target {
            Target::Port(p) => t.local == *p,
            Target::Vm(v) => t.vm == *v,
            Target::All => true,
        })
        .collect();
    if hits.is_empty() && target != Target::All {
        let what = match &target {
            Target::Port(p) => format!("port {p}"),
            Target::Vm(v) => format!("VM '{v}'"),
            Target::All => unreachable!(),
        };
        return Err(err(3, "not_found", format!("no tunnel on {what}")));
    }
    if matches!(target, Target::Vm(_)) && hits.len() > 1 && std::io::stdin().is_terminal() {
        hits = choose(hits)?;
    }

    let mut ports = vec![];
    for t in &hits {
        backend::tunnel::stop(t.local).map_err(lift)?;
        ports.push(t.local);
    }
    if json {
        out(&json!({"stopped": ports}));
    } else if hits.is_empty() {
        println!("no tunnels");
    }
    for t in &hits {
        if !json {
            println!("stopped localhost:{} → {}:{}", t.local, t.vm, t.remote);
        }
    }
    Ok(0)
}

/// Ask which of several tunnels to stop: a number, or `a` for all.
fn choose(hits: Vec<backend::tunnel::Tunnel>) -> Result<Vec<backend::tunnel::Tunnel>, AgentError> {
    for (n, t) in hits.iter().enumerate() {
        eprintln!("  {}) localhost:{} → {}:{}", n + 1, t.local, t.vm, t.remote);
    }
    eprint!("stop which? [1-{}, a=all]: ", hits.len());
    let _ = std::io::stderr().flush();
    let mut line = String::new();
    std::io::stdin()
        .read_line(&mut line)
        .map_err(|e| err(1, "error", e.to_string()))?;
    match line.trim() {
        "a" => Ok(hits),
        n => match n
            .parse::<usize>()
            .ok()
            .filter(|n| (1..=hits.len()).contains(n))
        {
            Some(n) => Ok(vec![hits[n - 1].clone()]),
            None => Err(err(2, "usage", format!("not a choice: '{n}'"))),
        },
    }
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
        Cmd::Tunnel { t } => return tunnel(&t),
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
    fn tunnel_forms() {
        let t = |a: &[&str], all| tunnel_op(&s(a), all);
        let start = |vm: &str, spec: &str| TunnelOp::Start {
            vm: vm.into(),
            spec: spec.into(),
        };
        assert_eq!(t(&["list"], false).unwrap(), TunnelOp::List);
        assert_eq!(
            t(&["stop", "5432"], false).unwrap(),
            TunnelOp::Stop(Target::Port(5432))
        );
        assert_eq!(
            t(&["stop", "web"], false).unwrap(),
            TunnelOp::Stop(Target::Vm("web".into()))
        );
        assert_eq!(t(&["stop"], true).unwrap(), TunnelOp::Stop(Target::All));
        assert_eq!(t(&["web", "5432"], false).unwrap(), start("web", "5432"));
        assert_eq!(
            t(&["up", "web", "5433:5432"], false).unwrap(),
            start("web", "5433:5432")
        );
        // reserved words need `up`
        assert_eq!(
            t(&["up", "list", "5432"], false).unwrap(),
            start("list", "5432")
        );
        assert_eq!(
            t(&["up", "stop", "5432"], false).unwrap(),
            start("stop", "5432")
        );
        for (a, all) in [
            (&[][..], false),
            (&["5432"], false),
            (&["web"], false),
            (&["stop"], false),
            (&["list", "5432"], false),
            (&["stop", "web", "x"], false),
            (&["stop", "bad name"], false),
            (&["list"], true),
            (&["web", "5432"], true),
            (&["stop", "web"], true),
        ] {
            assert_eq!(t(a, all).unwrap_err().code, 2, "{a:?} {all}");
        }
    }

    #[test]
    fn tunnel_flags_parse() {
        assert_eq!(
            parse(&s(&["tunnel", "--iap", "--json", "web", "5432"])).unwrap(),
            Cmd::Tunnel {
                t: TunnelArgs {
                    iap: true,
                    detach: false,
                    json: true,
                    all: false,
                    project: None,
                    args: s(&["web", "5432"]),
                }
            }
        );
        let Cmd::Tunnel { t } = parse(&s(&["tunnel", "stop", "--all"])).unwrap() else {
            panic!("not a tunnel command");
        };
        assert!(t.all && t.args == ["stop"]);
    }

    #[test]
    fn age_and_state() {
        assert_eq!(age(0), "0s");
        assert_eq!(age(59), "59s");
        assert_eq!(age(60), "1m");
        assert_eq!(age(3599), "59m");
        assert_eq!(age(3600), "1h");
        assert_eq!(age(86400), "1d");
        assert_eq!((state(true), state(false)), ("up", "dead"));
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
