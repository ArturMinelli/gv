//! The tunnel popups: `form` (`^o`, open a forward on the selected VM) and `tunnels` (`^l`, the registry card).
use super::hints::hints;
use super::text::{w, wrap};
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
        .saturating_add(2)
        .min(area.height);
    let [r] = Layout::vertical([Constraint::Length(h)])
        .flex(Flex::Center)
        .areas(area);
    let [r] = Layout::horizontal([Constraint::Length(width)])
        .flex(Flex::Center)
        .areas(r);

    let blk = card(&title)
        .border_style(fg(ACCENT))
        .padding(Padding::horizontal(2));
    let inner = blk.inner(r);
    f.render_widget(Clear, r);
    f.render_widget(blk, r);
    f.render_widget(Paragraph::new(lines), inner);
    inner
}

/// `^o`: ports field (checked as you type), IAP toggle, attached/detached choice, then the connecting or error block.
pub(super) fn form(f: &mut Frame, a: &App, t: &TunnelForm, area: Rect) {
    let width = 60.min(area.width.saturating_sub(4));
    let iw = width.saturating_sub(6) as usize; // border and padding
    let port = tunnel::parse_ports(&t.ports);

    let input = if t.ports.is_empty() {
        Span::styled("5432 or 5433:5432", fg(DIM))
    } else {
        Span::styled(t.ports.clone(), fg(FG))
    };
    let check: Vec<Line> = match (&port, t.ports.is_empty()) {
        (_, true) => vec![Line::raw("")],
        (Ok((l, r)), _) => vec![Line::styled(
            format!("⇄ localhost:{l} → {}:{r}", t.vm.name),
            fg(DIM),
        )],
        (Err(e), _) => wrap(&format!("{G_ERR} {e}"), iw)
            .into_iter()
            .map(|s| Line::styled(s, fg(RED)))
            .collect(),
    };
    let mode = |s: &str, on: bool| {
        if on {
            Span::styled(format!("[{s}]"), bold(ACCENT))
        } else {
            Span::styled(s.to_string(), fg(DIM))
        }
    };

    let mut v = vec![Line::from(vec![Span::styled("ports  ", fg(DIM)), input])];
    v.extend(check);
    v.push(Line::raw(""));
    v.push(if t.iap {
        Line::styled("[x] IAP", fg(FG))
    } else {
        Line::styled("[ ] IAP", fg(DIM))
    });
    v.push(Line::raw(""));
    v.push(Line::from(vec![
        mode("attached", !t.detached),
        Span::styled(" | ", fg(DIM)),
        mode("detached", t.detached),
    ]));
    for l in wrap(
        "attached = stops when gv quits; detached = keeps running after gv quits",
        iw,
    ) {
        v.push(Line::styled(l, fg(DIM)));
    }
    v.push(Line::raw(""));

    if t.busy {
        v.push(Line::from(vec![
            Span::styled(format!("{} ", spin(a)), fg(ACCENT)),
            Span::styled("connecting…", fg(FG)),
        ]));
        v.push(hints(&[("esc", "close")], usize::MAX));
    } else {
        if let Some(b) = &t.err {
            v.push(Line::styled(format!("{G_ERR} {}", b.title), bold(RED)));
            for l in wrap(&b.hint, iw) {
                v.push(Line::styled(l, fg(DIM)));
            }
            v.push(Line::raw(""));
        }
        let keys = [
            ("↵", "start"),
            ("space", "iap"),
            ("←→", "mode"),
            ("esc", "cancel"),
        ];
        v.push(hints(&keys, usize::MAX));
    }

    let inner = popup(f, area, width, format!(" Tunnel · {} ", t.vm.name), v);
    if !t.busy {
        let x = inner.x + 7 + u16::try_from(w(&t.ports)).unwrap_or(0); // 7 = "ports  "
        f.set_cursor_position((x, inner.y));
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
            iap: true,
            detached: false,
            busy: false,
            err: None,
        };
        a.tunnel = Some(t.clone());
        let s = render(&a, 90, 24);
        for w in [
            "Tunnel · api-prod",
            "[attached]",
            "detached",
            "stops when gv quits",
            "[x] IAP",
            "↵ start",
            "5432 or 5433:5432",
        ] {
            assert!(s.contains(w), "{w}");
        }

        t.ports = "0".into();
        a.tunnel = Some(t.clone());
        assert!(render(&a, 90, 24).contains("bad port spec"));

        t.ports = "5433:5432".into();
        t.err = Some(Banner::new("Port 5433 is already in use", "pick another"));
        a.tunnel = Some(t.clone());
        let s = render(&a, 90, 24);
        assert!(s.contains("⇄ localhost:5433 → api-prod:5432") && s.contains("already in use"));

        t.busy = true;
        a.tunnel = Some(t);
        let s = render(&a, 90, 24);
        assert!(s.contains("connecting…") && s.contains("esc close"));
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
