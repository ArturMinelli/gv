//! Generic helpers for turning raw CLI stderr into a short title + actionable hint. Each
//! provider supplies its own classifier ([`crate::backend::Provider::friendly`]).

/// A classified failure: short `title` plus actionable `hint`.
#[derive(Debug, Clone, PartialEq)]
pub struct Friendly {
    /// One-line summary.
    pub title: String,
    /// Suggested fix; may be empty.
    pub hint: String,
}

/// True for lines that are Python traceback / numpy noise, not a message.
fn noise(l: &str) -> bool {
    let t = l.trim();
    t.is_empty()
        || l.starts_with(char::is_whitespace)
        || t.starts_with("Traceback")
        || t.starts_with("File \"")
        || t.contains("NumPy")
        || t.contains("numpy")
        || t.starts_with("A module that was compiled")
        || t.starts_with("If you are a user")
        || t.starts_with("Some module may need to")
        || t.starts_with("Updating project ssh metadata")
        || t.starts_with("Waiting for")
}

/// Replaces terminal control chars (ESC, BEL, ...) and invisible/bidi formatting chars
/// (zero-width, bidi overrides, line/paragraph separators, BOM) so remote text can't drive the
/// terminal or visually reorder what the user reads. Keeps \n and \t.
pub fn strip_controls(s: &str) -> String {
    s.chars()
        .map(|c| {
            let hidden = matches!(c, '\u{200B}'..='\u{200F}' | '\u{2028}'..='\u{202E}' | '\u{2060}'..='\u{2069}' | '\u{FEFF}');
            if (c.is_control() && c != '\n' && c != '\t') || hidden {
                ' '
            } else {
                c
            }
        })
        .collect()
}

/// Last meaningful (non-traceback) line, with a leading "ERROR: " dropped.
pub fn clean_line(stderr: &str) -> String {
    stderr
        .lines()
        .rfind(|l| !noise(l))
        .map(|l| {
            strip_controls(l)
                .trim()
                .trim_start_matches("ERROR:")
                .trim()
                .trim_start_matches("(gcloud.compute.ssh)")
                .trim()
                .to_string()
        })
        .unwrap_or_default()
}

/// Pretty, colored (tty only, honors NO_COLOR) failure block for the plain terminal.
///
/// # Security
/// `title`, `hint` and `extra` are passed through [`strip_controls`], so remote-controlled
/// text cannot inject terminal escape sequences.
pub fn render(title: &str, hint: &str, extra: &[String]) -> String {
    let c = std::io::IsTerminal::is_terminal(&std::io::stderr())
        && std::env::var_os("NO_COLOR").is_none();
    let p = |code: &str, t: &str| {
        if c {
            format!("\x1b[{code}m{t}\x1b[0m")
        } else {
            t.to_string()
        }
    };
    // strip before adding our own color escapes, which are control chars too
    let title = &strip_controls(title);
    let hint = &strip_controls(hint);
    let mut o = format!("\n  {} {}\n", p("1;31", "✕"), p("1", title));
    if !hint.is_empty() {
        o += &format!("    {} {}\n", p("36", "→"), hint);
    }
    for e in extra {
        o += &format!("    {} {}\n", p("36", "→"), strip_controls(e));
    }
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_controls_keeps_newline_and_tab() {
        assert_eq!(strip_controls("a\x1b[31mb\x07\tc\nd"), "a [31mb \tc\nd");
    }

    #[test]
    fn strips_bidi_and_zero_width() {
        assert_eq!(
            strip_controls("a\u{202E}b\u{200B}c\u{2066}d\u{FEFF}e\u{2028}f"),
            "a b c d e f"
        );
        assert_eq!(
            strip_controls("ok \u{4e2d}\u{6587}\n\t"),
            "ok \u{4e2d}\u{6587}\n\t"
        );
    }
}
