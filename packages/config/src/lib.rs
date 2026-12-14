#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

//! Configuration loading for `b9s`, composed with `bmux_config_composition`
//! the way bmux and bcode compose theirs.
//!
//! # Layers
//!
//! Lowest first; tables merge recursively, and scalars and arrays replace:
//!
//! 1. Built-in defaults.
//! 2. The user file, `config.toml` in the config directory (see
//!    [Directories](#directories)), or `$B9S_CONFIG`. A missing user file is
//!    fine; a missing `$B9S_CONFIG` is an error.
//! 3. Fragments: every `*.toml` in `config.d/` next to the user file, in
//!    filename order. Generated or shared settings (an organization's
//!    protected contexts) can live in their own files.
//! 4. `filters.toml` next to the user file, read as the `[filters]` table
//!    (`[resources.<label>]`, `[events.<label>]`). Filters may also be
//!    declared under `[filters]` in any other layer.
//! 5. Project files: every `b9s.toml` from the root of the git repository
//!    holding the working directory down to the working directory itself,
//!    outermost first, so the nearest wins (outside a repository, only the
//!    working directory's). They are *restricted*: they may set only
//!    [`PROJECT_KEYS`] (which includes `logs`: wrapping and log formats
//!    only change how lines are shown). Anything else (which contexts are protected or
//!    read-only, profiles, key bindings) is dropped with a warning, so a
//!    checked-out repository can't loosen b9s's guards.
//! 6. `$B9S_CONFIG_TOML`: TOML text, so any key can be set from the
//!    environment: `B9S_CONFIG_TOML='ui.color = "16"'`. This is the
//!    `<APP>_CONFIG_TOML` convention bmux and bcode share; no other `B9S_*`
//!    variable is read as configuration.
//! 7. Explicit files (`--config`, repeatable), in order; each must exist.
//!
//! # Profiles and patterns
//!
//! `[profiles.<name>]` holds context settings that a context, or another
//! profile, inherits with `extends = ["<name>", ...]` (left to right, then
//! its own keys). See [`profiles`]. A `[context]` key with `*` or `?` is a
//! name pattern applied before the exact entry; see
//! [`Config::context_settings`].
//!
//! # Directories
//!
//! From [`AppDirs`] for `b9s`: configuration in `$XDG_CONFIG_HOME/b9s`, else
//! `~/.config/b9s` (macOS included, like bmux and bcode; `%APPDATA%\b9s` on
//! Windows); state (saved filters, window layout, logs, crash log) in
//! `$XDG_STATE_HOME/b9s`, else `~/.local/state/b9s` (`%LOCALAPPDATA%\b9s\state`
//! on Windows).
//!
//! # Policies
//!
//! * Symlinks are followed (dotfiles managed by Nix or stow are links).
//! * Duplicates are allowed: a file named twice (say `--config` naming the
//!   user file) applies at each position, as in bmux and bcode.
//! * No containment boundary: `$B9S_CONFIG` and `--config` may be anywhere.
//!   The project search stops at the repository root (a `.git` directory or
//!   worktree file).
//! * The library's default limits: 1 MiB per file, 8 MiB in all, 128 files.
//! * Profile chains are at most 32 deep; cycles are errors.

mod profiles;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub use b9s_config_models::{
    AssistantAccess, AssistantConfig, AssistantTools, BcodeRuntime, ColorMode, ColumnSpec,
    CommandMode, Config, ContextSettings, DeclaredFilters, FilterScreen, GlyphMode, Hotkey,
    LogFormatKind, LogFormatRule, LogsConfig, ProtectedPolicy, SavedFilter, SignIn, SignInSettings,
    SignInWhen, UiConfig, UserCommand, ViewSettings, WrapMode, commands, filters, glob_matches,
    is_pattern, parse_duration, views,
};
pub use bmux_config_composition::{AppDirs, Platform};
use bmux_config_composition::{
    ConfigValue, DecodeDetail, DuplicatePolicy, Layer, LoadContext, Loader, PathSegment,
    Requirement, SearchBoundary, SearchMatches, SearchOrder, SearchPolicy, Source, SourceId,
    SymlinkPolicy, TomlCodec,
};

/// The application name: the directory under the platform's config and
/// state directories.
pub const APPLICATION: &str = "b9s";

/// The user config file's environment override.
pub const CONFIG_ENV: &str = "B9S_CONFIG";

/// The environment variable holding TOML applied over the files.
pub const CONFIG_TOML_ENV: &str = "B9S_CONFIG_TOML";

/// The fragments directory, next to the user config file.
pub const FRAGMENTS_DIR: &str = "config.d";

/// The project file name, looked up from the working directory to the
/// repository root.
pub const PROJECT_FILE: &str = "b9s.toml";

