use ratatui::style::{Color, Modifier, Style};

pub const ACCENT: Color = Color::Rgb(122, 162, 247);
pub const FG: Color = Color::Rgb(192, 202, 245);
pub const DIM: Color = Color::Rgb(100, 109, 150);
pub const FAINT: Color = Color::Rgb(59, 66, 97);
pub const SEL: Color = Color::Rgb(36, 40, 59);
pub const GREEN: Color = Color::Rgb(158, 206, 106);
// Okabe-Ito, color-blind safe; status is also encoded by glyph shape.
pub const RUN: Color = Color::Rgb(86, 180, 233);
pub const WARN: Color = Color::Rgb(230, 159, 0);
pub const RED: Color = Color::Rgb(247, 118, 142);

pub const G_ERR: &str = "✕";
pub const G_OK: &str = "✓";
pub const G_RUN: &str = "●";
pub const G_STOP: &str = "○";
pub const G_WARN: &str = "▲";
pub const G_TUN: &str = "⇄";
pub const G_INFO: &str = "·";

/// NO_COLOR set and non-empty: styles go plain so glyph shapes carry the meaning. Read once.
fn plain() -> bool {
    static P: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *P.get_or_init(|| std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty()))
}

fn fg_as(plain: bool, c: Color) -> Style {
    if plain {
        Style::new()
    } else {
        Style::new().fg(c)
    }
}

fn bold_as(plain: bool, c: Color) -> Style {
    if plain {
        Style::new()
    } else {
        Style::new().fg(c).add_modifier(Modifier::BOLD)
    }
}

pub fn fg(c: Color) -> Style {
    fg_as(plain(), c)
}

pub fn bold(c: Color) -> Style {
    bold_as(plain(), c)
}

/// Selected-row highlight; reversed video under NO_COLOR so the row still stands out.
pub fn sel() -> Style {
    if plain() {
        Style::new().add_modifier(Modifier::REVERSED)
    } else {
        Style::new().bg(SEL)
    }
}

pub fn hit() -> Style {
    bold(ACCENT)
}

fn rgb(c: Color) -> (f32, f32, f32) {
    match c {
        Color::Rgb(r, g, b) => (r as f32, g as f32, b as f32),
        _ => (255.0, 255.0, 255.0),
    }
}

/// Linear blend of two RGB palette colors, t clamped to 0..=1.
pub fn lerp(a: Color, b: Color, t: f32) -> Color {
    let (t, (ar, ag, ab), (br, bg, bb)) = (t.clamp(0.0, 1.0), rgb(a), rgb(b));
    let m = |x: f32, y: f32| (x + (y - x) * t).round() as u8;
    Color::Rgb(m(ar, br), m(ag, bg), m(ab, bb))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_color_is_plain() {
        assert_eq!(fg_as(true, RED), Style::new());
        assert_eq!(bold_as(true, RED), Style::new());
        assert_eq!(fg_as(false, RED).fg, Some(RED));
        assert!(bold_as(false, RED).add_modifier.contains(Modifier::BOLD));
    }
}
