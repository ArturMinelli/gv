//! `gv tunnel`: start, list and stop the port forwards in [`backend::tunnel`]'s registry.
use super::{
    AgentError, auth, check_name, connect_ok, err, lift, out, project_of, resolve_vm, running,
};
use crate::backend::provider::labels;
use crate::backend::{
    self,
    tunnel::{INTERRUPT, Tunnel},
};
use clap::Args;
use serde_json::{Value, json};
use std::{
    io::{IsTerminal, Write},
    process::Child,
    sync::atomic::Ordering,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// How often an attached tunnel checks for Ctrl-C and for gcloud exiting.
const POLL: Duration = Duration::from_millis(200);

/// Flags and positionals of `gv tunnel`; see [`Op::parse`] for how the positionals are read.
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

/// What `gv tunnel` was asked to do.
#[derive(Debug, PartialEq)]
enum Op {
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

impl Target {
    fn matches(&self, t: &Tunnel) -> bool {
        match self {
            Self::Port(p) => t.local == *p,
            Self::Vm(v) => t.vm == *v,
            Self::All => true,
        }
    }
}

impl std::fmt::Display for Target {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Self::Port(p) => write!(f, "port {p}"),
            Self::Vm(v) => write!(f, "VM '{v}'"),
            Self::All => f.write_str("any port"),
        }
    }
}

impl Op {
    /// Read the positionals: `list`, `stop PORT|VM`, `stop --all`, `up VM SPEC` or `VM SPEC`.
    /// `list` and `stop` are reserved as the first word, so a VM with those names needs `up`.
    fn parse(args: &[String], all: bool) -> Result<Self, AgentError> {
        let usage = || {
            err(
                2,
                "usage",
                "usage: gv tunnel [--iap] [--detach] [--json] <vm> [LOCAL:]REMOTE | list | stop PORT|VM|--all",
            )
        };
        let s: Vec<&str> = args.iter().map(String::as_str).collect();
        let start = |vm: &str, spec: &str| Self::Start {
            vm: vm.into(),
            spec: spec.into(),
        };
        Ok(match s[..] {
            ["list"] if !all => Self::List,
            ["stop"] if all => Self::Stop(Target::All),
            ["stop", t] if !all => Self::Stop(match t.parse() {
                Ok(p) => Target::Port(p),
                Err(_) => {
                    check_name(t, "VM name")?;
                    Target::Vm(t.into())
                }
            }),
            _ if all => return Err(usage()),
            ["up", vm, spec] => start(vm, spec),
            [vm, spec] if !matches!(vm, "list" | "stop") => start(vm, spec),
            _ => return Err(usage()),
        })
    }
}

/// Run `gv tunnel`; returns the exit code.
pub(super) fn run(a: &TunnelArgs) -> Result<i32, AgentError> {
    let json = a.json || !std::io::stdout().is_terminal();
    match Op::parse(&a.args, a.all)? {
        Op::Start { vm, spec } => start(&vm, &spec, a, json),
        Op::List => {
            list(json);
            Ok(0)
        }
        Op::Stop(t) => stop(&t, json),
    }
}

/// Start a forward. JSON output implies detached: nobody is there to press Ctrl-C.
fn start(vm: &str, spec: &str, a: &TunnelArgs, json: bool) -> Result<i32, AgentError> {
    let (local, remote) =
        backend::tunnel::parse_ports(spec).map_err(|e| err(2, "usage", e.to_string()))?;
    let p = project_of(a.project.clone())?;
    connect_ok()?;
    auth()?;
    let i = resolve_vm(&p, vm, true, true)?;
    check_name(&i.name, "VM name")?;
    check_name(&i.zone, &labels().region_col.to_lowercase())?;
    running(&i)?;

    let detach = a.detach || json;
    if !detach {
        // before `start`, so Ctrl-C while connecting aborts it
        ctrlc::set_handler(|| INTERRUPT.store(true, Ordering::SeqCst))
            .map_err(|e| err(1, "error", e.to_string()))?;
    }
    if std::io::stderr().is_terminal() {
        eprintln!("connecting…");
    }
    let (t, child) = backend::tunnel::start(&p, &i, local, remote, a.iap, detach).map_err(lift)?;
    if json {
        out(&tunnel_json(&t, true));
    } else if detach {
        println!(
            "{}",
            status(&t, &format!("detached; stop with: gv tunnel stop {local}"))
        );
    } else {
        println!("{}", status(&t, "Ctrl-C to stop"));
        return attach(&t, child);
    }
    Ok(0)
}

