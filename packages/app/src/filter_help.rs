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
    /// The filter being typed that the helper serves.
    #[must_use]
    pub const fn help_target(&self) -> Option<(Scope, &crate::field::TextField)> {
        if self.modal.is_some() {
            return None;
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
    pub const fn filter_help_open(&self) -> bool {
        self.help_target().is_some()
    }

    /// The problems of the current screen's filter.
    #[must_use]
    pub fn filter_problems(&self) -> &[String] {
        match self.tab {
            Screen::Resources => &self.resources.problems,
            Screen::Events => &self.events.problems,
            Screen::PortForwards => &[],
        }
    }

    /// The saved filters for `screen` in this context: `(label, filter)`.
    fn saved_pairs(&self, screen: b9s_config::FilterScreen) -> Vec<(String, String)> {
        let context = self.context_label();
        self.config
            .filters
            .of(screen)
            .iter()
            .filter(|(_, f)| f.applies_to(context))
            .map(|(label, f)| (label.clone(), f.filter.clone()))
            .collect()
    }

    /// What the suggestions are drawn from, for `scope`.
    fn sources(&self, scope: Scope) -> Sources {
        let mut src = Sources::default();
        match scope {
            Scope::Resources => {
                src.saved = self.saved_pairs(b9s_config::FilterScreen::Resources);
                src.noun = self
                    .resources
                    .resource
                    .as_ref()
                    .map_or_else(|| "row".to_owned(), |r| r.kind.to_ascii_lowercase());
                let Some(table) = &self.resources.table else {
                    return src;
                };
                let status = table
                    .column_index("Status")
                    .or_else(|| table.column_index("Phase"));
                let node = table.column_index("Node");
                for row in &table.rows {
                    if let Some(ns) = row.namespace() {
                        src.add("ns", ns);
                    }
                    if let Some(c) = status {
                        src.add("status", &row.cell_text(c));
                    }
                    if let Some(c) = node {
                        src.add("node", &row.cell_text(c));
                    }
                    if let Some(object) = &row.object {
                        for (k, v) in object.labels() {
                            src.add("label", &format!("{k}={v}"));
                        }
                    }
                }
            }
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
            Some((scope, field)) => {
                let (text, cursor) = (field.value().to_owned(), field.cursor());
                suggest::help(scope, &text, cursor, &self.sources(scope))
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

    /// Use suggestion `index` (0: the filter as typed, which leaves the box).
    pub fn use_suggestion(&mut self, index: usize) -> Update<Msg> {
        let Some(item) = index
            .checked_sub(1)
            .and_then(|i| self.filter_help.items.get(i))
            .cloned()
        else {
            self.stop_editing();
            return self.after_filter_change(true);
        };
        let Some((_, field)) = self.help_target() else {
            return Update::none();
        };
        let (text, cursor) = suggest::apply(field.value(), &item);
        let list = self.list_mut();
        list.filter.set(&text);
        list.filter.set_cursor(cursor);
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
