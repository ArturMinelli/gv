//! Local port forwards to VMs (`gcloud compute ssh -N -L`), tracked as registry files.
//!
//! A live tunnel has `<cache>/gv/tunnels/<local>.json` (the [`Tunnel`]) and `<local>.log`
//! (gcloud's stderr). Liveness is read from `/proc`, so a reused pid never looks alive.

use super::{cache, errors, fsutil, kill_group, name_ok, provider};
use crate::model::{GvError, Instance, Usage};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    net::{SocketAddr, TcpListener, TcpStream},
    os::unix::{fs::OpenOptionsExt, process::CommandExt},
    path::{Path, PathBuf},
    process::Command,
    process::{Child, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const TIMEOUT: Duration = Duration::from_secs(30);
const POLL: Duration = Duration::from_millis(200);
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
    /// Pid of the gcloud process, which is also its process group leader. The group can outlive
    /// the leader: an ssh child orphaned by a killed gcloud keeps forwarding in it.
    pub pid: u32,
    /// Start time, unix seconds.
    pub started: u64,
    /// Whether the caller let it run in the background.
    pub detached: bool,
    /// Id of the provider that opened the forward. Registry entries written before providers
    /// existed have no field and load as `gcp`.
    #[serde(default = "gcp")]
    pub provider: String,
}

fn gcp() -> String {
    "gcp".into()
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

/// An entry only counts under the port in its file name, so `stop` can always remove it.
fn load_entry(path: &Path) -> Option<Tunnel> {
    let (t, _) = cache::load::<Tunnel>(path)?;
    let named = path.file_stem().and_then(|s| s.to_str()) == Some(&t.local.to_string());
    (named && valid(&t)).then_some(t)
}

/// Last [`MAX_LOG`] bytes of the tunnel's log, classified by [`errors::friendly`]. The log can
/// grow without bound (any local user can make the forward log), so it is never read whole.
fn log_friendly(log: &Path) -> errors::Friendly {
    use std::io::{Read, Seek, SeekFrom};
    let tail = || -> Option<Vec<u8>> {
        let mut f = fs::OpenOptions::new()
            .read(true)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
            .open(log)
            .ok()?;
        let m = f.metadata().ok()?;
        if !fsutil::private_file(&m, fsutil::my_uid()) {
            return None;
        }
        f.seek(SeekFrom::Start(m.len().saturating_sub(MAX_LOG)))
            .ok()?;
        let mut b = Vec::new();
        f.take(MAX_LOG).read_to_end(&mut b).ok()?;
        Some(b)
    };
    let text = tail().map(|b| String::from_utf8_lossy(&b).into_owned());
    provider::friendly(&text.unwrap_or_default())
}

/// Registry, log and lock paths for the tunnel on `local`.
fn paths(dir: &Path, local: u16) -> (PathBuf, PathBuf) {
    (
        dir.join(format!("{local}.json")),
        dir.join(format!("{local}.log")),
    )
}

fn lock_path(dir: &Path, local: u16) -> PathBuf {
    dir.join(format!("{local}.lock"))
}

fn already_has_tunnel(local: u16) -> anyhow::Error {
    gv_err(
        &format!("Port {local} already has a tunnel"),
        "stop it first, or pick another local port",
    )
}

/// Exclusive, non-blocking lock on the port: held by `start` from claim to registry write, and
/// by `stop` while it removes the entry. Fails at once rather than waiting on another gv.
fn lock(dir: &Path, local: u16) -> Result<fs::File> {
    let f = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(lock_path(dir, local))?;
    match rustix::fs::flock(&f, rustix::fs::FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => Ok(f),
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Err(already_has_tunnel(local)),
        Err(e) => Err(e.into()),
    }
}

/// Refuse a port that has a live tunnel or a foreign listener; prune a dead registry entry.
fn claim_port(reg: &Path, local: u16, remote: u16) -> Result<()> {
    if load_entry(reg).is_some_and(|t| is_alive(&t)) {
        return Err(already_has_tunnel(local));
    }
    let _ = fs::remove_file(reg);

    // catches busy ports up front, before gcloud spends time on a doomed forward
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
    Ok(())
}

/// Run gcloud in its own process group with stderr going to a fresh private `log`.
fn spawn(mut cmd: Command, log: &Path) -> Result<Child> {
    // remove first so a planted symlink is replaced, not followed
    let _ = fs::remove_file(log);
    let logf = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(log)?;
    // shortcut: no setsid, so a detached tunnel keeps gv's session; it survives gv exiting
    // because the Child is dropped, not killed.
    cmd.stdout(Stdio::null())
        .stderr(Stdio::from(logf))
        .process_group(0)
        .spawn()
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => {
                let f = provider::friendly("gcloud: command not found");
                gv_err(&f.title, &f.hint)
            }
            _ => anyhow::anyhow!("could not start gcloud: {e}"),
        })
}

