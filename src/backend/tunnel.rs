//! Local port forwards to VMs (`gcloud compute ssh -N -L`), tracked as registry files.
//!
//! A live tunnel has `<cache>/gv/tunnels/<local>.json` (the [`Tunnel`]) and `<local>.log`
//! (gcloud's stderr). Liveness is read from `/proc`, so a reused pid never looks alive.

use super::{cache, errors, fsutil, gcloud, kill_group, name_ok};
use crate::model::{GvError, Instance, Usage};
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    net::{SocketAddr, TcpListener, TcpStream},
    os::unix::{fs::OpenOptionsExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const TIMEOUT: Duration = Duration::from_secs(30);
/// Set by a Ctrl-C handler; [`start`] then gives up instead of waiting out the 30s.
pub static INTERRUPT: AtomicBool = AtomicBool::new(false);

const MAX_LOG: u64 = 64 << 10;

/// A registry entry: one forward that gv started.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Tunnel {
    /// VM name.
    pub vm: String,
    /// VM zone.
    pub zone: String,
    /// Project id.
    pub project: String,
    /// Local port on 127.0.0.1.
    pub local: u16,
    /// Port on the VM.
    pub remote: u16,
    /// Whether the forward goes through IAP.
    pub iap: bool,
    /// Pid of the gcloud process, which is also its process group leader.
    pub pid: u32,
    /// Start time, unix seconds.
    pub started: u64,
    /// Whether the caller let it run in the background.
    pub detached: bool,
}

impl Tunnel {
    /// `localhost:LOCAL → vm:REMOTE`, the way people read a forward.
    pub fn route(&self) -> String {
        format!("localhost:{} → {}:{}", self.local, self.vm, self.remote)
    }
}

fn gv_err(title: &str, hint: &str) -> anyhow::Error {
    GvError {
        title: title.into(),
        hint: hint.into(),
    }
    .into()
}

fn forward(local: u16, remote: u16) -> String {
    format!("127.0.0.1:{local}:localhost:{remote}")
}

/// Parse `PORT` or `LOCAL:REMOTE` (each 1-65535). A lone `PORT` forwards the same port on both ends.
///
/// # Errors
/// A [`Usage`] for anything else: zero, out of range, non-numeric, empty or extra colons.
pub fn parse_ports(s: &str) -> Result<(u16, u16)> {
    let bad = || {
        Usage(format!(
            "bad port spec '{s}': use PORT or LOCAL:REMOTE, each 1-65535"
        ))
    };
    let port = |p: &str| p.parse::<u16>().ok().filter(|&n| n != 0).ok_or_else(bad);
    match s.split(':').collect::<Vec<_>>()[..] {
        [p] => {
            let p = port(p)?;
            Ok((p, p))
        }
        [l, r] => Ok((port(l)?, port(r)?)),
        _ => Err(bad().into()),
    }
}

/// The `gcloud` arguments that forward `local` to `remote` on `i`.
fn argv(project: &str, i: &Instance, local: u16, remote: u16, iap: bool) -> Vec<String> {
    let mut a = vec![
        "compute",
        "ssh",
        i.name.as_str(),
        "--zone",
        i.zone.as_str(),
        "--project",
        project,
        "--quiet",
    ];
    if iap {
        a.push("--tunnel-through-iap");
    }
    let fwd = forward(local, remote);
    a.extend([
        "--",
        "-N",
        "-L",
        fwd.as_str(),
        "-o",
        "ExitOnForwardFailure=yes",
        "-o",
        "ServerAliveInterval=30",
        "-o",
        "BatchMode=yes",
    ]);
    a.into_iter().map(String::from).collect()
}

/// Entries with names and ports that gv would have written; anything else is dropped.
fn valid(t: &Tunnel) -> bool {
    name_ok(&t.vm) && name_ok(&t.zone) && name_ok(&t.project) && t.local != 0 && t.remote != 0
}

fn registry_dir() -> Result<PathBuf> {
    cache::tunnels_dir().ok_or_else(|| {
        gv_err(
            "Cache directory is not usable",
            "check $XDG_CACHE_HOME or $HOME",
        )
    })
}

