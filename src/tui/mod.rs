//! Interactive terminal UI for browsing and connecting to GCP VMs.
//!
//! # Architecture
//! - `app`: `App` is pure state. `App::key` maps a key to a `Cmd`; `App::apply` folds a worker `Msg` in. No I/O.
//! - `event_loop`: owns the terminal. Draws, reads keys, executes each `Cmd` (spawn workers, copy, quit) and drains
//!   `Msg`s. Refresh/prefetch scheduling lives here and in `refresh`.
//! - `ui`: draws an `&App` onto a `Frame`; read-only, with small pure helpers (`ui::text`) that are unit-tested.
//! - `connect`: the ssh preflight (dry-run, probe, failure classification) and the terminal handoff to ssh.
//! - `tunnels`: tunnel popups, registry snapshot and in-flight starts (state and keys, like `app`).
//! - `theme`, `demo`: palette/styles and canned `--demo` data.
//!
//! [`run`] wires these together and returns the chosen action (or `None`) after restoring the terminal.
mod app;
pub(crate) use app::Banner;
mod connect;
mod demo;
mod event_loop;
mod refresh;
mod setup;
mod theme;
mod tunnels;
mod ui;

use crate::backend;
use crate::model::{Action, Instance};
use crate::skill;
use anyhow::Result;
use app::App;
use demo::{demo_projects, demo_tunnels, demo_vms};
use event_loop::event_loop;
use refresh::refresh;
use setup::Setup;
use std::sync::mpsc::channel;
use std::time::Duration;

/// Command-line choices that shape the first screen.
pub struct Opts {
    /// Open the project picker first.
    pub picker: bool,
    /// Initial filter text.
    pub query: String,
    /// Use canned data instead of calling gcloud.
    pub demo: bool,
    /// Start with IAP tunneling selected.
    pub iap: bool,
    /// Open the cloud setup screen first (`gv setup`); also opened when nothing is set up yet.
    pub setup: bool,
}

/// What the user picked: action, project id, VM.
pub type Pick = (Action, String, Instance);

/// Run the TUI. Returns the chosen action (terminal already restored), or None on quit.
pub fn run(o: Opts) -> Result<Option<Pick>> {
    // setup first: no cloud CLI may run (start_project asks gcloud) before the user confirms
    let setup = o.setup || (!o.demo && backend::provider::needs_setup());
    let project = if o.demo {
        Some("demo-project".into())
    } else if setup {
        None
    } else {
        backend::start_project()
    };
    let mut app = App::new(project.clone(), &o.query);
    app.iap = o.iap;
    let (tx, rx) = channel();

    // instant paint from cache
    if o.demo {
        app.set_vms(demo_vms(), Duration::from_secs(180), false);
        app.set_projects(demo_projects());
        app.tunnels.registry = demo_tunnels();
    } else {
        app.tunnels.registry = backend::tunnel::list();
        if !setup {
            refresh::paint_cache(&mut app);
            app.note = skill::hint().map(|h| format!("{} {h}", theme::G_INFO));
        }
    }

    if setup {
        app.projects_busy = false;
        app.setup = Some(Setup::detect(backend::provider::needs_setup()));
    } else {
        if app.project.is_none() || o.picker {
            app.open_picker();
        }
        refresh(&mut app, &tx, o.demo, true, false);
    }

    // shortcut: SIGHUP/SIGTERM are not handled (no libc dep); the terminal is restored only on
    // normal exit or panic. Upgrade by adding a signal handler that calls `restore()`.
    let mut term = ratatui::init();
    let _guard = Guard; // restores the terminal on every exit path, including unwinding
    std::panic::set_hook(Box::new(|_| {
        restore();
        eprintln!(
            "gv: something went wrong inside the interface and it had to close. Your terminal is restored; please try again."
        );
    }));

    event_loop(&mut term, &mut app, &tx, &rx, o.demo)
}

pub(crate) fn restore() {
    ratatui::restore();
    let _ = crossterm::execute!(std::io::stdout(), crossterm::cursor::Show);
}

struct Guard;

impl Drop for Guard {
    fn drop(&mut self) {
        restore();
    }
}
