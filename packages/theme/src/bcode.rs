//! b9s's colors from bcode themes.
//!
//! b9s shares bcode's theme catalog (its bundled palettes and profiles,
//! the user's theme files), so a palette chosen anywhere looks the same here.
//! [`Theme::from_definition`] reads a resolved theme's semantic roles
//! (`canvas`, `surface.*`, `text.*`, `border.*`, `selection.active`,
//! `state.*`, and the `accent` palette color) into b9s's handful of colors,
//! then lifts any text color that would fall below b9s's contrast floor on
//! the surfaces it is drawn on, so every palette stays legible.
//!
//! b9s's own four themes ship as palettes too ([`builtin_palettes`]); they
//! are written as theme files where b9s's appearance loading points
//! discovery, with ids prefixed `b9s-` so they never shadow bcode's.

use std::collections::BTreeSet;
use std::sync::{Mutex, OnceLock};

use bcode_tui_theme::definition::ResolvedThemeDefinition;
use bmux_color::Rgb;
use bmux_tui::style::{Color, Style};

use crate::{NativeColors, Theme};

/// Minimum contrast of body text on every surface.
pub const TEXT_CONTRAST: f64 = 4.5;
/// Minimum contrast of secondary text on every surface.
pub const MUTED_CONTRAST: f64 = 3.0;

/// Id prefix of b9s's own palettes in the catalog.
pub const PALETTE_PREFIX: &str = "b9s-";

