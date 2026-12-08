//! Display-width text helpers (truncate, wrap, highlight) shared by every view.
//!
//! Pure functions over strings and spans: no `Frame`, no `App`. Widths are terminal columns, not chars.
use super::super::theme::hit;
use ratatui::style::Style;
use ratatui::text::Span;
use std::collections::HashSet;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// Display width in terminal columns.
pub(super) fn w(s: &str) -> usize {
    UnicodeWidthStr::width(s)
}

/// Highlighted spans, cut by display width to `maxw` with a trailing `…` when it does not fit.
pub(super) fn hl(text: &str, m: &[usize], base: Style, maxw: usize) -> Vec<Span<'static>> {
    let hot: HashSet<usize> = m.iter().copied().collect();
    let cut = w(text) > maxw;
    let (mut used, mut out) = (0, vec![]);
    for (i, c) in text.chars().take(128).enumerate() {
        used += c.width().unwrap_or(0);
        if used > if cut { maxw.saturating_sub(1) } else { maxw } {
            break;
        }
        out.push(Span::styled(
            c.to_string(),
            if hot.contains(&i) { hit() } else { base },
        ));
    }
    if cut {
        out.push(Span::styled("…", base));
    }
    out
}

/// Word-wrap by display width (long words are chopped).
pub(super) fn wrap(s: &str, max: usize) -> Vec<String> {
    let max = max.max(1);
    let (mut out, mut cur) = (vec![], String::new());
    for word in s.split_whitespace() {
        let mut parts: Vec<String> = vec![String::new()];
        for ch in word.chars() {
            let last = parts.last_mut().unwrap();
            if w(last) + ch.width().unwrap_or(0) > max && !last.is_empty() {
                parts.push(String::new());
            }
            parts.last_mut().unwrap().push(ch);
        }
        for (k, part) in parts.into_iter().enumerate() {
            let sep = usize::from(k == 0 && !cur.is_empty());
            if w(&cur) + sep + w(&part) > max {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            } else if sep == 1 {
                cur.push(' ');
            }
            cur.push_str(&part);
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Cut by display width to `n` columns, ending with `…` when something was dropped.
pub(super) fn trunc(s: &str, n: usize) -> String {
    if w(s) <= n {
        return s.to_string();
    }
    let (mut used, mut out) = (0, String::new());
    for c in s.chars() {
        used += c.width().unwrap_or(0);
        if used > n.saturating_sub(1) {
            break;
        }
        out.push(c);
    }
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn width_aware_truncation() {
        assert_eq!(trunc("日本語日本語", 5), "日本…");
        assert!(w(&trunc("日本語日本語", 5)) <= 5);
        assert_eq!(trunc("abcdef", 4), "abc…");
        let sp: String = hl("runner-7wxcgstfh-auto-scale-runner", &[], Style::new(), 12)
            .iter()
            .map(|s| s.content.to_string())
            .collect();
        assert_eq!(sp, "runner-7wxc…");
        assert!(wrap("日本語 日本語", 6).iter().all(|l| w(l) <= 6));
    }

    #[test]
    fn wraps_by_words_and_chops_long_words() {
        assert_eq!(wrap("aaa bbb cc", 7), ["aaa bbb", "cc"]);
        assert_eq!(wrap("abcdefghij", 4), ["abcd", "efgh", "ij"]);
    }
}
