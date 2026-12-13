//! Saved filters: a label for a resource filter or an events filter, and
//! `@label` references that expand to it inside another filter.
//!
//! Declared filters come from configuration (`filters.toml`, or
//! `[filters.resources.<label>]` / `[filters.events.<label>]` /
//! `[filters.logs.<label>]` in any config file); b9s keeps the ones saved
//! from the app in its state file. Both answer to `@label`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Which filter a saved filter is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FilterScreen {
    /// The resource filter (tables and the graph).
    Resources,
    /// The events filter.
    Events,
}

impl FilterScreen {
    /// `resources` / `events`.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Resources => "resources",
            Self::Events => "events",
        }
    }
}

/// Saved filters declared in configuration, by label.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DeclaredFilters {
    /// Resource filters.
    pub resources: BTreeMap<String, SavedFilter>,
    /// Events filters.
    pub events: BTreeMap<String, SavedFilter>,
    /// Logs queries (`[filters.logs.<label>]`), for `@label` in the logs'
    /// query box.
    pub logs: BTreeMap<String, SavedFilter>,
}

impl DeclaredFilters {
    /// The filters for `screen`.
    #[must_use]
    pub const fn of(&self, screen: FilterScreen) -> &BTreeMap<String, SavedFilter> {
        match screen {
            FilterScreen::Resources => &self.resources,
            FilterScreen::Events => &self.events,
        }
    }

    /// Every label that is not valid, with why.
    #[must_use]
    pub fn invalid_labels(&self) -> Vec<String> {
        self.resources
            .keys()
            .chain(self.events.keys())
            .chain(self.logs.keys())
            .filter_map(|label| check_label(label).err().map(|e| format!("`{label}`: {e}")))
            .collect()
    }
}

/// One saved filter.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SavedFilter {
    /// The filter text.
    pub filter: String,
    /// What it is for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Only in these kubeconfig contexts (empty: all).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub contexts: Vec<String>,
}

impl SavedFilter {
    /// Whether it applies in `context`.
    #[must_use]
    pub fn applies_to(&self, context: &str) -> bool {
        self.contexts.is_empty() || self.contexts.iter().any(|c| c == context)
    }
}

/// Longest label.
pub const MAX_LABEL: usize = 60;

/// Check a label: not empty, no quotes, no surrounding space, at most
/// [`MAX_LABEL`] characters.
///
/// # Errors
///
/// Why the label cannot be used.
pub fn check_label(label: &str) -> Result<(), String> {
    if label.trim().is_empty() {
        return Err("a label can't be empty".to_owned());
    }
    if label.trim() != label {
        return Err("a label can't start or end with a space".to_owned());
    }
    if label.contains('"') || label.chars().any(char::is_control) {
        return Err("a label can't contain quotes".to_owned());
    }
    if label.chars().count() > MAX_LABEL {
        return Err(format!("a label can have at most {MAX_LABEL} characters"));
    }
    Ok(())
}

/// How a label is referred to: `@label`, or `@"label"` when it has
/// characters a bare reference stops at.
#[must_use]
pub fn reference(label: &str) -> String {
    if !label.is_empty() && label.chars().all(bare) {
        format!("@{label}")
    } else {
        format!("@\"{label}\"")
    }
}

/// Characters a bare `@label` may contain.
const fn bare(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/')
}

/// Expand every `@label` (outside quotes) in `text`, recursively.
///
/// `lookup` says what a label is. With `group`, each expansion is parenthesized
/// (resource filters); without, it is spliced in (events filters, whose
/// terms all intersect anyway). Unknown labels and labels that refer to themselves
/// are reported and expand to nothing (`()` in a group, which selects
/// nothing).
///
/// Returns the expanded text and the problems.
#[must_use]
pub fn expand_references(
    text: &str,
    lookup: &dyn Fn(&str) -> Option<String>,
    group: bool,
) -> (String, Vec<String>) {
    let mut problems = Vec::new();
    let mut stack = Vec::new();
    let out = expand(text, lookup, group, &mut stack, &mut problems);
    (out, problems)
}

