//! The cloud setup screen: a centered card listing each cloud with a tick box, what was found on this
//! machine and which one is in use. Read-only; state lives in `tui::setup`.
use super::card;
use super::hints::hints;
use super::text::{w, wrap};
use crate::tui::setup::Setup;
use crate::tui::theme::*;
use ratatui::Frame;
use ratatui::layout::{Constraint, Flex, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Padding, Paragraph};

const MAX_W: u16 = 64;
const IN_USE: &str = "● in use";
const IND: &str = "      "; // under the tick box

/// Lines of the body; the install URL shows for the cursor row, or for every missing row when there is room.
fn body(s: &Setup, cw: usize, h: u16) -> Vec<Line<'static>> {
    let url = |u: &str| -> Vec<Line<'static>> {
        wrap(u, cw.saturating_sub(IND.len()))
            .into_iter()
            .map(|c| Line::styled(format!("{IND}{c}"), fg(DIM)))
            .collect()
    };
    let (roomy, gap) = (h >= 14, h >= 11); // short terminals lose the blank lines first
    let mut v = vec![];
    if !s.any_found() {
        v.push(Line::styled("No cloud CLI found yet.", bold(FG)));
        v.push(Line::styled("Install one, then run gv again.", fg(DIM)));
        for r in &s.rows {
            v.push(Line::raw(""));
            v.push(Line::from(vec![
                Span::styled(format!("{G_WARN} "), fg(WARN)),
                Span::styled(r.cloud, fg(FG)),
            ]));
            v.extend(url(r.url));
        }
        return v;
    }
    v.push(Line::styled("Choose the clouds gv connects to.", fg(FG)));
    v.push(Line::styled("Change any time with ^g.", fg(DIM)));
    for (i, r) in s.rows.iter().enumerate() {
        if gap {
            v.push(Line::raw(""));
        }
        let here = i == s.cur;
        let name = if !r.found {
            fg(DIM)
        } else if here {
            bold(FG)
        } else {
            fg(FG)
        };
        let mut head = vec![
            Span::styled(if here { "▌ " } else { "  " }, hit()),
            if r.on {
                Span::styled("[x] ", bold(GREEN))
            } else {
                Span::styled("[ ] ", fg(DIM))
            },
            Span::styled(r.cloud, name),
        ];
        let used: usize = head.iter().map(|s| w(&s.content)).sum();
        if r.on && i == s.active && cw >= used + 1 + w(IN_USE) {
            head.push(Span::raw(" ".repeat(cw - used - w(IN_USE))));
            head.push(Span::styled(IN_USE, bold(GREEN)));
        }
        let status = if r.found {
            Span::styled(format!("{G_OK} {} found", r.cli), fg(GREEN))
        } else {
            Span::styled(format!("{G_WARN} {} not found", r.cli), fg(DIM))
        };
        let rows = [Line::from(head), Line::from(vec![Span::raw(IND), status])];
        let mut rows = rows.to_vec();
        if !r.found && (here || roomy) {
            rows.extend(url(r.url));
        }
        v.extend(
            rows.into_iter()
                .map(|l| if here { l.style(sel()) } else { l }),
        );
    }
    v
}

pub(super) fn setup(f: &mut Frame, s: &Setup, area: Rect) {
    let title = if s.first {
        " Welcome to gv "
    } else {
        " Clouds "
    };
    let cw = MAX_W.min(area.width.saturating_sub(2)).max(1);
    let blk = card(title).padding(Padding::new(2, 2, 1, 0));
    f.render_widget(&blk, area);
    let inner = blk.inner(area);
    let [main, note, foot] = Layout::vertical([
        Constraint::Fill(1),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(inner);

    let cw = cw.min(inner.width);
    let lines = body(s, cw as usize, main.height);
    let h = u16::try_from(lines.len())
        .unwrap_or(u16::MAX)
        .min(main.height);
    let [r] = Layout::vertical([Constraint::Length(h)])
        .flex(Flex::Center)
        .areas(main);
    let [r] = Layout::horizontal([Constraint::Length(cw)])
        .flex(Flex::Center)
        .areas(r);
    f.render_widget(Paragraph::new(lines), r);

    if let Some(n) = s.note {
        f.render_widget(
            Paragraph::new(format!("{G_WARN} {n}")).style(fg(WARN)),
            note,
        );
    }
    let esc = if s.first { "quit" } else { "back" };
    let keys: &[(&str, &str)] = if s.any_found() {
        &[
            (
                "↵",
                if foot.width >= 56 {
                    "use this cloud"
                } else {
                    "use"
                },
            ),
            ("space", "include"),
            ("esc", esc),
            ("↑↓", "move"),
        ]
    } else {
        &[("esc", esc)]
    };
    f.render_widget(Paragraph::new(hints(keys, foot.width as usize)), foot);
}

#[cfg(test)]
mod tests {
    use super::super::render;
    use crate::tui::app::App;
    use crate::tui::setup::{
        Setup,
        tests::{both, row},
    };

    fn show(s: Setup, w: u16, h: u16) -> String {
        let mut a = App::new(None, "");
        a.setup = Some(s);
        render(&a, w, h)
    }

    #[test]
    fn both_found_80x24() {
        let t = show(both(true), 80, 24);
        for want in [
            "Welcome to gv",
            "Choose the clouds",
            "[x] Google Cloud",
            "● in use",
            "gcloud found",
            "[ ] Amazon Web Services",
            "aws found",
            "↵ use this cloud",
            "space include",
            "esc quit",
            "↑↓ move",
        ] {
            assert!(t.contains(want), "{want}\n{t}");
        }
        assert!(
            show(both(false), 80, 24).contains(" Clouds ")
                && show(both(false), 80, 24).contains("esc back")
        );
    }

    #[test]
    fn tiny_terminal_keeps_the_list() {
        let t = show(both(true), 40, 12);
        assert!(
            t.contains("Google Cloud") && t.contains("[ ] Amazon") && t.contains("esc quit"),
            "{t}"
        );
        assert!(show(both(true), 32, 10).contains("Google Cloud"));
    }

    #[test]
    fn missing_cli_shows_install_help() {
        let one = Setup::new(
            vec![row("gcp", true, true), row("aws", false, false)],
            "gcp",
            true,
        );
        let t = show(one, 80, 24);
        assert!(
            t.contains("aws not found") && t.contains("docs.aws.amazon.com"),
            "{t}"
        );
        let none = Setup::new(
            vec![row("gcp", false, false), row("aws", false, false)],
            "gcp",
            true,
        );
        let t = show(none, 80, 24);
        assert!(
            t.contains("No cloud CLI found yet")
                && t.contains("cloud.google.com/sdk")
                && !t.contains("[x]")
                && !t.contains("use this cloud"),
            "{t}"
        );
    }

    #[test]
    fn ticked_and_unticked_differ_by_glyph() {
        let mut s = both(false);
        s.rows[1].on = true;
        let t = show(s, 80, 24);
        assert!(
            t.contains("[x] Amazon Web Services") && t.contains("[x] Google Cloud"),
            "{t}"
        );
    }
}
