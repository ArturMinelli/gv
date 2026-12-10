//! The tunnel popups: `form` (`^o`, open a forward on the selected VM) and `tunnels` (`^l`, the registry card).
use super::hints::hints;
use super::text::{trunc, w, wrap};
use super::{card, spin};
use crate::backend::tunnel;
use crate::tui::app::{App, TunnelForm};
use crate::tui::theme::*;
use ratatui::Frame;
use ratatui::layout::{Constraint, Flex, Layout, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Padding, Paragraph};
use std::time::{SystemTime, UNIX_EPOCH};

/// Centered card of `width` columns, as tall as `lines`; returns the inner rect.
fn popup(f: &mut Frame, area: Rect, width: u16, title: String, lines: Vec<Line>) -> Rect {
    let h = u16::try_from(lines.len())
        .unwrap_or(u16::MAX)
        .saturating_add(4) // border and one row of padding, top and bottom
        .min(area.height);
    let [r] = Layout::vertical([Constraint::Length(h)])
        .flex(Flex::Center)
        .areas(area);
    let [r] = Layout::horizontal([Constraint::Length(width)])
        .flex(Flex::Center)
        .areas(r);

    let blk = card(&title)
        .border_style(fg(ACCENT))
        .padding(Padding::symmetric(2, 1));
    let inner = blk.inner(r);
    f.render_widget(Clear, r);
    f.render_widget(blk, r);
    f.render_widget(Paragraph::new(lines), inner);
    inner
}

/// One radio row: `❯ Label  description` (selected) or `  Label  description`, descriptions cut to fit.
fn radio(on: bool, label: &str, desc: &str, iw: usize) -> Line<'static> {
    let (mark, name) = if on {
        ("❯ ", bold(FG))
    } else {
        ("  ", fg(DIM))
    };
    Line::from(vec![
        Span::styled(mark, fg(ACCENT)),
        Span::styled(format!("{label:<8}  "), name),
        Span::styled(trunc(desc, iw.saturating_sub(12)), fg(DIM)),
    ])
}

/// `^o`: a three-step wizard (ports, route, lifetime) with a progress header; the connecting or error block ends step 2.
pub(super) fn form(f: &mut Frame, a: &App, t: &TunnelForm, area: Rect) {
    const STEPS: [&str; 3] = ["Ports", "Route", "Lifetime"];
    const LABEL: &str = "local → remote  "; // columns before the ports input
    let width = 56.min(area.width.saturating_sub(4));
    let iw = width.saturating_sub(6) as usize; // border and padding
    let step = usize::from(t.step.min(2));
    let port = tunnel::parse_ports(&t.ports);
    let route = match &port {
        Ok((l, r)) => format!("localhost:{l} → {}:{r}", t.vm.name),
        Err(_) => String::new(),
    };

    let mut head = vec![];
    for i in 0..3 {
        if i > 0 {
            head.push(Span::raw(" "));
        }
        let (dot, s) = if i == step {
            (G_RUN, bold(ACCENT))
        } else if i < step {
            (G_RUN, fg(DIM))
        } else {
            (G_STOP, fg(DIM))
        };
        head.push(Span::styled(dot, s));
    }
    head.push(Span::styled(format!("  {}", STEPS[step]), bold(FG)));
    let mut v = vec![Line::from(head), Line::raw("")];

    let keys: &[(&str, &str)] = match step {
        0 => {
            let input = if t.ports.is_empty() {
                Span::styled("5433:5432", fg(DIM))
            } else {
                Span::styled(t.ports.clone(), fg(FG))
            };
            v.push(Line::from(vec![Span::styled(LABEL, fg(DIM)), input]));
            match (&port, t.ports.is_empty()) {
                (_, true) => v.push(Line::raw("")),
                (Ok(_), _) => v.push(Line::styled(format!("{G_TUN} {route}"), fg(DIM))),
                (Err(e), _) => v.extend(
                    wrap(&format!("{G_ERR} {e}"), iw)
                        .into_iter()
                        .map(|s| Line::styled(s, fg(RED))),
                ),
            }
            if port.is_ok() || t.ports.is_empty() {
                v.push(Line::styled(
                    "Type one port (5432) to use it on both sides.",
                    fg(DIM),
                ));
            }
            &[("↵", "next"), ("esc", "cancel")]
        }
        1 => {
            v.push(Line::styled(route.as_str(), fg(DIM)));
            v.push(Line::raw(""));
            v.push(radio(
                !t.iap,
                "Direct",
                "Connects to the VM's public address",
                iw,
            ));
            v.push(radio(t.iap, "Via IAP", "For VMs without a public IP", iw));
            &[("↑↓", "choose"), ("↵", "next"), ("esc", "back")]
        }
        _ => {
            let how = if t.iap { "via IAP" } else { "direct" };
            v.push(Line::styled(format!("{route} · {how}"), fg(DIM)));
            v.push(Line::raw(""));
            v.push(radio(!t.detached, "Attached", "Stops when gv quits", iw));
            v.push(radio(
                t.detached,
                "Detached",
                "Keeps running after gv quits",
                iw,
            ));
            &[("↑↓", "choose"), ("↵", "open tunnel"), ("esc", "back")]
        }
    };

    v.push(Line::raw(""));
    if t.busy {
        v.push(Line::from(vec![
            Span::styled(format!("{} ", spin(a)), fg(ACCENT)),
            Span::styled("connecting…", fg(FG)),
        ]));
        v.push(Line::raw(""));
        v.push(hints(&[("esc", "close")], usize::MAX));
    } else {
        if let Some(b) = &t.err {
            v.push(Line::styled(format!("{G_ERR} {}", b.title), bold(RED)));
            v.extend(
                wrap(&b.hint, iw)
                    .into_iter()
                    .map(|l| Line::styled(l, fg(DIM))),
            );
            v.push(Line::raw(""));
        }
        v.push(hints(keys, usize::MAX));
    }

    let inner = popup(f, area, width, format!(" Tunnel · {} ", t.vm.name), v);
    if step == 0 && !t.busy {
        let x = inner.x + u16::try_from(w(LABEL) + w(&t.ports)).unwrap_or(0);
        f.set_cursor_position((x, inner.y + 2)); // line 2: the ports input
    }
}