/// Top-level keys a project file may set.
pub const PROJECT_KEYS: [&str; 7] = [
    "aliases",
    "default_context",
    "filters",
    "logs",
    "theme",
    "ui",
    "views",
];

/// `[ui]` keys a project file may not set: what the node shell runs, and
/// where (a repository must not choose the image of a privileged pod).
pub const PROJECT_UI_DENIED: [&str; 2] = ["node_shell_image", "node_shell_namespace"];

/// Declared saved filters, next to the user config file.
pub const FILTERS_FILE: &str = "filters.toml";

/// How far the project search walks up looking for the repository root.
const MAX_PROJECT_DEPTH: usize = 64;

const DEFAULTS_LAYER: &str = "defaults";
const USER_LAYER: &str = "user";
const FRAGMENTS_LAYER: &str = "config.d";
const FILTERS_LAYER: &str = "filters";
const PROJECT_LAYER: &str = "project";

/// Errors loading configuration.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// A file could not be read.
    #[error("cannot read {path}: {source}")]
    Read {
        /// The file.
        path: PathBuf,
        /// The cause.
        source: std::io::Error,
    },
    /// The merged configuration is invalid.
    #[error("invalid configuration: {0}")]
    Invalid(String),
    /// A layer could not be read or parsed.
    #[error("{origin}: {kind}{location}")]
    Layer {
        /// The file or layer.
        origin: String,
        /// What went wrong.
        kind: String,
        /// ` at line L, column C` for syntax errors.
        location: String,
    },
    /// A value has the wrong shape.
    #[error("{origin}: invalid value at `{key}`: {detail}")]
    Decode {
        /// The file or layer that set it.
        origin: String,
        /// Dotted key path.
        key: String,
        /// What is wrong.
        detail: String,
    },
    /// A profile is unknown, or profiles extend each other in a cycle.
    #[error("{origin}: `{key}`: {detail}")]
    Profile {
        /// The file or layer that set the key.
        origin: String,
        /// Dotted key path.
        key: String,
        /// What is wrong.
        detail: String,
    },
    /// No config directory could be determined.
    #[error("cannot determine the config directory (is $HOME set?)")]
    NoConfigDir,
    /// Writing a file failed.
    #[error("cannot write {path}: {source}")]
    Write {
        /// The file.
        path: PathBuf,
        /// The cause.
        source: std::io::Error,
    },
}

/// One layer that contributed to a [`Loaded`] configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayerSource {
    /// What it is: `defaults`, `user`, `config.d`, `filters`, `project`,
    /// [`CONFIG_TOML_ENV`] or `--config #N`.
    pub layer: String,
    /// The file, for file layers.
    pub path: Option<PathBuf>,
}

impl std::fmt::Display for LayerSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match (&self.path, self.layer.as_str()) {
            (Some(path), _) => write!(f, "{}", path.display()),
            (None, DEFAULTS_LAYER) => f.write_str("built-in defaults"),
            (None, CONFIG_TOML_ENV) => write!(f, "${CONFIG_TOML_ENV}"),
            (None, layer) => f.write_str(layer),
        }
    }
}

/// A loaded configuration plus where it came from.
#[derive(Debug, Clone, Default)]
pub struct Loaded {
    /// The merged config.
    pub config: Config,
    /// Files that contributed, lowest layer first.
    pub sources: Vec<PathBuf>,
    /// Every layer that contributed (files, the environment, defaults),
    /// lowest first.
    pub layers: Vec<LayerSource>,
    /// Where each value was set: dotted key (`context.prod.protected`) to
    /// the layer, with ` (profile <name>)` when a context inherited it.
    pub origins: BTreeMap<String, String>,
    /// Non-fatal problems (ignored project keys, …).
    pub warnings: Vec<String>,
}

impl Loaded {
    /// The context to open: `requested`, else `default_context`, else the
    /// kubeconfig's `current`.
    #[must_use]
    pub fn context_name(&self, requested: Option<&str>, current: Option<&str>) -> Option<String> {
        requested
            .or(self.config.default_context.as_deref())
            .or(current)
            .map(str::to_owned)
    }
}

/// The process environment (variables that are not UTF-8 are skipped).
#[must_use]
pub fn process_environment() -> BTreeMap<String, String> {
    std::env::vars_os()
        .filter_map(|(key, value)| Some((key.into_string().ok()?, value.into_string().ok()?)))
        .collect()
}

/// b9s's directories for this platform and process environment.
///
/// # Errors
///
/// * [`ConfigError::NoConfigDir`] if the home directory is unknown
pub fn app_dirs() -> Result<AppDirs, ConfigError> {
    AppDirs::resolve(APPLICATION, &process_environment(), Platform::current())
        .map_err(|_| ConfigError::NoConfigDir)
}