fn expand(
    text: &str,
    lookup: &dyn Fn(&str) -> Option<String>,
    group: bool,
    stack: &mut Vec<String>,
    problems: &mut Vec<String>,
) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut quoted = false;
    let mut i = 0;
    let nothing = if group { "()" } else { "" };
    while i < chars.len() {
        let c = chars[i];
        let starts_word = i == 0
            || chars[i - 1].is_whitespace()
            || matches!(chars[i - 1], '(' | '+' | '*' | '-' | '!');
        if c == '"' {
            quoted = !quoted;
        }
        if c != '@' || quoted || !starts_word {
            out.push(c);
            i += 1;
            continue;
        }
        // The label: quoted, or bare characters.
        let (label, next) = if chars.get(i + 1) == Some(&'"') {
            let end = chars[i + 2..]
                .iter()
                .position(|c| *c == '"')
                .map_or(chars.len(), |p| i + 2 + p);
            (
                chars[i + 2..end].iter().collect::<String>(),
                (end + 1).min(chars.len()),
            )
        } else {
            let end = chars[i + 1..]
                .iter()
                .position(|c| !bare(*c))
                .map_or(chars.len(), |p| i + 1 + p);
            (chars[i + 1..end].iter().collect::<String>(), end)
        };
        i = next;
        if label.is_empty() {
            out.push('@');
            continue;
        }
        if stack.contains(&label) {
            problems.push(format!("`{}` refers to itself", reference(&label)));
            out.push_str(nothing);
            continue;
        }
        if let Some(filter) = lookup(&label) {
            stack.push(label);
            let inner = expand(&filter, lookup, group, stack, problems);
            stack.pop();
            if group {
                out.push('(');
                out.push_str(inner.trim());
                out.push(')');
            } else {
                out.push_str(inner.trim());
            }
        } else {
            problems.push(format!("no saved filter `{}`", reference(&label)));
            out.push_str(nothing);
        }
    }
    out
}

/// `text` with every `@old` reference (outside quotes) pointing at `new`.
#[must_use]
pub fn rename_references(text: &str, old: &str, new: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut quoted = false;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let starts_word = i == 0
            || chars[i - 1].is_whitespace()
            || matches!(chars[i - 1], '(' | '+' | '*' | '-' | '!');
        if c == '"' {
            quoted = !quoted;
        }
        if c != '@' || quoted || !starts_word {
            out.push(c);
            i += 1;
            continue;
        }
        let (label, next) = if chars.get(i + 1) == Some(&'"') {
            let end = chars[i + 2..]
                .iter()
                .position(|c| *c == '"')
                .map_or(chars.len(), |p| i + 2 + p);
            (
                chars[i + 2..end].iter().collect::<String>(),
                (end + 1).min(chars.len()),
            )
        } else {
            let end = chars[i + 1..]
                .iter()
                .position(|c| !bare(*c))
                .map_or(chars.len(), |p| i + 1 + p);
            (chars[i + 1..end].iter().collect::<String>(), end)
        };
        if label == old {
            out.push_str(&reference(new));
        } else {
            out.extend(&chars[i..next]);
        }
        i = next.max(i + 1);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saved(label: &str) -> Option<String> {
        match label {
            "stale" => Some("status:crashloop".to_owned()),
            "api" => Some(r#"name:"api-*""#.to_owned()),
            "crashing api" => Some("@stale @api".to_owned()),
            "loop" => Some("@loop ns:x".to_owned()),
            _ => None,
        }
    }

    #[test]
    fn references_expand_in_groups_and_nest() {
        let (out, problems) = expand_references("@stale kind:pod", &saved, true);
        assert_eq!(out, "(status:crashloop) kind:pod");
        assert_eq!(problems, Vec::<String>::new());
        let (out, _) = expand_references(r#"+@"crashing api"+ or not @api"#, &saved, true);
        assert_eq!(
            out,
            r#"+((status:crashloop) (name:"api-*"))+ or not (name:"api-*")"#
        );
    }

    #[test]
    fn events_filters_splice() {
        let (out, _) = expand_references("type:warning @stale", &saved, false);
        assert_eq!(out, "type:warning status:crashloop");
    }

    #[test]
    fn unknown_and_cyclic_references_are_reported() {
        let (out, problems) = expand_references("@nope ns:a", &saved, true);
        assert_eq!(out, "() ns:a");
        assert_eq!(problems, ["no saved filter `@nope`"]);
        let (_, problems) = expand_references("@loop", &saved, true);
        assert_eq!(problems, ["`@loop` refers to itself"]);
    }

    #[test]
    fn at_signs_elsewhere_stay() {
        let (out, problems) =
            expand_references(r#"label:mail=me@example.com name:"a@b" @"#, &saved, true);
        assert_eq!(out, r#"label:mail=me@example.com name:"a@b" @"#);
        assert_eq!(problems, Vec::<String>::new());
    }

    #[test]
    fn renaming_rewrites_references_only() {
        assert_eq!(
            rename_references(
                r#"@old kind:x or +@old+ @older name:"@old""#,
                "old",
                "new one"
            ),
            r#"@"new one" kind:x or +@"new one"+ @older name:"@old""#
        );
    }

    #[test]
    fn labels_and_references() {
        assert!(check_label("crashing api").is_ok());
        assert!(check_label(" x").is_err());
        assert!(check_label("a\"b").is_err());
        assert!(check_label("").is_err());
        assert_eq!(reference("crashing-api"), "@crashing-api");
        assert_eq!(reference("crashing api"), "@\"crashing api\"");
    }
}
