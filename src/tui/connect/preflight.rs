//! The silent probes that run in a worker thread before the terminal is handed to ssh:
//! `gcloud --dry-run` (get the ssh argv), a quiet ssh probe that warms the ControlMaster, and the output capture
//! they share.
//!
//! Must not touch the TUI or `App`; results are plain `Result`s the `connect` orchestration turns into messages.
use super::argv::{control_flags, control_path, rewrite_ssh, split_shell, ssh_command};
use super::failure::generic_failure;
use crate::backend;
use crate::model::{Action, Instance};
use crate::tui::app::Stage;
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

/// Value of the pid slot meaning "cancelled": set by `kill_preflight`, honored by `capture`.
pub(super) const CANCELLED: u32 = u32::MAX;

/// SIGKILL a whole process group (best effort). Only call while the group leader is not yet reaped.
fn kill_group(id: u32) {
    let _ = Command::new("kill")
        .args(["-KILL", "--", &format!("-{id}")])
        .status();
}

/// Run `cmd` capturing output (stdin null, own process group).
/// Ok(stdout, if want_out) on success, Err(stderr tail) on failure (empty if killed).
///
/// Cancellation protocol (no signal race): `pid` holds the child's pid while it runs and
/// [`CANCELLED`] once `kill_preflight` asked to stop. Only this function signals the group, and
/// only before it reaps the child, so a pid can never be signalled after it was reaped/reused.
/// It acknowledges by resetting the slot to 0.
pub(super) fn capture(mut cmd: Command, pid: &AtomicU32, want_out: bool) -> Result<String, String> {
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

/// `gcloud ... --dry-run` yields the ssh argv (one ~2.8s gcloud start-up); Ok(None) = unparseable, use the gcloud flow.
pub(super) fn dry_run(
    a: Action,
    project: &str,
    i: &Instance,
    pid: &AtomicU32,
) -> Result<Option<Vec<String>>, String> {
    let mut args = vec![
        "compute".to_string(),
        "ssh".into(),
        i.name.clone(),
        "--zone".into(),
        i.zone.clone(),
        format!("--project={project}"),
    ];
    if a == Action::SshIap {
        args.push("--tunnel-through-iap".into());
    }
    args.extend(["--quiet".into(), "--dry-run".into()]);
    let out = capture(
        backend::gcloud_command(&args.iter().map(String::as_str).collect::<Vec<_>>()),
        pid,
        true,
    )?;
    let argv = out
        .lines()
        .rev()
        .find(|l| l.starts_with('/'))
        .and_then(split_shell);
    // anything but the exact shape gcloud emits is not executed: use the gcloud flow
    Ok(argv.filter(|v| backend::argv_ok(v)))
}

/// A quiet ssh warms the master; Ok(argv for the interactive handoff).
pub(super) fn probe(argv: &[String], pid: &AtomicU32) -> Result<Vec<String>, String> {
    let sock = control_path();
    capture(
        ssh_command(&rewrite_ssh(argv, sock.as_deref(), true)),
        pid,
        false,
    )?;
    Ok(rewrite_ssh(argv, sock.as_deref(), false))
}

/// Errors where a fresh dry-run can't help (killed, or IAP says not authorized): never retried.
pub(super) fn final_error(e: &str) -> bool {
    let l = e.to_lowercase();
    e.is_empty() || l.contains("4033") || l.contains("not authorized")
}

/// ssh with ControlPersist swallows the ProxyCommand's stderr (e.g. the IAP 4033 traceback): when the failure text
/// is generic, one re-run without Control* options tells why. Err(stderr to classify).
pub(super) fn probe_diag(
    argv: &[String],
    pid: &AtomicU32,
    stage: &dyn Fn(Stage),
) -> Result<Vec<String>, String> {
    let e = match probe(argv, pid) {
        Err(e) if !e.is_empty() && generic_failure(&e) => e,
        r => return r,
    };
    stage(Stage::Diagnosing);
    let mut p = rewrite_ssh(argv, None, true);
    p.iter_mut().for_each(|x| {
        if x == "ConnectTimeout=20" {
            *x = "ConnectTimeout=10".into()
        }
    });
    match capture(ssh_command(&p), pid, false) {
        Err(d) if !d.trim().is_empty() => Err(format!("{d}\n{e}")),
        _ => Err(e),
    }
}

/// Old flow: warm the master through gcloud itself.
pub(super) fn legacy_preflight(
    a: Action,
    project: &str,
    i: &Instance,
    pid: &AtomicU32,
) -> Result<String, String> {
    let mut args = vec![
        "compute",
        "ssh",
        &i.name,
        "--zone",
        &i.zone,
        "--project",
        project,
    ];
    if a == Action::SshIap {
        args.push("--tunnel-through-iap");
    }
    let (cp, host) = (
        control_flags(),
        "--ssh-flag=-oStrictHostKeyChecking=accept-new",
    );
    args.extend(["--quiet", "--command=true", host]);
    args.extend(cp.iter().map(String::as_str));
    args.extend(["--", "-T", "-o", "BatchMode=yes", "-o", "ConnectTimeout=20"]);
    capture(backend::gcloud_command(&args), pid, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::app::Connecting;
    use crate::tui::connect::failure::ssh_failure;
    use crate::tui::connect::testutil::{TRACE, vm};
    use std::time::Instant;

    #[test]
    fn capture_keeps_early_lines() {
        // long traceback after the 4033 line must not push it out of the kept tail
        let mut c = Command::new("sh");
        c.args(["-c", "echo \"[4033: 'not authorized']\" >&2; i=0; while [ $i -lt 200 ]; do echo \"  File \\\"/x/y.py\\\", line $i, in f\" >&2; i=$((i+1)); done; exit 255"]);
        let e = capture(c, &AtomicU32::new(0), false).unwrap_err();
        assert!(
            ssh_failure(Action::SshIap, &vm(None), true, Some(255), &e)
                .unwrap()
                .title
                .contains("IAP")
        );
    }

    #[test]
    fn final_errors() {
        assert!(
            final_error("")
                && final_error("[4033]")
                && !final_error("Host key verification failed.")
        );
    }

    #[test]
    fn diagnoses_swallowed_proxy_stderr() {
        use std::os::unix::fs::PermissionsExt;
        let d = std::env::temp_dir().join(format!("gv-fake-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let f = d.join("ssh");
        let script = format!(
            "#!/bin/sh\ncase \"$*\" in *ControlPath*) echo 'Connection closed by UNKNOWN port 65535' >&2;; *) printf '%s\\n' '{}' >&2;; esac\nexit 255\n",
            TRACE.replace('\'', "")
        );
        std::fs::write(&f, script).unwrap();
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o755)).unwrap();
        let argv = vec![f.to_string_lossy().into_owned(), "u@h".into()];
        let seen = std::cell::Cell::new(false);
        let e = probe_diag(&argv, &AtomicU32::new(0), &|s| {
            seen.set(s == Stage::Diagnosing)
        })
        .unwrap_err();
        let _ = std::fs::remove_dir_all(&d);
        assert!(seen.get());
        let b = ssh_failure(Action::SshIap, &vm(Some("192.0.2.1")), true, Some(255), &e).unwrap();
        assert_eq!(b.title, "IAP isn't authorized for this VM");
        let c = Connecting {
            action: Action::SshIap,
            vm: vm(Some("192.0.2.1")),
            started: Instant::now(),
            failed: Some(b),
            detail: String::new(),
            done: None,
            stage: Stage::Preparing,
        };
        assert!(c.direct_retry());
        assert!(
            generic_failure("Connection closed by UNKNOWN port 65535") && !generic_failure(TRACE)
        );
        assert!(
            !ssh_failure(
                Action::SshIap,
                &vm(None),
                true,
                Some(255),
                "Connection closed by UNKNOWN port 65535"
            )
            .unwrap()
            .hint
            .contains("IAP")
        );
    }
}
