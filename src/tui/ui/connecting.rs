//! The full-screen connecting view: animated route while preflight runs, then the failed and connected states.
//!
//! Every helper is a pure function of (elapsed seconds, tick, width, height), so layout is unit-testable and the
//! block never changes width between frames (no jitter).
use super::hints::hints;
use super::text::{trunc, w, wrap};
use super::{SPIN, card};
use crate::backend::provider::labels;
use crate::model::Action;
use crate::tui::app::{App, Connecting, Stage};
use crate::tui::theme::*;
use ratatui::Frame;
use ratatui::layout::{Constraint, Flex, Layout, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

/// The route animation needs this much room.
const FULL_W: usize = 36;
const FULL_H: usize = 14;
const DOTS: [&str; 4] = ["", ".", "..", "..."];

/// Honest label of what is really running.
pub(super) fn label(stage: Stage, action: Action, ip: Option<&str>) -> String {
    match (stage, action) {
        (Stage::Preparing, _) => "Preparing connection".into(),
        (Stage::Connecting, Action::SshIap) => format!("Opening {} tunnel", labels().transport),
        (Stage::Connecting, _) => format!("Connecting to {}", ip.unwrap_or("the instance")),
        (Stage::Diagnosing, _) => "Finding out why…".into(),
        (Stage::Opening, _) => "Opening session".into(),
    }
}

pub(super) fn bold_rgb(c: ratatui::style::Color) -> Style {
    bold(c)
}

pub(super) fn shimmer(text: &str, tick: usize) -> Vec<Span<'static>> {
    let n = w(text).max(1) as f32;
    let head = (tick as f32 * 0.35) % (n + 8.0) - 4.0; // bright band sweeping left to right
    text.chars()
        .enumerate()
        .map(|(i, ch)| {
            let base = lerp(ACCENT, RUN, i as f32 / n);
            let glow = (1.0 - (i as f32 - head).abs() / 4.0).max(0.0);
            Span::styled(ch.to_string(), bold_rgb(lerp(base, FG, glow)))
        })
        .collect()
}

/// `you ●━━ ✦ ━━ ◉ vm`: packets with fading trails travel left to right.
pub(super) fn route(vm: &str, iap: bool, secs: f32, tick: usize, width: usize) -> Line<'static> {
    let vm = short_vm(vm, width);
    let (l, r) = ("you ●", format!("◉ {vm}"));
    let n = width.saturating_sub(w(l) + w(&r) + 2).clamp(8, 40);
    let tr = format!(" {} ", labels().transport);
    let mid = if iap {
        Some((n / 2, tr.as_str()))
    } else {
        None
    };
    let head = tick * 2 / 3;
    let mut sp = vec![Span::styled(l, fg(ACCENT)), Span::raw(" ")];
    let mut i = 0;
    while i < n {
        if let Some((_, label)) = mid.filter(|(m, _)| *m == i) {
            sp.push(Span::styled(
                format!("[{}]", label.trim()),
                fg(lerp(RUN, FG, 0.5 + 0.5 * (secs * 2.0).sin())),
            ));
            i += w(label.trim()) + 2;
            continue;
        }
        let d = (head + n - i % n) % n; // distance behind the nearest packet head
        let d = d.min((head + n / 2 + n - i % n) % n);
        let (ch, col) = match d {
            0 => ("✦", FG),
            1..=4 => ("━", lerp(ACCENT, FAINT, d as f32 / 5.0)),
            _ => ("─", FAINT),
        };
        sp.push(Span::styled(ch, fg(col)));
        i += 1;
    }
    let pulse = (0.5 + 0.5 * (secs * 3.0).sin()) * (secs / 3.0).min(1.0);
    let glyph = if pulse > 0.5 { "◉" } else { "◎" }; // shape changes too, not only color
    sp.push(Span::raw(" "));
    sp.push(Span::styled(glyph, bold(lerp(DIM, GREEN, pulse))));
    sp.push(Span::styled(format!(" {vm}"), fg(FG)));
    Line::from(sp).centered()
}

/// Node label: the real name when there is room, else `vm`.
pub(super) fn short_vm(vm: &str, width: usize) -> String {
    if width >= 60 && w(vm) + 30 <= width {
        vm.to_string()
    } else {
        "vm".into()
    }
}