/// The home directory (`$HOME`, or `%USERPROFILE%` on Windows).
#[must_use]
pub fn home_dir() -> Option<PathBuf> {
    bmux_config_composition::home_dir(&process_environment(), Platform::current())
}

/// The config directory: `$XDG_CONFIG_HOME/b9s`, else `~/.config/b9s`
/// (`%APPDATA%\b9s` on Windows).
///
/// # Errors
///
/// * [`ConfigError::NoConfigDir`] if the home directory is unknown
pub fn config_dir() -> Result<PathBuf, ConfigError> {
    app_dirs().map(|dirs| dirs.config)
}

/// The user config file path (`$B9S_CONFIG` overrides).
///
/// # Errors
///
/// * [`ConfigError::NoConfigDir`] if no config directory can be determined
pub fn user_config_path() -> Result<PathBuf, ConfigError> {
    user_config_path_in(&process_environment(), Platform::current())
}

/// [`user_config_path`] for an explicit environment and platform.
///
/// # Errors
///
/// * [`ConfigError::NoConfigDir`] if no config directory can be determined
pub fn user_config_path_in(
    environment: &BTreeMap<String, String>,
    platform: Platform,
) -> Result<PathBuf, ConfigError> {
    if let Some(path) = environment.get(CONFIG_ENV).filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(path));
    }
    AppDirs::resolve(APPLICATION, environment, platform)
        .map(|dirs| dirs.config_file())
        .map_err(|_| ConfigError::NoConfigDir)
}

/// The state directory for saved filters, window layout, logs and the
/// crash log: `$XDG_STATE_HOME/b9s`, else `~/.local/state/b9s`.
#[must_use]
pub fn state_dir() -> Option<PathBuf> {
    state_dir_in(&process_environment(), Platform::current())
}

/// [`state_dir`] for a given environment and platform.
#[must_use]
pub fn state_dir_in(
    environment: &std::collections::BTreeMap<String, String>,
    platform: Platform,
) -> Option<PathBuf> {
    AppDirs::resolve(APPLICATION, environment, platform)
        .ok()
        .map(|dirs| dirs.state)
}

/// Expand a leading `~` to the home directory (unchanged when it is
/// unknown).
#[must_use]
pub fn expand_home(path: &str) -> PathBuf {
    bmux_config_composition::expand_home(path, &process_environment(), Platform::current())
        .unwrap_or_else(|_| PathBuf::from(path))
}

/// Which project files to read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ProjectFiles {
    /// None.
    #[default]
    None,
    /// Exactly this file (skipped when missing).
    File(PathBuf),
    /// Every [`PROJECT_FILE`] from this directory up to its repository root.
    Search(PathBuf),
}

/// Which layers to load.
#[derive(Clone, Default)]
pub struct LoadOptions {
    /// The user file (`None` skips it).
    pub user: Option<PathBuf>,
    /// The fragments directory (`None` skips it).
    pub fragments: Option<PathBuf>,
    /// Declared saved filters (`None` skips it).
    pub filters: Option<PathBuf>,
    /// Project files.
    pub project: ProjectFiles,
    /// Explicit files, applied last in order; each must exist.
    pub explicit: Vec<PathBuf>,
    /// The environment: [`CONFIG_ENV`] makes the user file required and
    /// [`CONFIG_TOML_ENV`] is a layer. Empty reads neither.
    pub environment: BTreeMap<String, String>,
    /// The directory relative paths are anchored to (`None`: the process's).
    pub cwd: Option<PathBuf>,
}

impl std::fmt::Debug for LoadOptions {
    // The environment may hold credentials: list only what is set.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoadOptions")
            .field("user", &self.user)
            .field("fragments", &self.fragments)
            .field("filters", &self.filters)
            .field("project", &self.project)
            .field("explicit", &self.explicit)
            .field("environment", &self.environment.len())
            .field("cwd", &self.cwd)
            .finish()
    }
}

impl LoadOptions {
    /// The standard layers for this process: its environment and working
    /// directory, and `explicit`.
    ///
    /// # Errors
    ///
    /// * [`ConfigError::NoConfigDir`] if no config directory can be determined
    /// * [`ConfigError::Read`] if the working directory is unavailable
    pub fn standard(explicit: Vec<PathBuf>) -> Result<Self, ConfigError> {
        let cwd = std::env::current_dir().map_err(|source| ConfigError::Read {
            path: PathBuf::from("."),
            source,
        })?;
        Self::standard_in(&cwd, process_environment(), Platform::current(), explicit)
    }