/// The uid owning the LISTEN socket on 127.0.0.1:`port` in a `/proc/net/tcp` dump. Rows are
/// `sl local_address rem_address st tx:rx tr:tm retrnsmt uid ...`; malformed rows are skipped.
fn listener_uid(table: &str, port: u16) -> Option<u32> {
    let want = format!("0100007F:{port:04X}");
    table.lines().skip(1).find_map(|l| {
        let f: Vec<&str> = l.split_whitespace().collect();
        if f.get(1) == Some(&want.as_str()) && f.get(3) == Some(&"0A") {
            f.get(7)?.parse().ok()
        } else {
            None
        }
    })
}

/// After something accepted on `local`, check that it is our child's forward: any local user can
/// bind the port first, and it shows up in `ps`. The child must also still be running.
fn confirm(child: &mut Child, local: u16, log: &Path) -> Result<()> {
    if child.try_wait()?.is_some() {
        let f = log_friendly(log);
        return Err(gv_err(&f.title, &f.hint));
    }
    let table = fs::read_to_string("/proc/net/tcp").unwrap_or_default();
    if listener_uid(&table, local) != Some(fsutil::my_uid()) {
        kill_group(child.id());
        let _ = child.wait();
        return Err(gv_err(
            &format!("Port {local} is held by another user"),
            "pick another local port",
        ));
    }
    Ok(())
}

/// Poll until `local` accepts connections. Kills the child on timeout or interrupt; a child that
/// exits on its own is reported from its log.
fn wait_ready(child: &mut Child, local: u16, log: &Path) -> Result<()> {
    let addr = SocketAddr::from(([127, 0, 0, 1], local));
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if child.try_wait()?.is_some() {
            let f = log_friendly(log);
            return Err(gv_err(&f.title, &f.hint));
        }
        if TcpStream::connect_timeout(&addr, POLL).is_ok() {
            return confirm(child, local, log);
        }
        let interrupted = INTERRUPT.load(Ordering::SeqCst);
        if interrupted || Instant::now() > deadline {
            kill_group(child.id());
            let _ = child.wait();
            return Err(if interrupted {
                gv_err("Interrupted", "")
            } else {
                gv_err("Tunnel did not come up in 30s", &log_friendly(log).hint)
            });
        }
        thread::sleep(POLL);
    }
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
    if let Some((v, what)) = [
        (project, "project"),
        (&i.name, "VM name"),
        (&i.zone, "zone"),
    ]
    .into_iter()
    .find(|(v, _)| !name_ok(v))
    {
        return Err(gv_err(
            &format!("Invalid {what} '{v}'"),
            "use lowercase letters, digits, '.', '_' or '-'",
        ));
    }
    let dir = registry_dir()?;
    let _lock = lock(&dir, local)?;
    let res = launch(&dir, project, i, local, remote, iap, detached);
    if res.is_err() {
        // a failed start leaves no lock behind; it is still held while the file is removed
        let _ = fs::remove_file(lock_path(&dir, local));
    }
    res
}

/// The part of [`start`] that runs under the port lock.
fn launch(
    dir: &Path,
    project: &str,
    i: &Instance,
    local: u16,
    remote: u16,
    iap: bool,
    detached: bool,
) -> Result<(Tunnel, Child)> {
    let prov = provider::active()?;
    let (reg, log) = paths(dir, local);
    claim_port(&reg, local, remote)?;

    let started = (|| {
        let mut child = spawn(prov.tunnel_cmd(project, i, local, remote, iap), &log)?;
        wait_ready(&mut child, local, &log)?;
        Ok::<_, anyhow::Error>(child)
    })();
    let child = match started {
        Ok(c) => c,
        Err(e) => {
            let _ = fs::remove_file(&log); // only a running tunnel keeps its log
            return Err(e);
        }
    };

    let t = Tunnel {
        vm: i.name.clone(),
        zone: i.zone.clone(),
        project: project.into(),
        local,
        remote,
        iap,
        pid: child.id(),
        started: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs()),
        detached,
        provider: prov.id().into(),
    };
    if !cache::store(&reg, &t) {
        // untracked tunnels can't be stopped later, so don't leave one running
        let mut child = child;
        kill_group(t.pid);
        let _ = child.wait();
        let _ = fs::remove_file(&log);
        return Err(gv_err(
            "Could not record the tunnel",
            "check that the gv cache directory is writable",
        ));
    }
    Ok((t, child))
}

