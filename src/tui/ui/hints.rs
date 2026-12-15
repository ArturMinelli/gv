//! The key-hint line (`key label  key label ...`) and the list view's footer built from it.
//!
//! Hints are given in priority order: on narrow terminals the tail is dropped, never clipped mid-word.
use super::text::w;
use crate::backend::provider::labels;
use crate::tui::theme::*;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

/// Key hints: key in accent, label dim, 2-space separator. Trailing hints that would not fit in `max` columns are dropped.
pub(super) fn hints(keys: &[(&str, &str)], max: usize) -> Line<'static> {
    let (mut sp, mut used) = (vec![], 0);
    for (i, (k, l)) in keys.iter().enumerate() {
        let add = w(k) + 1 + w(l) + if i > 0 { 2 } else { 0 };
        if used + add > max {
            break;
        }
        if i > 0 {
            sp.push(Span::raw("  "));
        }
        sp.push(Span::styled(k.to_string(), hit()));
        sp.push(Span::styled(format!(" {l}"), fg(DIM)));
        used += add;
    }
    Line::from(sp)
}

/// Bottom row of the main and picker views.
pub(super) fn footer(f: &mut Frame, picker: bool, iap: bool, login: bool, r: Rect) {
    let l = labels();
    let transport = l.transport.to_lowercase();
    let ssh = if iap {
        format!("ssh ({transport})")
    } else {
        "ssh".into()
    };
    // priority order: the tail is what gets dropped on narrow terminals
    let keys: &[(&str, &str)] = if picker {
        &[("↵", "select"), ("↑↓", "move"), ("esc", "back")]
    } else {
        &[
            ("↵", &ssh),
            ("^t", &transport),
            ("^o", "tunnel"),
            ("^l", "tunnels"),
            ("tab", l.scope),
            ("^y", "copy ip"),
            ("^a", if login { "sign in" } else { "" }), // empty = hidden
            ("^r", "reload"),
            ("^g", "clouds"),
            ("esc", "quit"),
        ]
    };

    let keys: Vec<_> = keys.iter().copied().filter(|k| !k.1.is_empty()).collect();
    f.render_widget(Paragraph::new(hints(&keys, r.width as usize)), r);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::app::tests::app;
    use crate::tui::ui::render;

    #[test]
    fn hints_priority_and_fit() {
        let keys = [
            ("↵", "ssh"),
            ("^t", "iap"),
            ("tab", "project"),
            ("^y", "copy ip"),
            ("^r", "reload"),
            ("esc", "quit"),
        ];
        let text = |l: Line| {
            l.spans
                .iter()
                .map(|s| s.content.to_string())
                .collect::<String>()
        };
        assert!(text(hints(&keys, 100)).ends_with("esc quit"));
        let t = text(hints(&keys, 53));
        assert!(
            t.starts_with("↵ ssh  ^t iap") && t.ends_with("^r reload") && w(&t) <= 53,
            "{t}"
        );
        assert_eq!(text(hints(&keys, 5)), "↵ ssh");
        // never clips mid-word at 57 cols
        let s = render(&app(), 57, 16);
        assert!(
            s.contains("^l tunnels") && s.contains("tab project") && !s.contains("^y c"),
            "{s}"
        );
        assert!(render(&app(), 120, 16).contains("^r reload"));
        assert!(!render(&app(), 120, 16).contains("^a"));
        let mut a = app();
        a.err = Some(crate::tui::app::Banner::from_raw(
            "invalid_grant: token expired",
            false,
        ));
        assert!(render(&a, 120, 16).contains("^a sign in"));
    }
}