/// `up 45s`, `up 3m`, `up 2h5m`: how long since the unix time `started`.
fn uptime(started: u64) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let s = now.saturating_sub(started);
    match s {
        0..60 => format!("up {s}s"),
        60..3600 => format!("up {}m", s / 60),
        _ => format!("up {}h{}m", s / 3600, s % 3600 / 60),
    }
}

/// `^l`: every tunnel gv knows about, with the starts still connecting on top.
pub(super) fn tunnels(f: &mut Frame, a: &App, area: Rect) {
    let mut v: Vec<Line> = a
        .starting
        .iter()
        .map(|(vm, local, remote)| {
            Line::from(vec![
                Span::styled(format!("{} ", spin(a)), fg(WARN)),
                Span::styled(format!("{local} → {vm}:{remote}  "), fg(FG)),
                Span::styled("connecting…", fg(DIM)),
            ])
        })
        .collect();

    let sel = a
        .tunnel_list
        .unwrap_or(0)
        .min(a.registry.len().saturating_sub(1));
    for (n, (t, alive)) in a.registry.iter().enumerate() {
        let (glyph, state) = if *alive {
            (Span::styled(G_RUN, bold(GREEN)), uptime(t.started))
        } else {
            (Span::styled(G_ERR, bold(RED)), "dead".into())
        };
        let mode = if t.detached { "detached" } else { "attached" };
        let row = Line::from(vec![
            glyph,
            Span::styled(format!(" {} → {}:{}", t.local, t.vm, t.remote), fg(FG)),
            Span::styled(format!("  {state}  {mode}"), fg(DIM)),
        ]);
        v.push(if n == sel {
            row.style(Style::new().bg(SEL))
        } else {
            row
        });
    }
    if v.is_empty() {
        v.push(Line::styled(
            "No tunnels. Press ^o on a VM to open one.",
            fg(DIM),
        ));
    }

    v.push(Line::raw(""));
    v.push(hints(
        &[("↑↓", "move"), ("x", "stop"), ("esc", "close")],
        usize::MAX,
    ));
    let width = 64.min(area.width.saturating_sub(4));
    popup(f, area, width, " Tunnels ".into(), v);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::app::Banner;
    use crate::tui::app::tests::{app, tun};
    use crate::tui::ui::render;

    #[test]
    fn renders_form_states() {
        let mut a = app();
        let vm = a.vms[0].clone();
        let mut t = TunnelForm {
            vm,
            ports: String::new(),
            step: 0,
            iap: true,
            detached: false,
            busy: false,
            err: None,
        };
        a.tunnel = Some(t.clone());
        let s = render(&a, 90, 24);
        for w in [
            "Tunnel · api-prod",
            "● ○ ○  Ports",
            "5433:5432",
            "Type one port (5432)",
            "↵ next",
        ] {
            assert!(s.contains(w), "{w}");
        }

        t.ports = "0".into();
        a.tunnel = Some(t.clone());
        assert!(render(&a, 90, 24).contains("bad port spec"));

        t.ports = "5433:5432".into();
        a.tunnel = Some(t.clone());
        let s = render(&a, 90, 24);
        assert!(s.contains("⇄ localhost:5433 → api-prod:5432"));

        t.step = 1;
        a.tunnel = Some(t.clone());
        let s = render(&a, 90, 24);
        for w in [
            "● ● ○  Route",
            "localhost:5433 → api-prod:5432",
            "❯ Via IAP",
            "Direct",
            "For VMs without a public IP",
            "↵ next",
        ] {
            assert!(s.contains(w), "{w}");
        }

        t.step = 2;
        a.tunnel = Some(t.clone());
        let s = render(&a, 90, 24);
        for w in [
            "● ● ●  Lifetime",
            "via IAP",
            "❯ Attached",
            "Detached",
            "Keeps running after gv quits",
            "↵ open tunnel",
        ] {
            assert!(s.contains(w), "{w}");
        }

        t.err = Some(Banner::new("Port 5433 is already in use", "pick another"));
        a.tunnel = Some(t.clone());
        let s = render(&a, 90, 24);
        assert!(s.contains("already in use") && s.contains("pick another"));

        t.busy = true;
        a.tunnel = Some(t);
        let s = render(&a, 90, 24);
        assert!(s.contains("connecting…") && s.contains("esc close"));
        assert!(!s.contains("↵ open tunnel"));
        assert!(render(&a, 20, 5).contains("too small"));
    }

    #[test]
    fn renders_tunnels_card() {
        let mut a = app();
        a.tunnel_list = Some(0);
        assert!(render(&a, 90, 24).contains("No tunnels. Press ^o on a VM to open one."));

        a.registry = vec![(tun("web-1", 5432), true), (tun("api-prod", 8080), false)];
        a.starting = vec![("db-prod".into(), 5433, 5432)];
        let s = render(&a, 90, 24);
        for w in [
            "5432 → web-1:5432",
            "up ",
            "dead",
            "attached",
            "connecting…",
        ] {
            assert!(s.contains(w), "{w}");
        }
    }
}