/// A `'static` copy of a theme name (names come from a bounded catalog).
fn intern(name: &str) -> &'static str {
    static NAMES: OnceLock<Mutex<BTreeSet<&'static str>>> = OnceLock::new();
    let mut names = NAMES
        .get_or_init(|| Mutex::new(BTreeSet::new()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(existing) = names.get(name) {
        return existing;
    }
    let leaked: &'static str = Box::leak(name.to_owned().into_boxed_str());
    names.insert(leaked);
    leaked
}

/// An RGB value for a terminal color: ANSI colors take their usual xterm
/// values, `Default` takes `fallback`.
#[must_use]
pub const fn rgb_of(color: Color, fallback: Rgb) -> Rgb {
    let (r, g, b) = match color {
        Color::Rgb(r, g, b) => (r, g, b),
        Color::Black => (0, 0, 0),
        Color::Red => (205, 49, 49),
        Color::Green => (13, 188, 121),
        Color::Yellow => (229, 229, 16),
        Color::Blue => (36, 114, 200),
        Color::Magenta => (188, 63, 188),
        Color::Cyan => (17, 168, 205),
        Color::White => (229, 229, 229),
        Color::BrightBlack => (102, 102, 102),
        Color::BrightRed => (241, 76, 76),
        Color::BrightGreen => (35, 209, 139),
        Color::BrightYellow => (245, 245, 67),
        Color::BrightBlue => (59, 142, 234),
        Color::BrightMagenta => (214, 112, 214),
        Color::BrightCyan => (41, 184, 219),
        Color::BrightWhite => (255, 255, 255),
        Color::Indexed(i) => return indexed(i, fallback),
        Color::Default => return fallback,
    };
    Rgb::new(r, g, b)
}

/// One channel of the xterm 6×6×6 color cube.
const fn cube_level(v: u8) -> u8 {
    if v == 0 { 0 } else { 55 + v * 40 }
}

/// The xterm 256-color palette.
const fn indexed(i: u8, fallback: Rgb) -> Rgb {
    match i {
        16..=231 => {
            let i = i - 16;
            Rgb::new(
                cube_level(i / 36),
                cube_level((i / 6) % 6),
                cube_level(i % 6),
            )
        }
        232..=255 => {
            let v = 8 + (i - 232) * 10;
            Rgb::new(v, v, v)
        }
        _ => fallback,
    }
}

/// Blend `a` toward `b` by `t` (0 = a, 1 = b).
#[must_use]
pub fn mix(a: Rgb, b: Rgb, t: f64) -> Rgb {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // clamped to 0..=255
    let ch = |x: u8, y: u8| -> u8 {
        (f64::from(y) - f64::from(x))
            .mul_add(t, f64::from(x))
            .round()
            .clamp(0.0, 255.0) as u8
    };
    Rgb::new(ch(a.r, b.r), ch(a.g, b.g), ch(a.b, b.b))
}

/// WCAG contrast ratio.
#[must_use]
pub fn contrast(a: Rgb, b: Rgb) -> f64 {
    a.contrast_ratio(b)
}

/// `fg`, moved toward white or black (whichever its backgrounds allow) until
/// it reaches `minimum` against every background.
pub(crate) fn legible(fg: Rgb, backgrounds: &[Rgb], minimum: f64) -> Rgb {
    let worst = |c: Rgb| {
        backgrounds
            .iter()
            .map(|b| contrast(c, *b))
            .fold(f64::INFINITY, f64::min)
    };
    if worst(fg) >= minimum {
        return fg;
    }
    let white = Rgb::new(255, 255, 255);
    let black = Rgb::new(0, 0, 0);
    let target = if worst(white) >= worst(black) {
        white
    } else {
        black
    };
    // Twenty small steps keep the hue as long as possible.
    for step in 1..=20 {
        let candidate = mix(fg, target, f64::from(step) / 20.0);
        if worst(candidate) >= minimum {
            return candidate;
        }
    }
    target
}

impl Theme {
    /// b9s's colors for a resolved bcode theme.
    #[must_use]
    pub fn from_definition(theme: &ResolvedThemeDefinition) -> Self {
        Self::from_definition_on(theme, false)
    }

    /// Like [`Self::from_definition`], for a terminal whose own background
    /// is light (`light`) or dark: colors a theme leaves to the terminal
    /// start from a light or dark base, and are recorded in
    /// [`Self::native`] so output can use the terminal's colors exactly.
    #[must_use]
    #[allow(clippy::too_many_lines)] // one semantic role after another
    pub fn from_definition_on(theme: &ResolvedThemeDefinition, light: bool) -> Self {
        let fallback = if light { Self::PAPER } else { Self::VAULT };
        let fg = |role: &str| theme.style(role).and_then(|s: Style| s.fg);
        let bg = |role: &str| theme.style(role).and_then(|s: Style| s.bg);
        let palette = |name: &str| theme.color(name);
        let rgb = |c: Option<Color>, f: Rgb| c.map_or(f, |c| rgb_of(c, f));

        let canvas = rgb(bg("canvas").or_else(|| palette("background")), fallback.bg);
        let dark = canvas.relative_luminance() < 0.4;
        let lift = |t: f64| {
            if dark {
                mix(canvas, Rgb::new(255, 255, 255), t)
            } else {
                mix(canvas, Rgb::new(0, 0, 0), t)
            }
        };
        // Panels are drawn in the canvas color; the palette's surface is
        // what b9s raises (header, cards, unfocused selection).
        let raised = rgb(
            bg("surface.raised")
                .or_else(|| palette("surface"))
                .filter(|c| rgb_of(*c, canvas) != canvas),
            lift(0.07),
        );
        let overlay = rgb(bg("surface.overlay"), lift(0.05));
        let text = rgb(
            fg("text.primary").or_else(|| palette("text")),
            fallback.text,
        );
        let muted = rgb(
            fg("text.muted").or_else(|| palette("comment")),
            mix(text, canvas, 0.45),
        );
        let info = rgb(fg("state.info").or_else(|| palette("info")), fallback.info);
        let accent = rgb(palette("accent").or_else(|| fg("border.focused")), info);
        let accent2 = rgb(
            palette("cyan")
                .or_else(|| palette("magenta"))
                .filter(|c| rgb_of(*c, accent) != accent),
            mix(accent, rgb(palette("magenta"), fallback.special), 0.6),
        );
        let selection = rgb(
            bg("selection.active").or_else(|| palette("selection")),
            mix(canvas, accent, 0.3),
        );
        let surfaces = [canvas, raised, overlay];
        let text = legible(text, &[canvas, raised, overlay], TEXT_CONTRAST);
        // A selection the text cannot be read on moves toward the canvas.
        let selection = (0..=20)
            .map(|step| mix(selection, canvas, f64::from(step) / 20.0))
            .find(|s| contrast(text, *s) >= TEXT_CONTRAST)
            .unwrap_or(canvas);
        let mut out = Self {
            name: intern(&theme.id),
            bg: canvas,
            surface: canvas,
            raised,
            overlay,
            border: rgb(
                fg("border.default").or_else(|| palette("border")),
                mix(canvas, text, 0.2),
            ),
            text,
            muted: legible(muted, &surfaces, MUTED_CONTRAST),
            accent,
            accent2,
            success: rgb(
                fg("state.success").or_else(|| palette("success")),
                fallback.success,
            ),
            warning: rgb(
                fg("state.warning").or_else(|| palette("warning")),
                fallback.warning,
            ),
            error: rgb(
                fg("state.error").or_else(|| palette("error")),
                fallback.error,
            ),
            info,
            special: rgb(palette("magenta"), fallback.special),
            selection,
            native: NativeColors::NONE,
        };
        // Colors the theme leaves to the terminal: record what each stands
        // for, unless contrast fixes changed it.
        let mut native = NativeColors::NONE;
        let roles: [(Option<Color>, Rgb); 10] = [
            (bg("canvas").or_else(|| palette("background")), out.bg),
            (fg("text.primary").or_else(|| palette("text")), out.text),
            (fg("text.muted").or_else(|| palette("comment")), out.muted),
            (
                fg("border.default").or_else(|| palette("border")),
                out.border,
            ),
            (
                palette("accent").or_else(|| fg("border.focused")),
                out.accent,
            ),
            (fg("state.info").or_else(|| palette("info")), out.info),
            (
                fg("state.success").or_else(|| palette("success")),
                out.success,
            ),
            (
                fg("state.warning").or_else(|| palette("warning")),
                out.warning,
            ),
            (fg("state.error").or_else(|| palette("error")), out.error),
            (palette("magenta"), out.special),
        ];
        for (source, rgb) in roles {
            if let Some(c) = source.filter(|c| !matches!(c, Color::Rgb(..)))
                && rgb_of(c, rgb) == rgb
            {
                native.insert(rgb, c);
            }
        }
        out.native = native;
        out
    }
}

/// b9s's own themes as bcode palette files: `(id, file text)`.
#[must_use]
pub fn builtin_palettes() -> Vec<(String, String)> {
    Theme::ALL
        .iter()
        .map(|theme| {
            let id = format!("{PALETTE_PREFIX}{}", theme.name);
            let hex = |c: Rgb| c.to_hex();
            let mut display = theme.name.to_owned();
            if let Some(first) = display.get_mut(0..1) {
                first.make_ascii_uppercase();
            }
            let text = format!(
                r#"# b9s's {name} theme, as a bcode palette.
display_name   = "b9s {display}"
extends        = ["seeded-base"]
id             = "{id}"
schema_version = 2

[palette]
background     = "{bg}"
surface        = "{surface}"
text           = "{text}"
comment        = "{muted}"
accent         = "{accent}"
cyan           = "{accent2}"
blue           = "{info}"
magenta        = "{special}"
green          = "{success}"
yellow         = "{warning}"
orange         = "{warning}"
red            = "{error}"
info           = "{info}"
success        = "{success}"
warning        = "{warning}"
error          = "{error}"
border         = "{border}"
border_focused = "{accent}"
selection      = "{selection}"
line_highlight = "{raised}"
gutter         = "{border}"
diff_add       = "{success}"
diff_remove    = "{error}"
"#,
                name = theme.name,
                bg = hex(theme.bg),
                surface = hex(theme.surface),
                text = hex(theme.text),
                muted = hex(theme.muted),
                accent = hex(theme.accent),
                accent2 = hex(theme.accent2),
                info = hex(theme.info),
                special = hex(theme.special),
                success = hex(theme.success),
                warning = hex(theme.warning),
                error = hex(theme.error),
                border = hex(theme.border),
                selection = hex(theme.selection),
                raised = hex(theme.raised),
            );
            (id, text)
        })
        .collect()
}

/// The catalog id for a name written in b9s's config: b9s's old theme
/// names (`vault`) become their palettes (`b9s-vault`); anything else is a
/// catalog id as given.
#[must_use]
pub fn palette_id(name: &str) -> String {
    let name = name.trim();
    if Theme::ALL.iter().any(|t| t.name.eq_ignore_ascii_case(name)) {
        format!("{PALETTE_PREFIX}{}", name.to_ascii_lowercase())
    } else {
        name.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use bcode_tui_theme::appearance::AppearanceSources;
    use bcode_tui_theme::definition::ThemeKind;
    use bmux_tui::capabilities::TerminalBackground;

    use super::*;

    /// Resolve `palette` from bcode's catalog plus b9s's palettes in `dir`.
    fn resolve(dir: &std::path::Path, palette: &str) -> (Theme, Vec<String>) {
        let mut sources = AppearanceSources {
            user_config_dir: dir.join("config"),
            project_root: dir.join("project"),
            ..AppearanceSources::default()
        };
        sources.configured.paths = vec![dir.join("palettes")];
        sources.saved.theme = Some(palette.to_owned());
        let resolution = sources.resolve(TerminalBackground::Unknown);
        let ids = resolution
            .catalog
            .definitions()
            .filter(|d| d.kind() == ThemeKind::Theme)
            .map(|d| d.id().to_owned())
            .collect();
        let theme = Theme::from_definition(resolution.resolved.as_ref().expect(palette));
        (theme, ids)
    }

    /// A directory under the system temp dir, removed on drop.
    struct TempDir(std::path::PathBuf);

    impl TempDir {
        fn new() -> Self {
            use std::sync::atomic::{AtomicU64, Ordering};
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "b9s-theme-test-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &std::path::Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn write_palettes(dir: &std::path::Path) {
        let palettes = dir.join("palettes");
        std::fs::create_dir_all(&palettes).unwrap();
        for (id, text) in builtin_palettes() {
            std::fs::write(palettes.join(format!("{id}.toml")), text).unwrap();
        }
    }

    #[test]
    fn every_palette_is_legible_in_b9s() {
        let dir = TempDir::new();
        write_palettes(dir.path());
        let (_, ids) = resolve(dir.path(), "b9s-vault");
        assert!(ids.iter().any(|id| id == "b9s-vault"), "{ids:?}");
        assert!(ids.iter().any(|id| id == "nord"), "{ids:?}");
        assert!(ids.len() > 40, "{}", ids.len());
        for id in &ids {
            let (theme, _) = resolve(dir.path(), id);
            for surface in [theme.bg, theme.surface, theme.raised, theme.overlay] {
                assert!(
                    contrast(theme.text, surface) >= TEXT_CONTRAST - 0.01,
                    "{id}: body text {:.2}",
                    contrast(theme.text, surface)
                );
                assert!(
                    contrast(theme.muted, surface) >= MUTED_CONTRAST - 0.01,
                    "{id}: muted {:.2}",
                    contrast(theme.muted, surface)
                );
            }
            assert!(
                contrast(theme.text, theme.selection) >= TEXT_CONTRAST - 0.01,
                "{id}: selection"
            );
            crate::tests::log_colors_are_legible(&theme, id);
        }
    }

    #[test]
    fn b9s_palettes_round_trip() {
        let dir = TempDir::new();
        write_palettes(dir.path());
        let (vault, _) = resolve(dir.path(), "b9s-vault");
        assert_eq!(vault.name, "b9s-vault");
        assert_eq!(vault.bg, Theme::VAULT.bg);
        assert_eq!(vault.text, Theme::VAULT.text);
        assert_eq!(vault.accent, Theme::VAULT.accent);
        assert_eq!(vault.error, Theme::VAULT.error);
        assert_eq!(palette_id("Vault"), "b9s-vault");
        assert_eq!(palette_id("nord"), "nord");
    }

    #[test]
    fn ansi_colors_map_to_rgb() {
        let f = Rgb::new(1, 2, 3);
        assert_eq!(rgb_of(Color::Default, f), f);
        assert_eq!(rgb_of(Color::Indexed(16), f), Rgb::new(0, 0, 0));
        assert_eq!(rgb_of(Color::Indexed(231), f), Rgb::new(255, 255, 255));
        assert_eq!(rgb_of(Color::Indexed(232), f), Rgb::new(8, 8, 8));
    }

    #[test]
    fn terminal_native_records_the_terminal_colors() {
        let dir = TempDir::new();
        write_palettes(dir.path());
        let (theme, _) = resolve(dir.path(), "terminal-native");
        assert_eq!(theme.native.get(theme.bg), Some(Color::Default));
        assert_eq!(theme.native.get(theme.error), Some(Color::Red));
        // b9s's own palettes are exact.
        let (vault, _) = resolve(dir.path(), "b9s-vault");
        assert!(vault.native.is_empty());
    }
}
