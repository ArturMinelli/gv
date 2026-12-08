//! Argument parsing and dispatch for the `gv` binary.
//!
//! [`main`] is the whole program: it parses `std::env::args`, runs the picker, the
//! `ssh`/`refresh` commands or the [`agent`] JSON commands, prints errors in a friendly
//! form and exits the process.

use crate::{
    agent, backend,
    model::{self, Action},
    tui,
};
use anyhow::Result;
use std::io::IsTerminal;

/// `gv <version>`, as printed by `gv --version`.
pub fn version() -> String {
    format!("gv {}", env!("CARGO_PKG_VERSION"))
}

/// Help text for the interactive commands (`gv --help` appends [`agent::HELP`]).
pub const HELP: &str = "gv - pick a GCP VM and connect

usage:
  gv                 VM picker for the current project
  gv project         open on the project picker
  gv ssh [--iap] [query]  pre-filtered picker; a single match connects at once
                     --iap tunnels through Identity-Aware Proxy
  gv refresh         refetch projects + instances into the cache
  gv --help | --version

agent (non-interactive, JSON): gv list|projects|resolve|exec|cp  (see `gv help agent`)

keys: enter ssh | ctrl-t ssh via IAP | tab project | ctrl-y copy ip
      ctrl-r refresh | ctrl-j/k or arrows move | esc quit";

/// Run `f`; if it fails with an auth error, reauth on the tty and retry once.
fn with_auth<T>(f: impl Fn() -> Result<T>) -> Result<T> {
    match f() {
        Err(e) if tui::is_auth(&format!("{e:#}")) => {
            backend::ensure_auth()?;
            f()
        }
        r => r,
    }
}

/// `gv refresh`: refetch projects and the current project's VMs into the cache.
///
/// Writes the cache files; reauthenticates on the tty once if gcloud reports an auth error.
fn refresh() -> Result<()> {
    let projects = with_auth(backend::fetch_projects)?;
    backend::store_projects(&projects);

    let Some(p) = backend::current_project() else {
        println!("refreshed {} projects (no active project)", projects.len());
        return Ok(());
    };

    let vms = with_auth(|| backend::fetch_instances(&p))?;
    backend::store_instances(&p, &vms);
    println!(
        "refreshed {} projects, {} VMs in {p}",
        projects.len(),
        vms.len()
    );

    Ok(())
}

/// Program entry: runs the CLI, prints failures (friendly, or `gv: ...` for usage errors)
/// to stderr and exits with the resulting code. Never returns.
pub fn main() -> ! {
    if let Some(w) = backend::secret_file_warning() {
        eprintln!("{w}"); // before any TUI/alt screen
    }
    let code = match run(std::env::args().skip(1).collect()) {
        Ok(c) => c,
        Err(e) => {
            let msg = format!("{e:#}");
            if let Some(u) = msg.strip_prefix("usage: ") {
                eprintln!("gv: {u}");
            } else {
                let f = backend::errors::friendly(&msg);
                eprint!("{}", backend::errors::render(&f.title, &f.hint, &[]));
            }
            1
        }
    };
    std::process::exit(code);
}

/// Dispatch `args` (without argv[0]). Returns the exit code; usage errors are `Err` with a `usage: ` prefix.
fn run(mut args: Vec<String>) -> Result<i32> {
    if args.first().is_some_and(|a| agent::is_agent(a)) {
        return Ok(agent::run(&args));
    }
    if args.first().is_some_and(|a| a == "help") && args.get(1).is_some_and(|a| a == "agent") {
        println!("{}", agent::HELP);
        return Ok(0);
    }
    let demo = args.iter().any(|a| a == "--demo");
    args.retain(|a| a != "--demo");

    let mut opts = tui::Opts {
        picker: false,
        query: String::new(),
        demo,
        iap: false,
    };

    match args.first().map(String::as_str) {
        None => {}
        Some("-V" | "--version") => {
            println!("{}", version());
            return Ok(0);
        }
        Some("-h" | "--help" | "help") => {
            println!("{HELP}\n\n{}", agent::HELP);
            return Ok(0);
        }
        Some("refresh") => return refresh().map(|_| 0),
        Some("project") => opts.picker = true,
        Some("ssh") => {
            let iap = args.iter().any(|a| a == "--iap");
            args.retain(|a| a != "--iap");
            let act = if iap { Action::SshIap } else { Action::Ssh };
            opts.iap = iap;
            if let Some(f) = args[1..].iter().find(|a| a.starts_with('-')) {
                anyhow::bail!("usage: unknown option '{f}' for ssh (try gv --help)");
            }
            opts.query = args[1..].join(" ");

            // one match: skip the TUI
            let cached = backend::current_project()
                .and_then(|p| Some((backend::cached_instances(&p)?.0, p)));
            if let (Some((vms, p)), false, false) = (cached, demo, opts.query.is_empty()) {
                match tui::quick_matches(&vms, &opts.query).as_slice() {
                    [one] => return connect(act, &p, one, false),
                    [] => anyhow::bail!(
                        "usage: no VM matches '{}' in project {p} (gv refresh to update the cache)",
                        opts.query
                    ),
                    _ => {}
                }
            }
        }
        Some(a) => anyhow::bail!("usage: unknown command '{a}' (try gv --help)"),
    }

    if !demo && !(std::io::stdin().is_terminal() && std::io::stdout().is_terminal()) {
        anyhow::bail!(
            "usage: gv needs an interactive terminal (for scripts use `gv list|resolve|exec`, see gv help agent)"
        );
    }

    match tui::run(opts)? {
        Some((a, p, i)) => connect(a, &p, &i, demo),
        None => Ok(0),
    }
}

/// Authenticate, then run the chosen action (or just print it with `--demo`).
fn connect(a: Action, project: &str, i: &model::Instance, demo: bool) -> Result<i32> {
    if demo {
        println!("demo: {a:?} -> {} ({project})", i.name);
        return Ok(0);
    }

    backend::ensure_auth()?;
    backend::run_action(a, project, i)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usage_err(a: &[&str]) -> String {
        format!(
            "{:#}",
            run(a.iter().map(|s| s.to_string()).collect()).unwrap_err()
        )
    }

    #[test]
    fn usage_errors() {
        assert!(usage_err(&["bogus"]).starts_with("usage: unknown command 'bogus'"));
        assert!(usage_err(&["ssh", "--nope"]).starts_with("usage: unknown option '--nope'"));
    }

    #[test]
    fn version_matches_package() {
        assert_eq!(version(), format!("gv {}", env!("CARGO_PKG_VERSION")));
        assert!(HELP.contains("--version"));
    }

    #[test]
    fn help_lists_every_command() {
        for w in [
            "project", "ssh", "refresh", "--iap", "list", "projects", "resolve", "exec", "cp",
        ] {
            assert!(HELP.contains(w) || agent::HELP.contains(w), "{w}");
        }
    }
}
