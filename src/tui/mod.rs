//! Interactive terminal UI for browsing and connecting to GCP VMs.
//!
//! # Architecture
//! - `app`: `App` is pure state. `App::key` maps a key to a `Cmd`; `App::apply` folds a worker `Msg` in. No I/O.
//! - `event_loop`: owns the terminal. Draws, reads keys, executes each `Cmd` (spawn workers, copy, quit) and drains
//!   `Msg`s. Refresh/prefetch scheduling lives here and in `refresh`.
//! - `ui`: draws an `&App` onto a `Frame`; read-only, with small pure helpers (`ui::text`) that are unit-tested.
//! - `connect`: the ssh preflight (dry-run, probe, failure classification) and the terminal handoff to ssh.
//! - `fuzzy`, `theme`, `demo`: filter scoring, palette/styles, and canned `--demo` data.
//!
//! [`run`] wires these together and returns the chosen action (or `None`) after restoring the terminal.
mod app;
mod connect;
mod demo;
mod event_loop;
mod fuzzy;
mod refresh;
mod theme;
mod ui;

use crate::backend;
use crate::model::{Action, Instance};
use anyhow::Result;
use app::{App, List};
use demo::{demo_projects, demo_vms};
use event_loop::event_loop;
use refresh::refresh;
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
}

/// What the user picked: action, project id, VM.
pub type Pick = (Action, String, Instance);

/// True when `e` looks like an authentication problem (gcloud needs `auth login`).
pub fn is_auth(e: &str) -> bool {
    let e = e.to_lowercase();
    ["auth", "credential", "login", "token"]
        .iter()
        .any(|k| e.contains(k))
}

/// Instances of the cached project that match `q` (for `gv ssh <query>`).
pub fn quick_matches(vms: &[Instance], q: &str) -> Vec<Instance> {
    let mut l = List {
        q: q.into(),
        ..Default::default()
    };
    l.refilter(&app::vm_rows(vms));
    l.hits.iter().map(|h| vms[h.i].clone()).collect()
}

/// Run the TUI. Returns the chosen action (terminal already restored), or None on quit.
pub fn run(o: Opts) -> Result<Option<Pick>> {
    let project = if o.demo {
        Some("demo-project".into())
    } else {
        backend::current_project()
    };
    let mut app = App::new(project.clone(), &o.query);
    app.iap = o.iap;
    let (tx, rx) = channel();

    // instant paint from cache
    if o.demo {
        app.set_vms(demo_vms(), Duration::from_secs(180), false);
        app.set_projects(demo_projects());
    } else {
        if let Some((v, age)) = project.as_deref().and_then(backend::cached_instances) {
            app.set_vms(v, age, false);
        }
        if let Some((p, _)) = backend::cached_projects() {
            app.set_projects(p);
        }
    }

    if app.project.is_none() || o.picker {
        app.open_picker();
    }
    refresh(&mut app, &tx, o.demo, true, false);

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
