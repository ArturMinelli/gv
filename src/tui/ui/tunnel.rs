//! The tunnel popups: `form` (`^o`, open a forward on the selected VM) and `tunnels` (`^l`, the registry card).
use super::hints::hints;
use super::text::{trunc, w, wrap};
use super::{card, spin};
use crate::backend::provider::labels;
use crate::backend::tunnel;
use crate::tui::app::App;
use crate::tui::theme::*;
use crate::tui::tunnels::{Form, Step};
use ratatui::Frame;
use ratatui::layout::{Constraint, Flex, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Padding, Paragraph};
use std::time::{SystemTime, UNIX_EPOCH};

const FORM_W: u16 = 56;
const CARD_W: u16 = 64;
const MARGIN: u16 = 4; // kept free beside a popup
const CHROME_W: u16 = 6; // border and padding, both sides
const CHROME_H: u16 = 4; // border and one row of padding, top and bottom

/// Popup width: `want`, or what the terminal leaves.
fn width(area: Rect, want: u16) -> u16 {
    want.min(area.width.saturating_sub(MARGIN))
}

/// Centered card of `width` columns, as tall as `lines`; returns the inner rect.
fn popup(f: &mut Frame, area: Rect, width: u16, title: String, lines: Vec<Line>) -> Rect {
    let h = u16::try_from(lines.len())
        .unwrap_or(u16::MAX)
        .saturating_add(CHROME_H)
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

/// `^o`: a two-step wizard (ports, route) with a progress header; the connecting or error block ends the route step.
pub(super) fn form(f: &mut Frame, a: &App, t: &Form, area: Rect) {
    const STEPS: [&str; 2] = ["Ports", "Route"];
    const LABEL: &str = "local → remote  "; // columns before the ports input
    let width = width(area, FORM_W);
    let iw = width.saturating_sub(CHROME_W) as usize;
    let step = t.step as usize;
    let port = tunnel::parse_ports(&t.ports);
    let route = match &port {
        Ok((l, r)) => format!("localhost:{l} → {}:{r}", t.vm.name),
        Err(_) => String::new(),
    };

    let mut head = vec![];
    for i in 0..2 {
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

    let keys: &[(&str, &str)] = match t.step {
        Step::Ports => {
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
        Step::Route => {
            v.push(Line::styled(route.as_str(), fg(DIM)));
            v.push(Line::raw(""));
            v.push(radio(
                !t.iap,
                "Direct",
                "Connects to the VM's public address",
                iw,
            ));
            let l = labels();
            v.push(radio(
                t.iap,
                &format!("Via {}", l.transport),
                l.transport_desc,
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
        v.push(hints(&[("esc", "close")], iw));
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
        v.push(hints(keys, iw));
    }

    let inner = popup(f, area, width, format!(" Tunnel · {} ", t.vm.name), v);
    if t.step == Step::Ports && !t.busy {
        let x = inner.x + u16::try_from(w(LABEL) + w(&t.ports)).unwrap_or(0);
        f.set_cursor_position((x, inner.y + 2)); // line 2: the ports input
    }
}

/// `up 45s`, `up 3m`, `up 2h5m`: how long since the unix time `started`.
fn uptime(now: u64, started: u64) -> String {
    let s = now.saturating_sub(started);
    match s {
        0..60 => format!("up {s}s"),
        60..3600 => format!("up {}m", s / 60),
        _ => format!("up {}h{}m", s / 3600, s % 3600 / 60),
    }
}

/// `^l`: every tunnel gv knows about, with the starts still connecting on top.
pub(super) fn tunnels(f: &mut Frame, a: &App, area: Rect) {
    let (tun, iw) = (
        &a.tunnels,
        width(area, CARD_W).saturating_sub(CHROME_W) as usize,
    );
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let mut v: Vec<Line> = tun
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

    let cur = tun.selected();
    for (n, (t, alive)) in tun.registry.iter().enumerate() {
        let (glyph, state) = if *alive {
            (Span::styled(G_RUN, bold(GREEN)), uptime(now, t.started))
        } else {
            (Span::styled(G_ERR, bold(RED)), "dead".into())
        };
        // TUI tunnels are always detached; only CLI attached ones carry a tag
        let mode = if t.detached { "" } else { "  attached" };
        let row = Line::from(vec![
            glyph,
            Span::styled(format!(" {} → {}:{}", t.local, t.vm, t.remote), fg(FG)),
            Span::styled(format!("  {state}{mode}"), fg(DIM)),
        ]);
        v.push(if n == cur { row.style(sel()) } else { row });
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
        iw,
    ));
    popup(f, area, width(area, CARD_W), " Tunnels ".into(), v);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::app::Banner;
    use crate::tui::app::tests::{app, tun};
    use crate::tui::ui::render;

    fn with_form(f: impl FnOnce(&mut Form)) -> App {
        let mut a = app();
        let mut form = Form::new(a.vms[0].clone(), true);
        f(&mut form);
        a.tunnels.form = Some(form);
        a
    }

    fn has(s: &str, words: &[&str]) {
        for w in words {
            assert!(s.contains(w), "{w} in\n{s}");
        }
    }

    #[test]
    fn ports_step() {
        let s = render(&with_form(|_| {}), 90, 24);
        has(
            &s,
            &[
                "Tunnel · api-prod",
                "● ○  Ports",
                "5433:5432",
                "Type one port (5432)",
                "↵ next",
            ],
        );

        let s = render(&with_form(|f| f.ports = "0".into()), 90, 24);
        has(&s, &["bad port spec"]);
        assert!(!s.contains("Type one port"));

        let s = render(&with_form(|f| f.ports = "5433:5432".into()), 90, 24);
        has(&s, &["⇄ localhost:5433 → api-prod:5432"]);
    }

    #[test]
    fn route_step() {
        let route = |f: &mut Form| {
            f.ports = "5433:5432".into();
            f.step = Step::Route;
        };
        let s = render(&with_form(route), 90, 24);
        has(
            &s,
            &[
                "● ●  Route",
                "localhost:5433 → api-prod:5432",
                "❯ Via IAP",
                "Direct",
                "For VMs without a public IP",
                "↵ open tunnel",
            ],
        );

        let s = render(
            &with_form(|f| {
                route(f);
                f.iap = false;
            }),
            90,
            24,
        );
        has(&s, &["❯ Direct"]);

        let s = render(
            &with_form(|f| {
                route(f);
                f.err = Some(Banner::new("Port 5433 is already in use", "pick another"));
            }),
            90,
            24,
        );
        has(&s, &["already in use", "pick another", "↵ open tunnel"]);

        let s = render(
            &with_form(|f| {
                route(f);
                f.busy = true;
            }),
            90,
            24,
        );
        has(&s, &["connecting…", "esc close"]);
        assert!(!s.contains("↵ open tunnel"));
    }

    #[test]
    fn narrow_terminals() {
        let route = |f: &mut Form| {
            f.ports = "5433:5432".into();
            f.step = Step::Route;
        };
        assert!(render(&with_form(|_| {}), 20, 5).contains("too small"));
        // the smallest allowed size still draws the title and keeps hints whole
        for step in [|_: &mut Form| {}, route] {
            let s = render(&with_form(step), 32, 12);
            has(&s, &["Tunnel"]);
            assert!(
                !s.contains("esc cance ") && !s.contains("↵ open tunn "),
                "{s}"
            );
        }
        let mut a = app();
        a.tunnels.card = Some(0);
        has(&render(&a, 32, 10), &["Tunnels"]);
    }

    #[test]
    fn card_rows_and_states() {
        let mut a = app();
        a.tunnels.card = Some(0);
        has(
            &render(&a, 90, 24),
            &["No tunnels. Press ^o on a VM to open one."],
        );

        let mut cli = tun("api-prod", 8080);
        cli.detached = false; // started by `gv tunnel` (attached)
        a.tunnels.registry = vec![(tun("web-1", 5432), true), (cli, false)];
        a.tunnels.starting = vec![("db-prod".into(), 5433, 5432)];
        let s = render(&a, 90, 24);
        has(
            &s,
            &[
                "5432 → web-1:5432",
                "up ",
                "dead",
                "attached",
                "connecting…",
                "x stop",
            ],
        );
        // the detached row carries no mode tag: only one "attached" in the card
        assert_eq!(s.matches("attached").count(), 1, "{s}");
    }

    #[test]
    fn uptime_formats() {
        assert_eq!(uptime(100, 55), "up 45s");
        assert_eq!(uptime(1000, 820), "up 3m");
        assert_eq!(uptime(10_000, 2_500), "up 2h5m");
        assert_eq!(uptime(5, 10), "up 0s"); // clock skew
    }
}