/// Hold the tunnel until Ctrl-C (exit 0) or until gcloud dies (exit 1). Either way the process
/// group and registry entry are cleaned up before returning.
fn attach(t: &Tunnel, mut child: Child) -> Result<i32, AgentError> {
    let died = loop {
        match child.try_wait() {
            Ok(None) if !INTERRUPT.load(Ordering::SeqCst) => std::thread::sleep(POLL),
            Ok(None) => break false,
            // a child we cannot query cannot be supervised: tear it down too
            Ok(Some(_)) | Err(_) => break true,
        }
    };
    let _ = backend::tunnel::stop(t.local);
    let _ = child.wait();
    if died {
        return Err(err(
            1,
            "error",
            format!("tunnel {} to {} exited", t.local, t.vm),
        ));
    }
    println!("stopped");
    Ok(0)
}

fn list(json: bool) {
    let rows = backend::tunnel::list();
    if json {
        out(&Value::Array(
            rows.iter()
                .map(|(t, alive)| tunnel_json(t, *alive))
                .collect(),
        ));
    } else if rows.is_empty() {
        println!("no tunnels");
    } else {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        print!("{}", table(&rows, now));
    }
}

/// Stop the matching tunnels. `stop VM` with several matches asks on a terminal (never in JSON
/// mode, where nobody can answer), else stops them all.
fn stop(target: &Target, json: bool) -> Result<i32, AgentError> {
    let mut hits: Vec<Tunnel> = backend::tunnel::list()
        .into_iter()
        .map(|(t, _)| t)
        .filter(|t| target.matches(t))
        .collect();
    if hits.is_empty() && *target != Target::All {
        return Err(err(3, "not_found", format!("no tunnel on {target}")));
    }
    if matches!(target, Target::Vm(_)) && hits.len() > 1 && !json && std::io::stdin().is_terminal()
    {
        hits = choose(hits)?;
    }
    // one failing stop must not leave the others running
    let (mut stopped, mut failed) = (vec![], vec![]);
    for t in hits {
        match backend::tunnel::stop(t.local) {
            Ok(()) => stopped.push(t),
            Err(e) => failed.push((t, lift(e))),
        }
    }
    if json {
        out(&stop_json(&stopped, &failed));
    } else if stopped.is_empty() && failed.is_empty() {
        println!("no tunnels");
    }
    if !json {
        for t in &stopped {
            println!("stopped {}", t.route());
        }
        for (t, e) in &failed {
            eprintln!("could not stop {}: {}", t.route(), e.msg);
        }
    }
    Ok(if failed.is_empty() { 0 } else { 1 })
}

/// `{"stopped":[ports]}`, plus `"failed":[{"local","message"}]` only when something failed.
fn stop_json(stopped: &[Tunnel], failed: &[(Tunnel, AgentError)]) -> Value {
    let mut v = json!({"stopped": stopped.iter().map(|t| t.local).collect::<Vec<_>>()});
    if !failed.is_empty() {
        v["failed"] = failed
            .iter()
            .map(|(t, e)| json!({"local": t.local, "message": e.msg}))
            .collect();
    }
    v
}

/// Ask which of several tunnels to stop.
fn choose(hits: Vec<Tunnel>) -> Result<Vec<Tunnel>, AgentError> {
    for (n, t) in hits.iter().enumerate() {
        eprintln!("  {}) {}", n + 1, t.route());
    }
    eprint!("stop which? [1-{}, a=all]: ", hits.len());
    let _ = std::io::stderr().flush();
    let mut line = String::new();
    std::io::stdin()
        .read_line(&mut line)
        .map_err(|e| err(1, "error", e.to_string()))?;
    selection(&line, hits)
}

/// Apply an answer to [`choose`]: a 1-based number, or `a` for all.
fn selection(answer: &str, mut hits: Vec<Tunnel>) -> Result<Vec<Tunnel>, AgentError> {
    let answer = answer.trim();
    if answer == "a" {
        return Ok(hits);
    }
    match answer.parse::<usize>() {
        Ok(n) if (1..=hits.len()).contains(&n) => Ok(vec![hits.swap_remove(n - 1)]),
        _ => Err(err(2, "usage", format!("not a choice: '{answer}'"))),
    }
}

fn state(alive: bool) -> &'static str {
    if alive { "up" } else { "dead" }
}

/// The tunnel as JSON with its `state`.
fn tunnel_json(t: &Tunnel, alive: bool) -> Value {
    let mut v = json!(t);
    v["state"] = json!(state(alive));
    v
}

/// The status line, e.g. `⇄ localhost:5432 → prod-db:5432 · up (Ctrl-C to stop)`.
fn status(t: &Tunnel, note: &str) -> String {
    format!("⇄ {} · up ({note})", t.route())
}

