//! Your own commands (k9s's plugins): `[commands.<name>]`.
//!
//! ```toml
//! [commands.describe-in-less]
//! key = "ctrl+l"                  # optional; bound in the `resources` scope
//! kinds = ["pods", "deploy"]      # kinds or short names; "*" for every kind
//! description = "kubectl describe, paged"
//! command = ["sh", "-c", "kubectl describe {kind} {name} -n {namespace} | less"]
//! mode = "foreground"             # background, foreground (or pane)
//! confirm = false                 # ask first (the default: true)
//! protected = "typed"             # in protected contexts: typed or deny
//! ```
//!
//! Each argument may hold variables in braces ([`VARIABLES`], plus
//! `{labels.<key>}`); `{{` and `}}` are literal braces. An argument that is
//! exactly `{selection}` becomes one argument per marked row. Expansion
//! never goes through a shell: each argument stays one argument, unless the
//! command itself is a shell (`sh -c`).

use serde::{Deserialize, Serialize};

/// The variables a command's arguments may use (and `labels.<key>`).
pub const VARIABLES: &[&str] = &[
    "context",
    "namespace",
    "name",
    "kind",
    "group",
    "version",
    "resource",
    "uid",
    "selection",
];

/// Variables that need no selected object.
pub const CONTEXT_VARIABLES: &[&str] = &["context", "namespace"];

/// How a command runs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CommandMode {
    /// b9s steps aside: the command has the terminal until it exits.
    #[default]
    Foreground,
    /// Runs without a terminal; a toast says how it ended and its first
    /// lines of output.
    Background,
    /// In a terminal pane inside b9s. Not available yet: runs in the
    /// foreground (with a warning when the config loads).
    Pane,
}

impl CommandMode {
    /// Its name in configuration.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Foreground => "foreground",
            Self::Background => "background",
            Self::Pane => "pane",
        }
    }
}

/// What a command does in a protected context.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProtectedPolicy {
    /// Runs once the context's name is typed.
    #[default]
    Typed,
    /// Never runs there.
    Deny,
}

/// One of your commands.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UserCommand {
    /// A key (or sequence) that runs it, as in `[keys]`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// The key's scope (`resources` unless set: the table and the graph).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// The kinds it applies to: plural, singular, kind, short name or
    /// `plural.group`; `*` (or nothing) for every kind.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub kinds: Vec<String>,
    /// What it does (the palette, help and menus show it; else the name).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// The program and its arguments, with variables.
    pub command: Vec<String>,
    /// How it runs.
    pub mode: CommandMode,
    /// Ask first (`None`: yes). A command that does not ask is taken to be
    /// safe: it also runs in read-only contexts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confirm: Option<bool>,
    /// What it does in a protected context.
    pub protected: ProtectedPolicy,
}

impl UserCommand {
    /// Whether it asks before running.
    #[must_use]
    pub fn asks(&self) -> bool {
        self.confirm.unwrap_or(true)
    }

    /// Whether it applies to every kind.
    #[must_use]
    pub fn any_kind(&self) -> bool {
        self.kinds.is_empty() || self.kinds.iter().any(|k| k.trim() == "*")
    }

    /// Every variable its arguments use (in order, repeats kept).
    #[must_use]
    pub fn variables(&self) -> Vec<String> {
        self.command
            .iter()
            .filter_map(|arg| variables(arg).ok())
            .flatten()
            .collect()
    }

    /// Whether it needs a selected object (any variable but `context` and
    /// `namespace`).
    #[must_use]
    pub fn needs_object(&self) -> bool {
        self.variables()
            .iter()
            .any(|v| !CONTEXT_VARIABLES.contains(&v.as_str()))
    }

    /// What is wrong with it: an empty command, malformed braces, unknown
    /// variables, a mode not available yet.
    #[must_use]
    pub fn problems(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.command.first().is_none_or(|p| p.trim().is_empty()) {
            out.push("`command` needs a program (an argv list)".to_owned());
        }
        for arg in &self.command {
            match variables(arg) {
                Err(e) => out.push(format!("`{arg}`: {e}")),
                Ok(vars) => {
                    for var in vars {
                        if !known(&var) {
                            out.push(format!(
                                "unknown variable {{{var}}} (known: {}, labels.<key>)",
                                VARIABLES.join(", ")
                            ));
                        }
                    }
                }
            }
        }
        if self.mode == CommandMode::Pane {
            out.push("mode \"pane\" is not available yet; it runs in the foreground".to_owned());
        }
        out
    }
}

