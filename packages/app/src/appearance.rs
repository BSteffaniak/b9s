// Copied from bdag (packages/app/src/appearance.rs); keep in sync until the shared shell is extracted.
//! b9s's appearance: bcode's theme catalog, and a live picker.
//!
//! b9s presents the palette and profile bcode's appearance model resolves
//! for it, with the precedence bcode's own apps use (highest first):
//!
//! * a palette pinned by b9s's config (`theme = "…"`);
//! * b9s's own choice, saved by its picker in bcode's user state
//!   (`[apps.b9s.theme]`);
//! * bcode's saved choice;
//! * bcode's configured `[tui.theme]`.
//!
//! The catalog is bcode's (bundled palettes and profiles, the user's theme
//! files) plus b9s's own four themes as `b9s-*` palettes, written where
//! discovery reads them.
//!
//! The picker ([`AppPicker`], shared with bcode's apps) restyles the whole UI
//! as the cursor moves; `enter` saves b9s's choice (or, on Follow Bcode,
//! removes it), `esc` restores what was presented. Contrast edits are saved
//! per theme, shared with bcode and its other apps. A watcher restyles when
//! configuration, the saved choices or theme files change, except while the
//! picker previews.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use b9s_theme::Theme;
use bcode_config_layers::user_state::{
    SavedAppAppearance, SavedTuiAppearance, default_tui_state_path_with_environment,
    load_saved_theme_overrides, save_app_tui_appearance, update_theme_override,
};
use bcode_config_layers::{ConfigEnvironment, ConfigLoadOverrides, ProcessConfigEnvironment};
use bcode_tui_theme::appearance::{
    AppearanceResolution, AppearanceSources, AppearanceWatcher, SavedAppearance, ThemePreferences,
};
use bcode_tui_theme::picker::LiveAppearance;
use bcode_tui_theme::picker::app::{AppContrastOutcome, AppPicker};
use bcode_tui_theme::picker::contrast::{ContrastKey, ContrastRow};
use bmux_tui::capabilities::{TerminalBackground, TerminalCapabilities};

use bmux_tui_runtime::Update;

use crate::msg::Msg;
use crate::state::{App, Modal};

/// b9s's name in bcode's user state (`[apps.b9s.theme]`).
pub const APPEARANCE_APP: &str = "b9s";

/// How often the watcher checks the appearance inputs.
const WATCH_INTERVAL: Duration = Duration::from_millis(750);

/// What the theme is resolved from, and the appearance presented.
#[derive(Debug, Clone)]
pub struct Appearance {
    /// The sources the presented theme came from.
    pub sources: AppearanceSources,
    /// The presented appearance, shared with the watcher.
    pub live: Arc<LiveAppearance>,
    /// bcode's user state file, where choices are saved.
    pub state_file: PathBuf,
    /// b9s's config (for re-reading the pin).
    pub pinned: Option<String>,
    /// Problems found while loading.
    pub diagnostics: Vec<String>,
    /// The terminal's own background is light (themes that leave colors to
    /// the terminal start from a light base).
    pub light: bool,
}

impl Appearance {
    /// Load the appearance inputs for b9s's config.
    #[must_use]
    pub fn load(theme_pin: Option<&str>) -> Self {
        let sources = sources(theme_pin, &ProcessConfigEnvironment);
        let background = TerminalCapabilities::detect().background;
        let resolution = sources.0.resolve(background);
        Self {
            light: background == TerminalBackground::Light,
            live: Arc::new(LiveAppearance::new(resolution)),
            state_file: default_tui_state_path_with_environment(&ProcessConfigEnvironment),
            pinned: theme_pin.map(str::to_owned),
            sources: sources.0,
            diagnostics: sources.1,
        }
    }

    /// Appearance from given sources (tests, or a host that resolved them).
    #[must_use]
    pub fn with_sources(sources: AppearanceSources, state_file: PathBuf) -> Self {
        let resolution = sources.resolve(TerminalBackground::Unknown);
        Self {
            light: false,
            live: Arc::new(LiveAppearance::new(resolution)),
            state_file,
            pinned: None,
            sources,
            diagnostics: Vec::new(),
        }
    }