/// Whether the NUL-separated `cmdline` has `want` as a whole argument.
fn has_arg(cmdline: &[u8], want: &str) -> bool {
    cmdline.split(|&b| b == 0).any(|a| a == want.as_bytes())
}

/// The process group id (field 5) of a `/proc/<pid>/stat` line. Fields after the comm are
/// counted from the last `)`, since comm itself may contain spaces and parens.
fn pgrp_of_stat(stat: &str) -> Option<u32> {
    let rest = &stat[stat.rfind(')')? + 1..];
    rest.split_whitespace().nth(2)?.parse().ok()
}

/// Whether a member of process group `pgid` runs `want`. Scans `/proc`, which is only worth it
/// once the leader is gone; the exact-argument match is checked before the costlier stat read.
fn group_has_forward(pgid: u32, want: &str) -> bool {
    let Ok(procs) = fs::read_dir("/proc") else {
        return false;
    };
    procs
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok())
        .any(|pid| {
            fs::read(format!("/proc/{pid}/cmdline")).is_ok_and(|c| has_arg(&c, want))
                && fs::read_to_string(format!("/proc/{pid}/stat"))
                    .ok()
                    .and_then(|s| pgrp_of_stat(&s))
                    == Some(pgid)
        })
}

/// Whether `t`'s forward is still running: its leader runs the exact forward argument, or any
/// member of its process group does (an ssh orphaned by a dead gcloud keeps the port). Exact
/// arguments mean a reused pid does not count; zombies have an empty cmdline.
fn is_alive(t: &Tunnel) -> bool {
    let Some(prov) = provider::get(&t.provider) else {
        return false; // unknown provider: its forward can't be told apart from a reused pid
    };
    let want = prov.tunnel_marker(t.local, t.remote);
    if want.is_empty() {
        return false; // a provider with no marker would match every process (`has_arg` sees an empty last arg)
    }
    fs::read(format!("/proc/{}/cmdline", t.pid)).is_ok_and(|c| has_arg(&c, &want))
        || group_has_forward(t.pid, &want)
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

/// Kill the tunnel's process group if it is alive, orphaned forwards included, then delete its
/// registry and log files.
///
/// # Errors
/// A [`GvError`] if there is no tunnel on that port.
pub fn stop(local: u16) -> Result<()> {
    let dir = registry_dir()?;
    let (reg, log) = paths(&dir, local);
    let t = load_entry(&reg).ok_or_else(|| gv_err(&format!("No tunnel on port {local}"), ""))?;
    let _lock = lock(&dir, local)?;
    if is_alive(&t) {
        kill_group(t.pid);
    }
    let _ = fs::remove_file(&reg);
    let _ = fs::remove_file(&log);
    // shortcut: a start that opened the lock just before this unlink can overlap a later one;
    // harmless for a port nobody is starting, revisit if stop ever runs beside start
    let _ = fs::remove_file(lock_path(&dir, local));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::gcloud::Gcp;
    use crate::backend::provider::Provider;
    use std::os::unix::fs::PermissionsExt;

    fn words(c: &std::process::Command) -> String {
        c.get_args()
            .map(|a| a.to_string_lossy())
            .collect::<Vec<_>>()
            .join(" ")
    }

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
    fn parse_ports_boundaries() {
        assert_eq!(parse_ports("1").unwrap(), (1, 1));
        assert_eq!(parse_ports("1:65535").unwrap(), (1, 65535));
        assert!(parse_ports("65535:65536").is_err());
    }

    #[test]
    fn is_alive_matches_exact_forward() {
        let mut c = std::process::Command::new("sh")
            .args(["-c", "sleep 30", "sh", "127.0.0.1:5432:localhost:5432"])
            .spawn()
            .unwrap();
        let pid = c.id();
        let t = |local, remote| Tunnel {
            vm: "web".into(),
            zone: "z".into(),
            project: "p".into(),
            local,
            remote,
            iap: false,
            pid,
            started: 1,
            detached: true,
            provider: "gcp".into(),
        };
        // cmdline still shows the parent until the child execs
        for _ in 0..100 {
            if is_alive(&t(5432, 5432)) {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(is_alive(&t(5432, 5432)));
        assert!(!is_alive(&t(5432, 543))); // prefix of the real spec
        assert!(!is_alive(&t(432, 5432)));
        let _ = c.kill();
        let _ = c.wait();
        assert!(!is_alive(&t(5432, 5432)));
    }

    #[test]
    fn pgrp_of_stat_reads_the_field_after_comm() {
        assert_eq!(pgrp_of_stat("1234 (sh) S 1 1234 1234 0 -1"), Some(1234));
        // comm may hold spaces and parens; only the last ')' ends it
        assert_eq!(pgrp_of_stat("42 (a ) b) S 7 88 99"), Some(88));
        assert_eq!(pgrp_of_stat("42 (sh) S 1"), None);
        assert_eq!(pgrp_of_stat("42 sh S 1 2 3"), None);
        assert_eq!(pgrp_of_stat(""), None);
    }

    /// Kills a process group on drop, so a failed test does not leave its processes behind.
    struct Group(u32);

    impl Drop for Group {
        fn drop(&mut self) {
            kill_group(self.0);
        }
    }

    #[test]
    fn is_alive_follows_an_orphaned_forward() {
        let _g = cache::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let d = std::env::temp_dir().join(format!("gv-tunnel-orphan-{}", std::process::id()));
        unsafe { std::env::set_var("XDG_CACHE_HOME", &d) };
        let dir = cache::tunnels_dir().unwrap();
        let (local, remote) = (40123, 5432);
        let fwd = Gcp.tunnel_marker(local, remote);
        // the leader forks a child carrying the forward; the leader's own cmdline lacks it
        let mut leader = std::process::Command::new("sh")
            .args(["-c", r#"sh -c "sleep 30; :" "$FWD" & wait"#])
            .env("FWD", &fwd)
            .process_group(0)
            .spawn()
            .unwrap();
        let pid = leader.id();
        let _group = Group(pid);
        for _ in 0..200 {
            if group_has_forward(pid, &fwd) {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(group_has_forward(pid, &fwd));
        let t = Tunnel {
            vm: "web".into(),
            zone: "us-central1-a".into(),
            project: "my-proj".into(),
            local,
            remote,
            iap: false,
            pid,
            started: 1,
            detached: true,
            provider: "gcp".into(),
        };
        assert!(cache::store(&dir.join(format!("{local}.json")), &t));
        leader.kill().unwrap();
        leader.wait().unwrap();
        assert!(is_alive(&t)); // the forward outlives its gcloud leader

        stop(local).unwrap();
        for _ in 0..200 {
            if !is_alive(&t) {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(!is_alive(&t));
        assert!(list().is_empty());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn failed_start_leaves_no_lock_behind() {
        let _g = cache::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let d = std::env::temp_dir().join(format!("gv-tunnel-busy-{}", std::process::id()));
        unsafe { std::env::set_var("XDG_CACHE_HOME", &d) };
        let dir = cache::tunnels_dir().unwrap();
        let busy = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = busy.local_addr().unwrap().port();
        // claim_port refuses a busy port before gcloud is ever spawned
        assert!(start("my-proj", &inst(), port, 5432, false, true).is_err());
        assert!(!lock_path(&dir, port).exists());
        drop(busy);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn claim_port_prunes_dead_and_rejects_busy() {
        let _g = cache::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let d = std::env::temp_dir().join(format!("gv-tunnel-claim-{}", std::process::id()));
        unsafe { std::env::set_var("XDG_CACHE_HOME", &d) };
        let dir = cache::tunnels_dir().unwrap();
        let busy = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = busy.local_addr().unwrap().port();
        let (reg, _) = paths(&dir, port);
        let dead = Tunnel {
            vm: "web".into(),
            zone: "z".into(),
            project: "p".into(),
            local: port,
            remote: 1,
            iap: false,
            pid: u32::MAX,
            started: 1,
            detached: true,
            provider: "gcp".into(),
        };
        assert!(cache::store(&reg, &dead));
        assert!(claim_port(&reg, port, 1).is_err()); // busy, but the dead entry is pruned first
        assert!(!reg.exists());
        drop(busy);
        assert!(claim_port(&reg, port, 1).is_ok());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn registry_without_provider_loads_as_gcp() {
        let old = r#"{"vm":"web-1","zone":"us-east1-b","project":"p1","local":8080,"remote":80,"iap":false,"pid":1,"started":0,"detached":true}"#;
        let t: Tunnel = serde_json::from_str(old).unwrap();
        assert_eq!(t.provider, "gcp");
    }

    #[test]
    fn argv_shape() {
        let a = words(&Gcp.tunnel_cmd("my-proj", &inst(), 5433, 5432, true));
        assert_eq!(
            a,
            "compute ssh web --zone us-central1-a --project my-proj --quiet --tunnel-through-iap -- -N -L 127.0.0.1:5433:localhost:5432 -o ExitOnForwardFailure=yes -o ServerAliveInterval=30 -o BatchMode=yes"
        );
        assert!(!words(&Gcp.tunnel_cmd("my-proj", &inst(), 5432, 5432, false)).contains("tunnel"));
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
            provider: "gcp".into(),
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
    fn listener_uid_reads_only_our_loopback_listener() {
        const HEAD: &str = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n";
        let row = |local: &str, st: &str, uid: &str| {
            format!(
                "   0: {local} 00000000:0000 {st} 00000000:00000000 00:00000000 00000000  {uid}        0 1 1 1 1 1"
            )
        };
        let ours = format!("{HEAD}{}\n", row("0100007F:1538", "0A", "1000"));
        assert_eq!(listener_uid(&ours, 5432), Some(1000));
        let theirs = format!("{HEAD}{}\n", row("0100007F:1538", "0A", "1001"));
        assert_eq!(listener_uid(&theirs, 5432), Some(1001));
        // established sockets on the port (the client side too) are not listeners
        let connected = format!("{HEAD}{}\n", row("0100007F:1538", "01", "1001"));
        assert_eq!(listener_uid(&connected, 5432), None);
        // a wildcard listener is not on 127.0.0.1
        let wild = format!("{HEAD}{}\n", row("00000000:1538", "0A", "1001"));
        assert_eq!(listener_uid(&wild, 5432), None);
        assert_eq!(
            listener_uid(
                &format!("{HEAD}{}\n", row("0100007F:1539", "0A", "1000")),
                5432
            ),
            None
        );
        // malformed rows are skipped, not matched
        let junk = format!(
            "{HEAD}0100007F:1538 0A\n{}\n",
            row("0100007F:1538", "0A", "x")
        );
        assert_eq!(listener_uid(&junk, 5432), None);
        assert_eq!(listener_uid("", 5432), None);
    }

    #[test]
    fn lock_is_exclusive_and_private() {
        let _g = cache::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let d = std::env::temp_dir().join(format!("gv-tunnel-lock-{}", std::process::id()));
        unsafe { std::env::set_var("XDG_CACHE_HOME", &d) };
        let dir = cache::tunnels_dir().unwrap();
        let held = lock(&dir, 5432).unwrap();
        assert_eq!(
            fs::metadata(lock_path(&dir, 5432))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        let e = lock(&dir, 5432).unwrap_err();
        assert!(e.to_string().contains("already has a tunnel"), "{e}");
        drop(held);
        assert!(lock(&dir, 5432).is_ok());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn stop_removes_the_lock_file_and_load_rejects_mismatched_names() {
        let _g = cache::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let d = std::env::temp_dir().join(format!("gv-tunnel-stale-{}", std::process::id()));
        unsafe { std::env::set_var("XDG_CACHE_HOME", &d) };
        let dir = cache::tunnels_dir().unwrap();
        let t = Tunnel {
            vm: "web".into(),
            zone: "z".into(),
            project: "p".into(),
            local: 6000,
            remote: 5432,
            iap: false,
            pid: u32::MAX,
            started: 1,
            detached: true,
            provider: "gcp".into(),
        };
        // a file named for another port is never listed, so it cannot be stuck behind stop
        assert!(cache::store(&dir.join("5000.json"), &t));
        assert!(list().is_empty());
        assert!(cache::store(&dir.join("6000.json"), &t));
        assert_eq!(list().len(), 1);
        fs::write(lock_path(&dir, 6000), "").unwrap();
        stop(6000).unwrap();
        assert!(!lock_path(&dir, 6000).exists() && list().is_empty());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn log_friendly_reads_the_tail_of_a_big_log() {
        let _g = cache::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let d = std::env::temp_dir().join(format!("gv-tunnel-log-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        let log = d.join("big.log");
        let mut body = vec![b'x'; (MAX_LOG * 3) as usize];
        body.extend_from_slice(b"gcloud: command not found\n");
        fs::write(&log, &body).unwrap();
        fs::set_permissions(&log, fs::Permissions::from_mode(0o600)).unwrap();
        let want = provider::friendly("gcloud: command not found");
        assert_eq!(log_friendly(&log).title, want.title);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn start_rejects_bad_names_before_touching_anything() {
        // name rules are per provider: pin gcp so a parallel test's saved choice can't change them
        let _g = cache::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        unsafe { std::env::set_var("GV_PROVIDER", "gcp") };
        let mut bad = inst();
        bad.name = "Bad Name".into();
        let e = start("p", &bad, 5432, 5432, false, true).unwrap_err();
        assert!(e.to_string().contains("Invalid VM name"), "{e}");
        let e = start("Bad_Project", &inst(), 5432, 5432, false, true).unwrap_err();
        assert!(e.to_string().contains("Invalid project"), "{e}");
        unsafe { std::env::remove_var("GV_PROVIDER") };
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
