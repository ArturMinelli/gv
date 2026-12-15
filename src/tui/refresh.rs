//! Background data fetching: stale-while-revalidate refresh of VMs and projects on worker threads.
//!
//! Results travel back to the event loop as `Msg::Vms` / `Msg::Projects`; this module never draws.
use super::app::{App, Banner, Msg};
use super::demo::{demo_projects, demo_vms};
use super::tunnels::Forward;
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

/// Instant paint from the cache: the app's project's VMs and the project list.
pub(super) fn paint_cache(app: &mut App) {
    if let Some((v, age)) = app.project.as_deref().and_then(backend::cached_instances) {
        app.set_vms(v, age, false);
    }
    if let Some((p, _)) = backend::cached_projects() {
        app.set_projects(p);
    }
}

/// Start a detached forward on a worker thread: `tunnel::start` blocks until the port answers or 30s pass.
/// The tunnel outlives gv; the same thread then reaps the child, so it never lingers as a zombie
/// (which would still look alive to the registry).
pub(super) fn start_tunnel(tx: &Sender<Msg>, f: Forward) {
    let tx = tx.clone();
    std::thread::spawn(move || {
        match backend::tunnel::start(&f.project, &f.vm, f.local, f.remote, f.iap, true) {
            Ok((t, mut child)) => {
                let _ = tx.send(Msg::Tunnel(f.local, Ok(t)));
                let _ = child.wait();
            }
            Err(e) => {
                let b = match e.downcast_ref::<GvError>() {
                    Some(g) => Banner::new(&g.title, &g.hint),
                    None => Banner::from_raw(&format!("{e:#}"), false),
                };
                let _ = tx.send(Msg::Tunnel(f.local, Err(b)));
            }
        }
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
