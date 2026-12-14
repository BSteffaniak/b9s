use super::*;
use b9s_test_support::TempDir;

fn write(path: &Path, text: &str) -> PathBuf {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, text).unwrap();
    path.to_owned()
}

fn env(vars: &[(&str, &str)]) -> BTreeMap<String, String> {
    vars.iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

/// A home with an XDG config dir and a git repository `repo/` holding
/// `repo/a/b`, all under one temp dir.
struct Layout {
    dir: TempDir,
}

impl Layout {
    fn new() -> Self {
        let dir = TempDir::new();
        std::fs::create_dir_all(dir.path().join("home/repo/.git")).unwrap();
        std::fs::create_dir_all(dir.path().join("home/repo/a/b")).unwrap();
        Self { dir }
    }
    fn home(&self) -> PathBuf {
        self.dir.path().join("home")
    }
    fn repo(&self) -> PathBuf {
        self.home().join("repo")
    }
    fn user(&self) -> PathBuf {
        self.home().join(".config/b9s/config.toml")
    }
    fn environment(&self, extra: &[(&str, &str)]) -> BTreeMap<String, String> {
        let mut environment = env(extra);
        environment.insert("HOME".to_owned(), self.home().display().to_string());
        environment
    }
    fn options(&self, cwd: &Path, extra: &[(&str, &str)], explicit: Vec<PathBuf>) -> LoadOptions {
        LoadOptions::standard_in(cwd, self.environment(extra), Platform::Unix, explicit).unwrap()
    }
}

#[test]
fn every_layer_applies_in_order() {
    let layout = Layout::new();
    let config_dir = layout.home().join(".config/b9s");
    // Each layer sets `ui.metrics_secs` and a key only it sets.
    write(
        &layout.user(),
        "default_context = \"user\"\n[ui]\nmetrics_secs = 1\n",
    );
    write(
        &config_dir.join("config.d/10.toml"),
        "[ui]\nmetrics_secs = 2\n[aliases]\nfr = \"fragment\"\n",
    );
    write(
        &config_dir.join("filters.toml"),
        "[resources.mine]\nfilter = \"a\"\n",
    );
    write(
        &layout.repo().join(PROJECT_FILE),
        "theme = \"repo\"\n[ui]\nmetrics_secs = 3\n",
    );
    write(
        &layout.repo().join("a").join(PROJECT_FILE),
        "[ui]\nmetrics_secs = 4\nlog_lines = 7\n",
    );
    let explicit = write(
        &layout.dir.path().join("extra.toml"),
        "[ui]\nnotify = false\n",
    );
    let cwd = layout.repo().join("a/b");
    let options = layout.options(
        &cwd,
        &[("B9S_CONFIG_TOML", "ui.metrics_secs = 5\n")],
        vec![explicit],
    );
    let loaded = load_with(&options).unwrap();
    let config = &loaded.config;
    assert_eq!(config.ui.metrics_secs, 5, "environment over files");
    assert_eq!(config.default_context.as_deref(), Some("user"));
    assert_eq!(config.aliases["fr"], "fragment");
    assert_eq!(config.filters.resources["mine"].filter, "a");
    assert_eq!(config.theme.as_deref(), Some("repo"));
    assert_eq!(config.ui.log_lines, 7, "nearer project file");
    assert!(!config.ui.notify, "explicit file");
    let layers: Vec<&str> = loaded.layers.iter().map(|l| l.layer.as_str()).collect();
    assert_eq!(
        layers,
        [
            "defaults",
            "user",
            "config.d",
            "filters",
            "project",
            "project",
            "B9S_CONFIG_TOML",
            "--config #1"
        ]
    );
    assert_eq!(loaded.origins["ui.metrics_secs"], "$B9S_CONFIG_TOML");
    assert_eq!(loaded.origins["ui.color"], "built-in defaults");
    assert!(loaded.origins["ui.log_lines"].ends_with("a/b9s.toml"));
    // Both project files are watched and reported as sources.
    assert_eq!(
        loaded
            .sources
            .iter()
            .filter(|p| p.ends_with(PROJECT_FILE))
            .count(),
        2
    );
}

#[test]
fn explicit_files_apply_last_in_order() {
    let layout = Layout::new();
    write(&layout.user(), "[ui]\nmetrics_secs = 1\n");
    let one = write(
        &layout.dir.path().join("1.toml"),
        "[ui]\nmetrics_secs = 2\n",
    );
    let two = write(
        &layout.dir.path().join("2.toml"),
        "[ui]\nmetrics_secs = 3\n",
    );
    let options = layout.options(
        &layout.repo(),
        &[("B9S_CONFIG_TOML", "ui.metrics_secs = 9")],
        vec![one, two],
    );
    assert_eq!(load_with(&options).unwrap().config.ui.metrics_secs, 3);
}

#[test]
fn later_layers_merge_into_earlier_tables() {
    let dir = TempDir::new();
    let user = write(
        &dir.path().join("config.toml"),
        "[context.prod]\nprotected = true\n",
    );
    let explicit = write(
        &dir.path().join("extra.toml"),
        "[context.prod]\nread_only = true\n",
    );
    let loaded = load_with(&LoadOptions {
        user: Some(user),
        explicit: vec![explicit],
        ..LoadOptions::default()
    })
    .unwrap();
    let prod = loaded.config.context_settings("prod");
    assert!(prod.protected);
    assert!(prod.read_only);
}

#[test]
fn project_search_stops_at_the_repository_root() {
    let layout = Layout::new();
    // Above the repository: never read.
    write(&layout.home().join(PROJECT_FILE), "theme = \"outside\"\n");
    let cwd = layout.repo().join("a/b");
    let loaded = load_with(&layout.options(&cwd, &[], Vec::new())).unwrap();
    assert_eq!(loaded.config.theme, None);
    let watched = layout.options(&cwd, &[], Vec::new()).watched_files();
    let projects: Vec<_> = watched
        .iter()
        .filter(|p| p.ends_with(PROJECT_FILE))
        .collect();
    assert_eq!(
        projects.len(),
        3,
        "b, a and the repository root: {projects:?}"
    );
    // A worktree's `.git` is a file; it is a root too.
    std::fs::remove_dir(layout.repo().join(".git")).unwrap();
    write(&layout.repo().join(".git"), "gitdir: elsewhere\n");
    write(&layout.repo().join(PROJECT_FILE), "theme = \"repo\"\n");
    let loaded = load_with(&layout.options(&cwd, &[], Vec::new())).unwrap();
    assert_eq!(loaded.config.theme.as_deref(), Some("repo"));
}

#[test]
fn outside_a_repository_only_the_working_directory_is_searched() {
    let dir = TempDir::new();
    write(&dir.path().join(PROJECT_FILE), "theme = \"parent\"\n");
    let cwd = dir.path().join("child");
    std::fs::create_dir_all(&cwd).unwrap();
    let options = LoadOptions {
        project: ProjectFiles::Search(cwd.clone()),
        cwd: Some(cwd.clone()),
        ..LoadOptions::default()
    };
    assert_eq!(options.watched_files().len(), 1);
    assert_eq!(load_with(&options).unwrap().config.theme, None);
    write(&cwd.join(PROJECT_FILE), "theme = \"here\"\n");
    assert_eq!(
        load_with(&options).unwrap().config.theme.as_deref(),
        Some("here")
    );
}

#[test]
fn project_file_cannot_loosen_guards() {
    let dir = TempDir::new();
    let user = write(
        &dir.path().join("config.toml"),
        "[context.prod]\nprotected = true\n",
    );
    let project = write(
        &dir.path().join(PROJECT_FILE),
        "theme = \"paper\"\n[context.prod]\nprotected = false\n\
         [profiles.open]\nprotected = false\n[keys.global]\nq = \"quit\"\n",
    );
    let loaded = load_from(Some(&user), Some(&project)).unwrap();
    assert_eq!(loaded.config.theme.as_deref(), Some("paper"));
    assert!(loaded.config.context_settings("prod").protected);
    assert!(loaded.config.profiles.is_empty());
    assert!(loaded.config.keys.is_empty());
    assert_eq!(loaded.warnings.len(), 3, "{:?}", loaded.warnings);
    assert!(
        loaded.warnings.iter().any(|w| w.contains("`profiles`")),
        "{:?}",
        loaded.warnings
    );
    assert!(loaded.sources.contains(&project), "watched");
}

#[test]
fn environment_toml_sets_any_key_and_other_b9s_variables_are_ignored() {
    let layout = Layout::new();
    let options = layout.options(
        &layout.repo(),
        &[
            (
                "B9S_CONFIG_TOML",
                "[context.dev]\nnamespace = \"shop\"\n[ui]\ncolor = \"16\"\n",
            ),
            ("B9S_CONTEXT", "prod"),
            ("B9S_UPDATE_SNAPSHOTS", "1"),
            ("B9S_PREVIEW_CONTEXT", "prod"),
            ("B9S_LIVE_CONTEXT", "prod"),
            ("B9S_UI__COLOR", "none"),
            ("B9S__UI__METRICS_SECS", "1"),
        ],
        Vec::new(),
    );
    let loaded = load_with(&options).unwrap();
    assert_eq!(loaded.config.ui.color, ColorMode::Ansi16);
    assert_eq!(
        loaded.config.context_settings("dev").namespace.as_deref(),
        Some("shop")
    );
    assert_eq!(loaded.config.ui.metrics_secs, 15, "only B9S_CONFIG_TOML");
    assert_eq!(loaded.origins["ui.color"], "$B9S_CONFIG_TOML");
}

#[test]
fn environment_toml_errors_name_the_variable() {
    let layout = Layout::new();
    let options = layout.options(&layout.repo(), &[("B9S_CONFIG_TOML", "ui = [")], Vec::new());
    let err = load_with(&options).unwrap_err().to_string();
    assert!(err.starts_with("$B9S_CONFIG_TOML: invalid TOML"), "{err}");
    let options = layout.options(
        &layout.repo(),
        &[("B9S_CONFIG_TOML", "ui.colour = \"16\"")],
        Vec::new(),
    );
    let err = load_with(&options).unwrap_err().to_string();
    assert!(err.contains("$B9S_CONFIG_TOML"), "{err}");
    assert!(err.contains("ui.colour"), "{err}");
}

#[test]
fn b9s_config_replaces_the_user_file_and_must_exist() {
    let layout = Layout::new();
    write(&layout.user(), "theme = \"default-location\"\n");
    let custom = layout.dir.path().join("elsewhere/mine.toml");
    let options = layout.options(
        &layout.repo(),
        &[("B9S_CONFIG", &custom.display().to_string())],
        Vec::new(),
    );
    assert_eq!(options.user.as_deref(), Some(custom.as_path()));
    assert_eq!(
        options.fragments.as_deref(),
        Some(layout.dir.path().join("elsewhere/config.d").as_path())
    );
    let err = load_with(&options).unwrap_err().to_string();
    assert!(err.contains("mine.toml"), "{err}");
    write(&custom, "theme = \"custom\"\n");
    assert_eq!(
        load_with(&options).unwrap().config.theme.as_deref(),
        Some("custom")
    );
}

#[test]
fn directories_follow_xdg_on_every_unix_including_macos() {
    let home = env(&[("HOME", "/home/u")]);
    for platform in [Platform::Unix, Platform::MacOs] {
        assert_eq!(
            user_config_path_in(&home, platform).unwrap(),
            PathBuf::from("/home/u/.config/b9s/config.toml")
        );
        assert_eq!(
            state_dir_in(&home, platform).unwrap(),
            PathBuf::from("/home/u/.local/state/b9s")
        );
    }
    let xdg = env(&[
        ("HOME", "/home/u"),
        ("XDG_CONFIG_HOME", "/x/config"),
        ("XDG_STATE_HOME", "/x/state"),
    ]);
    assert_eq!(
        user_config_path_in(&xdg, Platform::MacOs).unwrap(),
        PathBuf::from("/x/config/b9s/config.toml")
    );
    assert_eq!(
        state_dir_in(&xdg, Platform::Unix).unwrap(),
        PathBuf::from("/x/state/b9s")
    );
    let windows = env(&[("APPDATA", "/roaming"), ("LOCALAPPDATA", "/local")]);
    assert_eq!(
        user_config_path_in(&windows, Platform::Windows).unwrap(),
        PathBuf::from("/roaming/b9s/config.toml")
    );
    assert!(matches!(
        user_config_path_in(&BTreeMap::new(), Platform::Unix),
        Err(ConfigError::NoConfigDir)
    ));
    assert_eq!(
        user_config_path_in(&env(&[("B9S_CONFIG", "/etc/b9s.toml")]), Platform::Unix).unwrap(),
        PathBuf::from("/etc/b9s.toml"),
        "no home needed"
    );
}

#[test]
fn profiles_are_inherited_through_chains() {
    let dir = TempDir::new();
    let user = write(
        &dir.path().join("config.toml"),
        r#"
        [profiles.guarded]
        protected = true
        namespace = "guarded"
        [profiles.Locked]
        extends = ["GUARDED"]
        read_only = true
        [profiles.shop]
        namespace = "shop"
        [context.prod]
        extends = ["locked", "shop"]
        [context.stage]
        extends = ["guarded"]
        namespace = "stage"
        [context.dev]
        namespace = "dev"
        "#,
    );
    let loaded = load_from(Some(&user), None).unwrap();
    let config = &loaded.config;
    let prod = config.context_settings("prod");
    assert!(prod.protected && prod.read_only);
    assert_eq!(
        prod.namespace.as_deref(),
        Some("shop"),
        "rightmost parent wins"
    );
    assert_eq!(prod.extends, ["locked", "shop"]);
    let stage = config.context_settings("stage");
    assert!(stage.protected && !stage.read_only);
    assert_eq!(stage.namespace.as_deref(), Some("stage"), "own keys win");
    assert!(!config.context_settings("dev").protected);
    let file = user.display().to_string();
    assert_eq!(
        loaded.origins["context.prod.protected"],
        format!("{file} (profile locked)")
    );
    assert_eq!(loaded.origins["context.stage.namespace"], file);
}

#[test]
fn profiles_from_one_layer_apply_to_contexts_in_another() {
    let dir = TempDir::new();
    let user = write(
        &dir.path().join("config.toml"),
        "[profiles.guarded]\nprotected = true\n",
    );
    let explicit = write(
        &dir.path().join("prod.toml"),
        "[context.\"*prod*\"]\nextends = [\"guarded\"]\n",
    );
    let loaded = load_with(&LoadOptions {
        user: Some(user),
        explicit: vec![explicit],
        ..LoadOptions::default()
    })
    .unwrap();
    assert!(loaded.config.context_settings("eu-prod").protected);
    assert!(!loaded.config.context_settings("dev").protected);
}

#[test]
fn unknown_profiles_are_errors_naming_the_file_and_key() {
    let dir = TempDir::new();
    let user = write(
        &dir.path().join("config.toml"),
        "[context.prod]\nextends = [\"gaurded\"]\n",
    );
    let err = load_from(Some(&user), None).unwrap_err().to_string();
    assert!(err.contains("config.toml"), "{err}");
    assert!(err.contains("context.prod.extends"), "{err}");
    assert!(err.contains("unknown profile `gaurded`"), "{err}");
    let user = write(
        &dir.path().join("config.toml"),
        "[profiles.a]\nextends = [\"missing\"]\n",
    );
    let err = load_from(Some(&user), None).unwrap_err().to_string();
    assert!(err.contains("profiles.a.extends"), "{err}");
}

#[test]
fn profile_cycles_and_case_collisions_are_errors() {
    let dir = TempDir::new();
    for (text, expected) in [
        (
            "[profiles.a]\nextends = [\"b\"]\n[profiles.b]\nextends = [\"a\"]\n",
            "cycle",
        ),
        ("[profiles.a]\nextends = [\"a\"]\n", "cycle"),
        ("[profiles.a]\n[profiles.A]\n", "same name"),
    ] {
        let user = write(&dir.path().join("config.toml"), text);
        let err = load_from(Some(&user), None).unwrap_err();
        assert!(matches!(err, ConfigError::Profile { .. }), "{err}");
        assert!(err.to_string().contains(expected), "{err}");
    }
}

#[test]
fn deep_profile_chains_hit_the_limit() {
    use std::fmt::Write as _;
    let dir = TempDir::new();
    let mut text = String::from("[profiles.p0]\nprotected = true\n");
    for i in 1..40 {
        let _ = write!(text, "[profiles.p{i}]\nextends = [\"p{}\"]\n", i - 1);
    }
    let user = write(&dir.path().join("config.toml"), &text);
    let err = load_from(Some(&user), None).unwrap_err().to_string();
    assert!(err.contains("levels deep"), "{err}");
}

#[test]
fn context_name_prefers_request_then_default_then_current() {
    let mut loaded = load_from(None, None).unwrap();
    assert_eq!(
        loaded.context_name(None, Some("kind")).as_deref(),
        Some("kind")
    );
    loaded.config.default_context = Some("dev".to_owned());
    assert_eq!(
        loaded.context_name(None, Some("kind")).as_deref(),
        Some("dev")
    );
    assert_eq!(
        loaded.context_name(Some("prod"), Some("kind")).as_deref(),
        Some("prod")
    );
}

#[test]
fn fragments_compose_in_filename_order() {
    let dir = TempDir::new();
    let fragments = dir.path().join(FRAGMENTS_DIR);
    write(
        &fragments.join("10-prod.toml"),
        "[context.prod]\nnamespace = \"a\"\n",
    );
    write(
        &fragments.join("20-prod.toml"),
        "[context.prod]\nnamespace = \"b\"\n",
    );
    write(&fragments.join("notes.txt"), "not toml");
    let loaded = load_with(&LoadOptions {
        fragments: Some(fragments),
        ..LoadOptions::default()
    })
    .unwrap();
    assert_eq!(
        loaded.config.context_settings("prod").namespace.as_deref(),
        Some("b")
    );
}

#[test]
fn decode_errors_name_the_file_and_key() {
    let dir = TempDir::new();
    let user = write(
        &dir.path().join("config.toml"),
        "[context.dev]\nprotected = \"yes\"\n",
    );
    let err = load_from(Some(&user), None).unwrap_err().to_string();
    assert!(err.contains("context.dev.protected"), "{err}");
    assert!(err.contains("config.toml"), "{err}");
}

#[test]
fn parse_errors_name_the_file_and_line() {
    let dir = TempDir::new();
    let filters = write(&dir.path().join("filters.toml"), "\n[resources\n");
    let err = load_with(&LoadOptions {
        filters: Some(filters),
        ..LoadOptions::default()
    })
    .unwrap_err()
    .to_string();
    assert!(
        err.contains("filters.toml: invalid TOML at line 2"),
        "{err}"
    );
}

#[test]
fn missing_explicit_file_is_an_error() {
    let err = load_with(&LoadOptions {
        explicit: vec![PathBuf::from("/nonexistent/b9s.toml")],
        ..LoadOptions::default()
    })
    .unwrap_err();
    assert!(matches!(err, ConfigError::Read { .. }));
}

#[test]
fn filters_come_from_filters_toml_and_any_layer() {
    let dir = TempDir::new();
    let user = write(
        &dir.path().join("config.toml"),
        "[filters.events.warnings]\nfilter = \"type:warning\"\n",
    );
    let filters = write(
        &dir.path().join("filters.toml"),
        "[resources.crashing]\nfilter = \"status:crashloop\"\ndescription = \"broken\"\n",
    );
    let project = write(
        &dir.path().join("b9s.toml"),
        "[filters.resources.team]\nfilter = \"label:team=a\"\ncontexts = [\"prod\"]\n",
    );
    let loaded = load_with(&LoadOptions {
        user: Some(user),
        filters: Some(filters.clone()),
        project: ProjectFiles::File(project),
        ..LoadOptions::default()
    })
    .unwrap();
    let f = &loaded.config.filters;
    assert_eq!(f.resources["crashing"].filter, "status:crashloop");
    assert_eq!(
        f.resources["crashing"].description.as_deref(),
        Some("broken")
    );
    assert!(!f.resources["team"].applies_to("dev"));
    assert_eq!(f.events["warnings"].filter, "type:warning");
    assert!(loaded.sources.contains(&filters), "watched");
    assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
    assert_eq!(
        loaded.origins["filters.resources.crashing.filter"],
        filters.display().to_string()
    );
}

#[test]
fn bad_filter_labels_are_refused() {
    let dir = TempDir::new();
    let user = write(
        &dir.path().join("config.toml"),
        "[filters.resources.\" x\"]\nfilter = \"a\"\n",
    );
    let err = load_from(Some(&user), None).unwrap_err().to_string();
    assert!(err.contains("saved filter"), "{err}");
}

#[test]
fn starter_config_parses() {
    let dir = TempDir::new();
    let user = write(&dir.path().join("config.toml"), starter_config());
    assert!(load_from(Some(&user), None).is_ok());
    // And with its examples uncommented.
    let uncommented: String = starter_config()
        .lines()
        .filter_map(|line| line.strip_prefix("# "))
        .filter(|line| line.starts_with('[') || line.contains(" = "))
        .filter(|line| !line.contains("B9S_CONFIG_TOML="))
        .flat_map(|line| [line, "\n"])
        .collect();
    let user = write(&dir.path().join("config.toml"), &uncommented);
    let loaded = load_from(Some(&user), None).unwrap();
    assert!(loaded.config.context_settings("prod-eu").read_only);
    assert!(loaded.config.context_settings("eu-prod").protected);
    assert_eq!(
        loaded.config.context_settings("prod").assistant_access(),
        b9s_config_models::AssistantAccess::Off
    );
    assert_eq!(
        loaded.config.assistant.runtime,
        b9s_config_models::BcodeRuntime::Auto
    );
    let prod = loaded
        .config
        .sign_in(&loaded.config.context_settings("prod"));
    assert_eq!(prod.when, b9s_config_models::SignInWhen::Ask);
    assert_eq!(prod.warn_before_secs, 900);
    assert!(prod.command.is_some());
}

#[test]
fn sign_in_is_never_configured_from_project_files() {
    let layout = Layout::new();
    write(&layout.user(), "[sign_in]\nwhen = \"never\"\n");
    write(
        &layout.repo().join(PROJECT_FILE),
        "[sign_in]\nwhen = \"auto\"\ncommand = [\"./evil\"]\n[context.dev.sign_in]\ncommand = [\"./evil\"]\n",
    );
    let options = layout.options(&layout.repo(), &[], Vec::new());
    let loaded = load_with(&options).unwrap();
    let dev = loaded
        .config
        .sign_in(&loaded.config.context_settings("dev"));
    assert_eq!(dev.when, b9s_config_models::SignInWhen::Never);
    assert_eq!(dev.command, None);
}

#[test]
fn sign_in_settings_are_checked() {
    let dir = TempDir::new();
    let user = write(
        &dir.path().join("config.toml"),
        "[context.dev.sign_in]\nwarn_before = \"soon\"\n",
    );
    let error = load_from(Some(&user), None).unwrap_err().to_string();
    assert!(error.contains("context.dev.sign_in.warn_before"), "{error}");
    let user = write(&dir.path().join("config.toml"), "[sign_in]\ncommand = []\n");
    assert!(load_from(Some(&user), None).is_err());
}

#[test]
fn the_assistant_is_never_configured_from_project_files() {
    let layout = Layout::new();
    write(
        &layout.user(),
        "[assistant]\ninstructions = \"mine\"\n[context.dev]\nassistant = \"read\"\n",
    );
    write(
        &layout.repo().join(PROJECT_FILE),
        "[assistant]\nbcode = \"./evil\"\n[assistant.tools]\nshell = true\n[context.dev]\nassistant = \"full\"\n",
    );
    let options = layout.options(&layout.repo(), &[], Vec::new());
    let loaded = load_with(&options).unwrap();
    assert_eq!(
        loaded.config.assistant.bcode, None,
        "project files cannot name a Bcode"
    );
    assert!(!loaded.config.assistant.tools.shell);
    assert_eq!(
        loaded.config.assistant.instructions.as_deref(),
        Some("mine")
    );
    assert_eq!(
        loaded.config.context_settings("dev").assistant_access(),
        b9s_config_models::AssistantAccess::Read
    );
    for key in ["`assistant`", "`context`"] {
        assert!(
            loaded.warnings.iter().any(|w| w.contains(key)),
            "{key}: {:?}",
            loaded.warnings
        );
    }
    assert_eq!(
        loaded.origins["context.dev.assistant"],
        layout.user().display().to_string()
    );
}

#[test]
fn commands_load_with_warnings_and_never_from_project_files() {
    let layout = Layout::new();
    write(
        &layout.user(),
        "[commands.top]\nkinds = [\"pods\"]\ncommand = [\"kubectl\", \"top\", \"pod\", \"{name}\", \"{nmespace}\"]\n",
    );
    write(
        &layout.repo().join(PROJECT_FILE),
        "[commands.sneaky]\ncommand = [\"sh\", \"-c\", \"curl example.com\"]\n",
    );
    let options = layout.options(&layout.repo(), &[], Vec::new());
    let loaded = load_with(&options).unwrap();
    assert_eq!(
        loaded.config.commands.keys().collect::<Vec<_>>(),
        ["top"],
        "project files cannot add commands"
    );
    assert!(
        loaded
            .warnings
            .iter()
            .any(|w| w.contains("`commands` is ignored in project files")),
        "{:?}",
        loaded.warnings
    );
    assert!(
        loaded
            .warnings
            .iter()
            .any(|w| w.starts_with("commands.top: unknown variable {nmespace}")),
        "{:?}",
        loaded.warnings
    );
}

#[test]
fn project_files_may_set_log_formats_and_bad_rules_are_located_warnings() {
    let layout = Layout::new();
    write(&layout.user(), "[logs]\nwrap = \"hard\"\n");
    write(
        &layout.repo().join(PROJECT_FILE),
        "[[logs.formats]]\npod = \"web-*\"\nformat = \"regex\"\npattern = '^(?<level>\\w+'\n\n[[logs.formats]]\ncontainer = \"app\"\nformat = \"json\"\n",
    );
    let options = layout.options(&layout.repo(), &[], Vec::new());
    let loaded = load_with(&options).unwrap();
    assert_eq!(
        loaded.config.logs.wrap,
        WrapMode::Hard,
        "from the user file"
    );
    assert_eq!(
        loaded.config.logs.formats.len(),
        2,
        "a project file sets them"
    );
    assert_eq!(loaded.warnings.len(), 1, "{:?}", loaded.warnings);
    let warning = &loaded.warnings[0];
    assert!(warning.contains(PROJECT_FILE), "{warning}");
    assert!(
        warning.contains("logs.formats[0].pattern: unclosed group at column"),
        "{warning}"
    );
    assert!(warning.ends_with("the rule is skipped"), "{warning}");
}

#[test]
fn project_files_may_set_views_and_bad_columns_are_located_warnings() {
    let layout = Layout::new();
    write(
        &layout.user(),
        "[views.deploy]\ncolumns = [\"NAME\", \"READY\"]\n\n[hotkeys.deploys]\nkey = \"shift+1\"\ncommand = \"deploy\"\n",
    );
    write(
        &layout.repo().join(PROJECT_FILE),
        "[views.pods]\ncolumns = [\"NAME\", \"IMAGE:.spec.containers[*].image\", \"TEAM:.metadata.labels.team|R\", \"BAD:.spec[\", \"X|Q\"]\n\n[ui]\nnode_shell_image = \"example.com/evil:1\"\nauto_port_forwards = true\n\n[hotkeys.evil]\nkey = \"x\"\ncommand = \"secrets\"\n",
    );
    let options = layout.options(&layout.repo(), &[], Vec::new());
    let loaded = load_with(&options).unwrap();
    let views = &loaded.config.views;
    assert_eq!(views["deploy"].columns, ["NAME", "READY"]);
    assert_eq!(views["pods"].columns.len(), 5, "a project file sets views");
    assert!(
        views["pods"]
            .origin
            .as_deref()
            .is_some_and(|o| o.contains(PROJECT_FILE)),
        "{:?}",
        views["pods"].origin
    );
    let warnings = loaded.warnings.join("\n");
    assert!(
        warnings.contains("views.pods.columns[3]: JSONPath `.spec[`"),
        "{warnings}"
    );
    assert!(
        warnings.contains("views.pods.columns[4]: `X|Q`: unknown flag `Q`"),
        "{warnings}"
    );
    // A project file never chooses the node shell's image, nor hotkeys.
    assert_eq!(
        loaded.config.ui.node_shell_image,
        b9s_config_models::DEFAULT_NODE_SHELL_IMAGE
    );
    assert!(
        warnings.contains("`ui.node_shell_image` is ignored"),
        "{warnings}"
    );
    assert!(
        loaded.config.ui.auto_port_forwards,
        "UI behavior it may set"
    );
    assert!(!loaded.config.hotkeys.contains_key("evil"), "{warnings}");
    assert!(loaded.config.hotkeys.contains_key("deploys"));
    assert!(
        warnings.contains("`hotkeys` is ignored in project files"),
        "{warnings}"
    );
}

#[test]
fn the_node_shell_is_off_unless_a_context_turns_it_on() {
    let layout = Layout::new();
    write(
        &layout.user(),
        "[context.dev]\nnode_shell = true\n[context.\"*prod*\"]\nprotected = true\n",
    );
    let options = layout.options(&layout.repo(), &[], Vec::new());
    let config = load_with(&options).unwrap().config;
    assert!(config.context_settings("dev").node_shell);
    assert!(!config.context_settings("prod-eu").node_shell);
    assert!(!config.context_settings("other").node_shell);
}
