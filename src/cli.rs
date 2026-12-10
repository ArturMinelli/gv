//! Argument parsing and dispatch for the `gv` binary.
//!
//! [`main`] is the whole program: it parses `std::env::args`, runs the picker, the
//! `ssh`/`refresh` commands or the [`agent`] JSON commands, prints errors in a friendly
//! form and exits the process.

use crate::{
    agent, backend,
    model::{self, Action, Usage},
    search, tui,
};
use anyhow::Result;
use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};
use std::io::IsTerminal;

/// Help text for the interactive commands (`gv --help` appends [`agent::HELP`]).
pub const HELP: &str = "gv - pick a GCP VM and connect

usage:
  gv                 VM picker for the current project
  gv project         open on the project picker
  gv ssh [--iap] [query]  pre-filtered picker; a single match connects at once
                     --iap tunnels through Identity-Aware Proxy
  gv refresh         refetch projects + instances into the cache
  gv skill install [--dir D]  install the agent skill (default ~/.claude/skills)
  gv skill print     print the agent skill (SKILL.md) to stdout
  gv --help | --version

agent (non-interactive, JSON): gv list|projects|resolve|exec|cp|tunnel  (see `gv help agent`)

keys: enter ssh | ctrl-t ssh via IAP | ctrl-o tunnel | ctrl-l tunnels
      tab project | ctrl-y copy ip | ctrl-r refresh | ctrl-j/k or arrows move | esc quit";

/// Run `f`; if it fails with an auth error, reauth on the tty and retry once.
fn with_auth<T>(f: impl Fn() -> Result<T>) -> Result<T> {
    match f() {
        Err(e) if backend::errors::is_auth(&format!("{e:#}")) => {
            backend::ensure_auth(true)?;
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

    let Some(p) = backend::start_project() else {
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
                let f = backend::errors::friendly(&format!("{e:#}"));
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
}

/// The agent skill, embedded so `cargo install` users get it without the repo.
const SKILL: &str = include_str!("../skills/gv/SKILL.md");

/// Write the skill to `<base>/gv/SKILL.md`; returns the file path.
fn install_skill(base: &std::path::Path) -> Result<std::path::PathBuf> {
    let dir = base.join("gv");
    std::fs::create_dir_all(&dir)?;
    let file = dir.join("SKILL.md");
    std::fs::write(&file, SKILL)?;
    Ok(file)
}

/// Dispatch `args` (without argv[0]). Returns the exit code; usage errors are [`Usage`] errors.
fn run(args: Vec<String>) -> Result<i32> {
    if args.first().is_some_and(|a| agent::is_agent(a)) {
        return Ok(agent::run(&args));
    }
    if args.first().is_some_and(|a| a == "help") && args.get(1).is_some_and(|a| a == "agent") {
        println!("{}", agent::HELP);
        return Ok(0);
    }
    let help = format!("{HELP}\n\n{}", agent::HELP);
    let cmd = Cli::command().override_help(help.clone());
    let cli = match cmd.try_get_matches_from(std::iter::once("gv".to_string()).chain(args)) {
        Ok(m) => Cli::from_arg_matches(&m).map_err(|e| e.exit())?,
        Err(e) => e.exit(),
    };
    let demo = cli.demo;

    let mut opts = tui::Opts {
        picker: false,
        query: String::new(),
        demo,
        iap: false,
    };

    match cli.cmd {
        None => {}
        Some(Cmd::Help) => {
            println!("{help}");
            return Ok(0);
        }
        Some(Cmd::Refresh) => return refresh().map(|_| 0),
        Some(Cmd::Skill(SkillCmd::Print)) => {
            print!("{SKILL}");
            return Ok(0);
        }
        Some(Cmd::Skill(SkillCmd::Install { dir })) => {
            let base = match dir {
                Some(d) => d,
                None => std::env::var_os("HOME")
                    .map(|h| std::path::PathBuf::from(h).join(".claude/skills"))
                    .ok_or_else(|| Usage("HOME is not set, pass --dir".into()))?,
            };
            println!("installed {}", install_skill(&base)?.display());
            return Ok(0);
        }
        Some(Cmd::Project) => opts.picker = true,
        Some(Cmd::Ssh { iap, query }) => {
            let act = if iap { Action::SshIap } else { Action::Ssh };
            opts.iap = iap;
            opts.query = query.join(" ");

            // one match: skip the TUI
            let cached = backend::start_project()
                .and_then(|p| Some((backend::cached_instances(&p)?.0, p)));
            if let (Some((vms, p)), false, false) = (cached, demo, opts.query.is_empty()) {
                match search::matches(&vms, &opts.query).as_slice() {
                    [one] => return connect(act, &p, one, false),
                    [] => anyhow::bail!(Usage(format!(
                        "no VM matches '{}' in project {p} (gv refresh to update the cache)",
                        opts.query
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

    backend::ensure_auth(true)?;
    backend::run_action(a, project, i)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_skill_writes_embedded_file() {
        let base = std::env::temp_dir().join(format!("gv-skill-test-{}", std::process::id()));
        let file = install_skill(&base).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), SKILL);
        install_skill(&base).unwrap(); // overwrite is fine
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn version_matches_package() {
        assert_eq!(
            Cli::command().render_version().trim(),
            format!("gv {}", env!("CARGO_PKG_VERSION"))
        );
        assert!(HELP.contains("--version"));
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
            assert!(HELP.contains(w) || agent::HELP.contains(w), "{w}");
        }
    }
}
