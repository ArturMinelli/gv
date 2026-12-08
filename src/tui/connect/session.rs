//! Hands the real terminal to an interactive ssh/gcloud session and reports how it ended.
//!
//! Owns leaving and re-entering the TUI around the child process; must not decide what a failure means (that is
//! `failure::ssh_failure`).
use super::failure::ssh_failure;
use crate::backend;
use crate::model::{Action, Instance};
use crate::tui::app::Banner;
use crate::tui::connect::argv::control_flags;
use crate::tui::restore;
use crossterm::event;
use ratatui::DefaultTerminal;
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::time::Duration;

/// Hand the terminal to gcloud ssh (fallback); Some = failure to show in the TUI.
pub(in crate::tui) fn run_ssh(
    term: &mut DefaultTerminal,
    a: Action,
    project: &str,
    i: &Instance,
    direct_ok: bool,
) -> Option<(Banner, String)> {
    let (cp, mut args) = (
        control_flags(),
        vec![
            "compute",
            "ssh",
            &i.name,
            "--zone",
            &i.zone,
            "--project",
            project,
        ],
    );
    if a == Action::SshIap {
        args.push("--tunnel-through-iap");
    }
    args.extend(cp.iter().map(String::as_str)); // attach to the master the preflight opened
    run_session(term, backend::gcloud_command(&args), a, i, direct_ok)
}

/// Run an interactive session on the real terminal; None = ended fine.
pub(in crate::tui) fn run_session(
    term: &mut DefaultTerminal,
    mut cmd: Command,
    a: Action,
    i: &Instance,
    direct_ok: bool,
) -> Option<(Banner, String)> {
    restore();
    let child = cmd.stdin(Stdio::inherit()).stderr(Stdio::piped()).spawn();
    let (code, err) = match child {
        Err(_) => (
            None,
            "(gcloud.spawn) could not start the connection".to_string(),
        ),
        Ok(mut c) => {
            // buffer stderr: echoed only if the session isn't a failure we explain ourselves
            let mut pipe = c.stderr.take();
            let tee = std::thread::spawn(move || {
                let (mut tail, mut buf) = (Vec::new(), [0u8; 4096]);
                while let Some(n) = pipe
                    .as_mut()
                    .and_then(|p| p.read(&mut buf).ok())
                    .filter(|n| *n > 0)
                {
                    tail.extend_from_slice(&buf[..n]);
                    tail.drain(..tail.len().saturating_sub(32768));
                }
                String::from_utf8_lossy(&tail).into_owned()
            });
            let st = c.wait().ok().and_then(|s| s.code());
            (st, tee.join().unwrap_or_default())
        }
    };
    let fail = ssh_failure(a, i, direct_ok, code, &err);
    if fail.is_none() {
        let _ = std::io::stderr().write_all(backend::errors::strip_controls(&err).as_bytes());
    }
    *term = ratatui::init();
    while event::poll(Duration::ZERO).unwrap_or(false) {
        let _ = event::read(); // drop keys buffered while ssh ran
    }

    fail.map(|b| (b, err))
}