/// Frozen route after a failure: the dest node blinks red/dim via tick parity.
pub(super) fn broken_route(vm: &str, tick: usize, width: usize) -> Line<'static> {
    let vm = &short_vm(vm, width);
    let n = width.saturating_sub(24 + w(vm)).clamp(8, 40);
    let (a, b) = (n / 2, n - n / 2);
    let x = if tick % 4 < 2 { fg(RED) } else { fg(DIM) };
    Line::from(vec![
        Span::styled("you ●", fg(ACCENT)),
        Span::styled(format!(" {}", "━".repeat(a)), fg(ACCENT)),
        Span::styled(
            format!(" {G_ERR} "),
            x.add_modifier(ratatui::style::Modifier::BOLD),
        ),
        Span::styled("╌".repeat(b), fg(FAINT)),
        Span::styled(" ◌", fg(DIM)),
        Span::styled(format!(" {vm}"), fg(DIM)),
    ])
    .centered()
}

/// Success route: solid green line into a filled node.
pub(super) fn done_route(vm: &str, width: usize) -> Line<'static> {
    let vm = &short_vm(vm, width);
    let n = width.saturating_sub(14 + w(vm)).clamp(8, 40);
    Line::from(vec![
        Span::styled("you ●", fg(ACCENT)),
        Span::styled(format!(" {} ", "━".repeat(n)), fg(GREEN)),
        Span::styled(G_RUN, bold(GREEN)),
        Span::styled(format!(" {vm}"), fg(FG)),
    ])
    .centered()
}

/// Key hints under the group; empty once connected (nothing to cancel). `^t` only for a failed direct ssh.
pub(super) fn footer_keys(c: &Connecting) -> Vec<(&'static str, String)> {
    if c.done.is_some() {
        return vec![];
    }
    if c.failed.is_none() {
        return vec![("esc", "cancel".into())];
    }
    let mut k = vec![(
        "↵",
        if c.direct_retry() {
            "ssh direct".into()
        } else {
            "retry".into()
        },
    )];
    if c.action == Action::Ssh {
        k.push(("^t", format!("try via {}", labels().transport)));
    }
    k.push(("esc", "back".into()));
    k
}

/// Longest stage label, so the spinner line never changes width.
pub(super) fn label_w(c: &Connecting) -> usize {
    let ip = c.vm.ip.as_deref();
    [
        Stage::Preparing,
        Stage::Connecting,
        Stage::Diagnosing,
        Stage::Opening,
    ]
    .iter()
    .map(|s| w(&label(*s, c.action, ip)))
    .max()
    .unwrap_or(0)
}

/// `⠋ Label…      1.2s`: fixed width whatever the stage, dots or timer.
pub(super) fn spinner_line(c: &Connecting, secs: f32, tick: usize) -> Line<'static> {
    let text = format!(
        "{}{:<3}",
        label(c.stage, c.action, c.vm.ip.as_deref()),
        DOTS[tick / 4 % 4]
    );
    let pad = (label_w(c) + 3).saturating_sub(w(&text));
    Line::from(vec![
        Span::styled(format!("{} ", SPIN[tick % SPIN.len()]), fg(ACCENT)),
        Span::styled(format!("{text}{}", " ".repeat(pad)), fg(FG)),
        Span::styled(format!("  {secs:>6.1}s"), fg(DIM)),
    ])
    .centered()
}

