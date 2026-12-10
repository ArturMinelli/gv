//! The status area under the list: a dismissable error banner (title, wrapped hint) or a one-row note.
//!
//! Capped at `STATUS_ROWS` rows so a long error can never push the list off screen.
use super::hints::hints;
use super::text::{trunc, w, wrap};
use crate::tui::app::App;
use crate::tui::theme::*;
use ratatui::text::{Line, Span};

/// The banner area never takes more rows than this.
pub(super) const STATUS_ROWS: usize = 3;

/// Banner (title, wrapped hint, dismiss key) or a one-row note; at most STATUS_ROWS rows.
pub(super) fn status_lines(a: &App, width: usize) -> Vec<Line<'static>> {
    let pad = |t: String| Line::styled(format!("  {t}"), fg(DIM));
    match (&a.err, &a.note) {
        (Some(e), _) => {
            let mut v = vec![Line::from(vec![
                Span::styled(format!("{G_ERR} "), bold(RED)),
                Span::styled(trunc(&e.title, width.saturating_sub(2)), fg(RED)),
            ])];
            let mut body = wrap(&e.hint, width.saturating_sub(2));
            if body.len() > STATUS_ROWS - 1 {
                body.truncate(STATUS_ROWS - 1);
                let last = body.len() - 1;
                body[last] = trunc(&format!("{}…", body[last]), width.saturating_sub(2));
            }
            let dismiss = hints(&[("esc", "dismiss")], usize::MAX);
            let last = body.last().map_or(0, |l| w(l));
            let fits = 2 + last + 2 + dismiss.width() <= width;
            v.extend(body.into_iter().map(pad));
            if fits && v.len() > 1 {
                let l = v.last_mut().unwrap();
                l.spans.push(Span::raw("  "));
                l.spans.extend(dismiss.spans);
            } else if v.len() < STATUS_ROWS {
                v.push(Line::from([vec![Span::raw("  ")], dismiss.spans].concat()));
            } else if v[0].width() + 2 + dismiss.width() <= width {
                v[0].spans.push(Span::raw("  "));
                v[0].spans.extend(dismiss.spans);
            }
            v
        }
        (_, Some(n)) => {
            let c = if n.starts_with(G_ERR) {
                RED
            } else if n.starts_with(G_INFO) {
                DIM
            } else {
                GREEN
            };
            vec![Line::styled(trunc(n, width), fg(c))]
        }
        _ => vec![],
    }
}

#[cfg(test)]
mod tests {
    use crate::tui::app::Banner;
    use crate::tui::app::tests::app;
    use crate::tui::ui::render;

    #[test]
    fn renders_banner() {
        let mut a = app();
        a.err = Some(Banner::new("Sign-in needed", "run gcloud auth login"));
        let s = render(&a, 90, 16);
        assert!(s.contains("Sign-in needed") && s.contains("gcloud auth login"));
    }

    #[test]
    fn skill_hint_is_a_dim_note_not_an_error() {
        use crate::tui::theme::{DIM, G_INFO};
        use ratatui::{Terminal, backend::TestBackend};
        let mut a = app();
        a.note = Some(format!(
            "{G_INFO} Your gv skill is from gv 0.1.0; run `gv skill install`."
        ));
        let mut t = Terminal::new(TestBackend::new(100, 16)).unwrap();
        t.draw(|f| crate::tui::ui::draw(f, &a)).unwrap();
        let s = t.backend().to_string();
        assert!(
            s.contains("Your gv skill is from gv 0.1.0") && !s.contains('✕'),
            "{s}"
        );
        let buf = t.backend().buffer();
        let cell = buf.content.iter().find(|c| c.symbol() == G_INFO).unwrap();
        assert_eq!(cell.fg, DIM);
    }

    #[test]
    fn long_banner_wraps_and_error_glyph() {
        let mut a = app();
        a.err = Some(Banner::new(
            "stag-long-vm-name is stopped",
            "start it first: `gcloud compute instances start stag-long-vm-name --zone us-central1-a`",
        ));
        let s = render(&a, 57, 20);
        assert!(s.contains("✕ stag-long-vm-name is stopped") && !s.contains("✗"));
        assert!(
            s.contains("us-central1-a`") && s.contains("esc dismiss"),
            "{s}"
        );
    }
}
