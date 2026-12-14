#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

//! Configuration types for `b9s`. Pure data: no I/O.
//!
//! Clusters, users and contexts come from the kubeconfig; b9s's own
//! configuration only adds what kubectl has no place for: which contexts are
//! protected or read-only, aliases, user commands, keys, UI settings, log
//! formats and saved filters.

pub mod commands;
pub mod filters;
pub mod logs;
pub mod views;

pub use commands::{CommandMode, ProtectedPolicy, UserCommand};
pub use filters::{DeclaredFilters, FilterScreen, SavedFilter};
pub use logs::{LogFormatKind, LogFormatRule, LogsConfig, WrapMode};
use std::collections::BTreeMap;
pub use views::{ColumnSpec, ViewSettings};

use serde::{Deserialize, Serialize};

/// The whole configuration (after merging every source).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// The context opened when none is given (else the kubeconfig's
    /// `current-context`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_context: Option<String>,
    /// Settings per kubeconfig context, by context name. A key with `*`
    /// (any run of characters) or `?` (one character) is a pattern:
    /// `[context."*prod*"]` applies to every context whose name matches,
    /// before the context's own entry (see [`Config::context_settings`]).
    pub context: BTreeMap<String, ContextSettings>,
    /// Named, reusable context settings: `[profiles.guarded] protected =
    /// true`, then `[context.prod] extends = ["guarded"]`. A profile may
    /// extend others; the loader resolves every `extends` chain into the
    /// contexts, so these are kept only for reference.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub profiles: BTreeMap<String, ContextSettings>,
    /// Color theme name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub theme: Option<String>,
    /// UI behavior.
    pub ui: UiConfig,
    /// Logs: wrapping, and per-app formats (`[[logs.formats]]`).
    pub logs: LogsConfig,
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
    /// Your own commands (k9s's plugins), by name: `[commands.<name>]`
    /// with the argv to run, the kinds it applies to, an optional key, and
    /// how it runs. See [`UserCommand`].
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub commands: BTreeMap<String, UserCommand>,
    /// The docked assistant (`[assistant]`): which Bcode, notes for the
    /// model, Bcode's own tools beside b9s's. Not read from project files.
    pub assistant: AssistantConfig,
    /// Custom table columns per kind (`[views."<kind>"]`, the kind by name,
    /// short name or `plural.group`, matched through discovery like
    /// aliases). See [`ViewSettings`].
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub views: BTreeMap<String, ViewSettings>,
    /// Keys that jump to a kind or run a palette command
    /// (`[hotkeys.<name>] key = "shift+1", command = "deploy"`). Not read
    /// from project files.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub hotkeys: BTreeMap<String, Hotkey>,
    /// Signing in again when a context's exec plugin says its sign-in expired (an AWS
    /// SSO session), for every context; `[context.<name>.sign_in]` overrides it. Not
    /// read from project files (it runs a command).
    #[serde(skip_serializing_if = "SignInSettings::is_empty")]
    pub sign_in: SignInSettings,
}

/// A key that jumps somewhere (`[hotkeys.<name>]`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Hotkey {
    /// The key (`shift+1`, `alt+p`, `ctrl+w d`), bound in the global scope.
    pub key: String,
    /// What it runs, as typed after `:` in the palette: a kind (`deploy`),
    /// optionally with a namespace and a filter (`po -n shop name:web*`,
    /// `-A` for every namespace), or a palette command by name
    /// (`overview`, `dumps`).
    pub command: String,
    /// What help and the palette say (else the command).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub description: String,
}

