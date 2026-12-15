//! Drawing: turns an `&App` into widgets on a `Frame`. Strictly read-only; no I/O, no state changes.
//!
//! One module per view: `list` (header, filter, table), `picker` (project overlay), `status` (banner/notes),
//! `hints` (key hints and footers), `connecting` (connect/failed/done screen), `tunnel` (`^o` popup and `^l` card),
//! `text` (width-aware helpers). `draw` is the only entry point and picks the view.
mod connecting;
mod hints;
mod list;
mod picker;
mod setup;
mod status;
mod text;
mod tunnel;

use super::app::App;
use super::theme::*;
use crate::backend::provider::labels;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout};
use ratatui::widgets::{Block, BorderType, Padding, Paragraph};
use status::STATUS_ROWS;

/// Below this size the UI is replaced by "terminal too small".
const MIN_W: u16 = 32;
const MIN_H: u16 = 10;

/// Spinner frames, shared by the header, the picker title and the connecting view.
const SPIN: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

pub(super) fn spin(a: &App) -> &'static str {
    SPIN[a.tick % SPIN.len()]
}

/// Rounded, faintly bordered card with horizontal padding.
pub(super) fn card(title: &str) -> Block<'static> {
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(fg(FAINT))
        .title(title.to_string())
        .padding(Padding::horizontal(1))
}

/// Draw the whole screen for the current `App` state.
pub fn draw(f: &mut Frame, a: &App) {
    let area = f.area();
    if area.width < MIN_W || area.height < MIN_H {
        f.render_widget(Paragraph::new("terminal too small").style(fg(DIM)), area);
        return;
    }

    if let Some(s) = &a.setup {
        setup::setup(f, s, area);
        return;
    }

    if let Some(c) = &a.connecting {
        connecting::connecting(f, a, c, area);
        return;
    }

    let blk = card("");
    let inner = blk.inner(area);
    f.render_widget(blk, area);

    let st = status::status_lines(a, inner.width as usize);
    let [head, _, input, _, body, status, foot] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(st.len().clamp(1, STATUS_ROWS) as u16),
        Constraint::Length(1),
    ])
    .areas(inner);

    list::header(f, a, head);
    let hint = format!(
        "type to filter  (name, {}, ip)",
        labels().region_col.to_lowercase()
    );
    let cur = list::input_line(f, &a.list, input, &hint);
    list::table(f, a, body);
    f.render_widget(Paragraph::new(st), status);
    let login = a.err.as_ref().is_some_and(|b| b.auth);
    hints::footer(f, a.picker.is_some(), a.iap, login, foot);

    if let Some(t) = &a.tunnels.form {
        tunnel::form(f, a, t, area);
    } else if a.tunnels.card.is_some() {
        tunnel::tunnels(f, a, area);
    } else if let Some(p) = &a.picker {
        picker::picker(f, a, p, area);
    } else {
        f.set_cursor_position(cur);
    }
}

#[cfg(test)]
pub(super) fn render(a: &App, w: u16, h: u16) -> String {
    use ratatui::{Terminal, backend::TestBackend};
    let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
    t.draw(|f| draw(f, a)).unwrap();
    t.backend().to_string()
}