pub(super) fn conn_lines(
    c: &Connecting,
    secs: f32,
    tick: usize,
    wd: usize,
    h: usize,
) -> Vec<Line<'static>> {
    let iap = c.action == Action::SshIap;
    let full = wd >= FULL_W && h >= FULL_H;
    let mut sub = vec![c.vm.zone.clone()];
    sub.push(match (iap, &c.vm.ip) {
        (true, _) => format!("through {} tunnel", labels().transport),
        (false, Some(ip)) => format!("direct via {ip}"),
        _ => "direct".into(),
    });
    // machine type is the first thing to go on narrow terminals
    if !c.vm.machine_type.is_empty() && w(&sub.join("  ·  ")) + 5 + w(&c.vm.machine_type) <= wd {
        sub.push(c.vm.machine_type.clone());
    }
    let title = if let Some(b) = &c.failed {
        Line::from(vec![
            Span::styled(format!("{G_ERR} "), bold(RED)),
            Span::styled(trunc(&b.title, wd.saturating_sub(4)), bold(RED)),
        ])
        .centered()
    } else if c.done.is_some() {
        Line::from(vec![
            Span::styled(format!("{G_OK} Connected to "), bold(GREEN)),
            Span::styled(c.vm.name.clone(), bold(GREEN)),
        ])
        .centered()
    } else {
        Line::from(
            [
                vec![Span::styled("Connecting to ", fg(DIM))],
                shimmer(&c.vm.name, tick),
            ]
            .concat(),
        )
        .centered()
    };
    let mut v = vec![
        title,
        Line::styled(trunc(&sub.join("  ·  "), wd), fg(DIM)).centered(),
        Line::raw(""),
    ];
    if let Some(b) = &c.failed {
        if full {
            v.push(broken_route(&c.vm.name, tick, wd));
            v.push(Line::raw(""));
        }
        for l in wrap(&b.hint, wd.saturating_sub(2)) {
            v.push(Line::styled(l, fg(FG)).centered());
        }
        // left-aligned block with one gutter, centered as a whole; empty detail = no block
        let clean = crate::backend::errors::strip_controls(&c.detail);
        let mut rows: Vec<String> = vec![];
        for l in clean
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .take(3)
        {
            let mut r = wrap(l, wd.saturating_sub(4));
            if r.len() > 2 {
                r.truncate(2);
                r[1] = trunc(&format!("{}…", r[1]), wd.saturating_sub(4));
            }
            rows.extend(r);
        }
        if !rows.is_empty() {
            v.push(Line::raw(""));
            let bw = rows.iter().map(|r| w(r)).max().unwrap_or(0) + 2;
            let pad = " ".repeat(wd.saturating_sub(bw) / 2);
            for r in rows {
                v.push(Line::from(vec![
                    Span::raw(pad.clone()),
                    Span::styled("│ ", fg(FAINT)),
                    Span::styled(r, fg(DIM)),
                ]));
            }
        }
        return keys_line(v, c);
    }
    if full {
        v.push(if c.done.is_some() {
            done_route(&c.vm.name, wd)
        } else {
            route(&c.vm.name, iap, secs, tick, wd)
        });
        v.push(Line::raw(""));
    }
    if c.done.is_some() {
        v.push(
            Line::from(vec![
                Span::styled(format!("{G_OK} "), bold(GREEN)),
                Span::styled("Opening session", fg(FG)),
            ])
            .centered(),
        );
        return keys_line(v, c);
    }
    v.push(spinner_line(c, secs, tick));
    // reserve the slow-warning rows up front so the block never re-centers when it appears
    let t = labels().transport;
    let slow_warn = format!("Taking unusually long: check your network, VPN or {t} permissions");
    let warn = wrap(&slow_warn, wd.saturating_sub(4));
    let (text, st) = if secs >= 20.0 {
        (Some(format!("{G_WARN} {slow_warn}")), fg(WARN))
    } else if secs >= 8.0 {
        (
            Some(format!(
                "Still trying: slow networks or {t} can take a while"
            )),
            fg(DIM),
        )
    } else {
        (None, fg(DIM))
    };
    let shown = text
        .map(|t| wrap(&t, wd.saturating_sub(4)))
        .unwrap_or_default();
    for i in 0..warn.len().max(shown.len()) {
        v.push(Line::styled(shown.get(i).cloned().unwrap_or_default(), st).centered());
    }
    keys_line(v, c)
}