    /// The standard layers for an explicit working directory, environment
    /// and platform: the user file and its `config.d/` and `filters.toml`,
    /// project files from `cwd` up, `$B9S_CONFIG_TOML`, and `explicit`.
    ///
    /// # Errors
    ///
    /// * [`ConfigError::NoConfigDir`] if no config directory can be determined
    pub fn standard_in(
        cwd: &Path,
        environment: BTreeMap<String, String>,
        platform: Platform,
        explicit: Vec<PathBuf>,
    ) -> Result<Self, ConfigError> {
        let user = user_config_path_in(&environment, platform)?;
        let user = if user.is_relative() {
            cwd.join(user)
        } else {
            user
        };
        let fragments = user.parent().map(|dir| dir.join(FRAGMENTS_DIR));
        let filters = user.parent().map(|dir| dir.join(FILTERS_FILE));
        Ok(Self {
            user: Some(user),
            fragments,
            filters,
            project: ProjectFiles::Search(cwd.to_owned()),
            explicit,
            environment,
            cwd: Some(cwd.to_owned()),
        })
    }

    /// Every file whose change should reload the configuration, existing
    /// or not: the user file, `filters.toml`, each project file the search
    /// could find, and the explicit files. (`config.d/` is a directory:
    /// watch [`LoadOptions::fragments`]' entries too.)
    #[must_use]
    pub fn watched_files(&self) -> Vec<PathBuf> {
        let project = match &self.project {
            ProjectFiles::None => Vec::new(),
            ProjectFiles::File(path) => vec![path.clone()],
            ProjectFiles::Search(start) => project_dirs(start)
                .into_iter()
                .map(|dir| dir.join(PROJECT_FILE))
                .collect(),
        };
        self.user
            .iter()
            .chain(self.filters.iter())
            .cloned()
            .chain(project)
            .chain(self.explicit.iter().cloned())
            .collect()
    }

    fn user_required(&self) -> bool {
        self.environment
            .get(CONFIG_ENV)
            .is_some_and(|value| !value.is_empty())
    }
}

/// The directories a project search visits: `start` and its ancestors up
/// to the first holding `.git` (inclusive), nearest first; only `start`
/// when none does.
fn project_dirs(start: &Path) -> Vec<PathBuf> {
    let start = std::fs::canonicalize(start).unwrap_or_else(|_| start.to_owned());
    let mut dirs = Vec::new();
    let mut dir = Some(start.as_path());
    while let Some(path) = dir {
        if dirs.len() > MAX_PROJECT_DEPTH {
            break;
        }
        dirs.push(path.to_owned());
        if std::fs::symlink_metadata(path.join(".git")).is_ok() {
            return dirs;
        }
        dir = path.parent();
    }
    vec![start]
}

/// Load the standard layers.
///
/// # Errors
///
/// * [`ConfigError`] if a file exists but cannot be read or parsed, or the
///   merged result is invalid
pub fn load() -> Result<Loaded, ConfigError> {
    load_with(&LoadOptions::standard(Vec::new())?)
}

/// Load a user file and a project file (missing files are skipped).
///
/// # Errors
///
/// * [`ConfigError`] as for [`load`]
pub fn load_from(user: Option<&Path>, project: Option<&Path>) -> Result<Loaded, ConfigError> {
    load_with(&LoadOptions {
        user: user.map(Path::to_owned),
        project: project.map_or(ProjectFiles::None, |p| ProjectFiles::File(p.to_owned())),
        ..LoadOptions::default()
    })
}

fn layer_label(sources: &[Source], id: Option<SourceId>) -> String {
    id.and_then(|id| sources.iter().find(|s| s.id == id))
        .map_or_else(
            || "configuration".to_owned(),
            |s| {
                LayerSource {
                    layer: s.layer.clone(),
                    path: s.path.clone(),
                }
                .to_string()
            },
        )
}

fn layer_error(error: bmux_config_composition::Error, sources: &[Source]) -> ConfigError {
    ConfigError::Layer {
        origin: layer_label(sources, error.source),
        kind: describe_kind(error.kind),
        location: error
            .location
            .map_or_default(|l| format!(" at line {}, column {}", l.line, l.column)),
    }
}

fn describe_kind(kind: bmux_config_composition::ErrorKind) -> String {
    use bmux_config_composition::ErrorKind;
    match kind {
        ErrorKind::Missing => "no such file".to_owned(),
        ErrorKind::Parse => "invalid TOML".to_owned(),
        ErrorKind::NotRegular => "not a regular file".to_owned(),
        ErrorKind::Limit => "too large (more than 1 MiB, or too deeply nested)".to_owned(),
        ErrorKind::Io => "cannot be read".to_owned(),
        kind => format!("{kind:?}"),
    }
}

