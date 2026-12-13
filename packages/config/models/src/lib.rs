#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

//! Configuration types for `b9s`. Pure data: no I/O.
//!
//! Clusters, users and contexts come from the kubeconfig; b9s's own
//! configuration only adds what kubectl has no place for: which contexts are
//! protected or read-only, aliases, user commands, keys, UI settings and
//! saved filters.

pub mod filters;

pub use filters::{DeclaredFilters, FilterScreen, SavedFilter};
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// The whole configuration (after merging every source).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// The context opened when none is given (else the kubeconfig's
    /// `current-context`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_context: Option<String>,
    /// Settings per kubeconfig context, by context name.
    pub context: BTreeMap<String, ContextSettings>,
    /// Color theme name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub theme: Option<String>,
    /// UI behavior.
    pub ui: UiConfig,
    /// Key bindings by scope: `[keys.resources] x = "delete"` binds `x` to
    /// the resources scope's `delete` action; `""` unbinds a key. A key
    /// bound here replaces that action's default keys. `b9s config keys`
    /// lists every scope, action and default.
    pub keys: BTreeMap<String, BTreeMap<String, String>>,
    /// Saved filters declared here (`[filters.resources.<label>]`); b9s also
    /// reads them from `filters.toml` next to the config file.
    pub filters: DeclaredFilters,
    /// Extra names for resource kinds in the palette: `dp = "deployments"`,
    /// `ing = "networking.k8s.io/ingresses"`. The server's short names and
    /// kubectl's names always work.
    pub aliases: BTreeMap<String, String>,
}

impl Config {
    /// The settings for `context` (defaults when it has none).
    #[must_use]
    pub fn context_settings(&self, context: &str) -> ContextSettings {
        self.context.get(context).cloned().unwrap_or_default()
    }
}

/// b9s's settings for one kubeconfig context.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ContextSettings {
    /// Writes need the context name typed.
    pub protected: bool,
    /// Refuse every write.
    pub read_only: bool,
    /// The namespace to open (else the context's namespace, else all).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
}

/// UI behavior.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UiConfig {
    /// Seconds between metrics refreshes (CPU and memory).
    pub metrics_secs: u64,
    /// Colors the terminal shows: detected from `NO_COLOR`, `COLORTERM`
    /// and `TERM` by default.
    pub color: ColorMode,
    /// Box drawing, dots and arrows, or plain ASCII: detected from the
    /// locale by default.
    pub glyphs: GlyphMode,
    /// A desktop notification (OSC 9) when something you are waiting on
    /// finishes (a rollout, a job) while the terminal is in the background.
    pub notify: bool,
    /// Lines a logs pane keeps; older lines are dropped as new ones arrive.
    pub log_lines: usize,
    /// The command a shell pane runs in a container (`kubectl exec -it …
    /// -- <shell>`): bash where the image has it, else sh.
    pub shell: Vec<String>,
}

/// The default [`UiConfig::log_lines`].
pub const DEFAULT_LOG_LINES: usize = 50_000;

/// The default [`UiConfig::shell`].
#[must_use]
pub fn default_shell() -> Vec<String> {
    [
        "/bin/sh",
        "-c",
        "command -v bash >/dev/null && exec bash || exec sh",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect()
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            metrics_secs: 15,
            color: ColorMode::Auto,
            glyphs: GlyphMode::Auto,
            notify: true,
            log_lines: DEFAULT_LOG_LINES,
            shell: default_shell(),
        }
    }
}

/// How many colors to use.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ColorMode {
    /// Whatever the terminal says it supports.
    #[default]
    Auto,
    /// 24-bit color.
    #[serde(alias = "24bit")]
    Truecolor,
    /// The 256-color palette.
    #[serde(rename = "256")]
    Ansi256,
    /// The 16 ANSI colors.
    #[serde(rename = "16")]
    Ansi16,
    /// No color (emphasis by reverse video and bold).
    #[serde(alias = "mono", alias = "monochrome")]
    None,
}

/// Which characters to draw with.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GlyphMode {
    /// Unicode unless the locale is not UTF-8 (or the Linux console).
    #[default]
    Auto,
    /// Box drawing, dots, arrows, Braille.
    Unicode,
    /// Plain ASCII only.
    Ascii,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_empty() {
        let config = Config::default();
        assert!(config.default_context.is_none());
        assert!(config.context.is_empty());
        assert_eq!(config.context_settings("dev"), ContextSettings::default());
    }

    #[test]
    fn parses_toml() {
        let config: Config = toml::from_str(
            r#"
            default_context = "dev"
            [context.prod]
            protected = true
            namespace = "shop"
            [aliases]
            dp = "deployments"
            [ui]
            color = "256"
            "#,
        )
        .unwrap();
        assert!(config.context_settings("prod").protected);
        assert_eq!(
            config.context_settings("prod").namespace.as_deref(),
            Some("shop")
        );
        assert!(!config.context_settings("dev").protected);
        assert_eq!(config.aliases["dp"], "deployments");
        assert_eq!(config.ui.color, ColorMode::Ansi256);
    }

    #[test]
    fn logs_and_shell_have_defaults_and_can_be_set() {
        let config = Config::default();
        assert_eq!(config.ui.log_lines, DEFAULT_LOG_LINES);
        assert_eq!(config.ui.shell[0], "/bin/sh");
        let config: Config =
            toml::from_str("[ui]\nlog_lines = 1000\nshell = [\"/bin/bash\"]\n").unwrap();
        assert_eq!(config.ui.log_lines, 1000);
        assert_eq!(config.ui.shell, vec!["/bin/bash".to_owned()]);
    }

    #[test]
    fn unknown_fields_are_refused() {
        assert!(toml::from_str::<Config>("[context.dev]\nprotect = true\n").is_err());
    }
}
