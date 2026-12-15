//! SSH connection pipeline: everything between pressing Enter on a VM and the terminal being handed to ssh.
//!
//! Flow: `preflight` spawns a worker that runs `connect` (cached or fresh `gcloud --dry-run` argv, then a quiet ssh
//! probe that warms a ControlMaster); progress and the result come back to the event loop as `Msg`s. On success
//! `session` runs ssh on the real terminal; on failure `failure` turns stderr into a banner.
//! Nothing here draws or touches `App`; it only talks to the loop through `Msg`.
mod argv;
mod failure;
mod preflight;
mod session;

pub(super) use argv::{argv_key, ssh_command};
pub(super) use failure::{fail_banner, tail_detail};
pub(super) use session::{run_session, run_ssh};

use crate::backend;
use crate::backend::CANCELLED;
use crate::model::{Action, Instance};
use crate::tui::app::{Msg, Stage};
use preflight::{legacy_preflight, probe, probe_diag, resolve};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::Sender;

/// A cached argv skips the gcloud call; if its probe fails (stale host key, key, address...) the entry is dropped and
/// the full flow runs once. `known` = argv from a dry-run whose probe already failed (user retry): reused, no redo.
/// Ok(argv for the handoff, empty = use the gcloud flow).
pub(super) fn connect(
    a: Action,
    project: &str,
    i: &Instance,
    pid: &AtomicU32,
    tx: &Sender<Msg>,
    id: u64,
    known: Option<Vec<String>>,
) -> Result<Vec<String>, String> {
    let prov = backend::active().map_err(|e| format!("{e:#}"))?;
    let alt = a == Action::SshIap;
    let key = argv_key(a, project, i);
    let stage = |s| {
        let _ = tx.send(Msg::Stage(id, s));
    };
    let cached = if known.is_some() {
        None
    } else {
        backend::cached_argv(&key)
    };
    if let Some(argv) = cached {
        stage(Stage::Connecting);
        match probe(&argv, pid) {
            Err(e) if prov.final_error(&e) => return Err(e),
            Err(_) => {
                backend::drop_argv(&key);
                stage(Stage::Preparing);
            }
            ok => return ok,
        }
    }
    let argv = match known {
        Some(k) => k,
        None => {
            let Some(argv) = resolve(prov, project, i, alt, pid)? else {
                return legacy_preflight(prov, project, i, alt, pid).map(|_| vec![]);
            };
            let _ = tx.send(Msg::Fresh(id, key.clone(), argv.clone()));
            argv
        }
    };
    stage(Stage::Connecting);
    let handoff = probe_diag(&argv, pid, &stage)?;
    backend::store_argv(&key, &argv);
    Ok(handoff)
}

/// Start the connection in the background; sends Msg::Connected(id, ..) when done. pid = process group to kill.
pub(super) fn preflight(
    tx: Sender<Msg>,
    id: u64,
    a: Action,
    project: String,
    i: Instance,
    pid: Arc<AtomicU32>,
    known: Option<Vec<String>>,
) {
    std::thread::spawn(move || {
        let r = connect(a, &project, &i, &pid, &tx, id, known);
        let _ = tx.send(Msg::Connected(id, r));
    });
}

/// Silent dry-run so the first Enter is fast; only stores the argv (Msg::Prefetched just frees the slot).
pub(super) fn prefetch(tx: Sender<Msg>, a: Action, project: String, i: Instance) {
    std::thread::spawn(move || {
        if let Ok(prov) = backend::active()
            && let Ok(Some(argv)) =
                resolve(prov, &project, &i, a == Action::SshIap, &AtomicU32::new(0))
        {
            backend::store_argv(&argv_key(a, &project, &i), &argv);
        }
        let _ = tx.send(Msg::Prefetched);
    });
}

/// Cancel the preflight: flags the pid slot [`CANCELLED`] and waits (up to 1s) for the running
/// `capture`, which owns the child, to kill its process group and acknowledge. Nothing is signalled
/// from here, so a reaped pid can never be hit.
pub(super) fn kill_preflight(pid: &AtomicU32) {
    if matches!(pid.swap(CANCELLED, Ordering::SeqCst), 0 | CANCELLED) {
        return;
    }
    for _ in 0..100 {
        if pid.load(Ordering::SeqCst) == 0 {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[cfg(test)]
pub(super) mod testutil {
    //! Fixtures shared by the connect submodule tests.
    use crate::model::Instance;

    pub fn vm(ip: Option<&str>) -> Instance {
        crate::tui::app::tests::vm("web", "z", ip)
    }

    pub const TRACE: &str = "Traceback (most recent call last):\n  File \"/g/lib/x.py\", line 10, in run\n    raise Foo()\n    ^^^^^^^^^\nConnectionCreationError: Error while connecting [4033: 'not authorized'].\nConnection closed by UNKNOWN port 65535";

    pub const NOISY: &str = "WARNING: \n\nTo increase the performance of the tunnel, consider installing NumPy. For instructions,\nplease see https://cloud.google.com/iap/docs/using-tcp-forwarding#increasing_the_tcp_upload_bandwidth\n\nERROR: [0] Error during local connection to [stdin]: Error while connecting [4033: 'not authorized'].\nTraceback (most recent call last):\n  File \"/g/iap_tunnel.py\", line 5, in run\n    raise X\ngooglecloudsdk.api_lib.compute.iap_tunnel_websocket.ConnectionCreationError: Error while connecting [4033: 'not authorized'].\nConnection closed by UNKNOWN port 65535\n";
}
