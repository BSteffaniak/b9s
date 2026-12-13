#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

//! Color themes for `b9s`.
//!
//! A [`Theme`] is a small set of semantic colors (surfaces, text, accent
//! gradient, status tones) plus helpers that produce ready-to-use styles.
//! Every built-in theme keeps body text at WCAG AA contrast (≥ 4.5:1)
//! against its background; a test enforces it.

pub mod bcode;

pub use bmux_color::Rgb;
use bmux_tui::gradient::{ColorGradient, gradient_line};
use bmux_tui::style::{Color, Modifier, Style};
use bmux_tui::text::Line;

/// A semantic tone for badges, toasts, and status text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Tone {
    /// Active / success / sent.
    Success,
    /// In progress / pending / expiring soon.
    Warning,
    /// Failed / deleted.
    Error,
    /// Informational / neutral highlight.
    Info,
    /// Awaiting approval / special.
    Special,
    /// Expired / inactive.
    Muted,
}

/// A log line's level, as the theme colors it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LogLevel {
    /// Trace.
    Trace,
    /// Debug.
    Debug,
    /// Info.
    Info,
    /// Warn.
    Warn,
    /// Error.
    Error,
    /// Fatal.
    Fatal,
}

impl LogLevel {
    /// Every level, least severe first.
    pub const ALL: [Self; 6] = [
        Self::Trace,
        Self::Debug,
        Self::Info,
        Self::Warn,
        Self::Error,
        Self::Fatal,
    ];
}

/// The log view's colors, derived from a theme once per frame
/// ([`Theme::log_colors`]): every one is legible (4.5:1) on the panels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogColors {
    /// Each level's badge text, by [`LogLevel`] order.
    pub levels: [Rgb; 6],
    /// A fatal badge's text, on [`Theme::error`].
    pub fatal_on: Rgb,
    /// The message of an error or fatal line.
    pub error_text: Rgb,
    /// The message of a warning line (subtle).
    pub warn_text: Rgb,
}

impl LogColors {
    /// A level's badge style: colored bold letters (fatal: filled).
    #[must_use]
    pub const fn badge(&self, level: LogLevel, error: Rgb) -> Style {
        let style = Style::new().add_modifier(Modifier::BOLD);
        match level {
            LogLevel::Fatal => style.fg(color(self.fatal_on)).bg(color(error)),
            _ => style.fg(color(self.levels[level as usize])),
        }
    }

    /// The message tint of a level (`None`: body text).
    #[must_use]
    pub const fn tint(&self, level: LogLevel) -> Option<Style> {
        match level {
            LogLevel::Error => Some(Style::new().fg(color(self.error_text))),
            LogLevel::Fatal => Some(
                Style::new()
                    .fg(color(self.error_text))
                    .add_modifier(Modifier::BOLD),
            ),
            LogLevel::Warn => Some(Style::new().fg(color(self.warn_text))),
            _ => None,
        }
    }
}

/// A color theme.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Theme {
    /// Theme name.
    pub name: &'static str,
    /// Canvas background.
    pub bg: Rgb,
    /// Panel background.
    pub surface: Rgb,
    /// Raised elements (header, status bar, selected rows when unfocused).
    pub raised: Rgb,
    /// Modal background.
    pub overlay: Rgb,
    /// Borders.
    pub border: Rgb,
    /// Body text.
    pub text: Rgb,
    /// Secondary text.
    pub muted: Rgb,
    /// Accent gradient start.
    pub accent: Rgb,
    /// Accent gradient end.
    pub accent2: Rgb,
    /// Success tone.
    pub success: Rgb,
    /// Warning tone.
    pub warning: Rgb,
    /// Error tone.
    pub error: Rgb,
    /// Info tone.
    pub info: Rgb,
    /// Special tone (approvals, workspaces).
    pub special: Rgb,
    /// Selected row background.
    pub selection: Rgb,
    /// Which of these colors stand for the terminal's own colors (its
    /// default foreground or background, or an ANSI palette entry), so
    /// output can use those instead of the approximations.
    pub native: NativeColors,
}

