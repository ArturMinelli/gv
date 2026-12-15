//! Argument parsing and dispatch for the `gv` binary.
//!
//! [`main`] is the whole program: it parses `std::env::args`, runs the picker, the
//! `ssh`/`refresh` commands or the [`agent`] JSON commands, prints errors in a friendly
//! form and exits the process.

use crate::backend::provider::labels;
use crate::{
    agent, backend,
    model::{self, Action, Usage},
    search, skill, tui,
};
use anyhow::Result;
use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};
use std::io::IsTerminal;

/// Help text for the interactive commands (`gv --help` appends [`agent::help`]).
pub fn help() -> String {
    let l = labels();
    let (abbr, scope, transport, long) = (l.cloud_abbr, l.scope, l.transport, l.transport_long);
    format!(
        "gv - pick a {abbr} VM and connect

usage:
  gv                 VM picker for the current {scope}
  gv project         open on the {scope} picker
  gv ssh [--iap] [query]  pre-filtered picker; a single match connects at once
                     --iap tunnels through {long}
  gv setup           choose which clouds gv uses (runs on first start)
  gv use [gcp|aws|auto]  show or switch the cloud (auto = first enabled)
  gv refresh         refetch projects + instances into the cache
  gv skill install [--dir D]  install the agent skill (default ~/.claude/skills)
  gv skill print     print the agent skill (SKILL.md) to stdout
  gv skill status    is the installed skill current? (gv never changes it on its own)
  gv --help | --version

agent (non-interactive, JSON): gv list|projects|resolve|exec|cp|tunnel  (see `gv help agent`)

keys: enter ssh | ctrl-t ssh via {transport} | ctrl-o tunnel | ctrl-l tunnels
      ctrl-g clouds | tab {scope} | ctrl-y copy ip | ctrl-r refresh | ctrl-j/k or arrows move | esc quit"
    )
}

/// `gv refresh`: refetch projects and the current project's VMs into the cache.
///
/// Writes the cache files. Never opens a login: an auth error is reported with the sign-in command.
fn refresh() -> Result<()> {
    let projects = backend::fetch_projects()?;
    backend::store_projects(&projects);

    let Some(p) = backend::start_project() else {
        let l = labels();
        println!(
            "refreshed {} {} (no active {})",
            projects.len(),
            l.scope_plural,
            l.scope
        );
        return Ok(());
    };

    let vms = backend::fetch_instances(&p)?;
    backend::store_instances(&p, &vms);
    println!(
        "refreshed {} {}, {} VMs in {p}",
        projects.len(),
        labels().scope_plural,
        vms.len()
    );

    Ok(())
}

/// `gv use [id|auto]`: list the clouds with what gv found, or save the choice.
fn use_cloud(arg: Option<&str>) -> Result<()> {
    use backend::provider::{active, all, forced, get, save};
    if let Some(a) = arg {
        let id = if a == "auto" { "" } else { a };
        if !id.is_empty() && get(id).is_none() {
            let ids: Vec<_> = all().iter().map(|p| p.id()).collect();
            anyhow::bail!(Usage(format!(
                "unknown cloud {a:?}; valid: {}, auto",
                ids.join(", ")
            )));
        }
        save(id);
    }
    let cur = active()?.id();
    let on = backend::provider::enabled();
    for p in all() {
        let l = p.labels();
        let state = if p.installed() {
            format!("{} found", l.cli)
        } else {
            format!("{} not found, install: {}", l.cli, l.install_url)
        };
        let mark = if p.id() == cur { "●" } else { "○" };
        let on = if on.iter().any(|e| e.id() == p.id()) {
            "enabled"
        } else {
            "off"
        };
        println!("{mark} {:<4}{:<22}{on:<9}{state}", p.id(), l.cloud);
    }
    if let Some(f) = forced() {
        println!("\nGV_PROVIDER={f} is set and wins over this choice; unset it to switch.");
    } else if arg.is_none() {
        println!(
            "\nswitch with `gv use <id>` (or ctrl-g inside gv); `gv setup` picks which clouds are enabled"
        );
    }
    Ok(())
}

/// Program entry: runs the CLI, prints failures (friendly, or `gv: ...` for [`Usage`] errors)
/// to stderr and exits with the resulting code. Never returns.
pub fn main() -> ! {
    if let Some(w) = backend::secret_file_warning() {
        eprintln!("{w}"); // before any TUI/alt screen
    }
    let args = std::env::args_os()
        .skip(1)
        .map(|a| a.into_string())
        .collect::<Result<Vec<_>, _>>();
    let args = args.map_err(|_| Usage("arguments must be valid UTF-8".into()).into());
    let code = match args.and_then(run) {
        Ok(c) => c,
        Err(e) => {
            if let Some(u) = e.downcast_ref::<Usage>() {
                eprintln!("gv: {u}");
            } else {
                let f = backend::provider::friendly(&format!("{e:#}"));
                eprint!("{}", backend::errors::render(&f.title, &f.hint, &[]));
            }
            1
        }
    };
    std::process::exit(code);
}