/// Key hints go right under the group (blank line, then the keys; dim `opening…` once connected).
pub(super) fn keys_line(mut v: Vec<Line<'static>>, c: &Connecting) -> Vec<Line<'static>> {
    v.push(Line::raw(""));
    let keys = footer_keys(c);
    if keys.is_empty() {
        v.push(Line::styled("opening…", fg(DIM)).centered());
        return v;
    }
    let owned: Vec<(&str, &str)> = keys.iter().map(|(k, l)| (*k, l.as_str())).collect();
    let sp = hints(&owned, usize::MAX).spans;
    v.push(Line::from(sp).centered());
    v
}

pub(super) fn connecting(f: &mut Frame, a: &App, c: &Connecting, area: Rect) {
    let blk = card("");
    let inner = blk.inner(area);
    f.render_widget(blk, area);

    let lines = conn_lines(
        c,
        c.started.elapsed().as_secs_f32(),
        a.tick,
        inner.width as usize,
        inner.height as usize,
    );
    let [mid] = Layout::vertical([Constraint::Length(
        u16::try_from(lines.len()).unwrap_or(u16::MAX),
    )])
    .flex(Flex::Center)
    .areas(inner);
    f.render_widget(Paragraph::new(lines), mid);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Instance;
    use crate::tui::app::Banner;
    use crate::tui::app::tests::app;
    use crate::tui::ui::{draw, render};
    use ratatui::{Terminal, backend::TestBackend};

    #[test]
    fn renders_connecting() {
        let vm = Instance {
            name: "web-1".into(),
            zone: "us-east1-b".into(),
            status: "RUNNING".into(),
            ip: Some("203.0.113.4".into()),
            internal_ip: None,
            machine_type: "e2-medium".into(),
        };
        let mut a = app();
        a.connecting = Some(Connecting {
            action: Action::SshIap,
            vm,
            started: std::time::Instant::now(),
            failed: None,
            detail: String::new(),
            done: None,
            stage: Stage::Preparing,
        });
        a.tick = 3;
        let s = render(&a, 100, 30);
        assert!(s.contains("web-1") && s.contains("esc") && s.contains("IAP"));
        a.tick = 17;
        assert_ne!(s, render(&a, 100, 30));
        assert!(render(&a, 40, 12).contains("web-1"));
        assert!(render(&a, 20, 5).contains("too small"));
        for (w, h) in [(0, 0), (1, 1), (32, 10), (45, 11), (60, 14), (31, 9)] {
            Terminal::new(TestBackend::new(w, h))
                .unwrap()
                .draw(|f| draw(f, &a))
                .unwrap();
        }
    }

    fn conn(action: Action) -> Connecting {
        let vm = Instance {
            name: "web-1".into(),
            zone: "us-east1-b".into(),
            status: "RUNNING".into(),
            ip: Some("203.0.113.4".into()),
            internal_ip: None,
            machine_type: "e2-medium".into(),
        };
        Connecting {
            action,
            vm,
            started: std::time::Instant::now(),
            failed: None,
            detail: String::new(),
            done: None,
            stage: Stage::Preparing,
        }
    }

    #[test]
    fn renders_connecting_failed_and_done() {
        let mut c = conn(Action::Ssh);
        c.failed = Some(Banner::new("Connection refused", "check the firewall rule"));
        c.detail = format!(
            "line1\n\x1b[31mline2\x1b[0m\n{}\nl4\nl5-hidden",
            "x".repeat(300)
        );
        let mut a = app();
        a.connecting = Some(c);
        let s = render(&a, 100, 30);
        for w in [
            "Connection refused",
            "check the firewall rule",
            "retry",
            "IAP",
            "esc",
            "line2",
            "…",
            "✕",
        ] {
            assert!(s.contains(w), "{w}");
        }
        assert!(!s.contains("l5-hidden") && !s.contains(&"x".repeat(100)));
        a.connecting.as_mut().unwrap().action = Action::SshIap;
        assert!(!render(&a, 100, 30).contains("^t"));
        assert!(render(&a, 40, 12).contains("Connection refused"));

        let mut c = conn(Action::Ssh);
        c.done = Some(std::time::Instant::now());
        a.connecting = Some(c);
        let s = render(&a, 100, 30);
        assert!(s.contains("Connected to web-1") && s.contains("Opening session"));
        for (w, h) in [(0, 0), (1, 1), (32, 10), (45, 11), (60, 14), (31, 9)] {
            Terminal::new(TestBackend::new(w, h))
                .unwrap()
                .draw(|f| draw(f, &a))
                .unwrap();
            a.connecting.as_mut().unwrap().failed = Some(Banner::new("t", "h"));
            Terminal::new(TestBackend::new(w, h))
                .unwrap()
                .draw(|f| draw(f, &a))
                .unwrap();
            a.connecting.as_mut().unwrap().failed = None;
        }
    }

    #[test]
    fn narrow_57x31() {
        let mut c = conn(Action::Ssh);
        c.vm.machine_type = "e2-highcpu-16".into();
        c.vm.zone = "southamerica-east1-b".into();
        let mut a = app();
        a.connecting = Some(c);
        let s = render(&a, 57, 31);
        assert!(
            s.contains("you")
                && s.contains("vm")
                && s.contains("direct via 203.0.113.4")
                && s.contains("southamerica-east1-b")
        );
        assert!(s.contains("Preparing connection") && s.contains("esc"));
        assert!(
            !s.contains("e2-highcpu-16"),
            "machine type dropped first when narrow"
        );

        let mut c = conn(Action::SshIap);
        c.failed = Some(Banner::new(
            "IAP isn't authorized for this VM",
            "ask for the IAP-secured Tunnel User role on this project, or try again later",
        ));
        c.detail = "ConnectionCreationError: 4033\nConnection closed by UNKNOWN port 65535".into();
        a.connecting = Some(c);
        let s = render(&a, 57, 31);
        assert!(s.contains("Tunnel User role") && s.contains("4033") && s.contains("retry"));
        assert!(s.contains("you"));
        let mut b = Banner::new("t", "h");
        b.direct = true;
        a.connecting.as_mut().unwrap().failed = Some(b);
        assert!(render(&a, 57, 31).contains("↵ ssh direct"));
    }

    #[test]
    fn footer_hidden_when_done_and_header_gap() {
        let mut c = conn(Action::Ssh);
        c.done = Some(std::time::Instant::now());
        assert!(footer_keys(&c).is_empty());
        let mut a = app();
        a.connecting = Some(c);
        let s = render(&a, 57, 31);
        assert!(!s.contains("cancel") && s.contains("opening"));

        let mut a = app();
        a.vms_busy = false;
        a.fresh = true;
        let s = render(&a, 57, 31);
        let first = s.lines().nth(1).unwrap();
        assert!(
            !first.contains("runningupdated") && !first.contains("running updated"),
            "{first}"
        );
    }

    #[test]
    fn detail_gutter_aligned() {
        let mut c = conn(Action::SshIap);
        c.failed = Some(Banner::new("IAP isn't authorized for this VM", "hint"));
        c.detail = format!("short\n{}\nthird line", "long words here ".repeat(8));
        let mut a = app();
        a.connecting = Some(c);
        let s = render(&a, 57, 31);
        let cols: Vec<usize> = s
            .lines()
            .filter_map(|l| {
                l.chars()
                    .enumerate()
                    .skip(2)
                    .find(|(i, ch)| *ch == '│' && *i < 57)
                    .map(|(i, _)| i)
            })
            .collect();
        assert!(cols.len() >= 4, "{s}");
        assert!(cols.iter().all(|c| *c == cols[0]), "{cols:?}");
        a.connecting.as_mut().unwrap().detail = String::new();
        let s = render(&a, 57, 31);
        assert!(!s.lines().any(|l| {
            l.chars()
                .enumerate()
                .skip(2)
                .any(|(i, ch)| ch == '│' && i < 57)
        }));
    }

    #[test]
    fn spinner_line_stable() {
        let mut c = conn(Action::Ssh);
        let mut ws = vec![];
        for st in [
            Stage::Preparing,
            Stage::Connecting,
            Stage::Diagnosing,
            Stage::Opening,
        ] {
            c.stage = st;
            for (secs, tick) in [(0.0, 0), (9.9, 5), (123.4, 11), (7.0, 14)] {
                ws.push(spinner_line(&c, secs, tick).width());
            }
        }
        assert!(ws.iter().all(|x| *x == ws[0]), "{ws:?}");
    }

    #[test]
    fn stage_labels() {
        assert_eq!(
            label(Stage::Preparing, Action::Ssh, None),
            "Preparing connection"
        );
        assert_eq!(
            label(Stage::Connecting, Action::Ssh, Some("203.0.113.4")),
            "Connecting to 203.0.113.4"
        );
        assert_eq!(
            label(Stage::Connecting, Action::SshIap, Some("203.0.113.4")),
            "Opening IAP tunnel"
        );
        assert_eq!(label(Stage::Opening, Action::Ssh, None), "Opening session");
    }
}