fn load_entry(path: &Path) -> Option<Tunnel> {
    let (t, _) = cache::load::<Tunnel>(path)?;
    valid(&t).then_some(t)
}

/// Last bytes of the tunnel's log, classified by [`errors::friendly`].
fn log_friendly(log: &Path) -> errors::Friendly {
    let text = fsutil::read_private(log, MAX_LOG)
        .map(|(b, _)| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default();
    errors::friendly(&text)
}

/// Start a forward of `local` to `remote` on `i` and wait until it accepts connections.
///
/// The returned [`Child`] owns the process; dropping it leaves the tunnel running, which is how
/// detached mode works. The registry entry is written either way.
///
/// # Errors
/// A [`GvError`] if the port is busy, gcloud is missing or fails, or it does not come up in 30s.
pub fn start(
    project: &str,
    i: &Instance,
    local: u16,
    remote: u16,
    iap: bool,
    detached: bool,
) -> Result<(Tunnel, Child)> {
    let dir = registry_dir()?;
    let reg = dir.join(format!("{local}.json"));
    let log = dir.join(format!("{local}.log"));

    if load_entry(&reg).is_some_and(|t| is_alive(&t)) {
        return Err(gv_err(
            &format!("Port {local} already has a tunnel"),
            "stop it first, or pick another local port",
        ));
    }
    let _ = fs::remove_file(&reg); // dead entry: prune it

    // the bind test catches busy ports up front, before gcloud spends time on a doomed forward
    if TcpListener::bind(("127.0.0.1", local)).is_err() {
        let alt = if local < u16::MAX {
            local + 1
        } else {
            local - 1
        };
        return Err(gv_err(
            &format!("Port {local} is already in use"),
            &format!("pick another local port, e.g. {alt}:{remote}"),
        ));
    }

    let args = argv(project, i, local, remote, iap);
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    // remove first so a planted symlink is replaced, not followed
    let _ = fs::remove_file(&log);
    let logf = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&log)?;
    let mut child = match gcloud::command(&refs)
        .stdout(Stdio::null())
        .stderr(Stdio::from(logf))
        .process_group(0)
        .spawn()
    {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let f = errors::friendly("gcloud: command not found");
            return Err(gv_err(&f.title, &f.hint));
        }
        Err(e) => bail!("could not start gcloud: {e}"),
    };

    // shortcut: no setsid, so a detached tunnel keeps gv's session; it survives gv exiting
    // because the Child is dropped, not killed.
    let addr = SocketAddr::from(([127, 0, 0, 1], local));
    let start = Instant::now();
    loop {
        if child.try_wait()?.is_some() {
            let f = log_friendly(&log);
            return Err(gv_err(&f.title, &f.hint));
        }
        if TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_ok() {
            break;
        }
        if INTERRUPT.load(Ordering::SeqCst) {
            kill_group(child.id());
            let _ = child.wait();
            let _ = fs::remove_file(&log);
            return Err(gv_err("Interrupted", ""));
        }
        if start.elapsed() > TIMEOUT {
            kill_group(child.id());
            let _ = child.wait();
            let f = log_friendly(&log);
            return Err(gv_err("Tunnel did not come up in 30s", &f.hint));
        }
        thread::sleep(Duration::from_millis(200));
    }

    let started = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let t = Tunnel {
        vm: i.name.clone(),
        zone: i.zone.clone(),
        project: project.into(),
        local,
        remote,
        iap,
        pid: child.id(),
        started,
        detached,
    };
    if !cache::store(&reg, &t) {
        // untracked tunnels can't be stopped later, so don't leave one running
        kill_group(t.pid);
        let _ = child.wait();
        return Err(gv_err(
            "Could not record the tunnel",
            "check that the gv cache directory is writable",
        ));
    }
    Ok((t, child))
}

/// Whether `t`'s process is still running the forward it was started with. Checks the forward
/// spec in `/proc/<pid>/cmdline`, so a reused pid does not count; zombies have an empty cmdline.
fn is_alive(t: &Tunnel) -> bool {
    fs::read(format!("/proc/{}/cmdline", t.pid))
        .is_ok_and(|c| String::from_utf8_lossy(&c).contains(&forward(t.local, t.remote)))
}

