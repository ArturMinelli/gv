//! The project picker overlay: a centered card with its own filter input and scrolling list.
use super::list::input_line;
use super::text::{hl, w};
use super::{card, spin};
use crate::backend::provider::labels;
use crate::tui::app::{App, List};
use crate::tui::theme::*;
use ratatui::Frame;
use ratatui::layout::{Constraint, Flex, Layout, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Padding, Paragraph, Wrap};

/// Draw the overlay on top of the main view.
pub(super) fn picker(f: &mut Frame, a: &App, p: &List, area: Rect) {
    let h = u16::try_from(p.hits.len())
        .unwrap_or(u16::MAX)
        .saturating_add(6)
        .clamp(8, 16)
        .min(area.height);
    let pw = 56.min(area.width.saturating_sub(4));
    let [r] = Layout::vertical([Constraint::Length(h)])
        .flex(Flex::Center)
        .areas(area);
    let [r] = Layout::horizontal([Constraint::Length(pw)])
        .flex(Flex::Center)
        .areas(r);

    let l = labels();
    let plural = l.scope_plural;
    let cap = plural[..1].to_uppercase() + &plural[1..];
    let title = if a.projects_busy {
        format!(" {cap} {} ", spin(a))
    } else {
        format!(" {cap} ")
    };
    let blk = card(&title)
        .border_style(fg(ACCENT))
        .padding(Padding::new(2, 2, 1, 0));
    let inner = blk.inner(r);
    f.render_widget(Clear, r);
    f.render_widget(blk, r);

    let [input, _, list] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(1),
    ])
    .areas(inner);

    let cur = input_line(f, p, input, &format!("filter {plural}"));
    f.set_cursor_position(cur);

    if p.hits.is_empty() {
        let msg = match (a.projects.is_empty(), a.projects_busy) {
            (true, true) => format!("{} loading {plural}…", spin(a)),
            (true, false) => format!("No {plural} found  (run `{}`)", l.auth_cmd),
            _ => format!("No {plural} match \"{}\"  (^u clears)", p.q),
        };
        let para = Paragraph::new(msg)
            .style(fg(DIM))
            .block(Block::new().padding(Padding::left(2)))
            .wrap(Wrap { trim: false });
        return f.render_widget(para, list);
    }

    let n = list.height as usize;
    let namew = p
        .hits
        .iter()
        .map(|h| w(&a.projects[h.i].name))
        .max()
        .unwrap_or(0)
        .min(list.width as usize / 2);
    let off = (p.sel + 1).saturating_sub(n);

    let lines: Vec<Line> = p
        .hits
        .iter()
        .enumerate()
        .skip(off)
        .take(n)
        .map(|(row, h)| {
            let pr = &a.projects[h.i];
            let mark = if Some(&pr.id) == a.project.as_ref() {
                "● "
            } else {
                "  "
            }; // G_RUN shape

            let mut s = vec![Span::styled(mark, bold(ACCENT))];
            s.extend(hl(&pr.name, &h.m[0], fg(FG), namew));
            s.push(Span::raw(" ".repeat(namew.saturating_sub(w(&pr.name)) + 2)));
            if pr.id != pr.name {
                s.extend(hl(&pr.id, &h.m[1], fg(DIM), usize::MAX)); // same text twice is noise
            }
            if a.visited.contains(&pr.id) {
                s.push(Span::styled("  cached", fg(DIM)));
            }

            let l = Line::from(s);
            if row == p.sel {
                l.style(Style::new().bg(SEL))
            } else {
                l
            }
        })
        .collect();

    f.render_widget(Paragraph::new(lines), list);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::app::tests::app;
    use crate::tui::ui::{draw, render};
    use ratatui::{Terminal, backend::TestBackend};

    #[test]
    fn renders_picker_empty_and_tiny() {
        let mut a = app();
        a.open_picker();
        assert!(render(&a, 90, 20).contains("Projects"));

        a.visited.insert("p2".into());
        assert!(render(&a, 90, 20).contains("cached"));

        let mut a = App::new(None, "");
        a.open_picker();
        assert!(render(&a, 90, 20).contains("loading projects"));

        let mut a = app();
        a.list.q = "zzz".into();
        a.list.hits.clear();
        assert!(render(&a, 60, 14).contains("No VMs match"));

        assert!(render(&a, 20, 5).contains("too small"));
        for (w, h) in [(0, 0), (1, 1), (32, 0), (0, 10), (31, 9)] {
            Terminal::new(TestBackend::new(w, h))
                .unwrap()
                .draw(|f| draw(f, &a))
                .unwrap(); // must not panic
        }
    }
}