    /// The theme for the presented appearance.
    #[must_use]
    pub fn theme(&self) -> Theme {
        theme_of(&self.live.current(), self.light)
    }

    /// Restyle on changes while b9s runs; `notify` is called (from the
    /// watcher's thread) when a new appearance is ready to present.
    #[must_use]
    pub fn watch(&self, notify: impl Fn() + Send + 'static) -> AppearanceWatcher {
        let live = Arc::clone(&self.live);
        let pin = self.pinned.clone();
        AppearanceWatcher::spawn(
            self.sources.clone(),
            TerminalCapabilities::detect().background,
            WATCH_INTERVAL,
            move || sources(pin.as_deref(), &ProcessConfigEnvironment).0,
            move |resolution| {
                if live.offer(resolution, |_| {}) {
                    notify();
                }
            },
        )
    }
}

/// b9s's colors for a resolution (b9s's default when it does not resolve),
/// on a terminal whose background is light or not.
#[must_use]
pub fn theme_of(resolution: &AppearanceResolution, light: bool) -> Theme {
    resolution
        .resolved
        .as_ref()
        .map_or(Theme::VAULT, |r| Theme::from_definition_on(r, light))
}

/// Where b9s writes its own palettes for discovery.
fn palette_dir() -> Option<PathBuf> {
    b9s_config::state_dir().map(|dir| dir.join("palettes"))
}

/// Write b9s's palettes where discovery finds them (only when changed).
fn install_palettes(dir: &Path) -> Result<(), std::io::Error> {
    std::fs::create_dir_all(dir)?;
    for (id, text) in b9s_theme::bcode::builtin_palettes() {
        let path = dir.join(format!("{id}.toml"));
        if std::fs::read_to_string(&path).ok().as_deref() != Some(text.as_str()) {
            std::fs::write(&path, text)?;
        }
    }
    Ok(())
}

fn user_config_home(environment: &impl ConfigEnvironment) -> PathBuf {
    if let Some(home) = environment.var_os("XDG_CONFIG_HOME") {
        return PathBuf::from(home);
    }
    if let Some(home) = environment.var_os("HOME") {
        return PathBuf::from(home).join(".config");
    }
    std::env::temp_dir()
}

/// The appearance sources: bcode's `[tui.theme]`, the saved choices, b9s's
/// palettes, and b9s's pin. Returns diagnostics alongside.
fn sources(
    theme_pin: Option<&str>,
    environment: &impl ConfigEnvironment,
) -> (AppearanceSources, Vec<String>) {
    let mut diagnostics = Vec::new();
    let start = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let candidates =
        bcode_config_layers::default_config_paths_from_with_environment(&start, environment);
    let mut configured = ThemePreferences::default();
    match bcode_config_layers::load_layered_from_paths(
        &candidates,
        &ConfigLoadOverrides::from_config_environment_with_cli(environment, None, None),
        toml::Table::new(),
    ) {
        Ok(layered) => {
            if let Some(theme) = layered.value.get("tui").and_then(|tui| tui.get("theme")) {
                match ThemePreferences::from_toml(theme) {
                    Ok(theme) => configured = theme,
                    Err(error) => diagnostics.push(format!("bcode tui.theme: {error}")),
                }
            }
        }
        Err(error) => diagnostics.push(format!("bcode configuration not read: {error}")),
    }
    if let Some(dir) = palette_dir() {
        match install_palettes(&dir) {
            Ok(()) => configured.paths.push(dir),
            Err(error) => diagnostics.push(format!("b9s palettes not installed: {error}")),
        }
    }
    let state = default_tui_state_path_with_environment(environment);
    let saved = |s: SavedTuiAppearance| SavedAppearance {
        theme: s.theme,
        profile: s.profile,
    };
    let (bcode_saved, app_saved) = match SavedAppAppearance::load(&state, APPEARANCE_APP) {
        Ok(loaded) => (saved(loaded.bcode), loaded.app.map(saved)),
        Err(error) => {
            diagnostics.push(format!("saved appearance not read: {error}"));
            (SavedAppearance::default(), None)
        }
    };
    match load_saved_theme_overrides(&state) {
        Ok(overrides) => configured.contrast.apply_saved(&overrides),
        Err(error) => diagnostics.push(format!("saved contrast not read: {error}")),
    }
    let theme_pinned_by = theme_pin.map(|name| {
        configured.name = b9s_theme::bcode::palette_id(name);
        "b9s config: theme".to_owned()
    });
    let mut watched_files = candidates;
    watched_files.push(state);
    if let Ok(user) = b9s_config::user_config_path() {
        watched_files.push(user);
    }
    (
        AppearanceSources {
            configured,
            saved: bcode_saved,
            app_saved,
            watched_files,
            user_config_dir: user_config_home(environment).join("bcode"),
            project_root: start,
            theme_pinned_by,
            profile_pinned_by: None,
        },
        diagnostics,
    )
}

