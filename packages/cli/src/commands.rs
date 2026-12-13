//! Scriptable commands. Output goes to stdout; decoration and errors to
//! stderr. Adapted from bdag's `commands.rs` (`config` only, so far).

use anyhow::Result;
use b9s_config::Loaded;

use crate::args::ConfigCommand;

const DIM: &str = "\x1b[2m";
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
        ConfigCommand::Show => {
            for source in &loaded.sources {
                eprintln!("{DIM}# from {}{RESET}", source.display());
            }
            println!("{}", serde_json::to_string_pretty(&loaded.config)?);
        }
        ConfigCommand::Keys => {
            print!("{}", keys_reference(loaded)?);
        }
    }
    Ok(())
}

/// Every scope, action and binding, with the config's `[keys]` applied.
fn keys_reference(loaded: &Loaded) -> Result<String> {
    let keymap = b9s_app::keymap::Keymap::new(&loaded.config.keys)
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
            sources: Vec::new(),
            warnings: Vec::new(),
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
    fn bad_keys_are_an_error() {
        assert!(keys_reference(&loaded(r#"{"nope": {"x": "describe"}}"#)).is_err());
    }
}