/// Up to [`NativeColors::MAX`] theme colors that stand for terminal colors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct NativeColors([Option<(Rgb, Color)>; Self::MAX]);

impl NativeColors {
    /// How many are kept.
    pub const MAX: usize = 16;
    /// None: every color is exact.
    pub const NONE: Self = Self([None; Self::MAX]);

    /// Record that `rgb` stands for the terminal color `native` (first
    /// record wins; extras beyond the capacity are dropped).
    pub fn insert(&mut self, rgb: Rgb, native: Color) {
        if self.get(rgb).is_some() {
            return;
        }
        if let Some(slot) = self.0.iter_mut().find(|s| s.is_none()) {
            *slot = Some((rgb, native));
        }
    }

    /// The terminal color `rgb` stands for, if any.
    #[must_use]
    pub fn get(&self, rgb: Rgb) -> Option<Color> {
        self.0
            .iter()
            .flatten()
            .find(|(r, _)| *r == rgb)
            .map(|(_, c)| *c)
    }

    /// Whether every color is exact.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.iter().all(Option::is_none)
    }
}

const fn rgb(hex: u32) -> Rgb {
    #[allow(clippy::cast_possible_truncation)] // masking extracts single bytes
    Rgb::new((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

/// Convert an [`Rgb`] into a terminal color.
#[must_use]
pub const fn color(c: Rgb) -> Color {
    Color::Rgb(c.r, c.g, c.b)
}

impl Theme {
    /// Deep navy with a blue → teal accent (default).
    pub const VAULT: Self = Self {
        name: "vault",
        bg: rgb(0x0b_1220),
        surface: rgb(0x0f_172a),
        raised: rgb(0x16_2036),
        overlay: rgb(0x13_1c33),
        border: rgb(0x2a_3754),
        text: rgb(0xe2_e8f0),
        muted: rgb(0x8b_98b0),
        accent: rgb(0x3b_82f6),
        accent2: rgb(0x2d_d4bf),
        success: rgb(0x34_d399),
        warning: rgb(0xfb_bf24),
        error: rgb(0xf8_7171),
        info: rgb(0x60_a5fa),
        special: rgb(0xc0_84fc),
        selection: rgb(0x1e_3a8a),
        native: NativeColors::NONE,
    };

    /// Near-black with a violet → pink accent.
    pub const MIDNIGHT: Self = Self {
        name: "midnight",
        bg: rgb(0x0a_0a10),
        surface: rgb(0x11_1118),
        raised: rgb(0x1a_1a24),
        overlay: rgb(0x16_1620),
        border: rgb(0x2e_2e40),
        text: rgb(0xe7_e5f0),
        muted: rgb(0x8f_8ca6),
        accent: rgb(0x8b_5cf6),
        accent2: rgb(0xec_4899),
        success: rgb(0x4a_de80),
        warning: rgb(0xfa_cc15),
        error: rgb(0xfb_7185),
        info: rgb(0x81_8cf8),
        special: rgb(0xf4_72b6),
        selection: rgb(0x3b_0764),
        native: NativeColors::NONE,
    };

    /// Dark slate with a cyan → violet accent.
    pub const AURORA: Self = Self {
        name: "aurora",
        bg: rgb(0x0b_1016),
        surface: rgb(0x10_1821),
        raised: rgb(0x17_222e),
        overlay: rgb(0x14_1e29),
        border: rgb(0x26_3746),
        text: rgb(0xe0_f2fe),
        muted: rgb(0x86_9bb0),
        accent: rgb(0x22_d3ee),
        accent2: rgb(0xa7_8bfa),
        success: rgb(0x6e_e7b7),
        warning: rgb(0xfd_e68a),
        error: rgb(0xfc_a5a5),
        info: rgb(0x7d_d3fc),
        special: rgb(0xd8_b4fe),
        selection: rgb(0x16_4e63),
        native: NativeColors::NONE,
    };

    /// Light theme.
    pub const PAPER: Self = Self {
        name: "paper",
        bg: rgb(0xf8_fafc),
        surface: rgb(0xff_ffff),
        raised: rgb(0xee_f2f7),
        overlay: rgb(0xff_ffff),
        border: rgb(0xcb_d5e1),
        text: rgb(0x0f_172a),
        muted: rgb(0x52_5f73),
        accent: rgb(0x1d_4ed8),
        accent2: rgb(0x0e_7490),
        success: rgb(0x15_803d),
        warning: rgb(0xa1_6207),
        error: rgb(0xb9_1c1c),
        info: rgb(0x1d_4ed8),
        special: rgb(0x7e_22ce),
        selection: rgb(0xdb_eafe),
        native: NativeColors::NONE,
    };

    /// Every built-in theme.
    pub const ALL: [Self; 4] = [Self::VAULT, Self::MIDNIGHT, Self::AURORA, Self::PAPER];

    /// Look up a theme by name (case-insensitive); defaults to [`Theme::VAULT`].
    #[must_use]
    pub fn by_name(name: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|t| t.name.eq_ignore_ascii_case(name.trim()))
            .unwrap_or(Self::VAULT)
    }

    /// The next theme in [`Theme::ALL`] (for cycling).
    #[must_use]
    pub fn next(self) -> Self {
        let i = Self::ALL
            .iter()
            .position(|t| t.name == self.name)
            .unwrap_or(0);
        Self::ALL[(i + 1) % Self::ALL.len()]
    }

    /// Body text on the canvas.
    #[must_use]
    pub const fn base(&self) -> Style {
        Style::new().fg(color(self.text)).bg(color(self.bg))
    }

    /// Body text on a panel.
    #[must_use]
    pub const fn panel(&self) -> Style {
        Style::new().fg(color(self.text)).bg(color(self.surface))
    }

    /// Body text on a raised surface.
    #[must_use]
    pub const fn raised(&self) -> Style {
        Style::new().fg(color(self.text)).bg(color(self.raised))
    }

    /// Body text on an overlay (modal).
    #[must_use]
    pub const fn overlay(&self) -> Style {
        Style::new().fg(color(self.text)).bg(color(self.overlay))
    }

    /// Plain foreground text (inherits background).
    #[must_use]
    pub const fn text(&self) -> Style {
        Style::new().fg(color(self.text))
    }

    /// Secondary text.
    #[must_use]
    pub const fn muted(&self) -> Style {
        Style::new().fg(color(self.muted))
    }

    /// Accent text.
    #[must_use]
    pub const fn accent(&self) -> Style {
        Style::new().fg(color(self.accent))
    }

    /// Bold accent text.
    #[must_use]
    pub const fn title(&self) -> Style {
        Style::new()
            .fg(color(self.accent))
            .add_modifier(Modifier::BOLD)
    }

    /// Borders.
    #[must_use]
    pub const fn border(&self) -> Style {
        Style::new().fg(color(self.border))
    }

    /// Focused borders.
    #[must_use]
    pub const fn border_focused(&self) -> Style {
        Style::new()
            .fg(color(self.accent))
            .add_modifier(Modifier::BOLD)
    }

    /// A selected row.
    #[must_use]
    pub const fn selected(&self) -> Style {
        Style::new()
            .fg(color(self.text))
            .bg(color(self.selection))
            .add_modifier(Modifier::BOLD)
    }

    /// The color of a tone.
    #[must_use]
    pub const fn tone(&self, tone: Tone) -> Rgb {
        match tone {
            Tone::Success => self.success,
            Tone::Warning => self.warning,
            Tone::Error => self.error,
            Tone::Info => self.info,
            Tone::Special => self.special,
            Tone::Muted => self.muted,
        }
    }

    /// Text in a tone.
    #[must_use]
    pub const fn tone_text(&self, tone: Tone) -> Style {
        Style::new().fg(color(self.tone(tone)))
    }

    /// A filled badge (pill) in a tone: dark text on the tone color.
    #[must_use]
    pub const fn badge(&self, tone: Tone) -> Style {
        Style::new()
            .fg(color(self.bg))
            .bg(color(self.tone(tone)))
            .add_modifier(Modifier::BOLD)
    }

    /// Keyboard key caps in hints and help.
    #[must_use]
    pub const fn key(&self) -> Style {
        Style::new()
            .fg(color(self.accent2))
            .bg(color(self.raised))
            .add_modifier(Modifier::BOLD)
    }

    /// The log view's level colors (see [`LogColors`]).
    #[must_use]
    pub fn log_colors(&self) -> LogColors {
        let panels = [self.bg, self.surface, self.raised];
        let legible = |c: Rgb| bcode::legible(c, &panels, 4.5);
        LogColors {
            levels: [
                legible(self.muted),
                legible(self.info),
                legible(self.success),
                legible(self.warning),
                legible(self.error),
                legible(self.error),
            ],
            fatal_on: bcode::legible(self.bg, &[self.error], 4.5),
            error_text: legible(bcode::mix(self.text, self.error, 0.7)),
            warn_text: legible(bcode::mix(self.text, self.warning, 0.35)),
        }
    }

    /// The accent gradient.
    #[must_use]
    pub const fn gradient(&self) -> ColorGradient {
        ColorGradient::new(self.accent, self.accent2)
    }

    /// Text rendered with the accent gradient.
    #[must_use]
    pub fn gradient_text(&self, text: &str, base: Style) -> Line {
        gradient_line(text, self.gradient(), base)
    }

    /// The accent gradient sampled at `position` of `span` (for bars and borders).
    #[must_use]
    pub fn gradient_at(&self, position: u64, span: u64) -> Color {
        let c = self.gradient().sample(position, span.max(1));
        color(c)
    }
}

impl Default for Theme {
    fn default() -> Self {
        Self::VAULT
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn luminance(c: Rgb) -> f64 {
        let channel = |v: u8| {
            let v = f64::from(v) / 255.0;
            if v <= 0.039_28 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126f64.mul_add(
            channel(c.r),
            0.7152f64.mul_add(channel(c.g), 0.0722 * channel(c.b)),
        )
    }

    fn contrast(a: Rgb, b: Rgb) -> f64 {
        let (la, lb) = (luminance(a), luminance(b));
        let (hi, lo) = if la > lb { (la, lb) } else { (lb, la) };
        (hi + 0.05) / (lo + 0.05)
    }

    #[test]
    fn themes_meet_contrast() {
        for theme in Theme::ALL {
            for surface in [theme.bg, theme.surface, theme.raised, theme.overlay] {
                assert!(
                    contrast(theme.text, surface) >= 4.5,
                    "{}: body text contrast {:.2}",
                    theme.name,
                    contrast(theme.text, surface)
                );
                assert!(
                    contrast(theme.muted, surface) >= 3.0,
                    "{}: muted contrast {:.2}",
                    theme.name,
                    contrast(theme.muted, surface)
                );
            }
            assert!(
                contrast(theme.text, theme.selection) >= 4.5,
                "{}: selection",
                theme.name
            );
            log_colors_are_legible(&theme, theme.name);
        }
    }

    /// Every log color reads at 4.5:1 on the panels (a fatal badge's text
    /// on the error color).
    pub fn log_colors_are_legible(theme: &Theme, name: &str) {
        let colors = theme.log_colors();
        for surface in [theme.bg, theme.surface, theme.raised] {
            for (i, c) in colors
                .levels
                .iter()
                .chain([&colors.error_text, &colors.warn_text])
                .enumerate()
            {
                assert!(
                    contrast(*c, surface) >= 4.49,
                    "{name}: log color {i} {:.2}",
                    contrast(*c, surface)
                );
            }
        }
        assert!(
            contrast(colors.fatal_on, theme.error) >= 4.49,
            "{name}: fatal badge {:.2}",
            contrast(colors.fatal_on, theme.error)
        );
    }

    #[test]
    fn lookup_and_cycle() {
        assert_eq!(Theme::by_name("AURORA").name, "aurora");
        assert_eq!(Theme::by_name("nope").name, "vault");
        assert_eq!(Theme::PAPER.next().name, "vault");
    }
}