/// The picker as it is open.
#[derive(Debug, Clone)]
pub struct Picker {
    /// The shared picker model.
    pub model: AppPicker,
    /// A save failed.
    pub error: Option<String>,
}

impl App {
    /// Present an appearance.
    fn present(&mut self, resolution: &AppearanceResolution) {
        self.theme = theme_of(
            resolution,
            self.appearance.as_ref().is_some_and(|a| a.light),
        );
    }

    /// The watcher has a new appearance: present it unless the picker previews.
    pub fn appearance_changed(&mut self) -> Update<Msg> {
        let Some(appearance) = &self.appearance else {
            return Update::none();
        };
        if appearance.live.is_previewing() {
            return Update::none();
        }
        let current = appearance.live.current();
        self.present(&current);
        Update::redraw()
    }

    /// Open the appearance picker.
    pub fn open_appearance(&mut self) -> Update<Msg> {
        let Some(appearance) = &self.appearance else {
            self.toast(
                b9s_theme::Tone::Info,
                "Appearance comes from bcode's themes; none were loaded",
            );
            return Update::redraw();
        };
        let model = AppPicker::open(APPEARANCE_APP, &appearance.live, |path| {
            path.display().to_string()
        });
        self.modal = Some(Modal::Appearance(Box::new(Picker { model, error: None })));
        Update::redraw()
    }

    /// Move the picker's cursor, or the focused contrast row.
    pub(crate) fn appearance_menu_step(&mut self, delta: isize) -> Update<Msg> {
        let Some(live) = self.appearance.as_ref().map(|a| Arc::clone(&a.live)) else {
            return Update::none();
        };
        let Some(Modal::Appearance(picker)) = self.modal.as_mut() else {
            return Update::none();
        };
        if picker.model.contrast().focus().is_some() && delta.abs() == 1 {
            let key = if delta < 0 {
                ContrastKey::Up
            } else {
                ContrastKey::Down
            };
            if let AppContrastOutcome::Preview(preview) = picker.model.contrast_key(key, &live) {
                self.present(&preview);
            }
            return Update::redraw();
        }
        if let Some(preview) = picker.model.step(delta, &live) {
            self.present(&preview);
        }
        Update::redraw()
    }

    /// Close the picker, restoring what was presented.
    pub(crate) fn cancel_appearance(&mut self) -> Update<Msg> {
        let Some(live) = self.appearance.as_ref().map(|a| Arc::clone(&a.live)) else {
            self.modal = None;
            return Update::redraw();
        };
        let Some(Modal::Appearance(picker)) = self.modal.as_mut() else {
            return Update::none();
        };
        let restored = picker.model.cancel(&live, |_| {});
        self.modal = None;
        self.present(&restored);
        Update::redraw()
    }

