// Copied from bdag (packages/app/src/output.rs); keep in sync until the shared shell is extracted.
//! Fitting frames to the terminal: how many colors it shows, whether it
//! draws Unicode, and whether the theme uses the terminal's own colors.
//!
//! Color depth is the encoder's job (`Terminal::set_color_depth`); the rest
//! adapts a painted frame before it is shown ([`Output::adapt`]):
//!
//! * Monochrome: highlighted cells (selections, badges, the focused row)
//!   are drawn in reverse video, since their background no longer shows.
//! * ASCII: every non-ASCII glyph becomes a one-cell ASCII stand-in, so the
//!   layout is unchanged.
//! * Terminal-native themes: colors that stand for the terminal's default
//!   foreground or background, or an ANSI palette entry, are written as
//!   those, so the terminal's own palette shows.

use b9s_config::{ColorMode, GlyphMode, UiConfig};
use b9s_theme::{Rgb, Theme};
use bmux_tui::buffer::Buffer;
use bmux_tui::capabilities::{TerminalBackground, TerminalCapabilities, TerminalColorDepth};
use bmux_tui::geometry::{Point, Rect};
use bmux_tui::style::{Color, Modifier};

/// How the terminal shows a frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Output {
    /// Colors it shows.
    pub depth: TerminalColorDepth,
    /// Plain ASCII only.
    pub ascii: bool,
    /// Its own background is light (a hint for themes that use it).
    pub light: bool,
}

impl Default for Output {
    fn default() -> Self {
        Self {
            depth: TerminalColorDepth::TrueColor,
            ascii: false,
            light: false,
        }
    }
}

impl Output {
    /// From the configuration, detecting what it leaves on `auto`.
    #[must_use]
    pub fn detect(ui: &UiConfig) -> Self {
        Self::detect_with(ui, |name| std::env::var(name).ok())
    }

    /// Like [`Self::detect`] with an explicit environment.
    #[must_use]
    pub fn detect_with(ui: &UiConfig, mut env: impl FnMut(&str) -> Option<String>) -> Self {
        let caps = TerminalCapabilities::detect_with(&mut env);
        let depth = match ui.color {
            ColorMode::Auto => caps.color_depth,
            ColorMode::Truecolor => TerminalColorDepth::TrueColor,
            ColorMode::Ansi256 => TerminalColorDepth::Ansi256,
            ColorMode::Ansi16 => TerminalColorDepth::Ansi16,
            ColorMode::None => TerminalColorDepth::Monochrome,
        };
        let ascii = match ui.glyphs {
            GlyphMode::Unicode => false,
            GlyphMode::Ascii => true,
            GlyphMode::Auto => {
                let term = env("TERM").unwrap_or_default();
                // The effective locale: the first of these that is set.
                let locale = ["LC_ALL", "LC_CTYPE", "LANG"]
                    .into_iter()
                    .find_map(|name| env(name).filter(|v| !v.is_empty()));
                term == "linux"
                    || locale.is_some_and(|l| {
                        let l = l.to_ascii_lowercase();
                        !(l.contains("utf-8") || l.contains("utf8"))
                    })
            }
        };
        Self {
            depth,
            ascii,
            light: caps.background == TerminalBackground::Light,
        }
    }

    /// Whether frames need adapting for this theme.
    #[must_use]
    pub fn adapts(&self, theme: &Theme) -> bool {
        self.ascii || self.depth == TerminalColorDepth::Monochrome || !theme.native.is_empty()
    }

    /// Adapt a painted frame in place.
    pub fn adapt(&self, buffer: &mut Buffer, theme: &Theme) {
        let mono = self.depth == TerminalColorDepth::Monochrome;
        // Backgrounds that are just the page, not emphasis.
        let base = [theme.bg, theme.surface, theme.raised, theme.overlay];
        let is_base = |c: Option<Color>| match c {
            None | Some(Color::Default) => true,
            Some(Color::Rgb(r, g, b)) => base.contains(&Rgb::new(r, g, b)),
            Some(_) => false,
        };
        let native = |c: Option<Color>| match c {
            Some(Color::Rgb(r, g, b)) => theme.native.get(Rgb::new(r, g, b)).or(c),
            other => other,
        };
        let area = buffer.area();
        for y in area.y..area.bottom() {
            for x in area.x..area.right() {
                let point = Point::new(x, y);
                let Some(cell) = buffer.get(point) else {
                    continue;
                };
                if cell.is_wide_continuation() {
                    continue;
                }
                let wide = cell.width() > 1;
                let mut style = cell.style;
                if mono && !is_base(style.bg) {
                    style.modifiers |= Modifier::REVERSED;
                }
                if !theme.native.is_empty() {
                    style.fg = native(style.fg);
                    style.bg = native(style.bg);
                }
                let replacement = if self.ascii {
                    ascii(cell.symbol.as_str())
                } else {
                    None
                };
                match replacement {
                    Some(symbol) => {
                        buffer.set_cell(point, symbol, style);
                        // A wide glyph's second cell becomes a space.
                        if wide {
                            buffer.set_cell(Point::new(x + 1, y), " ", style);
                        }
                    }
                    None => buffer.restyle(Rect::new(x, y, 1, 1), |_| style),
                }
            }
        }
    }
}

