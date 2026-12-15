//! The silent probes that run in a worker thread before the terminal is handed to ssh:
//! `gcloud --dry-run` (get the ssh argv), a quiet ssh probe that warms the ControlMaster, and the output capture
//! they share.
//!
//! Must not touch the TUI or `App`; results are plain `Result`s the `connect` orchestration turns into messages.
use super::argv::{control_path, rewrite_ssh, ssh_command};
use super::failure::generic_failure;
use crate::backend::{self, Provider, capture};
use crate::model::Instance;
use crate::tui::app::Stage;
use std::sync::atomic::AtomicU32;

/// The ssh argv the provider resolved for VM `i`, or Ok(None) to use the fallback flow. Every
/// argv is checked with [`backend::argv_ok`] here, before it can be cached or run.
pub(super) fn resolve(
    p: &dyn Provider,
    project: &str,
    i: &Instance,
    alt: bool,
    pid: &AtomicU32,
) -> Result<Option<Vec<String>>, String> {
    Ok(p.ssh_resolve(project, i, alt, pid)?
        .filter(|v| backend::argv_ok(v, p)))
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
    p: &dyn Provider,
    project: &str,
    i: &Instance,
    alt: bool,
    pid: &AtomicU32,
) -> Result<String, String> {
    capture(p.ssh_warm(project, i, alt), pid, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Action;
    use crate::tui::app::Connecting;
    use crate::tui::connect::failure::ssh_failure;
    use crate::tui::connect::testutil::{TRACE, vm};
    use std::process::Command;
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