/// Every valid registry entry with its liveness, sorted by local port.
pub fn list() -> Vec<(Tunnel, bool)> {
    let Some(dir) = cache::tunnels_dir() else {
        return vec![];
    };
    let mut v: Vec<_> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| load_entry(&e.path()))
        .map(|t| {
            let alive = is_alive(&t);
            (t, alive)
        })
        .collect();
    v.sort_by_key(|(t, _)| t.local);
    v
}

/// Kill the tunnel on `local` if it is alive, then delete its registry and log files.
///
/// # Errors
/// A [`GvError`] if there is no tunnel on that port.
pub fn stop(local: u16) -> Result<()> {
    let dir = registry_dir()?;
    let reg = dir.join(format!("{local}.json"));
    let t = load_entry(&reg).ok_or_else(|| gv_err(&format!("No tunnel on port {local}"), ""))?;
    if is_alive(&t) {
        kill_group(t.pid);
    }
    let _ = fs::remove_file(&reg);
    let _ = fs::remove_file(dir.join(format!("{local}.log")));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn inst() -> Instance {
        Instance {
            name: "web".into(),
            zone: "us-central1-a".into(),
            status: "RUNNING".into(),
            ip: None,
            internal_ip: None,
            machine_type: "e2-medium".into(),
        }
    }

    #[test]
    fn parse_ports_good_and_bad() {
        assert_eq!(parse_ports("5432").unwrap(), (5432, 5432));
        assert_eq!(parse_ports("5433:5432").unwrap(), (5433, 5432));
        assert_eq!(parse_ports("65535").unwrap(), (65535, 65535));
        for bad in [
            "", "0", "0:5432", "5432:0", "65536", "-1", "abc", "1:2:3", "5432:", ":5432", " 5432",
        ] {
            let e = parse_ports(bad).unwrap_err();
            assert!(e.downcast_ref::<Usage>().is_some(), "{bad:?}");
        }
    }

    #[test]
    fn argv_shape() {
        let a = argv("my-proj", &inst(), 5433, 5432, true);
        assert_eq!(
            a.join(" "),
            "compute ssh web --zone us-central1-a --project my-proj --quiet --tunnel-through-iap -- -N -L 127.0.0.1:5433:localhost:5432 -o ExitOnForwardFailure=yes -o ServerAliveInterval=30 -o BatchMode=yes"
        );
        assert!(
            !argv("my-proj", &inst(), 5432, 5432, false)
                .join(" ")
                .contains("tunnel")
        );
    }

    #[test]
    fn registry_roundtrip_list_and_stop() {
        let _g = cache::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let d = std::env::temp_dir().join(format!("gv-tunnel-test-{}", std::process::id()));
        unsafe { std::env::set_var("XDG_CACHE_HOME", &d) };
        let dir = cache::tunnels_dir().unwrap();
        let t = Tunnel {
            vm: "web".into(),
            zone: "us-central1-a".into(),
            project: "my-proj".into(),
            local: 5432,
            remote: 5432,
            iap: false,
            pid: u32::MAX, // no such process
            started: 1,
            detached: true,
        };
        assert!(cache::store(&dir.join("5432.json"), &t));
        assert_eq!(list(), vec![(t.clone(), false)]);
        assert!(!is_alive(&t));

        // invalid entries are dropped
        let bad = Tunnel {
            vm: "../x".into(),
            local: 6000,
            ..t.clone()
        };
        assert!(cache::store(&dir.join("6000.json"), &bad));
        assert_eq!(list().len(), 1);

        stop(5432).unwrap();
        assert!(list().is_empty());
        assert!(stop(5432).is_err());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn tunnels_dir_is_private() {
        let _g = cache::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let d = std::env::temp_dir().join(format!("gv-tunnel-perm-{}", std::process::id()));
        unsafe { std::env::set_var("XDG_CACHE_HOME", &d) };
        let dir = cache::tunnels_dir().unwrap();
        assert_eq!(
            fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        let _ = fs::remove_dir_all(&d);
    }
}
