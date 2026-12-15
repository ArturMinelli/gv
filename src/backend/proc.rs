//! Process helpers shared by the TUI preflight and the agent CLI.

use crate::model::GvError;
use anyhow::Result;
use std::{
    io::Read,
    os::unix::process::CommandExt,
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicU32, Ordering},
        mpsc::{Receiver, channel},
    },
    time::{Duration, Instant},
};

/// Most bytes read from each CLI pipe.
const MAX_OUT: u64 = 32 << 20;

/// Names a provider's CLI in the errors [`run_capture`] raises.
pub(super) struct Cli {
    /// Binary name, e.g. `gcloud`.
    pub bin: &'static str,
    /// Hint shown when the binary is missing.
    pub install: &'static str,
    /// Cloud name for the timeout hint, e.g. `Google Cloud`.
    pub cloud: &'static str,
}

pub(super) fn gv_err(title: &str, hint: &str) -> anyhow::Error {
    GvError {
        title: title.into(),
        hint: hint.into(),
    }
    .into()
}

/// Spawn failure -> friendly error (a missing binary gets its own message).
pub(super) fn spawn_err(e: std::io::Error, cli: &Cli) -> anyhow::Error {
    if e.kind() == std::io::ErrorKind::NotFound {
        gv_err(&format!("{} not found", cli.bin), cli.install)
    } else {
        gv_err(&format!("Could not run {}", cli.bin), &e.to_string())
    }
}

/// Drain a child pipe on a thread so a chatty CLI can't deadlock on a full pipe.
pub(super) fn drain(pipe: impl Read + Send + 'static) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut b = Vec::new();
        let mut r = pipe.take(MAX_OUT);
        let _ = r.read_to_end(&mut b);
        let _ = std::io::copy(&mut r.into_inner(), &mut std::io::sink()); // keep draining so the child never blocks
        b
    })
}

/// Run `c` to completion, killed after `timeout`. Never prompts (stdin is null).
/// Returns (success, stdout, stderr).
pub(super) fn run_capture(
    mut c: Command,
    timeout: Duration,
    cli: &Cli,
) -> Result<(bool, String, String)> {
    c.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = c.spawn().map_err(|e| spawn_err(e, cli))?;
    let (ho, he) = (
        drain(child.stdout.take().unwrap()),
        drain(child.stderr.take().unwrap()),
    );
    let start = Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break s;
        }
        if start.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Err(gv_err(
                &format!("{} timed out", cli.bin),
                &format!(
                    "No response from {}. Check your network/VPN and try again",
                    cli.cloud
                ),
            ));
        }
        std::thread::sleep(Duration::from_millis(30));
    };
    let out = String::from_utf8_lossy(&ho.join().unwrap_or_default()).into_owned();
    let err = String::from_utf8_lossy(&he.join().unwrap_or_default()).into_owned();
    Ok((status.success(), out, err))
}

/// ssh forwards LANG/LC_* (SendEnv); VMs often lack pt_BR, so bash spams setlocale warnings. A CLI -o can't clear it (config wins), so scrub the env.
pub fn scrub_locale(c: &mut Command) {
    for (k, _) in std::env::vars_os().filter(|(k, _)| k.to_string_lossy().starts_with("LC_")) {
        c.env_remove(k);
    }
    c.env("LANG", "C.UTF-8");
}

/// Value of the pid slot meaning "cancelled": set by `kill_preflight`, honored by `capture`.
pub const CANCELLED: u32 = u32::MAX;

/// Run `cmd` capturing output (stdin null, own process group).
/// Ok(stdout, if want_out) on success, Err(stderr tail) on failure (empty if killed).
///
/// Cancellation protocol (no signal race): `pid` holds the child's pid while it runs and
/// [`CANCELLED`] once `kill_preflight` asked to stop. Only this function signals the group, and
/// only before it reaps the child, so a pid can never be signalled after it was reaped/reused.
/// It acknowledges by resetting the slot to 0.
pub fn capture(mut cmd: Command, pid: &AtomicU32, want_out: bool) -> Result<String, String> {
    let out = if want_out {
        Stdio::piped()
    } else {
        Stdio::null()
    };
    let spawned = cmd
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn();
    let mut c = spawned.map_err(|e| format!("(gcloud.spawn) could not start: {e}"))?;
    let id = c.id();
    if pid
        .compare_exchange(0, id, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        // cancelled before we started (or slot in use): don't run on
        kill_group(id);
        let _ = c.wait();
        pid.store(0, Ordering::SeqCst);
        return Err(String::new());
    }

    fn drain(pipe: Option<impl Read + Send + 'static>, cap: usize) -> Receiver<String> {
        let (etx, erx) = channel();
        std::thread::spawn(move || {
            let (mut tail, mut buf, mut pipe) = (Vec::new(), [0u8; 4096], pipe);
            while let Some(n) = pipe
                .as_mut()
                .and_then(|p| p.read(&mut buf).ok())
                .filter(|n| *n > 0)
            {
                tail.extend_from_slice(&buf[..n]);
                tail.drain(..tail.len().saturating_sub(cap));
            }
            let _ = etx.send(String::from_utf8_lossy(&tail).into_owned());
        });
        erx
    }
    let (so, se) = (drain(c.stdout.take(), 65536), drain(c.stderr.take(), 32768));
    let st = loop {
        match c.try_wait() {
            Ok(Some(s)) => break Ok(s),
            Ok(None) if pid.load(Ordering::SeqCst) == CANCELLED => {
                kill_group(id);
                let _ = c.kill();
                break c.wait();
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => break Err(e),
        }
    };
    // release the slot; if a cancel raced with a normal exit, report it as killed
    if pid.swap(0, Ordering::SeqCst) == CANCELLED {
        return Err(String::new());
    }

    // a persisted ssh master may keep the pipes open; never wait for EOF long
    match st {
        Ok(s) if s.success() => Ok(so
            .recv_timeout(Duration::from_millis(500))
            .unwrap_or_default()),
        Ok(s) if s.code().is_none() => Err(String::new()), // killed
        _ => Err(se
            .recv_timeout(Duration::from_millis(500))
            .unwrap_or_default()),
    }
}

/// SIGKILL the whole process group led by `pid` (best effort; errors ignored).
/// Only call while the group leader is not yet reaped, so the pid cannot have been reused.
pub fn kill_group(pid: u32) {
    if let Some(p) = i32::try_from(pid)
        .ok()
        .and_then(rustix::process::Pid::from_raw)
    {
        let _ = rustix::process::kill_process_group(p, rustix::process::Signal::KILL);
    }
}

#[cfg(test)]
mod tests {
    use super::kill_group;
    use std::os::unix::process::CommandExt;
    use std::process::Command;
    use std::time::{Duration, Instant};

    #[test]
    fn kill_group_kills_process_group() {
        let mut child = Command::new("sleep")
            .arg("30")
            .process_group(0)
            .spawn()
            .unwrap();
        let start = Instant::now();
        kill_group(child.id());
        let status = child.wait().unwrap();
        assert!(
            status.code().is_none(),
            "expected death by signal, got {status:?}"
        );
        assert!(start.elapsed() < Duration::from_secs(10));
    }
}