impl Config {
    /// The settings for `context` (defaults when it has none).
    ///
    /// Every pattern key that matches `context` applies first, least
    /// specific (fewest literal characters) first, then the entry named
    /// exactly `context`. Guards only accumulate: `protected` and
    /// `read_only` are on when any matching entry turns them on, so a
    /// narrower entry can add a guard but never remove one a pattern set.
    /// `namespace` comes from the most specific entry that sets it.
    #[must_use]
    pub fn context_settings(&self, context: &str) -> ContextSettings {
        let mut patterns: Vec<(&String, &ContextSettings)> = self
            .context
            .iter()
            .filter(|(key, _)| key.as_str() != context && is_pattern(key))
            .filter(|(key, _)| glob_matches(key, context))
            .collect();
        // Stable: equally specific patterns keep their key order.
        patterns.sort_by_key(|(key, _)| literal_chars(key));
        let exact = self.context.get_key_value(context);
        let mut out = ContextSettings::default();
        for (_, settings) in patterns.into_iter().chain(exact) {
            out.protected |= settings.protected;
            out.read_only |= settings.read_only;
            // The assistant's access only narrows, like the other guards.
            if let Some(level) = settings.assistant {
                out.assistant = Some(out.assistant.map_or(level, |was| was.min(level)));
            }
            if settings.namespace.is_some() {
                out.namespace.clone_from(&settings.namespace);
            }
            out.node_shell |= settings.node_shell;
            out.sign_in.overlay(&settings.sign_in);
            for parent in &settings.extends {
                if !out.extends.contains(parent) {
                    out.extends.push(parent.clone());
                }
            }
        }
        out
    }

    /// How `context` (its settings, from [`Self::context_settings`]) signs in again:
    /// `[sign_in]`, then the context's own `sign_in`, then the defaults (ask, warn 15
    /// minutes before).
    #[must_use]
    pub fn sign_in(&self, context: &ContextSettings) -> SignIn {
        let mut settings = self.sign_in.clone();
        settings.overlay(&context.sign_in);
        SignIn {
            when: settings.when.unwrap_or_default(),
            command: settings.command.filter(|c| !c.is_empty()),
            warn_before_secs: settings
                .warn_before
                .as_deref()
                .and_then(parse_duration)
                .unwrap_or(DEFAULT_WARN_BEFORE_SECS),
        }
    }
}

/// How long before an SSO session expires b9s warns, unless `warn_before` says.
pub const DEFAULT_WARN_BEFORE_SECS: u64 = 15 * 60;

/// When to sign in again.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SignInWhen {
    /// Ask first ("Sign in again?").
    #[default]
    Ask,
    /// Start signing in at once (once per expiry).
    Auto,
    /// Never: report the failure, with the command to run.
    Never,
}

impl SignInWhen {
    /// `ask`, `auto` or `never`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::Auto => "auto",
            Self::Never => "never",
        }
    }
}

/// Signing in again (`[sign_in]`, `[context.<name>.sign_in]`): each key unset falls
/// back to the wider table.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SignInSettings {
    /// `ask` (the default), `auto` or `never`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub when: Option<SignInWhen>,
    /// The command that signs in: the program, then its arguments (no shell). Unset,
    /// `aws sso login --profile <the plugin's profile>` when the AWS CLI reports an
    /// expired SSO sign-in.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<Vec<String>>,
    /// How long before the AWS SSO sign-in expires the header warns (`15m`, `1h`,
    /// `90s`; `0` turns the warning off).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warn_before: Option<String>,
}

impl SignInSettings {
    /// Whether nothing is set.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Take what `other` sets.
    pub fn overlay(&mut self, other: &Self) {
        if other.when.is_some() {
            self.when = other.when;
        }
        if other.command.is_some() {
            self.command.clone_from(&other.command);
        }
        if other.warn_before.is_some() {
            self.warn_before.clone_from(&other.warn_before);
        }
    }
}

/// How a context signs in again, resolved ([`Config::sign_in`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignIn {
    /// Ask, start at once, or never.
    pub when: SignInWhen,
    /// The configured command (`None`: the plugin's own, `aws sso login`).
    pub command: Option<Vec<String>>,
    /// Warn this many seconds before the SSO session expires (0: never).
    pub warn_before_secs: u64,
}

/// Seconds in a duration such as `15m`, `1h30m`, `90s`, `2d` or `0` (a bare number is
/// seconds). `None` when it is not one.
#[must_use]
pub fn parse_duration(text: &str) -> Option<u64> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    if let Ok(seconds) = text.parse::<u64>() {
        return Some(seconds);
    }
    let mut total: u64 = 0;
    let mut number = String::new();
    for c in text.chars() {
        if c.is_ascii_digit() {
            number.push(c);
            continue;
        }
        let unit = match c {
            's' => 1,
            'm' => 60,
            'h' => 3600,
            'd' => 86_400,
            _ => return None,
        };
        let n: u64 = std::mem::take(&mut number).parse().ok()?;
        total = total.checked_add(n.checked_mul(unit)?)?;
    }
    number.is_empty().then_some(total)
}

