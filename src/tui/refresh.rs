//! Background data fetching: stale-while-revalidate refresh of VMs and projects on worker threads.
//!
//! Results travel back to the event loop as `Msg::Vms` / `Msg::Projects`; this module never draws.
use super::app::{App, Banner, Forward, Msg};
use super::demo::{demo_projects, demo_vms};
use crate::backend;
use crate::model::{GvError, Instance, Project};
use anyhow::Result;
use std::sync::mpsc::Sender;
use std::time::Duration;

pub(super) fn fetch_vms(demo: bool, p: &str) -> Result<Vec<Instance>> {
    if demo {
        std::thread::sleep(Duration::from_millis(1500));
        return Ok(demo_vms());
    }
    backend::fetch_instances(p)
}

pub(super) fn fetch_projects(demo: bool) -> Result<Vec<Project>> {
    if demo {
        std::thread::sleep(Duration::from_millis(800));
        return Ok(demo_projects());
    }
    backend::fetch_projects()
}

/// Start a detached forward on a worker thread: `tunnel::start` blocks until the port answers or 30s pass.
/// The TUI never owns the tunnel process: the child is reaped on its own thread and the tunnel outlives gv.
pub(super) fn start_tunnel(tx: &Sender<Msg>, f: Forward) {
    let tx = tx.clone();
    std::thread::spawn(move || {
        let r = backend::tunnel::start(&f.project, &f.vm, f.local, f.remote, f.iap, true)
            .map(|(t, mut child)| {
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
                t
            })
            .map_err(|e| match e.downcast_ref::<GvError>() {
                Some(g) => Banner::new(&g.title, &g.hint),
                None => Banner::from_raw(&format!("{e:#}"), false),
            });
        let _ = tx.send(Msg::Tunnel(f.local, r));
    });
}

/// Spawn background refresh (stale-while-revalidate); results land in `tx`.
pub(super) fn refresh(app: &mut App, tx: &Sender<Msg>, demo: bool, projects: bool, set: bool) {
    if let Some(p) = app.project.clone() {
        let tx = tx.clone();
        app.busy += 1;

        std::thread::spawn(move || {
            // switch case: set_project runs here so the UI never blocks on gcloud
            let r = match (set && !demo).then(|| backend::set_project(&p)) {
                Some(Err(e)) => Err(format!("{e:#}")),
                _ => fetch_vms(demo, &p).map_err(|e| format!("{e:#}")),
            };
            if let (Ok(v), false) = (&r, demo) {
                backend::store_instances(&p, v);
            }
            let _ = tx.send(Msg::Vms(p, r));
        });
    }

    if projects {
        let tx = tx.clone();
        app.busy += 1;

        std::thread::spawn(move || {
            let r = fetch_projects(demo).map_err(|e| format!("{e:#}"));
            if let (Ok(p), false) = (&r, demo) {
                backend::store_projects(p);
            }
            let _ = tx.send(Msg::Projects(r));
        });
    }
}