/// Whether `var` is a variable commands know.
#[must_use]
pub fn known(var: &str) -> bool {
    VARIABLES.contains(&var) || var.strip_prefix("labels.").is_some_and(|k| !k.is_empty())
}

/// One piece of a templated argument.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Piece<'a> {
    /// Text as written (`{{` and `}}` already undoubled).
    Text(String),
    /// A variable's name.
    Var(&'a str),
}

/// Split `arg` into text and variables.
///
/// # Errors
///
/// A `{` without its `}`, or a lone `}`.
pub fn pieces(arg: &str) -> Result<Vec<Piece<'_>>, String> {
    let mut out = Vec::new();
    let mut text = String::new();
    let mut rest = arg;
    while let Some(c) = rest.chars().next() {
        match c {
            '{' if rest.starts_with("{{") => {
                text.push('{');
                rest = &rest[2..];
            }
            '}' if rest.starts_with("}}") => {
                text.push('}');
                rest = &rest[2..];
            }
            '{' => {
                let end = rest
                    .find('}')
                    .ok_or_else(|| "a `{` without its `}` (write `{{` for a brace)".to_owned())?;
                if !text.is_empty() {
                    out.push(Piece::Text(std::mem::take(&mut text)));
                }
                out.push(Piece::Var(rest[1..end].trim()));
                rest = &rest[end + 1..];
            }
            '}' => return Err("a `}` without its `{` (write `}}` for a brace)".to_owned()),
            c => {
                text.push(c);
                rest = &rest[c.len_utf8()..];
            }
        }
    }
    if !text.is_empty() {
        out.push(Piece::Text(text));
    }
    Ok(out)
}

/// The variables `arg` uses.
///
/// # Errors
///
/// As [`pieces`].
pub fn variables(arg: &str) -> Result<Vec<String>, String> {
    Ok(pieces(arg)?
        .into_iter()
        .filter_map(|p| match p {
            Piece::Var(v) => Some(v.to_owned()),
            Piece::Text(_) => None,
        })
        .collect())
}

/// `arg` with each variable replaced by `lookup`'s value.
///
/// # Errors
///
/// As [`pieces`], or a variable `lookup` has no value for.
pub fn expand(arg: &str, lookup: impl Fn(&str) -> Option<String>) -> Result<String, String> {
    let mut out = String::new();
    for piece in pieces(arg)? {
        match piece {
            Piece::Text(text) => out.push_str(&text),
            Piece::Var(var) => {
                let value = lookup(var).ok_or_else(|| format!("{{{var}}} has no value here"))?;
                out.push_str(&value);
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_variables_and_doubled_braces() {
        assert_eq!(
            variables("{kind}/{name} -n {namespace}").unwrap(),
            ["kind", "name", "namespace"]
        );
        assert_eq!(
            expand("{{x}} {name}", |v| (v == "name").then(|| "web".to_owned())).unwrap(),
            "{x} web"
        );
        assert!(variables("{name").is_err());
        assert!(variables("name}").is_err());
        assert_eq!(
            expand("{labels.app}", |v| Some(v.to_uppercase())).unwrap(),
            "LABELS.APP"
        );
        assert!(expand("{nope}", |_| None).unwrap_err().contains("{nope}"));
    }

    #[test]
    fn problems_name_unknown_variables_and_empty_commands() {
        let command = UserCommand {
            command: vec!["kubectl".into(), "{nme}".into(), "{labels.app}".into()],
            ..UserCommand::default()
        };
        let problems = command.problems();
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("{nme}"));
        assert!(UserCommand::default().problems()[0].contains("needs a program"));
        let pane = UserCommand {
            command: vec!["htop".into()],
            mode: CommandMode::Pane,
            ..UserCommand::default()
        };
        assert!(pane.problems()[0].contains("pane"));
    }

    #[test]
    fn defaults_ask_and_apply_to_every_kind() {
        let command: UserCommand = toml::from_str("command = [\"true\"]").unwrap();
        assert!(command.asks());
        assert!(command.any_kind());
        assert_eq!(command.mode, CommandMode::Foreground);
        assert_eq!(command.protected, ProtectedPolicy::Typed);
        assert!(!command.needs_object());
        let command: UserCommand = toml::from_str(
            "command = [\"kubectl\", \"get\", \"{selection}\"]\nkinds = [\"po\"]\nmode = \"background\"\nprotected = \"deny\"\nconfirm = false",
        )
        .unwrap();
        assert!(!command.asks() && !command.any_kind() && command.needs_object());
        assert_eq!(command.protected, ProtectedPolicy::Deny);
        assert!(toml::from_str::<UserCommand>("command = []\nmode = \"tab\"").is_err());
    }
}