/// A one-cell ASCII stand-in for a glyph (`None` when it is ASCII already).
#[must_use]
#[allow(clippy::match_same_arms)] // grouped by kind of glyph, not by stand-in
pub fn ascii(symbol: &str) -> Option<&'static str> {
    let mut chars = symbol.chars();
    let c = chars.next()?;
    if c.is_ascii() && chars.next().is_none() {
        return None;
    }
    Some(match c {
        // Box drawing and rules.
        '─' | '━' | '═' | '┄' | '┅' | '╌' | '╍' | '⎯' => "-",
        '│' | '┃' | '║' | '┆' | '┇' | '╎' | '╏' => "|",
        '╭' | '╮' | '╰' | '╯' | '┌' | '┐' | '└' | '┘' | '┏' | '┓' | '┗' | '┛' | '╔' | '╗' | '╚'
        | '╝' | '├' | '┤' | '┬' | '┴' | '┼' | '┣' | '┫' | '┳' | '┻' | '╋' | '╠' | '╣' | '╦'
        | '╩' | '╬' => "+",
        // Blocks and bars.
        '▏' | '▎' | '▍' | '▌' | '▐' | '▕' => "|",
        '█' | '▉' | '▊' | '▋' | '▓' | '▒' => "#",
        '░' => ":",
        '▀' | '▔' => "\"",
        '▄' | '▁' | '▂' | '▃' => "_",
        '▅' | '▆' | '▇' => "#",
        '▬' => "=",
        // Dots, marks and status.
        '●' | '•' | '◆' | '◉' | '⬤' => "*",
        '○' | '◌' | '◇' | '◯' | '◦' => "o",
        '·' | '⋅' | '∙' => ".",
        '…' => ".",
        '✓' | '✔' => "v",
        '✗' | '✘' | '×' | '✕' => "x",
        '⚠' | '❗' => "!",
        '⊘' => "/",
        '↷' | '⟳' | '↻' => "@",
        '▦' | '▣' | '▤' | '▥' | '▧' | '▨' | '▩' => "#",
        '≡' | '☰' => "=",
        '⌂' => "^",
        '⤢' => "^",
        '≥' => ">",
        '≤' => "<",
        '◈' => "*",
        // Arrows and pointers.
        '▶' | '▸' | '►' | '→' | '⟶' | '➜' | '›' | '»' => ">",
        '◀' | '◂' | '◄' | '←' | '⟵' | '‹' | '«' => "<",
        '▲' | '▴' | '↑' | '⇡' | '△' => "^",
        '▼' | '▾' | '↓' | '⇣' | '▽' | '⌄' => "v",
        '⇄' | '↔' => "=",
        // Braille (graph edges, spinners): by how many dots are raised.
        '\u{2800}' => " ",
        '\u{2801}'..='\u{28ff}' => match (c as u32 - 0x2800).count_ones() {
            1 | 2 => ".",
            3..=5 => ":",
            _ => "#",
        },
        // Anything else that is one cell wide.
        _ => "?",
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> impl FnMut(&str) -> Option<String> + use<> {
        let pairs: Vec<(String, String)> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        move |name| {
            pairs
                .iter()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.clone())
        }
    }

    #[test]
    fn detection_follows_the_environment_and_config_overrides_it() {
        let auto = UiConfig::default();
        let out = Output::detect_with(&auto, env(&[("NO_COLOR", "1"), ("LANG", "en_US.UTF-8")]));
        assert_eq!(out.depth, TerminalColorDepth::Monochrome);
        assert!(!out.ascii);
        let out = Output::detect_with(&auto, env(&[("COLORTERM", "truecolor"), ("LANG", "C")]));
        assert_eq!(out.depth, TerminalColorDepth::TrueColor);
        assert!(out.ascii, "a non-UTF-8 locale draws ASCII");
        let out = Output::detect_with(&auto, env(&[("TERM", "xterm-256color")]));
        assert_eq!(out.depth, TerminalColorDepth::Ansi256);
        assert!(!out.ascii, "no locale set: assume Unicode");
        let forced = UiConfig {
            color: ColorMode::Ansi16,
            glyphs: GlyphMode::Ascii,
            ..UiConfig::default()
        };
        let out = Output::detect_with(&forced, env(&[("COLORTERM", "truecolor")]));
        assert_eq!(out.depth, TerminalColorDepth::Ansi16);
        assert!(out.ascii);
    }

    #[test]
    fn ascii_stand_ins_are_one_ascii_cell() {
        for glyph in [
            "─", "╭", "▎", "●", "○", "✓", "✗", "▶", "▾", "⠋", "⣿", "▣", "≡", "…", "⚠", "ж",
        ] {
            let stand_in = ascii(glyph).unwrap();
            assert!(
                stand_in.len() == 1 && stand_in.is_ascii(),
                "{glyph} → {stand_in}"
            );
        }
        assert_eq!(ascii("a"), None);
        assert_eq!(ascii("\u{2800}"), Some(" "));
    }
}