    /// The picker's own actions: follow Bcode, and the contrast controls.
    pub(crate) fn appearance_action(&mut self, action: crate::keymap::Action) -> Update<Msg> {
        use crate::keymap::Action;
        let Some(live) = self.appearance.as_ref().map(|a| Arc::clone(&a.live)) else {
            return Update::none();
        };
        let Some(Modal::Appearance(picker)) = self.modal.as_mut() else {
            return Update::none();
        };
        let key = match action {
            Action::FollowBcode => {
                if let Some(preview) = picker.model.select(0, &live) {
                    self.present(&preview);
                }
                return Update::redraw();
            }
            Action::ContrastNext => ContrastKey::Next,
            Action::ContrastPrevious => ContrastKey::Previous,
            // Adjusting needs a focused control.
            _ if picker.model.contrast().focus().is_none() => return Update::none(),
            Action::ContrastLower => ContrastKey::Lower,
            Action::ContrastRaise => ContrastKey::Raise,
            Action::ContrastReset => ContrastKey::Reset,
            _ => return Update::none(),
        };
        if let AppContrastOutcome::Preview(preview) = picker.model.contrast_key(key, &live) {
            self.present(&preview);
        }
        Update::redraw()
    }

    /// Preview the picker row at `row` (a click); `apply` saves it too.
    pub fn appearance_pick(&mut self, row: usize, apply: bool) -> Update<Msg> {
        let Some(live) = self.appearance.as_ref().map(|a| Arc::clone(&a.live)) else {
            return Update::none();
        };
        let Some(Modal::Appearance(picker)) = self.modal.as_mut() else {
            return Update::none();
        };
        picker.model.focus_contrast(None);
        if let Some(preview) = picker.model.select(row, &live) {
            self.present(&preview);
        }
        if apply {
            return self.apply_appearance();
        }
        Update::redraw()
    }

    /// A click (focus) or wheel notch (step) on a contrast row.
    pub fn appearance_contrast(&mut self, row: ContrastRow, step: Option<bool>) -> Update<Msg> {
        let Some(live) = self.appearance.as_ref().map(|a| Arc::clone(&a.live)) else {
            return Update::none();
        };
        let Some(Modal::Appearance(picker)) = self.modal.as_mut() else {
            return Update::none();
        };
        match step {
            None => {
                picker.model.focus_contrast(Some(row));
            }
            Some(raise) => {
                if let Some(preview) = picker.model.step_contrast(row, raise, &live) {
                    self.present(&preview);
                }
            }
        }
        Update::redraw()
    }

    /// Step the picker's cursor (the wheel).
    pub fn appearance_step(&mut self, delta: isize) -> Update<Msg> {
        let Some(live) = self.appearance.as_ref().map(|a| Arc::clone(&a.live)) else {
            return Update::none();
        };
        let Some(Modal::Appearance(picker)) = self.modal.as_mut() else {
            return Update::none();
        };
        if let Some(preview) = picker.model.step(delta, &live) {
            self.present(&preview);
        }
        Update::redraw()
    }

    /// Save the previewed choice and close the picker.
    pub(crate) fn apply_appearance(&mut self) -> Update<Msg> {
        let Some((live, state_file)) = self
            .appearance
            .as_ref()
            .map(|a| (Arc::clone(&a.live), a.state_file.clone()))
        else {
            return Update::none();
        };
        let Some(Modal::Appearance(picker)) = self.modal.as_mut() else {
            return Update::none();
        };
        let saved = picker.model.apply(
            &live,
            |edits| {
                edits.iter().try_for_each(|(theme, edits)| {
                    update_theme_override(&state_file, theme, |prior| edits.saved_over(prior))
                })
            },
            |own| {
                let own = own.map(|own| SavedTuiAppearance {
                    theme: own.theme.clone(),
                    profile: own.profile.clone(),
                });
                save_app_tui_appearance(&state_file, APPEARANCE_APP, own.as_ref())
            },
            |_| {},
        );
        match saved {
            Ok(applied) => {
                self.modal = None;
                self.present(&applied);
                self.toast(
                    b9s_theme::Tone::Success,
                    format!("Appearance: {}", self.theme.name),
                );
            }
            Err(error) => {
                let current = live.current();
                self.present(&current);
                let model =
                    AppPicker::open(APPEARANCE_APP, &live, |path| path.display().to_string());
                self.modal = Some(Modal::Appearance(Box::new(Picker {
                    model,
                    error: Some(format!("could not save the appearance: {error}")),
                })));
            }
        }
        Update::redraw()
    }
}
