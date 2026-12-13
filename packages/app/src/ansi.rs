//! ANSI escape sequences in log lines: colors (SGR) become styled runs,
//! every other escape sequence and control character is dropped.
//!
//! Log lines are short and painted a screen at a time, so each line is
//! parsed when it is painted; the buffer keeps the plain text (for search,
//! copying and saving) and the raw text only for lines that had escapes.
//! The sixteen ANSI colors are painted in the theme's colors
//! ([`theme_ansi`]); 256-color indices and true colors as written.

use b9s_theme::{Theme, color};
use bmux_tui::style::{Color, Modifier, Style};

/// A run of text and its style (relative to the line's base style).
pub type Run = (String, Style);

/// `text` without escape sequences and control characters (tabs become
/// spaces).
#[must_use]
pub fn strip(text: &str) -> String {
    runs(text, Style::new(), None)
        .into_iter()
        .map(|(t, _)| t)
        .collect()
}

/// Whether `text` needs [`runs`] (it has an escape or a control character).
#[must_use]
pub fn has_escapes(text: &str) -> bool {
    text.chars().any(char::is_control)
}

/// The theme's colors for the sixteen ANSI colors (normal, then bright).
#[must_use]
pub const fn theme_ansi(theme: &Theme) -> [Color; 16] {
    let normal = [
        color(theme.muted),
        color(theme.error),
        color(theme.success),
        color(theme.warning),
        color(theme.info),
        color(theme.special),
        color(theme.accent2),
        color(theme.text),
    ];
    [
        normal[0], normal[1], normal[2], normal[3], normal[4], normal[5], normal[6], normal[7],
        normal[0], normal[1], normal[2], normal[3], normal[4], normal[5], normal[6], normal[7],
    ]
}

/// `text` as styled runs over `base`: SGR sequences set colors and
/// emphasis, other sequences are dropped. With `palette`, ANSI colors 0–15
/// are painted from it.
#[must_use]
pub fn runs(text: &str, base: Style, palette: Option<&[Color; 16]>) -> Vec<Run> {
    let mut out: Vec<Run> = Vec::new();
    let mut style = base;
    let mut current = String::new();
    let mut chars = text.chars().peekable();
    let flush = |current: &mut String, style: Style, out: &mut Vec<Run>| {
        if current.is_empty() {
            return;
        }
        match out.last_mut() {
            Some((text, last)) if *last == style => text.push_str(current),
            _ => out.push((current.clone(), style)),
        }
        current.clear();
    };
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => match chars.peek() {
                Some('[') => {
                    chars.next();
                    // CSI: parameters, then one final byte in @..~.
                    let mut params = String::new();
                    let mut last = None;
                    for c in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            last = Some(c);
                            break;
                        }
                        params.push(c);
                    }
                    if last == Some('m') {
                        flush(&mut current, style, &mut out);
                        style = sgr(style, base, &params, palette);
                    }
                }
                Some(']') => {
                    // OSC: up to BEL or ST.
                    chars.next();
                    while let Some(c) = chars.next() {
                        if c == '\u{7}' {
                            break;
                        }
                        if c == '\u{1b}' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                Some(_) => {
                    chars.next();
                }
                None => {}
            },
            '\t' => current.push_str("    "),
            c if c.is_control() => {}
            c => current.push(c),
        }
    }
    flush(&mut current, style, &mut out);
    out
}