/// The `list` table; the VM column grows to fit the longest name.
fn table(rows: &[(Tunnel, bool)], now: u64) -> String {
    let w = rows.iter().map(|(t, _)| t.vm.len()).fold(16, usize::max) + 2;
    let mut s = format!(
        "{:<8}{:<8}{:<w$}{:<7}AGE\n",
        "LOCAL", "REMOTE", "VM", "STATE"
    );
    for (t, alive) in rows {
        let age = age(now.saturating_sub(t.started));
        let (l, r, vm, st) = (t.local, t.remote, &t.vm, state(*alive));
        s += &format!("{l:<8}{r:<8}{vm:<w$}{st:<7}{age}\n");
    }
    s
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::{Cmd, parse};

    fn s(a: &[&str]) -> Vec<String> {
        a.iter().map(|x| x.to_string()).collect()
    }
    fn tun(vm: &str, local: u16) -> Tunnel {
        Tunnel {
            vm: vm.into(),
            zone: "z".into(),
            project: "p".into(),
            local,
            remote: 5432,
            iap: false,
            pid: 1,
            started: 100,
            detached: true,
            provider: "gcp".into(),
        }
    }

    #[test]
    fn forms() {
        let t = |a: &[&str], all| Op::parse(&s(a), all);
        let start = |vm: &str, spec: &str| Op::Start {
            vm: vm.into(),
            spec: spec.into(),
        };
        assert_eq!(t(&["list"], false).unwrap(), Op::List);
        assert_eq!(
            t(&["stop", "5432"], false).unwrap(),
            Op::Stop(Target::Port(5432))
        );
        assert_eq!(
            t(&["stop", "web"], false).unwrap(),
            Op::Stop(Target::Vm("web".into()))
        );
        assert_eq!(t(&["stop"], true).unwrap(), Op::Stop(Target::All));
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
        // a number beyond u16 is a (valid) VM name, not a port
        assert_eq!(
            t(&["stop", "70000"], false).unwrap(),
            Op::Stop(Target::Vm("70000".into()))
        );
        for (a, all) in [
            (&[][..], false),
            (&["5432"], false),
            (&["web"], false),
            (&["stop"], false),
            (&["list", "5432"], false),
            (&["list", "web"], false),
            (&["stop", "web", "x"], false),
            (&["stop", "bad name"], false),
            (&["stop", "-x"], false),
            (&["up", "web", "1", "2"], false),
            (&["list"], true),
            (&["web", "5432"], true),
            (&["stop", "web"], true),
        ] {
            assert_eq!(Op::parse(&s(a), all).unwrap_err().code, 2, "{a:?} {all}");
        }
    }

    #[test]
    fn flags_parse() {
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
        assert_eq!(parse(&s(&["tunnel", "--bogus"])).unwrap_err().code, 2);
    }

    #[test]
    fn target_matching() {
        let t = tun("web", 5433);
        assert!(Target::Port(5433).matches(&t) && !Target::Port(5432).matches(&t));
        assert!(Target::Vm("web".into()).matches(&t) && !Target::Vm("we".into()).matches(&t));
        assert!(Target::All.matches(&t));
    }

    #[test]
    fn answers() {
        let hits = || vec![tun("a", 1), tun("b", 2)];
        assert_eq!(selection("a\n", hits()).unwrap().len(), 2);
        assert_eq!(selection(" 2 \n", hits()).unwrap(), vec![tun("b", 2)]);
        for bad in ["", "0", "3", "x", "-1"] {
            assert_eq!(selection(bad, hits()).unwrap_err().code, 2, "{bad:?}");
        }
    }

    #[test]
    fn age_and_state() {
        assert_eq!(age(0), "0s");
        assert_eq!(age(59), "59s");
        assert_eq!(age(60), "1m");
        assert_eq!(age(3599), "59m");
        assert_eq!(age(3600), "1h");
        assert_eq!(age(86399), "23h");
        assert_eq!(age(86400), "1d");
        assert_eq!((state(true), state(false)), ("up", "dead"));
    }

    #[test]
    fn stop_report_shape() {
        let ok = stop_json(&[tun("a", 1)], &[]);
        assert_eq!(ok, json!({"stopped": [1]}));
        let bad = stop_json(&[], &[(tun("b", 2), err(1, "error", "boom"))]);
        assert_eq!(
            bad,
            json!({"stopped": [], "failed": [{"local": 2, "message": "boom"}]})
        );
    }

    #[test]
    fn output() {
        let t = tun("prod-db", 5433);
        assert_eq!(
            status(&t, "Ctrl-C to stop"),
            "⇄ localhost:5433 → prod-db:5432 · up (Ctrl-C to stop)"
        );
        let j = tunnel_json(&t, false);
        assert_eq!(
            (&j["state"], &j["local"], &j["vm"]),
            (&json!("dead"), &json!(5433), &json!("prod-db"))
        );

        let long = "a-very-long-vm-name";
        let out = table(&[(t, true), (tun(long, 6000), false)], 160);
        let lines: Vec<&str> = out.lines().collect();
        assert!(lines[0].starts_with("LOCAL   REMOTE  VM") && lines[0].ends_with("STATE  AGE"));
        assert!(lines[1].starts_with("5433    5432    prod-db") && lines[1].ends_with("up     1m"));
        // the longest name still gets a gap before STATE
        assert!(lines[2].contains(&format!("{long}  dead")) && lines[2].ends_with("dead   1m"));
    }
}
