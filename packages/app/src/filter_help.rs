//! The filter helper above the filter box: the filter as typed (with its
//! problems), and suggestions to complete with.
//!
//! Adapted from bdag's `filter_help.rs`.

use bmux_tui_runtime::Update;

use crate::filter::Scope;
use crate::msg::Msg;
use crate::state::{App, Screen};
use crate::suggest::{self, Help, Sources};

impl App {
    /// The filter being typed that the helper serves: a screen's filter, or
    /// the saved filter editor's filter field.
    #[must_use]
    pub fn help_target(&self) -> Option<(Scope, &crate::field::TextField)> {
        match &self.modal {
            Some(crate::state::Modal::FilterEditor(editor))
                if editor.focus == Some(crate::favorites_ui::EditorField::Filter)
                    && !editor.read_only =>
            {
                let scope = match editor.screen {
                    b9s_config::FilterScreen::Resources => Scope::Resources,
                    b9s_config::FilterScreen::Events => Scope::Events,
                };
                return Some((scope, &editor.filter));
            }
            Some(_) => return None,
            None => {}
        }
        if let Some(view) = self.searching_slot().and_then(|slot| self.logs_view(slot)) {
            return Some((Scope::Logs, &view.search));
        }
        match self.tab {
            Screen::Resources if self.resources.list.filter_editing => {
                Some((Scope::Resources, &self.resources.list.filter))
            }
            Screen::Events if self.events.list.filter_editing => {
                Some((Scope::Events, &self.events.list.filter))
            }
            _ => None,
        }
    }

    /// Whether the helper is shown.
    #[must_use]
    pub fn filter_help_open(&self) -> bool {
        self.help_target().is_some()
    }

    /// Whether the helper serves the saved filter editor.
    #[must_use]
    pub const fn help_in_editor(&self) -> bool {
        matches!(self.modal, Some(crate::state::Modal::FilterEditor(_)))
    }

    /// Whether tab would change the filter (the highlighted or first
    /// suggestion is more than what is typed).
    #[must_use]
    pub fn completion_changes(&self) -> bool {
        let Some((_, field)) = self.help_target() else {
            return false;
        };
        // With nothing chosen, only a word being typed completes.
        let before = field.value().chars().take(field.cursor()).last();
        if self.filter_pick == 0 && before.is_none_or(char::is_whitespace) {
            return false;
        }
        let index = self.filter_pick.saturating_sub(1);
        self.filter_help.items.get(index).is_some_and(|item| {
            let (after, _) = suggest::apply(field.value(), item);
            after.trim_end() != field.value().trim_end()
        })
    }

    /// The problems of the current screen's filter.
    #[must_use]
    pub fn filter_problems(&self) -> &[String] {
        if let Some(view) = self.searching_slot().and_then(|slot| self.logs_view(slot)) {
            return &view.query.problems;
        }
        match self.tab {
            Screen::Resources if self.graph_active() => &self.resources.graph.problems,
            Screen::Resources => &self.resources.problems,
            Screen::Events => &self.events.problems,
            Screen::PortForwards | Screen::Overview => &[],
        }
    }

    /// The saved filters for `screen` in this context: `(label, filter)`.
    fn saved_pairs(&self, screen: b9s_config::FilterScreen) -> Vec<(String, String)> {
        self.favorites(screen)
            .into_iter()
            .map(|f| (f.label, f.filter))
            .collect()
    }

    /// What the suggestions are drawn from, for `scope` (the table's
    /// values are read once per snapshot).
    fn sources(&mut self, scope: Scope) -> Sources {
        let mut src = Sources::default();
        match scope {
            Scope::Resources => {
                src.saved = self.saved_pairs(b9s_config::FilterScreen::Resources);
                src.noun = self
                    .resources
                    .resource
                    .as_ref()
                    .map_or_else(|| "row".to_owned(), |r| r.kind.to_ascii_lowercase());
                src.values = self.resource_values();
            }
            Scope::Logs => {}
            Scope::Events => {
                src.saved = self.saved_pairs(b9s_config::FilterScreen::Events);
                "event".clone_into(&mut src.noun);
                for e in &self.events.items {
                    for (field, pointer) in [
                        ("type", "/type"),
                        ("reason", "/reason"),
                        ("kind", "/involvedObject/kind"),
                        ("obj", "/involvedObject/name"),
                        ("ns", "/metadata/namespace"),
                    ] {
                        if let Some(value) = e.str_at(pointer) {
                            src.add(field, value);
                        }
                    }
                }
            }
        }
        src
    }

    /// Recompute the suggestions for the filter as typed.
    pub fn refresh_filter_help(&mut self) {
        self.filter_pick = 0;
        self.filter_help = match self.help_target() {
            None => Help::default(),
            Some((Scope::Logs, field)) => {
                let (text, cursor) = (field.value(), field.cursor());
                let saved = self.saved_log_queries();
                self.searching_slot()
                    .and_then(|slot| self.logs_view(slot))
                    .map_or_else(Help::default, |view| {
                        suggest::logs_help(text, cursor, &view.vocabulary, &saved)
                    })
            }
            Some((scope, field)) => {
                let (text, cursor) = (field.value().to_owned(), field.cursor());
                let sources = self.sources(scope);
                suggest::help(scope, &text, cursor, &sources)
            }
        };
    }

    /// Highlight the next (`1`) or previous (`-1`) suggestion; with none,
    /// down leaves the filter.
    pub fn pick_suggestion(&mut self, step: isize) -> Update<Msg> {
        let len = self.filter_help.items.len();
        if len == 0 {
            return if step > 0 {
                self.stop_editing();
                Update::redraw()
            } else {
                Update::none()
            };
        }
        let count = isize::try_from(len + 1).unwrap_or(1);
        let at = isize::try_from(self.filter_pick).unwrap_or(0) + step;
        self.filter_pick = usize::try_from(at.rem_euclid(count)).unwrap_or(0);
        Update::redraw()
    }

    /// Use suggestion `index` (0: the filter as typed, which leaves the box;
    /// in the saved filter editor, for the next field).
    pub fn use_suggestion(&mut self, index: usize) -> Update<Msg> {
        let Some(item) = index
            .checked_sub(1)
            .and_then(|i| self.filter_help.items.get(i))
            .cloned()
        else {
            if self.help_in_editor() {
                return self.editor_step(1);
            }
            if self.log_searching() {
                self.stop_editing();
                return Update::redraw();
            }
            self.stop_editing();
            return self.after_filter_change(true);
        };
        let Some((_, field)) = self.help_target() else {
            return Update::none();
        };
        let (text, cursor) = suggest::apply(field.value(), &item);
        let Some(field) = self.active_field() else {
            return Update::none();
        };
        field.set(&text);
        field.set_cursor(cursor);
        self.after_field_change()
    }

    /// Tab: complete with the highlighted suggestion, or the first.
    pub fn complete_filter(&mut self) -> Update<Msg> {
        let index = self.filter_pick.max(1);
        if self.filter_help.items.len() < index {
            return Update::none();
        }
        self.use_suggestion(index)
    }
}