/// Parsed interactive CLI (agent commands bypass clap, see [`run`]).
#[derive(Parser)]
#[command(name = "gv", version, disable_help_subcommand = true)]
struct Cli {
    /// Accepted anywhere: fake data, nothing is run.
    #[arg(long, global = true, hide = true)]
    demo: bool,
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// open on the project picker
    Project,
    /// refetch projects + instances into the cache
    Refresh,
    /// choose which clouds gv uses
    Setup,
    /// show the clouds gv found, or switch to one (gcp, aws or auto)
    Use { cloud: Option<String> },
    /// pre-filtered picker; a single match connects at once
    Ssh {
        /// tunnel through Identity-Aware Proxy
        #[arg(long)]
        iap: bool,
        query: Vec<String>,
    },
    /// install or print the coding-agent skill
    #[command(subcommand)]
    Skill(SkillCmd),
    /// same as --help
    Help,
}

#[derive(Subcommand)]
enum SkillCmd {
    /// write <dir>/gv/SKILL.md (default dir: ~/.claude/skills), overwriting
    Install {
        #[arg(long)]
        dir: Option<std::path::PathBuf>,
    },
    /// print SKILL.md to stdout
    Print,
    /// show whether the installed skill matches this gv
    Status,
}

/// Dispatch `args` (without argv[0]). Returns the exit code; usage errors are [`Usage`] errors.
fn run(args: Vec<String>) -> Result<i32> {
    if args.first().is_some_and(|a| agent::is_agent(a)) {
        return Ok(agent::run(&args));
    }
    if args.first().is_some_and(|a| a == "help") && args.get(1).is_some_and(|a| a == "agent") {
        println!("{}", agent::help());
        return Ok(0);
    }
    let full = format!("{}\n\n{}", help(), agent::help());
    let cmd = Cli::command().override_help(full.clone());
    let cli = match cmd.try_get_matches_from(std::iter::once("gv".to_string()).chain(args)) {
        Ok(m) => Cli::from_arg_matches(&m).map_err(|e| e.exit())?,
        Err(e) => e.exit(),
    };
    let demo = cli.demo;
    if !demo && !matches!(cli.cmd, Some(Cmd::Help | Cmd::Skill(_) | Cmd::Use { .. })) {
        backend::active()?; // an unknown GV_PROVIDER is a usage error, not a confusing downstream one
        if !backend::provider::needs_setup() {
            backend::provider::ready()?; // missing CLI: say how to install it instead of a spawn error
        }
    }

    let mut opts = tui::Opts {
        picker: false,
        query: String::new(),
        demo,
        iap: false,
        setup: false,
    };

    match cli.cmd {
        None => {}
        Some(Cmd::Help) => {
            println!("{full}");
            return Ok(0);
        }
        Some(Cmd::Refresh) => return refresh().map(|_| 0),
        Some(Cmd::Setup) => opts.setup = true,
        Some(Cmd::Use { cloud }) => return use_cloud(cloud.as_deref()).map(|_| 0),
        Some(Cmd::Skill(SkillCmd::Print)) => {
            print!("{}", skill::SKILL);
            return Ok(0);
        }
        Some(Cmd::Skill(SkillCmd::Status)) => {
            let base = skill::default_base().ok_or_else(|| Usage("HOME is not set".into()))?;
            println!("{}", skill::status(&base));
            return Ok(0);
        }
        Some(Cmd::Skill(SkillCmd::Install { dir })) => {
            let base = match dir {
                Some(d) => d,
                None => skill::default_base()
                    .ok_or_else(|| Usage("HOME is not set, pass --dir".into()))?,
            };
            println!("installed {}", skill::install(&base)?.display());
            return Ok(0);
        }
        Some(Cmd::Project) => opts.picker = true,
        Some(Cmd::Ssh { iap, query }) => {
            let act = if iap { Action::SshIap } else { Action::Ssh };
            opts.iap = iap;
            opts.query = query.join(" ");

            // one match: skip the TUI
            let cached =
                backend::start_project().and_then(|p| Some((backend::cached_instances(&p)?.0, p)));
            if let (Some((vms, p)), false, false, false) = (
                cached,
                demo,
                opts.query.is_empty(),
                backend::provider::needs_setup(),
            ) {
                match search::matches(&vms, &opts.query).as_slice() {
                    [one] => return connect(act, &p, one, false),
                    [] => anyhow::bail!(Usage(format!(
                        "no VM matches '{}' in {} {p} (gv refresh to update the cache)",
                        opts.query,
                        labels().scope
                    ))),
                    _ => {}
                }
            }
        }
    }

    if !demo && !(std::io::stdin().is_terminal() && std::io::stdout().is_terminal()) {
        anyhow::bail!(Usage(
            "gv needs an interactive terminal (for scripts use `gv list|resolve|exec`, see gv help agent)".into()
        ));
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

    // refuse before auth so an unsupported provider never prompts for a login it can't use
    backend::provider::active()?.connect_ok()?;
    backend::ensure_auth(true)?;
    backend::run_action(a, project, i)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_matches_package() {
        assert_eq!(
            Cli::command().render_version().trim(),
            format!("gv {}", env!("CARGO_PKG_VERSION"))
        );
        assert!(help().contains("--version"));
    }

    #[test]
    fn usage_error_is_typed() {
        let e: anyhow::Error = Usage("x".into()).into();
        assert!(e.downcast_ref::<Usage>().is_some());
        assert!(
            anyhow::anyhow!("usage: x")
                .downcast_ref::<Usage>()
                .is_none()
        );
    }

    #[test]
    fn help_lists_every_command() {
        for w in [
            "project", "ssh", "refresh", "--iap", "list", "projects", "resolve", "exec", "cp",
            "tunnel", "--detach", "--all",
        ] {
            assert!(help().contains(w) || agent::help().contains(w), "{w}");
        }
    }
}