/// Whether a `[context]` key is a name pattern (has `*` or `?`).
#[must_use]
pub fn is_pattern(key: &str) -> bool {
    key.contains(['*', '?'])
}

fn literal_chars(pattern: &str) -> usize {
    pattern.chars().filter(|c| !matches!(c, '*' | '?')).count()
}

/// Whether `name` matches `pattern`, where `*` matches any run of
/// characters (including none) and `?` exactly one; everything else
/// matches itself.
#[must_use]
pub fn glob_matches(pattern: &str, name: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let name: Vec<char> = name.chars().collect();
    let (mut p, mut n) = (0, 0);
    // The last `*` seen and the name position it was tried at.
    let mut star: Option<(usize, usize)> = None;
    while n < name.len() {
        match pattern.get(p) {
            Some('*') => {
                star = Some((p, n));
                p += 1;
            }
            Some(&c) if c == '?' || c == name[n] => {
                p += 1;
                n += 1;
            }
            _ => match star {
                Some((star_p, star_n)) => {
                    p = star_p + 1;
                    n = star_n + 1;
                    star = Some((star_p, star_n + 1));
                }
                None => return false,
            },
        }
    }
    pattern[p..].iter().all(|c| *c == '*')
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
    /// Profiles (`[profiles.<name>]`) whose settings this inherits, applied
    /// left to right before its own. The loader resolves them; after
    /// loading this only records where the settings came from.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub extends: Vec<String>,
    /// What the assistant may do here: `off`, `read` or `full`. Unset,
    /// protected contexts get `read` and others `full` (see
    /// [`ContextSettings::assistant_access`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assistant: Option<AssistantAccess>,
    /// Allow the node shell (a privileged pod on the node, k9s's
    /// `nodeShell` feature gate). Off by default.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub node_shell: bool,
    /// Signing in again here, over `[sign_in]` (see [`SignInSettings`]). Patterns
    /// apply first; the most specific entry that sets a key wins.
    #[serde(skip_serializing_if = "SignInSettings::is_empty")]
    pub sign_in: SignInSettings,
}

impl ContextSettings {
    /// The assistant's access here: the configured level, else `read` in a
    /// protected context and `full` elsewhere.
    #[must_use]
    pub fn assistant_access(&self) -> AssistantAccess {
        self.assistant.unwrap_or(if self.protected {
            AssistantAccess::Read
        } else {
            AssistantAccess::Full
        })
    }
}

/// What the assistant may do in a context. Ordered: `off < read < full`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AssistantAccess {
    /// Nothing: the assistant's tools refuse every call here.
    Off,
    /// Its read tools; every write is refused.
    Read,
    /// Reads, and writes through b9s's confirmations.
    Full,
}

impl AssistantAccess {
    /// `off`, `read` or `full`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Read => "read",
            Self::Full => "full",
        }
    }
}

/// How the assistant reaches Bcode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BcodeRuntime {
    /// The installed Bcode named explicitly (`--bcode`, `BCODE_BIN`,
    /// `[assistant] bcode`), else the one built into b9s.
    #[default]
    Auto,
    /// Always the installed Bcode.
    Installed,
    /// Always the in-process Bcode.
    Embedded,
}

/// Assistant settings (`[assistant]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AssistantConfig {
    /// Turn the assistant off entirely.
    pub disabled: bool,
    /// Which Bcode to use.
    pub runtime: BcodeRuntime,
    /// An installed Bcode executable (`~` allowed).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bcode: Option<String>,
    /// Notes about your clusters for the assistant (what namespaces and
    /// apps are, conventions, what to watch out for), appended to its
    /// instructions.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    /// A file with more notes (`~` allowed), appended after `instructions`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instructions_file: Option<String>,
    /// Which of Bcode's own tools the assistant may use beside b9s's.
    pub tools: AssistantTools,
    /// Show each `exec_command` the assistant runs live in a read-only
    /// tab of the Shell pane (display only: every exec still asks).
    pub show_exec: bool,
}

impl Default for AssistantConfig {
    fn default() -> Self {
        Self {
            disabled: false,
            runtime: BcodeRuntime::default(),
            bcode: None,
            instructions: None,
            instructions_file: None,
            tools: AssistantTools::default(),
            show_exec: true,
        }
    }
}

