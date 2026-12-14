//! Hotkeys: keys that go where a palette command would.
//!
//! `[hotkeys.<name>] key = "shift+1", command = "deploy"`. Each is a global action the
//! keymap registers ([`crate::keymap::Keymap::build`]), listed in help and
//! the palette, rebindable like any; never read from project files.
//!
//! A command is what follows `:` in the palette: a kind (any name, short
//! name, `plural.group` or alias), optionally with `-n <namespace>` (or
//! `-A` for every namespace) and a filter (`po -n shop name:web*`), or a
//! palette command by name or short name (`overview`, `dumps`, `sd`).

use b9s_theme::Tone;
use bmux_tui_runtime::Update;

use crate::keymap::Action;
use crate::msg::Msg;
use crate::state::App;

/// A command as typed: what, and where.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PaletteCommand {
    /// The kind or command (`po`, `overview`).
    pub name: String,
    /// `-n <namespace>`: that namespace; `-A`: every one (`Some(None)`).
    pub namespace: Option<Option<String>>,
    /// The rest, as a filter (`name:web*`).
    pub filter: String,
}

/// Parse `po -n shop name:web*`.
#[must_use]
pub fn parse(text: &str) -> PaletteCommand {
    let mut words = text.split_whitespace();
    let mut out = PaletteCommand {
        name: words.next().unwrap_or_default().to_owned(),
        ..PaletteCommand::default()
    };
    let mut filter = Vec::new();
    while let Some(word) = words.next() {
        match word {
            "-n" | "--namespace" => out.namespace = words.next().map(|ns| Some(ns.to_owned())),
            "-A" | "--all-namespaces" => out.namespace = Some(None),
            _ => {
                if let Some(ns) = word.strip_prefix("--namespace=") {
                    out.namespace = Some(Some(ns.to_owned()));
                } else {
                    filter.push(word);
                }
            }
        }
    }
    out.filter = filter.join(" ");
    out
}

impl App {
    /// A hotkey: go where its command goes.
    pub fn run_hotkey(&mut self, action: Action) -> Update<Msg> {
        let Some(command) = self.keymap.hotkey(action).map(|h| h.command.clone()) else {
            return Update::none();
        };
        self.run_palette_text(&command)
    }

    /// Run `text` as typed after `:`.
    pub fn run_palette_text(&mut self, text: &str) -> Update<Msg> {
        let command = parse(text);
        if command.name.is_empty() {
            return Update::none();
        }
        if let Some(action) = crate::commands::command_alias(&command.name).or_else(|| {
            Action::ALL
                .iter()
                .copied()
                .find(|a| a.in_palette() && a.name().eq_ignore_ascii_case(&command.name))
        }) {
            return self.dispatch_action(action);
        }
        if self
            .cluster
            .find(&command.name, &self.config.aliases)
            .is_none()
        {
            self.toast(
                Tone::Warning,
                format!("`:{text}`: no kind or command `{}` here", command.name),
            );
            return Update::redraw();
        }
        let mut update = self.show_kind(&command.name);
        if let Some(namespace) = command.namespace {
            update = update.merge(self.set_namespace(namespace));
        }
        if self.resources.list.filter.value() != command.filter {
            self.resources.list.filter.set(&command.filter);
            update = update.merge(self.after_field_change());
        }
        update
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::live;
    use crate::tests::launch;

    #[test]
    fn commands_take_a_namespace_and_a_filter() {
        assert_eq!(
            parse("po -n shop name:web* status:running"),
            PaletteCommand {
                name: "po".to_owned(),
                namespace: Some(Some("shop".to_owned())),
                filter: "name:web* status:running".to_owned(),
            }
        );
        assert_eq!(parse("deploy -A").namespace, Some(None));
        assert_eq!(
            parse("svc --namespace=payments").namespace,
            Some(Some("payments".to_owned()))
        );
        assert_eq!(
            parse("overview"),
            PaletteCommand {
                name: "overview".to_owned(),
                ..PaletteCommand::default()
            }
        );
    }

    fn with_hotkeys() -> App {
        let mut launch = launch("staging");
        for (name, key, command) in [
            ("deploys", "shift+1", "deploy"),
            ("web", "alt+1", "po -n payments name:web*"),
            ("files", "alt+2", "sd"),
        ] {
            launch.config.hotkeys.insert(
                name.to_owned(),
                b9s_config::Hotkey {
                    key: key.to_owned(),
                    command: command.to_owned(),
                    description: String::new(),
                },
            );
        }
        let mut app = App::new(launch);
        app.assistant.status = crate::assistant::Status::Off("frames".to_owned());
        app
    }

    #[test]
    fn a_hotkey_jumps_to_its_kind_namespace_and_filter() {
        let mut app = with_hotkeys();
        live(&mut app);
        // shift+1 as terminals report it.
        let _ = app.on_event(&bmux_tui::event::Event::Key(bmux_keyboard::KeyStroke {
            key: bmux_keyboard::KeyCode::Char('1'),
            modifiers: bmux_keyboard::Modifiers {
                shift: true,
                ..bmux_keyboard::Modifiers::NONE
            },
        }));
        assert_eq!(app.resources.kind, "deployments");
        let _ = app.on_event(&crate::tests::alt('1'));
        assert_eq!(app.resources.kind, "pods");
        assert_eq!(app.namespace.as_deref(), Some("payments"));
        assert_eq!(app.resources.list.filter.value(), "name:web*");
        let _ = app.on_event(&crate::tests::alt('2'));
        assert!(matches!(
            app.modal,
            Some(crate::state::Modal::Choice(crate::logs::Choice {
                purpose: crate::logs::ChoicePurpose::SavedFiles(_),
                ..
            }))
        ));
    }

    #[test]
    fn hotkeys_are_in_help_and_the_palette() {
        let mut app = with_hotkeys();
        live(&mut app);
        let help = crate::view::modals::help_lines(&app.keymap);
        assert!(help.iter().any(|l| matches!(l,
            crate::view::modals::HelpLine::Row(keys, what) if keys == "alt+1" && what.contains(":po -n payments name:web*"))));
        let items = crate::commands::palette_items(&app, "web");
        assert!(
            items
                .iter()
                .any(|i| i.target == crate::state::PaletteTarget::Command(Action::Hotkey(2))),
            "{items:?}"
        );
    }
}
