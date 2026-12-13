//! `[[logs.formats]]` compiled: which [`Detector`] reads each container's
//! lines.
//!
//! Rules match in order and the first match decides. A rule that cannot be
//! used (a pattern that does not compile, a level that does not exist) is
//! reported and skipped; the others still apply.

use std::collections::BTreeMap;
use std::sync::Arc;

use b9s_config_models::{LogFormatKind, LogFormatRule, glob_matches};
use switchy_regex::Regex;

use crate::level::Level;
use crate::record::{Detector, Mode};

/// Where a container's lines come from (what rules match on).
#[derive(Debug, Clone, Copy)]
pub struct SourceFacts<'a> {
    /// The pod's namespace.
    pub namespace: &'a str,
    /// The pod.
    pub pod: &'a str,
    /// The container (`None`: the pod's only one).
    pub container: Option<&'a str>,
    /// The pod's labels.
    pub labels: &'a BTreeMap<String, String>,
}

/// A problem with one rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleProblem {
    /// The rule's position in `[[logs.formats]]`.
    pub index: usize,
    /// The key at fault (`pattern`, `levels.error`).
    pub key: String,
    /// What is wrong.
    pub message: String,
}

impl std::fmt::Display for RuleProblem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "logs.formats[{}].{}: {}; the rule is skipped",
            self.index, self.key, self.message
        )
    }
}

#[derive(Debug, Clone)]
struct Rule {
    namespace: Option<String>,
    pod: Option<String>,
    container: Option<String>,
    labels: BTreeMap<String, String>,
    detector: Arc<Detector>,
}

impl Rule {
    fn matches(&self, source: &SourceFacts<'_>) -> bool {
        let glob = |pattern: &Option<String>, value: &str| {
            pattern.as_ref().is_none_or(|p| glob_matches(p, value))
        };
        glob(&self.namespace, source.namespace)
            && glob(&self.pod, source.pod)
            && glob(&self.container, source.container.unwrap_or(""))
            && self.labels.iter().all(|(key, pattern)| {
                source
                    .labels
                    .get(key)
                    .is_some_and(|value| glob_matches(pattern, value))
            })
    }
}

/// The compiled rules.
#[derive(Debug, Clone, Default)]
pub struct Rules {
    rules: Vec<Rule>,
    auto: Arc<Detector>,
}

impl Rules {
    /// Compile `rules`, skipping (and reporting) the ones that cannot be
    /// used.
    #[must_use]
    pub fn compile(rules: &[LogFormatRule]) -> (Self, Vec<RuleProblem>) {
        let mut out = Self::default();
        let mut problems = Vec::new();
        for (index, rule) in rules.iter().enumerate() {
            match detector(rule) {
                Ok(detector) => out.rules.push(Rule {
                    namespace: rule.namespace.clone(),
                    pod: rule.pod.clone(),
                    container: rule.container.clone(),
                    labels: rule.labels.clone(),
                    detector: Arc::new(detector),
                }),
                Err((key, message)) => problems.push(RuleProblem {
                    index,
                    key,
                    message,
                }),
            }
        }
        (out, problems)
    }

    /// How `source`'s lines are read: the first rule that matches, else
    /// detection.
    #[must_use]
    pub fn detector(&self, source: &SourceFacts<'_>) -> Arc<Detector> {
        self.rules
            .iter()
            .find(|r| r.matches(source))
            .map_or_else(|| Arc::clone(&self.auto), |r| Arc::clone(&r.detector))
    }
}

/// What is wrong with each rule (for warnings at load).
#[must_use]
pub fn problems(rules: &[LogFormatRule]) -> Vec<RuleProblem> {
    Rules::compile(rules).1
}

fn detector(rule: &LogFormatRule) -> Result<Detector, (String, String)> {
    let mut levels = Vec::new();
    for (name, spellings) in &rule.levels {
        let level = Level::ALL
            .into_iter()
            .find(|l| l.name() == name.to_ascii_lowercase())
            .ok_or_else(|| {
                (
                    format!("levels.{name}"),
                    "not a level (trace, debug, info, warn, error, fatal)".to_owned(),
                )
            })?;
        levels.extend(spellings.iter().map(|s| (s.trim().to_owned(), level)));
    }
    if rule.format != LogFormatKind::Regex && rule.pattern.is_some() {
        return Err((
            "pattern".to_owned(),
            format!(
                "a pattern needs format = \"regex\" (this rule's is \"{}\")",
                rule.format.name()
            ),
        ));
    }
    let mode = match rule.format {
        LogFormatKind::Auto => Mode::Auto,
        LogFormatKind::Json => Mode::Json,
        LogFormatKind::Logfmt => Mode::Logfmt,
        LogFormatKind::Klog => Mode::Klog,
        LogFormatKind::None => Mode::None,
        LogFormatKind::Regex => {
            let pattern = rule.pattern.as_deref().ok_or_else(|| {
                (
                    "pattern".to_owned(),
                    "format = \"regex\" needs a pattern".to_owned(),
                )
            })?;
            Mode::Regex(Regex::new(pattern).map_err(|e| ("pattern".to_owned(), regex_error(&e)))?)
        }
    };
    Ok(Detector { mode, levels })
}