/// Build the loader for `options`.
fn loader(options: &LoadOptions) -> Result<Loader, ConfigError> {
    let defaults = TomlCodec::from_serde(&Config::default())
        .map_err(|e| ConfigError::Invalid(format!("built-in defaults: {:?}", e.kind)))?;
    let mut builder = Loader::builder()
        .defaults(defaults)
        .symlinks(SymlinkPolicy::Follow)
        .duplicates(DuplicatePolicy::Allow);
    if let Some(user) = &options.user {
        let requirement = if options.user_required() {
            Requirement::Required
        } else {
            Requirement::Optional
        };
        builder = builder.file(USER_LAYER, Some(user), requirement);
    }
    if let Some(fragments) = &options.fragments {
        builder = builder.layer(
            FRAGMENTS_LAYER,
            Layer::Fragments {
                directory: fragments.clone(),
                extension: "toml".to_owned(),
                requirement: Requirement::Optional,
            },
        );
    }
    builder = builder.file(
        FILTERS_LAYER,
        options.filters.as_deref(),
        Requirement::Optional,
    );
    match &options.project {
        ProjectFiles::None => {}
        ProjectFiles::File(path) => {
            builder = builder.file(PROJECT_LAYER, Some(path), Requirement::Optional);
        }
        ProjectFiles::Search(start) => {
            let dirs = project_dirs(start);
            builder = builder.layer(
                PROJECT_LAYER,
                Layer::AncestorSearch {
                    start: dirs.first().cloned(),
                    file_name: PROJECT_FILE.to_owned(),
                    max_depth: dirs.len().saturating_sub(1),
                    policy: SearchPolicy {
                        matches: SearchMatches::All,
                        order: SearchOrder::OuterFirst,
                        boundary: SearchBoundary::git_repository(),
                    },
                },
            );
        }
    }
    builder = builder.layer(
        CONFIG_TOML_ENV,
        Layer::EnvironmentText {
            variable: CONFIG_TOML_ENV.to_owned(),
        },
    );
    for (i, path) in options.explicit.iter().enumerate() {
        builder = builder.file(
            format!("--config #{}", i + 1),
            Some(path),
            Requirement::Required,
        );
    }
    builder.build().map_err(|e| layer_error(e, &[]))
}

/// Load the layers `options` names.
///
/// # Errors
///
/// * [`ConfigError`] if a file cannot be read or parsed, an explicit file
///   is missing, a profile is unknown or cyclic, or the merged result is
///   invalid
pub fn load_with(options: &LoadOptions) -> Result<Loaded, ConfigError> {
    let required_user = options.user.iter().filter(|_| options.user_required());
    for path in required_user.chain(&options.explicit) {
        if !path.is_file() {
            return Err(ConfigError::Read {
                path: path.clone(),
                source: std::io::Error::new(std::io::ErrorKind::NotFound, "no such file"),
            });
        }
    }
    let loader = loader(options)?;
    let cwd = match &options.cwd {
        Some(cwd) => cwd.clone(),
        None => std::env::current_dir().map_err(|source| ConfigError::Read {
            path: PathBuf::from("."),
            source,
        })?,
    };
    let context =
        LoadContext::new(cwd, options.environment.clone()).map_err(|e| layer_error(e, &[]))?;
    let captured = loader.capture(&context).map_err(|e| layer_error(e, &[]))?;
    let sources = captured.sources().to_vec();
    let user = options.user.as_deref();
    let mut warnings = Vec::new();
    let captured = captured
        .try_map_documents(&TomlCodec, |source, value| {
            Ok::<_, bmux_config_composition::Error>(match source.layer.as_str() {
                FILTERS_LAYER => {
                    ConfigValue::Table(BTreeMap::from([("filters".to_owned(), value)]))
                }
                PROJECT_LAYER => restrict_project(value, source, user, &mut warnings),
                _ => value,
            })
        })
        .map_err(|e| layer_error(e, &sources))?;
    let mut resolved = captured
        .resolve(&TomlCodec)
        .map_err(|e| layer_error(e, &sources))?;
    let inherited = profiles::resolve(&mut resolved.document).map_err(|error| {
        let origin = resolved.document.origin(&error.path);
        ConfigError::Profile {
            origin: layer_label(&sources, origin),
            key: dotted(&error.path),
            detail: error.detail,
        }
    })?;
    let mut config: Config = resolved
        .decode_located()
        .map_err(|failure| ConfigError::Decode {
            origin: layer_label(&sources, failure.error.source),
            key: dotted(&failure.path),
            detail: describe(&failure.detail),
        })?;
    validate(&config)?;
    warnings.extend(command_warnings(&config));
    let origins = origins(&resolved.document, &sources, &inherited);
    warnings.extend(log_format_warnings(&config, &origins));
    for (kind, view) in &mut config.views {
        view.origin = origins.get(&format!("views.{kind}.columns")).cloned();
    }
    warnings.extend(view_warnings(&config));
    warnings.extend(hotkey_warnings(&config));
    Ok(Loaded {
        config,
        sources: sources.iter().filter_map(|s| s.path.clone()).collect(),
        layers: sources
            .iter()
            .map(|s| LayerSource {
                layer: s.layer.clone(),
                path: s.path.clone(),
            })
            .collect(),
        origins,
        warnings,
    })
}

