//! Scriptable commands. Output goes to stdout; decoration and errors to
//! stderr. Adapted from bdag's `commands.rs` (`config` and `filters`).

use anyhow::Result;
use b9s_config::Loaded;

use crate::args::ConfigCommand;

const DIM: &str = "\x1b[2m";
const BOLD: &str = "\x1b[1m";
const RESET: &str = "\x1b[0m";

/// `b9s config …`.
///
/// # Errors
///
/// * The config directory cannot be determined or written, or the key
///   bindings are invalid
pub fn config(loaded: &Loaded, command: &ConfigCommand) -> Result<()> {
    match command {
        ConfigCommand::Path => {
            let user = b9s_config::user_config_path()?;
            println!("{}", user.display());
            if let Some(dir) = user.parent() {
                println!("{}", dir.join(b9s_config::FRAGMENTS_DIR).display());
            }
        }
        ConfigCommand::Init => {
            let (path, created) = b9s_config::init()?;
            if created {
                eprintln!("wrote {}", path.display());
            } else {
                eprintln!("{} already exists", path.display());
            }
        }
        ConfigCommand::Show { origins: false } => {
            for layer in &loaded.layers {
                eprintln!("{DIM}# from {layer}{RESET}");
            }
            // Problems that did not stop loading (a skipped [[logs.formats]]
            // rule, an ignored project key, a broken command).
            for warning in &loaded.warnings {
                eprintln!("# warning: {warning}");
            }
            println!("{}", serde_json::to_string_pretty(&loaded.config)?);
        }
        ConfigCommand::Show { origins: true } => {
            let width = loaded.origins.keys().map(String::len).max().unwrap_or(0);
            for (key, origin) in &loaded.origins {
                println!("{key:width$}  {origin}");
            }
        }
        ConfigCommand::Keys => {
            print!("{}", keys_reference(loaded)?);
        }
    }
    Ok(())
}

/// `b9s filters`: the saved filters for `context` (`None`: every one).
///
/// # Errors
///
/// * JSON cannot be written
pub fn filters(loaded: &Loaded, context: Option<&str>, json: bool) -> Result<()> {
    let saved = b9s_app::saved_filters::read_saved();
    print!("{}", format_filters(&loaded.config, &saved, context, json)?);
    Ok(())
}

/// The saved filters as `b9s filters` prints them.
fn format_filters(
    config: &b9s_config::Config,
    saved: &[b9s_app::saved_filters::StoredFilter],
    context: Option<&str>,
    json: bool,
) -> Result<String> {
    use b9s_app::saved_filters::{Origin, favorites_of};
    use std::fmt::Write as _;

    let mut rows = Vec::new();
    for screen in [
        b9s_config::FilterScreen::Resources,
        b9s_config::FilterScreen::Events,
    ] {
        for f in favorites_of(config, saved, context, screen) {
            rows.push((screen, f));
        }
    }
    if json {
        let list: Vec<serde_json::Value> = rows
            .iter()
            .map(|(screen, f)| {
                serde_json::json!({
                    "screen": screen.name(),
                    "label": f.label,
                    "filter": f.filter,
                    "description": f.description,
                    "contexts": f.contexts,
                    "declared": f.origin == Origin::Declared,
                })
            })
            .collect();
        return Ok(format!("{}\n", serde_json::to_string_pretty(&list)?));
    }
    let mut out = String::new();
    if rows.is_empty() {
        out.push_str(
            "No saved filters. Save one in the TUI (ctrl+s) or declare them in filters.toml.\n",
        );
    }
    for (screen, f) in rows {
        let mut notes = vec![screen.name().to_owned()];
        if f.origin == Origin::Declared {
            notes.push("declared".to_owned());
        }
        if !f.contexts.is_empty() {
            notes.push(format!("only {}", f.contexts.join(", ")));
        }
        let _ = writeln!(
            out,
            "{BOLD}{}{RESET} {DIM}{}{RESET}  {}",
            b9s_config::filters::reference(&f.label),
            notes.join(" · "),
            f.filter
        );
        if let Some(description) = &f.description {
            let _ = writeln!(out, "  {DIM}{description}{RESET}");
        }
    }
    Ok(out)
}

/// Every scope, action and binding, with the config's `[keys]` applied.
fn keys_reference(loaded: &Loaded) -> Result<String> {
    let keymap = b9s_app::keymap::Keymap::build(
        &loaded.config.keys,
        &loaded.config.commands,
        &loaded.config.hotkeys,
    )
    .map_err(|e| anyhow::anyhow!("key bindings: {e}"))?;
    Ok(keymap.reference())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn loaded(keys: &str) -> Loaded {
        Loaded {
            config: b9s_config::Config {
                keys: toml_keys(keys),
                ..b9s_config::Config::default()
            },
            ..Loaded::default()
        }
    }

    fn toml_keys(
        text: &str,
    ) -> std::collections::BTreeMap<String, std::collections::BTreeMap<String, String>> {
        let value: serde_json::Value = serde_json::from_str(text).unwrap();
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn keys_lists_scopes_with_rebinds_applied() {
        let text = keys_reference(&loaded(r#"{"resources": {"x": "describe"}}"#)).unwrap();
        assert!(text.contains("[keys.resources]"), "{text}");
        assert!(text.contains("describe"), "{text}");
        let line = text
            .lines()
            .find(|l| l.trim_start().starts_with("describe "))
            .unwrap();
        assert!(line.contains(" x "), "{line}");
    }

    #[test]
    fn filters_lists_declared_then_saved_for_the_context() {
        use b9s_app::saved_filters::StoredFilter;
        use b9s_config::FilterScreen;

        let mut config = b9s_config::Config::default();
        config.filters.resources.insert(
            "crashing".to_owned(),
            b9s_config::SavedFilter {
                filter: "status:crashloop".to_owned(),
                description: Some("pods that keep restarting".to_owned()),
                ..b9s_config::SavedFilter::default()
            },
        );
        let saved = vec![
            StoredFilter {
                screen: FilterScreen::Resources,
                label: "web pods".to_owned(),
                filter: "name:web-*".to_owned(),
                description: None,
                contexts: Vec::new(),
            },
            StoredFilter {
                screen: FilterScreen::Events,
                label: "warnings".to_owned(),
                filter: "type:warning".to_owned(),
                description: None,
                contexts: vec!["staging".to_owned()],
            },
        ];
        let plain = |text: String| text.replace(BOLD, "").replace(DIM, "").replace(RESET, "");
        let text = plain(format_filters(&config, &saved, Some("prod"), false).unwrap());
        assert_eq!(
            text,
            "@crashing resources · declared  status:crashloop\n  pods that keep restarting\n\
             @\"web pods\" resources  name:web-*\n"
        );
        let text = plain(format_filters(&config, &saved, None, false).unwrap());
        assert!(
            text.contains("@warnings events · only staging  type:warning"),
            "{text}"
        );
        let json: serde_json::Value =
            serde_json::from_str(&format_filters(&config, &saved, Some("staging"), true).unwrap())
                .unwrap();
        assert_eq!(json.as_array().unwrap().len(), 3);
        assert_eq!(json[0]["declared"], true);
        assert_eq!(json[2]["screen"], "events");
        let empty = format_filters(&b9s_config::Config::default(), &[], None, false).unwrap();
        assert!(empty.starts_with("No saved filters"), "{empty}");
    }

    #[test]
    fn bad_keys_are_an_error() {
        assert!(keys_reference(&loaded(r#"{"nope": {"x": "describe"}}"#)).is_err());
    }
}
