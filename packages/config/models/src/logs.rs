//! `[logs]`: how logs wrap, and per-app log formats.
//!
//! ```toml
//! [logs]
//! wrap = "soft"                  # "off", "soft" (at words) or "hard" (at the column)
//!
//! [[logs.formats]]
//! namespace = "shop"             # globs; every one given must match
//! pod = "web-*"
//! container = "app"
//! labels = { app = "web" }       # the pod's labels (values are globs)
//! format = "regex"               # "auto", "json", "logfmt", "klog", "regex", "none"
//! pattern = '^(?<time>\S+) \[(?<level>\w+)\] (?<msg>.*)$'
//! levels = { error = ["ERR", "E"], warn = ["WRN"] }
//! ```
//!
//! Rules match in order; the first that matches a container decides how its
//! lines are read. Without a match, b9s detects JSON, logfmt with a level
//! key, and klog exactly; other lines have no level.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// `[logs]`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LogsConfig {
    /// How long lines are shown (`w` cycles them in the TUI).
    pub wrap: WrapMode,
    /// Per-app formats, first match wins.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub formats: Vec<LogFormatRule>,
}

/// How long log lines are shown.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WrapMode {
    /// Cut at the edge (with a `…`); scroll sideways to see the rest.
    Off,
    /// Wrap at word boundaries, continuations indented under the message.
    #[default]
    Soft,
    /// Wrap at the exact column.
    Hard,
}

impl WrapMode {
    /// The next mode `w` gives: off → soft → hard → off.
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::Off => Self::Soft,
            Self::Soft => Self::Hard,
            Self::Hard => Self::Off,
        }
    }

    /// `off`, `soft`, `hard`.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Soft => "soft",
            Self::Hard => "hard",
        }
    }
}

/// One `[[logs.formats]]` rule.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LogFormatRule {
    /// The pod's namespace (a glob: `*`, `?`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    /// The pod's name (a glob).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pod: Option<String>,
    /// The container's name (a glob).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub container: Option<String>,
    /// Labels the pod must have (values are globs).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub labels: BTreeMap<String, String>,
    /// How the lines are read.
    pub format: LogFormatKind,
    /// With `format = "regex"`: the pattern (`switchy_regex`, regex 1.x
    /// syntax). Named groups `level`, `time` and `msg` are the line's
    /// level, time and message; other named groups become fields.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pattern: Option<String>,
    /// Extra level spellings, by level (`trace`, `debug`, `info`, `warn`,
    /// `error`, `fatal`): `{ error = ["E"] }`. Compared ignoring case.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub levels: BTreeMap<String, Vec<String>>,
}

/// How a container's lines are read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogFormatKind {
    /// Detect JSON, logfmt and klog (as without a rule).
    #[default]
    Auto,
    /// JSON objects only.
    Json,
    /// logfmt only (a level key is not required).
    Logfmt,
    /// klog/glog only.
    Klog,
    /// The rule's `pattern`.
    Regex,
    /// Nothing: no levels, no fields.
    None,
}

impl LogFormatKind {
    /// Its name in configuration.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Json => "json",
            Self::Logfmt => "logfmt",
            Self::Klog => "klog",
            Self::Regex => "regex",
            Self::None => "none",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_parse_and_wrap_defaults_to_soft() {
        let config: LogsConfig = toml::from_str(
            r#"
            [[formats]]
            namespace = "shop"
            pod = "web-*"
            labels = { app = "web" }
            format = "regex"
            pattern = '^(?<level>\w+) (?<msg>.*)$'
            levels = { error = ["E"] }
            [[formats]]
            container = "sidecar"
            format = "none"
            "#,
        )
        .unwrap();
        assert_eq!(config.wrap, WrapMode::Soft);
        assert_eq!(config.formats.len(), 2);
        assert_eq!(config.formats[0].format, LogFormatKind::Regex);
        assert_eq!(config.formats[0].levels["error"], vec!["E".to_owned()]);
        assert_eq!(config.formats[1].format, LogFormatKind::None);
        assert_eq!(WrapMode::Off.next(), WrapMode::Soft);
        assert_eq!(WrapMode::Hard.next(), WrapMode::Off);
        assert!(toml::from_str::<LogsConfig>("wrap = \"sideways\"").is_err());
        assert!(toml::from_str::<LogsConfig>("[[formats]]\nfromat = \"json\"").is_err());
    }
}