/// Apply one SGR parameter list to `style`.
fn sgr(mut style: Style, base: Style, params: &str, palette: Option<&[Color; 16]>) -> Style {
    let codes: Vec<u16> = if params.is_empty() {
        vec![0]
    } else {
        params
            .split([';', ':'])
            .map(|p| p.parse().unwrap_or(0))
            .collect()
    };
    let ansi = |index: u16| -> Color {
        let i = usize::from(index.min(15));
        palette.map_or_else(|| ANSI[i], |p| p[i])
    };
    let mut i = 0;
    while i < codes.len() {
        let code = codes[i];
        match code {
            0 => style = base,
            1 => style = style.add_modifier(Modifier::BOLD),
            2 => style = style.add_modifier(Modifier::DIM),
            3 => style = style.add_modifier(Modifier::ITALIC),
            4 => style = style.add_modifier(Modifier::UNDERLINE),
            7 => style = style.add_modifier(Modifier::REVERSED),
            22 => {
                style = style
                    .remove_modifier(Modifier::BOLD)
                    .remove_modifier(Modifier::DIM);
            }
            23 => style = style.remove_modifier(Modifier::ITALIC),
            24 => style = style.remove_modifier(Modifier::UNDERLINE),
            27 => style = style.remove_modifier(Modifier::REVERSED),
            30..=37 => style.fg = Some(ansi(code - 30)),
            90..=97 => style.fg = Some(ansi(code - 90 + 8)),
            39 => style.fg = base.fg,
            40..=47 => style.bg = Some(ansi(code - 40)),
            100..=107 => style.bg = Some(ansi(code - 100 + 8)),
            49 => style.bg = base.bg,
            38 | 48 => {
                let (extended, used) = extended_color(&codes[i + 1..], &ansi);
                if let Some(c) = extended {
                    if code == 38 {
                        style.fg = Some(c);
                    } else {
                        style.bg = Some(c);
                    }
                }
                i += used;
            }
            _ => {}
        }
        i += 1;
    }
    style
}

/// `5;n` or `2;r;g;b` after a 38 or 48, and how many codes it took.
fn extended_color(rest: &[u16], ansi: &dyn Fn(u16) -> Color) -> (Option<Color>, usize) {
    let byte = |i: usize| u8::try_from(*rest.get(i).unwrap_or(&0)).unwrap_or(u8::MAX);
    match rest.first() {
        Some(5) => {
            let n = byte(1);
            let c = if n < 16 {
                ansi(u16::from(n))
            } else {
                Color::Indexed(n)
            };
            (Some(c), 2)
        }
        Some(2) => (Some(Color::Rgb(byte(1), byte(2), byte(3))), 4),
        _ => (None, 0),
    }
}

/// The sixteen ANSI colors as the terminal names them.
const ANSI: [Color; 16] = [
    Color::Black,
    Color::Red,
    Color::Green,
    Color::Yellow,
    Color::Blue,
    Color::Magenta,
    Color::Cyan,
    Color::White,
    Color::BrightBlack,
    Color::BrightRed,
    Color::BrightGreen,
    Color::BrightYellow,
    Color::BrightBlue,
    Color::BrightMagenta,
    Color::BrightCyan,
    Color::BrightWhite,
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_escapes_and_keeps_text() {
        assert_eq!(strip("\u{1b}[1;31mERROR\u{1b}[0m boom"), "ERROR boom");
        assert_eq!(strip("a\u{1b}]0;title\u{7}b\u{1b}[2Kc"), "abc");
        assert_eq!(strip("tab\there"), "tab    here");
        assert!(has_escapes("\u{1b}[0m"));
        assert!(!has_escapes("plain"));
    }

    #[test]
    fn colors_become_styled_runs() {
        let runs = runs(
            "\u{1b}[32mok\u{1b}[0m then \u{1b}[38;5;200mpink",
            Style::new(),
            None,
        );
        assert_eq!(runs.len(), 3);
        assert_eq!(runs[0].0, "ok");
        assert_eq!(runs[0].1.fg, Some(Color::Green));
        assert_eq!(runs[1].1.fg, None);
        assert_eq!(runs[2].1.fg, Some(Color::Indexed(200)));
        let rgb = super::runs("\u{1b}[38;2;1;2;3mx", Style::new(), None);
        assert_eq!(rgb[0].1.fg, Some(Color::Rgb(1, 2, 3)));
    }

    #[test]
    fn a_palette_paints_ansi_colors() {
        let palette = [Color::Rgb(9, 9, 9); 16];
        let runs = runs("\u{1b}[91mx", Style::new(), Some(&palette));
        assert_eq!(runs[0].1.fg, Some(Color::Rgb(9, 9, 9)));
    }
}
