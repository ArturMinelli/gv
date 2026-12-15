//! The main loop: draw, read one key, run the resulting `Cmd`, drain worker `Msg`s, schedule prefetch.
//!
//! `App` stays pure (keys in, `Cmd` out); this is the only place that turns a `Cmd` into side effects (threads,
//! subprocesses, clipboard). Must not contain drawing code (see `ui`) or ssh details (see `connect`).
use super::app::{App, Banner, Cmd, Connecting, Msg, Stage};
use super::connect::{
    argv_key, fail_banner, kill_preflight, prefetch, preflight, run_session, run_ssh, ssh_command,
    tail_detail,
};
use super::refresh::{paint_cache, refresh, start_tunnel};
use super::{Pick, restore, ui};
use crate::backend;
use crate::backend::provider::is_auth;
use crate::model::Action;
use anyhow::Result;
use crossterm::event::{self, Event};
use ratatui::DefaultTerminal;
use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::AtomicU32;
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

/// Copy `s` to the clipboard via wl-copy or xclip; false when neither is installed.
fn copy(s: &str) -> bool {
    for (bin, args) in [
        ("wl-copy", &[][..]),
        ("xclip", &["-selection", "clipboard"][..]),
    ] {
        let child = Command::new(bin).args(args).stdin(Stdio::piped()).spawn();
        if let Ok(mut c) = child {
            let _ = c.stdin.take().map(|mut i| i.write_all(s.as_bytes()));
            // wl-copy/xclip may fork and linger; reap them off the UI thread
            std::thread::spawn(move || {
                let _ = c.wait();
            });
            return true;
        }
    }
    false
}

