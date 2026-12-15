//! The main view's header, filter input and VM table (plus empty and loading states).
//!
//! Reads `App` and draws; column visibility depends only on the width available.
use super::spin;
use super::text::{hl, w};

use crate::backend::provider::labels;
use crate::tui::app::{App, Hit, List};
use crate::tui::theme::*;
use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Cell, Padding, Paragraph, Row, Table, TableState, Wrap};
use std::collections::HashMap;
use std::time::Duration;

/// Table columns appear at these widths.
const ZONE_W: u16 = 56;
const MACH_W: u16 = 76;

/// Human-readable age such as `3m ago`.
pub(super) fn age(d: Duration) -> String {
    match d.as_secs() {
        0..5 => "just now".into(),
        s @ 5..60 => format!("{s}s ago"),
        s @ 60..3600 => format!("{}m ago", s / 60),
        s @ 3600..86400 => format!("{}h ago", s / 3600),
        s => format!("{}d ago", s / 86400),
    }
}

/// Top row: project, VM counts, and the freshness / refreshing stamp (right-aligned, dropped if it does not fit).
pub(super) fn header(f: &mut Frame, a: &App, r: Rect) {
    let l = labels();
    let proj = a
        .project
        .clone()
        .unwrap_or_else(|| format!("no {}", l.scope));
    let run = a.vms.iter().filter(|i| i.status == "RUNNING").count();
    let shown = if a.list.q.is_empty() {
        a.vms.len().to_string()
    } else {
        format!("{}/{}", a.list.hits.len(), a.vms.len())
    };

    let left = Line::from(vec![
        Span::styled("gv", hit()),
        Span::styled(format!(" {}  ", l.cloud_abbr), fg(DIM)),
        Span::styled(proj, fg(FG)),
        Span::styled(format!("   {shown} VMs · "), fg(DIM)),
        Span::styled(format!("{G_RUN} {run} running"), bold(RUN)),
    ]);

    let stamp = a.stamp.map(|s| {
        format!(
            "{} {}",
            if a.fresh { "updated" } else { "cached" },
            age(s.elapsed())
        )
    });
    let cands = match (a.vms_busy, stamp) {
        (true, Some(t)) => vec![
            format!("{} refreshing · {t}", spin(a)),
            t,
            spin(a).to_string(),
        ],
        (true, None) => vec![format!("{} refreshing", spin(a)), spin(a).to_string()],
        (false, t) => t.into_iter().collect(),
    };
    // never touch the left block: keep the first candidate that fits after a 2-col gap
    let avail = (r.width as usize).saturating_sub(left.width() + 2);
    let right = cands
        .into_iter()
        .find(|c| w(c) <= avail)
        .unwrap_or_default();

    f.render_widget(Paragraph::new(left), r);
    f.render_widget(
        Paragraph::new(right)
            .style(fg(DIM))
            .alignment(Alignment::Right),
        r,
    );
}

/// Returns the cursor position.
pub(super) fn input_line(f: &mut Frame, l: &List, r: Rect, hint: &str) -> (u16, u16) {
    let text = if l.q.is_empty() {
        Span::styled(hint.to_string(), fg(DIM))
    } else {
        Span::styled(l.q.clone(), fg(FG))
    };

    f.render_widget(
        Paragraph::new(Line::from(vec![Span::styled("› ", hit()), text])),
        r,
    );
    (
        r.x.saturating_add(2)
            .saturating_add(u16::try_from(w(&l.q)).unwrap_or(u16::MAX)),
        r.y,
    )
}

/// Status glyph: shape and color both carry the state.
pub(super) fn dot(status: &str) -> Span<'static> {
    match status {
        "RUNNING" => Span::styled(G_RUN, bold(RUN)),
        "TERMINATED" | "STOPPED" => Span::styled(G_STOP, fg(DIM)),
        _ => Span::styled(G_WARN, fg(WARN)),
    }
}

/// VM name to `⇄ 5432→5432, 8080→80` (local→remote): the live tunnels in the current project, once per frame.
fn badges(a: &App) -> HashMap<&str, String> {
    let mut ports: HashMap<&str, Vec<String>> = HashMap::new();
    for (t, _) in a
        .tunnels
        .registry
        .iter()
        .filter(|(t, alive)| *alive && Some(&t.project) == a.project.as_ref())
    {
        ports
            .entry(&t.vm)
            .or_default()
            .push(format!("{}→{}", t.local, t.remote));
    }
    ports
        .into_iter()
        .map(|(vm, p)| (vm, format!("{G_TUN} {}", p.join(", "))))
        .collect()
}