/// Groups of Bcode's tools the assistant may use (`[assistant.tools]`).
/// Every call is still subject to Bcode's permission policy: Bcode asks in
/// the panel before anything its rules don't allow.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
#[allow(clippy::struct_excessive_bools)] // independent switches, one config key each
pub struct AssistantTools {
    /// Read, list, find and grep files in the working directory.
    pub file_reads: bool,
    /// Write and edit files.
    pub file_writes: bool,
    /// Run shell commands (off by default: kubectl there would bypass
    /// b9s's confirmations).
    pub shell: bool,
    /// Fetch and search the web.
    pub web: bool,
    /// Other Bcode tools by exact name (`git.clone`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub extra: Vec<String>,
}

impl Default for AssistantTools {
    fn default() -> Self {
        Self {
            file_reads: true,
            file_writes: false,
            shell: false,
            web: true,
            extra: Vec::new(),
        }
    }
}

impl AssistantTools {
    /// The Bcode tool names these groups and `extra` select, sorted.
    #[must_use]
    pub fn names(&self) -> Vec<String> {
        let mut out: Vec<String> = [
            (
                self.file_reads,
                &[
                    "filesystem.read",
                    "filesystem.list",
                    "filesystem.find",
                    "filesystem.grep",
                    "filesystem.stat",
                    "filesystem.exists",
                ][..],
            ),
            (
                self.file_writes,
                &[
                    "filesystem.write",
                    "filesystem.edit",
                    "filesystem.multi_edit",
                ][..],
            ),
            (self.shell, &["shell.run"][..]),
            (
                self.web,
                &["web.fetch", "web.search", "web.inspect", "web.status"][..],
            ),
        ]
        .into_iter()
        .filter(|(on, _)| *on)
        .flat_map(|(_, names)| names.iter().map(|n| (*n).to_owned()))
        .chain(self.extra.iter().cloned())
        .collect();
        out.sort();
        out.dedup();
        out
    }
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
    /// Rows of history a terminal pane keeps (pod shells, your commands'
    /// panes, the assistant's execs).
    pub shell_scrollback: usize,
    /// CPU use (of a request, a limit, or a node's allocatable) at or above
    /// this percentage is tinted as a warning; at or above 100, as an error.
    pub cpu_warn: u8,
    /// Memory use at or above this percentage is tinted as a warning; at or
    /// above 100, as an error.
    pub mem_warn: u8,
    /// Samples the overview's sparklines keep (one every `metrics_secs`).
    pub metrics_history: usize,
    /// The node shell's image (it runs `nsenter` into the node's
    /// namespaces). Not read from project files.
    pub node_shell_image: String,
    /// The namespace the node shell's pod runs in. Not read from project
    /// files.
    pub node_shell_namespace: String,
    /// `f` on a pod or service whose annotations declare port-forwards
    /// (`k9scli.io/auto-port-forwards`, `b9s.io/port-forwards`) starts them
    /// at once instead of opening the dialog prefilled.
    pub auto_port_forwards: bool,
}

/// The default [`UiConfig::node_shell_image`].
pub const DEFAULT_NODE_SHELL_IMAGE: &str = "busybox:1.36";

/// The default [`UiConfig::log_lines`].
pub const DEFAULT_LOG_LINES: usize = 50_000;