/// Run until the user quits or a session ends; Some(pick) is a demo-mode selection.
pub(super) fn event_loop(
    term: &mut DefaultTerminal,
    app: &mut App,
    tx: &Sender<Msg>,
    rx: &Receiver<Msg>,
    demo: bool,
) -> Result<Option<Pick>> {
    let (mut authed, mut attempt, mut pid) = (false, 0u64, Arc::new(AtomicU32::new(0)));
    let mut polled = Instant::now();
    let mut fresh: Option<(String, Vec<String>)> = None; // dry-run argv whose probe failed: a retry reuses it
    let mut ready: Vec<String> = vec![]; // ssh argv for the direct handoff
    let (mut watch, mut prefetching, mut tried) = (
        (String::new(), Instant::now()),
        false,
        std::collections::HashSet::<String>::new(),
    );

    loop {
        app.tick += 1;
        term.draw(|f| ui::draw(f, app))?;

        if event::poll(Duration::from_millis(80))?
            && let Event::Key(k) = event::read()?
        {
            match app.key(k) {
                Cmd::None => {}
                Cmd::Quit => {
                    kill_preflight(&pid);
                    return Ok(None);
                }
                Cmd::Cancel => {
                    attempt += 1; // late Connected from the killed preflight is stale
                    ready.clear();
                    kill_preflight(&pid);
                }
                Cmd::Act(a, i) if demo => return Ok(app.project.clone().map(|p| (a, p, i))),
                Cmd::Act(a, i) => {
                    let Some(p) = app.project.clone() else {
                        continue;
                    };
                    kill_preflight(&pid);
                    attempt += 1;
                    ready.clear();
                    pid = Arc::new(AtomicU32::new(0));
                    let known = fresh
                        .take()
                        .filter(|(k, _)| *k == argv_key(a, &p, &i))
                        .map(|(_, v)| v);
                    preflight(tx.clone(), attempt, a, p, i.clone(), pid.clone(), known);
                    app.connecting = Some(Connecting {
                        action: a,
                        vm: i,
                        started: Instant::now(),
                        failed: None,
                        detail: String::new(),
                        done: None,
                        stage: Stage::Preparing,
                    });
                }
                Cmd::Refresh => refresh(app, tx, demo, true, false),
                Cmd::Tunnel(f) if demo => app.tunnels.fail(
                    f.local,
                    Banner::new("Demo mode", "tunnels are not started in --demo"),
                ),
                Cmd::Tunnel(f) => start_tunnel(tx, f),
                Cmd::StopTunnel(local) => {
                    if !demo {
                        let _ = backend::tunnel::stop(local);
                    }
                }
                Cmd::Cloud => {
                    use backend::provider::{forced, labels, next, save};
                    match (demo, forced(), next()) {
                        (true, ..) => app.note = Some("✕ Demo mode has one cloud".into()),
                        (_, Some(_), _) => {
                            app.note = Some("✕ GV_PROVIDER is set; unset it to switch".into())
                        }
                        (_, _, None) => {
                            app.note = Some(format!(
                                "✕ Only {} is installed; add the aws or gcloud CLI to switch",
                                labels().cloud
                            ))
                        }
                        (_, _, Some(p)) => {
                            save(p.id());
                            let (reg, iap) = (std::mem::take(&mut app.tunnels.registry), app.iap);
                            *app = App::new(backend::start_project(), "");
                            (app.tunnels.registry, app.iap) = (reg, iap);
                            paint_cache(app);
                            if app.project.is_none() {
                                app.open_picker();
                            }
                            refresh(app, tx, false, true, false);
                            app.note = Some(format!("✓ Now using {}", p.labels().cloud));
                        }
                    }
                }
                Cmd::Switch(id) => {
                    let cached = if demo {
                        None
                    } else {
                        backend::store_last_project(&id);
                        backend::cached_instances(&id)
                    };
                    app.switch(id, cached);
                    refresh(app, tx, demo, false, true);
                }
                // only IPs go to the clipboard; anything else is ignored
                Cmd::Copy(ip) if ip.parse::<std::net::IpAddr>().is_ok() => {
                    let ok = copy(&ip);
                    app.note = Some(if ok {
                        format!("✓ Copied {ip}")
                    } else {
                        "✕ Can't copy: install wl-copy or xclip".into()
                    });
                }
                Cmd::Copy(_) => {}
            }
        }

        // prefetch: selected RUNNING VM idle for 600 ms with no cached argv
        if !demo && !prefetching && app.connecting.is_none() && app.picker.is_none() {
            let act = if app.iap { Action::SshIap } else { Action::Ssh };
            let sel = app
                .project
                .as_ref()
                .zip(app.cur().filter(|i| i.status == "RUNNING"))
                .map(|(p, i)| (argv_key(act, p, i), p.clone(), i.clone()));
            match sel {
                Some((k, p, i)) if k == watch.0 => {
                    if watch.1.elapsed() >= Duration::from_millis(600)
                        && tried.insert(k.clone())
                        && backend::cached_argv(&k).is_none()
                    {
                        prefetching = true;
                        prefetch(tx.clone(), act, p, i);
                    }
                }
                Some((k, ..)) => watch = (k, Instant::now()),
                None => watch.0.clear(),
            }
        }

        // registry snapshot once a second (tunnels started elsewhere appear)
        if !demo && polled.elapsed() >= Duration::from_secs(1) {
            polled = Instant::now();
            app.tunnels.registry = backend::tunnel::list();
        }

        let mut retry = false;
        while let Ok(m) = rx.try_recv() {
            if let Msg::Stage(id, s) = m {
                if let Some(c) = app
                    .connecting
                    .as_mut()
                    .filter(|c| id == attempt && c.done.is_none())
                {
                    c.stage = s;
                }
                continue;
            }
            if let Msg::Fresh(id, k, v) = m {
                if id == attempt {
                    fresh = Some((k, v));
                }
                continue;
            }
            if let Msg::Prefetched = m {
                prefetching = false;
                continue;
            }
            if let Msg::Connected(id, r) = m {
                // not a background fetch: must not touch app.busy
                let direct_ok = !app.iap;
                let Some(c) = app
                    .connecting
                    .as_mut()
                    .filter(|c| id == attempt && c.failed.is_none())
                else {
                    continue;
                };
                match r {
                    Ok(argv) => {
                        c.done = Some(Instant::now());
                        c.stage = Stage::Opening;
                        fresh = None;
                        ready = argv;
                    }
                    Err(e) => {
                        c.failed = Some(fail_banner(c.action, &c.vm, direct_ok, &e));
                        c.detail = tail_detail(&e);
                    }
                }
                continue;
            }
            let auth = match &m {
                Msg::Vms(_, Err(e)) | Msg::Projects(Err(e)) => is_auth(e),
                _ => false,
            };
            app.apply(m);
            retry |= auth && !authed;
        }

        // success flash shown: hand the terminal to ssh
        if app
            .connecting
            .as_ref()
            .and_then(|c| c.done)
            .is_some_and(|t| t.elapsed() >= Duration::from_millis(250))
            && let (Some(c), Some(p)) = (app.connecting.take(), app.project.clone())
        {
            let direct_ok = !app.iap;
            let fail = if ready.is_empty() {
                run_ssh(term, c.action, &p, &c.vm, direct_ok)
            } else {
                run_session(term, ssh_command(&ready), c.action, &c.vm, direct_ok)
            };
            let Some((b, err)) = fail else {
                return Ok(None);
            };
            app.connecting = Some(Connecting {
                failed: Some(b),
                detail: tail_detail(&err),
                started: Instant::now(),
                done: None,
                stage: Stage::Preparing,
                ..c
            });
        }

        // auth failure: leave the TUI, let gcloud prompt on the tty, come back and retry once
        if retry && !demo {
            authed = true;
            restore();
            let r = backend::ensure_auth(true);
            *term = ratatui::init();

            app.err = r
                .err()
                .map(|e| Banner::from_raw(&format!("{e:#}"), app.loaded));
            refresh(app, tx, demo, true, false);
        }
    }
}