/// A project file's document with keys outside [`PROJECT_KEYS`] removed.
fn restrict_project(
    value: ConfigValue,
    source: &Source,
    user: Option<&Path>,
    warnings: &mut Vec<String>,
) -> ConfigValue {
    let ConfigValue::Table(mut table) = value else {
        return value;
    };
    let ignored: Vec<String> = table
        .keys()
        .filter(|k| !PROJECT_KEYS.contains(&k.as_str()))
        .cloned()
        .collect();
    let file = source
        .path
        .as_ref()
        .map_or_else(|| PROJECT_FILE.to_owned(), |p| p.display().to_string());
    let elsewhere = user.map_or_else(|| "the user config".to_owned(), |p| p.display().to_string());
    for key in &ignored {
        table.remove(key);
        warnings.push(format!(
            "{file}: `{key}` is ignored in project files (set it in {elsewhere})"
        ));
    }
    if let Some(ConfigValue::Table(ui)) = table.get_mut("ui") {
        for key in PROJECT_UI_DENIED {
            if ui.remove(key).is_some() {
                warnings.push(format!(
                    "{file}: `ui.{key}` is ignored in project files (set it in {elsewhere})"
                ));
            }
        }
    }
    ConfigValue::Table(table)
}

/// Each leaf value's layer, keyed by its dotted path.
fn origins(
    document: &bmux_config_composition::Document,
    sources: &[Source],
    inherited: &profiles::Inherited,
) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let mut stack: Vec<(Vec<PathSegment>, &ConfigValue)> = vec![(Vec::new(), &document.value)];
    while let Some((path, value)) = stack.pop() {
        if let ConfigValue::Table(entries) = value {
            for (key, value) in entries {
                let mut child = path.clone();
                child.push(PathSegment::Key(key.clone()));
                stack.push((child, value));
            }
            continue;
        }
        let layer = layer_label(sources, document.origin(&path));
        let label = match inherited.get(&path) {
            Some(profile) => format!("{layer} (profile {profile})"),
            None => layer,
        };
        out.insert(dotted(&path), label);
    }
    out
}

fn dotted(path: &[PathSegment]) -> String {
    let mut out = String::new();
    for segment in path {
        match segment {
            PathSegment::Key(key) => {
                if !out.is_empty() {
                    out.push('.');
                }
                out.push_str(key);
            }
            PathSegment::Index(i) => {
                out.push('[');
                out.push_str(&i.to_string());
                out.push(']');
            }
        }
    }
    if out.is_empty() {
        out.push_str("<root>");
    }
    out
}

fn describe(detail: &DecodeDetail) -> String {
    match detail {
        DecodeDetail::UnknownField { field, expected } => {
            format!("unknown field `{field}`, expected one of {expected:?}")
        }
        DecodeDetail::MissingField { field } => format!("missing field `{field}`"),
        DecodeDetail::InvalidType { expected } => format!("invalid type, expected {expected}"),
        DecodeDetail::InvalidValue { expected } => format!("invalid value, expected {expected}"),
        DecodeDetail::UnknownVariant { expected } => {
            format!("unknown variant, expected one of {expected:?}")
        }
        _ => "invalid value".to_owned(),
    }
}

/// What is wrong with the user commands (shown as warnings: the rest of
/// the configuration still loads, and a broken command is not offered).
#[must_use]
pub fn command_warnings(config: &Config) -> Vec<String> {
    let mut out = Vec::new();
    for (name, command) in &config.commands {
        for problem in command.problems() {
            out.push(format!("commands.{name}: {problem}"));
        }
    }
    out
}

/// What is wrong with `[[logs.formats]]` rules, each with the layer that
/// set them (a broken rule is skipped; the others still apply).
#[must_use]
pub fn log_format_warnings(config: &Config, origins: &BTreeMap<String, String>) -> Vec<String> {
    b9s_logs::rules::problems(&config.logs.formats)
        .into_iter()
        .map(|problem| {
            origins
                .get("logs.formats")
                .map_or_else(|| problem.to_string(), |o| format!("{o}: {problem}"))
        })
        .collect()
}