/// A regex error in one line: the reason and the column it points at
/// (`unclosed group at column 3`).
#[must_use]
pub fn regex_error(error: &switchy_regex::Error) -> String {
    let text = error.to_string();
    let lines: Vec<&str> = text.lines().collect();
    let reason = lines
        .iter()
        .rev()
        .find_map(|l| l.strip_prefix("error: "))
        .unwrap_or(text.as_str());
    // A one-line pattern is shown indented four, with carets under it.
    let column = match lines.as_slice() {
        [_, _, carets, ..] => carets
            .chars()
            .position(|c| c == '^')
            .map(|p| p.saturating_sub(4) + 1),
        _ => None,
    };
    column.map_or_else(|| reason.to_owned(), |c| format!("{reason} at column {c}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(text: &str) -> LogFormatRule {
        let config: b9s_config_models::LogsConfig =
            toml::from_str(&format!("[[formats]]\n{text}")).unwrap();
        config.formats[0].clone()
    }

    fn source<'a>(
        pod: &'a str,
        container: Option<&'a str>,
        labels: &'a BTreeMap<String, String>,
    ) -> SourceFacts<'a> {
        SourceFacts {
            namespace: "shop",
            pod,
            container,
            labels,
        }
    }

    #[test]
    fn the_first_matching_rule_decides() {
        let rules = [
            rule("pod = \"web-*\"\ncontainer = \"app\"\nformat = \"none\""),
            rule(
                "labels = { app = \"web\" }\nformat = \"regex\"\npattern = '^(?<level>\\w+) (?<msg>.*)$'\nlevels = { error = [\"E\"] }",
            ),
            rule("namespace = \"shop\"\nformat = \"json\""),
        ];
        let (compiled, problems) = Rules::compile(&rules);
        assert!(problems.is_empty(), "{problems:?}");
        let web = BTreeMap::from([("app".to_owned(), "web".to_owned())]);
        let none = BTreeMap::new();
        let d = compiled.detector(&source("web-1", Some("app"), &web));
        assert!(matches!(d.mode, Mode::None));
        let d = compiled.detector(&source("web-1", Some("proxy"), &web));
        assert_eq!(d.parse("E boom").level, Some(Level::Error));
        let d = compiled.detector(&source("api-1", None, &none));
        assert!(matches!(d.mode, Mode::Json));
        let other = SourceFacts {
            namespace: "payments",
            ..source("api-1", None, &none)
        };
        assert!(matches!(compiled.detector(&other).mode, Mode::Auto));
    }

    #[test]
    fn bad_rules_are_reported_and_skipped() {
        let rules = [
            rule("format = \"regex\"\npattern = '^(?<level>\\w+'"),
            rule("format = \"regex\""),
            rule("format = \"json\"\npattern = 'x'"),
            rule("levels = { loud = [\"L\"] }"),
            rule("format = \"klog\""),
        ];
        let (compiled, problems) = Rules::compile(&rules);
        assert_eq!(problems.len(), 4, "{problems:?}");
        assert_eq!(problems[0].index, 0);
        assert_eq!(problems[0].key, "pattern");
        assert!(
            problems[0].message.contains("unclosed group at column"),
            "{}",
            problems[0].message
        );
        assert_eq!(
            problems[0].to_string(),
            format!(
                "logs.formats[0].pattern: {}; the rule is skipped",
                problems[0].message
            )
        );
        assert!(problems[1].message.contains("needs a pattern"));
        assert!(problems[2].message.contains("needs format = \"regex\""));
        assert_eq!(problems[3].key, "levels.loud");
        // The good rule still applies.
        let none = BTreeMap::new();
        assert!(matches!(
            compiled.detector(&source("x", None, &none)).mode,
            Mode::Klog
        ));
    }

    #[test]
    fn regex_errors_name_the_column() {
        let error = Regex::new("ab(c").unwrap_err();
        assert_eq!(regex_error(&error), "unclosed group at column 3");
    }
}