/// The default [`UiConfig::shell_scrollback`].
pub const DEFAULT_SHELL_SCROLLBACK: usize = 5_000;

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
            shell_scrollback: DEFAULT_SHELL_SCROLLBACK,
            cpu_warn: 70,
            mem_warn: 90,
            metrics_history: 60,
            node_shell_image: DEFAULT_NODE_SHELL_IMAGE.to_owned(),
            node_shell_namespace: "default".to_owned(),
            auto_port_forwards: false,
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
    fn sign_in_settings_layer() {
        let config: Config = toml::from_str(
            r#"
            [sign_in]
            when = "auto"
            warn_before = "1h"
            [context."*prod*".sign_in]
            when = "ask"
            [context.prod.sign_in]
            command = ["aws", "sso", "login", "--sso-session", "shop-prod"]
            warn_before = "0"
            "#,
        )
        .unwrap();
        let dev = config.sign_in(&config.context_settings("dev"));
        assert_eq!(dev.when, SignInWhen::Auto);
        assert_eq!(dev.command, None);
        assert_eq!(dev.warn_before_secs, 3600);
        let prod = config.sign_in(&config.context_settings("prod"));
        assert_eq!(prod.when, SignInWhen::Ask);
        assert_eq!(prod.command.unwrap()[4], "shop-prod");
        assert_eq!(prod.warn_before_secs, 0);
        let defaults = Config::default().sign_in(&ContextSettings::default());
        assert_eq!(defaults.when, SignInWhen::Ask);
        assert_eq!(defaults.warn_before_secs, DEFAULT_WARN_BEFORE_SECS);
    }

    #[test]
    fn parses_durations() {
        assert_eq!(parse_duration("0"), Some(0));
        assert_eq!(parse_duration("15m"), Some(900));
        assert_eq!(parse_duration("1h30m"), Some(5400));
        assert_eq!(parse_duration(" 90s "), Some(90));
        assert_eq!(parse_duration("2d"), Some(172_800));
        assert_eq!(parse_duration("15"), Some(15));
        for bad in ["", "m", "15x", "1h30", "-5m"] {
            assert_eq!(parse_duration(bad), None, "{bad}");
        }
    }

    #[test]
    fn assistant_access_defaults_by_protection_and_only_narrows() {
        let config: Config = toml::from_str(
            r#"
            [assistant]
            runtime = "embedded"
            [assistant.tools]
            shell = true
            [context."*prod*"]
            protected = true
            [context.prod-eu]
            assistant = "off"
            [context."*-dev"]
            assistant = "read"
            [context.team-dev]
            assistant = "full"
            "#,
        )
        .unwrap();
        assert_eq!(config.assistant.runtime, BcodeRuntime::Embedded);
        assert!(
            config
                .assistant
                .tools
                .names()
                .contains(&"shell.run".to_owned())
        );
        assert!(
            !config
                .assistant
                .tools
                .names()
                .contains(&"filesystem.write".to_owned())
        );
        assert_eq!(
            config.context_settings("prod").assistant_access(),
            AssistantAccess::Read
        );
        assert_eq!(
            config.context_settings("prod-eu").assistant_access(),
            AssistantAccess::Off
        );
        assert_eq!(
            config.context_settings("dev").assistant_access(),
            AssistantAccess::Full
        );
        // A pattern's `read` is not widened by the exact entry's `full`.
        assert_eq!(
            config.context_settings("team-dev").assistant_access(),
            AssistantAccess::Read
        );
        assert!(AssistantAccess::Off < AssistantAccess::Read);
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
    fn patterns_apply_before_the_exact_name_and_guards_accumulate() {
        let config: Config = toml::from_str(
            r#"
            [context."*"]
            namespace = "default"
            [context."*prod*"]
            protected = true
            namespace = "shop"
            [context."prod-?"]
            read_only = true
            [context.prod-1]
            namespace = "web"
            "#,
        )
        .unwrap();
        let prod = config.context_settings("prod-1");
        assert!(prod.protected, "from *prod*");
        assert!(prod.read_only, "from prod-?");
        assert_eq!(prod.namespace.as_deref(), Some("web"), "exact wins");
        let other = config.context_settings("eu-prod-west");
        assert!(other.protected);
        assert!(!other.read_only);
        assert_eq!(other.namespace.as_deref(), Some("shop"), "more specific");
        let dev = config.context_settings("dev");
        assert!(!dev.protected);
        assert_eq!(dev.namespace.as_deref(), Some("default"));
    }

    #[test]
    fn globs_match_runs_and_single_characters() {
        assert!(glob_matches("*", ""));
        assert!(glob_matches("*prod*", "prod"));
        assert!(glob_matches("*prod*", "eu-prod-1"));
        assert!(!glob_matches("*prod*", "staging"));
        assert!(glob_matches("a*b*c", "axxbyyc"));
        assert!(!glob_matches("a*b*c", "axxbyy"));
        assert!(glob_matches("p?d", "pod"));
        assert!(!glob_matches("p?d", "pd"));
        assert!(glob_matches("ab", "ab"));
        assert!(!glob_matches("ab", "abc"));
        assert!(is_pattern("*x") && is_pattern("x?") && !is_pattern("x"));
    }

    #[test]
    fn unknown_fields_are_refused() {
        assert!(toml::from_str::<Config>("[context.dev]\nprotect = true\n").is_err());
    }
}