/// What is wrong with `[views]` columns, each with the layer that set them
/// (a broken column is left out; the rest of the view applies).
#[must_use]
pub fn view_warnings(config: &Config) -> Vec<String> {
    let mut out = Vec::new();
    for (kind, view) in &config.views {
        let at = |i: usize| {
            let place = format!("views.{kind}.columns[{i}]");
            view.origin
                .as_ref()
                .map_or_else(|| place.clone(), |o| format!("{o}: {place}"))
        };
        for (i, spec) in view.columns.iter().enumerate() {
            match ColumnSpec::parse(spec) {
                Err(problem) => out.push(format!("{}: {problem}", at(i))),
                Ok(column) => {
                    if let Some(path) = &column.path
                        && let Err(e) = b9s_kube_models::jsonpath::JsonPath::parse(path)
                    {
                        out.push(format!("{}: {e}", at(i)));
                    }
                }
            }
        }
    }
    out
}

/// What is wrong with `[hotkeys]` (a broken one is not bound).
#[must_use]
pub fn hotkey_warnings(config: &Config) -> Vec<String> {
    let mut out = Vec::new();
    for (name, hotkey) in &config.hotkeys {
        if hotkey.key.trim().is_empty() {
            out.push(format!("hotkeys.{name}: no key"));
        }
        if hotkey.command.trim().is_empty() {
            out.push(format!("hotkeys.{name}: no command"));
        }
    }
    out
}

fn validate(config: &Config) -> Result<(), ConfigError> {
    let sign_ins = std::iter::once(("sign_in".to_owned(), &config.sign_in)).chain(
        config
            .context
            .iter()
            .map(|(name, settings)| (format!("context.{name}.sign_in"), &settings.sign_in)),
    );
    for (at, sign_in) in sign_ins {
        if let Some(warn) = &sign_in.warn_before
            && parse_duration(warn).is_none()
        {
            return Err(ConfigError::Invalid(format!(
                "{at}.warn_before: `{warn}` is not a duration (15m, 1h, 90s, 0)"
            )));
        }
        if sign_in
            .command
            .as_ref()
            .is_some_and(|c| c.first().is_none_or(|p| p.trim().is_empty()))
        {
            return Err(ConfigError::Invalid(format!(
                "{at}.command: name the program first"
            )));
        }
    }
    if let Some(problem) = config.filters.invalid_labels().first() {
        return Err(ConfigError::Invalid(format!("saved filter {problem}")));
    }
    if let Some((alias, _)) = config
        .aliases
        .iter()
        .find(|(alias, target)| alias.trim().is_empty() || target.trim().is_empty())
    {
        return Err(ConfigError::Invalid(format!(
            "alias `{alias}` needs a name and a resource"
        )));
    }
    Ok(())
}

/// A commented starter config for `b9s config init`.
#[must_use]
#[allow(clippy::too_many_lines)] // one TOML document, every section commented
pub const fn starter_config() -> &'static str {
    r#"# b9s configuration. Clusters, users and contexts come from your
# kubeconfig; this file adds what kubectl has no place for.
#
# Layers, lowest first: this file; every *.toml in config.d/ next to it, in
# filename order; filters.toml next to it; b9s.toml files from the git
# repository root down to the working directory (only aliases,
# default_context, filters, logs, theme, ui and views); $B9S_CONFIG_TOML; then each
# `b9s --config FILE`. `b9s config show` prints the result and its sources.
#
# Any key can come from the environment as TOML:
#   B9S_CONFIG_TOML='ui.color = "16"' b9s
#   B9S_CONFIG_TOML='context.dev.namespace = "shop"' b9s get pods

# default_context = "dev"   # else the kubeconfig's current-context
# theme = "nord"            # pins a palette; otherwise b9s follows bcode's (`T` picks)

# [context.prod]
# protected = true   # writes need the context name typed
# read_only = true   # refuse every write
# namespace = "shop" # open in this namespace
# assistant = "off"  # the assistant: "off", "read" or "full" (protected: "read" unless set)
# [context.dev]
# node_shell = true  # allow the node shell (`s` on a Node: a privileged pod); off by default

# Profiles: settings several contexts share. A profile may extend others.
# [profiles.guarded]
# protected = true
# [profiles.locked]
# extends = ["guarded"]
# read_only = true
# [context.prod-eu]
# extends = ["locked"]
# namespace = "shop"   # its own keys win over the profiles'

# A key with * or ? matches context names; matching patterns apply before
# the exact entry, and a guard a pattern turns on stays on.
# [context."*prod*"]
# protected = true

# Signing in again when a context's exec plugin says its sign-in expired (an
# AWS SSO session behind `aws eks get-token`): b9s asks, runs the command in a
# terminal pane, then reconnects. Per context too; not read from project files.
# [sign_in]
# when = "ask"          # "ask", "auto" (sign in at once) or "never" (only say how)
# warn_before = "15m"   # warn in the header before an SSO sign-in expires; "0": never
# [context.prod.sign_in]
# command = ["aws", "sso", "login", "--sso-session", "shop-prod"]  # else aws sso login --profile <the plugin's>