/// The VM table; empty and loading states are handled here.
pub(super) fn table(f: &mut Frame, a: &App, r: Rect) {
    if a.list.hits.is_empty() {
        let l = labels();
        let msg = match (a.loaded, a.vms.is_empty()) {
            (false, _) if a.vms_busy => return skeleton(f, r),
            (false, _) if a.project.is_none() => {
                format!("No {} selected  (tab to pick one)", l.scope)
            }
            (false, _) => "No data yet  (^r to reload)".into(),
            (_, true) => format!("No VMs in this {}  (tab to switch {})", l.scope, l.scope),
            _ => format!("No VMs match \"{}\"  (^u clears)", a.list.q),
        };
        return empty(f, msg, r);
    }

    let zone = r.width >= ZONE_W;
    let mach = r.width >= MACH_W;
    // name column = what the fixed columns leave (highlight 2, dot 2, gaps 2 each)
    let others = 16 + if zone { 16 + 12 } else { 0 } + if mach { 14 } else { 0 };
    let cols = 3 + usize::from(zone) * 2 + usize::from(mach);
    // the tunnel badge sits after the name: it takes its width from the name column, or is hidden when that would cut names short
    let fill = (r.width as usize).saturating_sub(4 + others + 2 * (cols - 1));
    let tags = badges(a);
    let bw = tags.values().map(|b| w(b) + 2).max().unwrap_or(0);
    let show = fill >= bw + 12;
    let namew = (fill - if show { bw } else { 0 }).max(4);
    let dim = fg(DIM);

    let cell = |h: &Hit, col: usize, text: &str, st: Style, mw: usize| {
        Cell::from(Line::from(hl(text, &h.m[col], st, mw)))
    };

    let rows = a.list.hits.iter().map(|h| {
        let i = &a.vms[h.i];
        let ip = i.ip.as_deref();

        let mut name = hl(&i.name, &h.m[0], fg(FG), namew);
        let tag = tags.get(i.name.as_str()).filter(|_| show);
        if let Some(b) = tag {
            name.push(Span::styled(format!("  {b}"), fg(lerp(DIM, ACCENT, 0.5))));
        }
        let mut c = vec![
            Cell::from(Line::from(dot(&i.status))),
            Cell::from(Line::from(name)),
        ];
        if zone {
            c.push(cell(h, 1, &i.zone, dim, 16));
            c.push(Cell::from(Span::styled(i.status.to_lowercase(), dim)));
        }
        if mach {
            c.push(Cell::from(Span::styled(i.machine_type.clone(), dim)));
        }
        c.push(cell(
            h,
            2,
            ip.unwrap_or("-"),
            if ip.is_some() { fg(FG) } else { dim },
            16,
        ));

        Row::new(c)
    });

    let l = labels();
    let mut heads = vec!["", "NAME"];
    let mut w = vec![Constraint::Length(2), Constraint::Fill(1)];
    if zone {
        heads.push(l.region_col);
        w.push(Constraint::Length(16));
        heads.push("STATE");
        w.push(Constraint::Length(12));
    }
    if mach {
        heads.push("MACHINE");
        w.push(Constraint::Length(14));
    }
    heads.push("IP");
    w.push(Constraint::Length(16));

    let t = Table::new(rows, w)
        .header(Row::new(heads).style(dim))
        .row_highlight_style(Style::new().bg(SEL))
        .highlight_symbol(Line::styled("▌ ", fg(ACCENT)))
        .column_spacing(2);

    let mut st = TableState::default().with_selected(Some(a.list.sel));
    f.render_stateful_widget(t, r, &mut st);
}

/// Empty-state message, indented to line up with the filter prompt text.
pub(super) fn empty(f: &mut Frame, msg: String, r: Rect) {
    let p = Paragraph::new(format!("\n{msg}"))
        .style(fg(DIM))
        .block(Block::new().padding(Padding::left(2)))
        .wrap(Wrap { trim: false });
    f.render_widget(p, r);
}

pub(super) fn skeleton(f: &mut Frame, r: Rect) {
    let lines: Vec<Line> = (0..6usize)
        .map(|i| {
            let w = 10 + (i * 7) % 13;
            Line::from(vec![
                Span::styled("●  ", fg(FAINT)),
                Span::styled("░".repeat(w), fg(FAINT)),
                Span::raw("   "),
                Span::styled("░".repeat(14), fg(FAINT)),
            ])
        })
        .collect();

    f.render_widget(
        Paragraph::new(lines).block(Block::new().padding(Padding::top(2))),
        r,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::app::tests::app;
    use crate::tui::ui::render;

    #[test]
    fn renders_rows_and_header() {
        let s = render(&app(), 90, 16);
        assert!(s.contains("api-prod") && s.contains("web-1"));
        assert!(s.contains("3 VMs") && s.contains("cached 3m ago"));
        assert!(s.contains("refreshing · cached 3m ago"));
        assert!(s.contains("-")); // db-prod has no ip
    }

    #[test]
    fn status_glyphs_differ() {
        let g: Vec<_> = ["RUNNING", "TERMINATED", "STAGING"]
            .map(|s| dot(s).content.to_string())
            .into();
        assert_eq!(g, ["●", "○", "▲"]);
        assert!(render(&app(), 90, 16).contains("running"));
    }

    #[test]
    fn tunnel_badge_on_vm_row() {
        use crate::tui::app::tests::tun;
        let mut a = app();
        let mut web = tun("web-1", 8080);
        web.remote = 80;
        a.tunnels.registry = vec![
            (tun("web-1", 5432), true),
            (web, true),
            (tun("api-prod", 9000), false), // dead: no badge
        ];
        let s = render(&a, 120, 16);
        assert!(
            s.contains("⇄ 5432→5432, 8080→80") && !s.contains("9000"),
            "{s}"
        );
        assert!(!render(&a, 90, 16).contains("⇄")); // too narrow: badge hidden, names kept
    }

    #[test]
    fn list_layout_same_with_and_without_filter() {
        let mut a = app();
        let rows = |s: &str| s.lines().position(|l| l.contains("api-prod")).unwrap();
        let before = rows(&render(&a, 90, 16));
        a.list.q = "a".into();
        a.list.hits.truncate(3);
        assert_eq!(before, rows(&render(&a, 90, 16)));
    }
}