# The assistant (ctrl+k): Bcode conversations with b9s's Kubernetes tools.
# Reads go straight to the cluster (Secret values never reach the model);
# writes always open b9s's confirmation. Not read from project files.
# [assistant]
# disabled = false
# runtime = "auto"             # "auto", "installed" or "embedded"
# bcode = "~/bin/bcode"        # an installed Bcode (else --bcode or BCODE_BIN)
# instructions = "Namespaces ending in -canary take 5% of traffic."
# instructions_file = "~/notes/clusters.md"
# show_exec = true             # show its exec_command live in a read-only Shell pane tab
# [assistant.tools]            # Bcode's own tools beside b9s's
# file_reads = true
# file_writes = false
# shell = false                # kubectl in a shell would skip b9s's confirmations
# web = true
# extra = []                   # more Bcode tools by name

# Extra names for kinds in the palette (short names like `po` always work).
# [aliases]
# dp = "deployments"

# [ui]
# metrics_secs = 15   # how often CPU and memory are sampled
# cpu_warn = 70       # tint CPU use at or above this % (of request, limit, allocatable)
# mem_warn = 90       # the same for memory
# node_shell_image = "busybox:1.36"  # the node shell's image (not from project files)
# node_shell_namespace = "default"   # where its pod runs (not from project files)
# auto_port_forwards = false         # `f` starts what k9scli.io/auto-port-forwards declares
# shell_scrollback = 5000            # rows of history a terminal pane keeps (shift+pageup scrolls)

# Columns per kind, in order; HEADER:jsonpath adds one (|R right, |N numeric,
# |W wide only, |H hidden).
# [views.pods]
# columns = ["NAME", "READY", "IMAGE:.spec.containers[*].image", "TEAM:.metadata.labels.team|R", "AGE"]

# A key that runs a palette command (global; not from project files).
# [hotkeys.shop-web]
# key = "shift+1"
# command = "po -n shop name:web*"

# Logs: how long lines show (`w` cycles), and how an app's lines are read.
# Without a rule, b9s reads JSON, logfmt with a level key, and klog; other
# lines get no level. Rules match in order; the first match wins.
# [logs]
# wrap = "soft"                  # "off" (cut, scroll sideways), "soft" (words), "hard"
# [[logs.formats]]
# namespace = "shop"             # globs, all optional
# pod = "web-*"
# container = "app"
# labels = { app = "web" }
# format = "regex"               # "auto", "json", "logfmt", "klog", "regex", "none"
# pattern = '^(?<time>\S+) \[(?<level>\w+)\] (?<msg>.*)$'
# levels = { error = ["ERR", "E"], warn = ["WRN"] }

# Your own commands (k9s's plugins), in the palette, help and right-click
# menus. Variables: {context} {namespace} {name} {kind} {group} {version}
# {resource} {uid} {labels.<key>} {selection} (an argument that is exactly
# {selection} becomes one argument per marked row). The command gets
# KUBECONFIG, B9S_CONTEXT and B9S_NAMESPACE (alt+u lists background runs).
# Not read from project files.
# [commands.top-pod]
# key = "ctrl+t"                 # optional, in the resources scope
# kinds = ["pods"]               # "*" (the default): every kind
# description = "kubectl top for the pod"
# command = ["kubectl", "top", "pod", "{name}", "-n", "{namespace}", "--context", "{context}"]
# mode = "background"            # "foreground" (default: b9s steps aside), or "pane" (inside b9s)
# confirm = false                # the default asks first; false also runs read-only
# protected = "typed"            # or "deny" in protected contexts

# Every key is rebindable: `b9s config keys` lists the scopes, actions and
# defaults. A key bound to an action replaces its defaults; "" unbinds.
# [keys.resources]
# x = "delete"
# [keys.global]
# "ctrl+w m" = "pane-maximize"
"#
}

/// Write the starter config if no user config exists. Returns its path.
///
/// # Errors
///
/// * [`ConfigError::Write`] if the file cannot be created
/// * [`ConfigError::NoConfigDir`] if no config directory can be determined
pub fn init() -> Result<(PathBuf, bool), ConfigError> {
    let path = user_config_path()?;
    if path.exists() {
        return Ok((path, false));
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|source| ConfigError::Write {
            path: parent.to_owned(),
            source,
        })?;
    }
    std::fs::write(&path, starter_config()).map_err(|source| ConfigError::Write {
        path: path.clone(),
        source,
    })?;
    Ok((path, true))
}

#[cfg(test)]
mod tests;
