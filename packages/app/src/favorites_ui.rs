//! The saved filters panel (apply, edit, delete, new) and the editor for
//! one saved filter (label, filter, description, contexts, with a live
//! preview of what it selects).
//!
//! Adapted from bdag's `favorites_ui.rs`.

use b9s_config::FilterScreen;
use b9s_config::filters::{check_label, rename_references};
use b9s_theme::Tone;
use bmux_tui_components::uniform_list::UniformListState;
use bmux_tui_runtime::Update;

use crate::field::TextField;
use crate::keymap::Action;
use crate::msg::Msg;
use crate::saved_filters::{Favorite, Origin, StoredFilter, filter_screen};
use crate::state::{App, Modal};

/// The saved filters of a screen.
#[derive(Debug, Clone)]
pub struct Panel {
    /// Which filters.
    pub screen: FilterScreen,
    /// The highlighted row.
    pub rows: UniformListState,
    /// A delete waiting for its second press (the label).
    pub armed: Option<String>,
}

/// A field of the editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditorField {
    /// The label.
    Label,
    /// The filter text.
    Filter,
    /// The description.
    Description,
    /// The contexts it is limited to (comma-separated; empty: every one).
    Contexts,
}

impl EditorField {
    /// The fields, in tab order.
    pub const ORDER: [Self; 4] = [Self::Label, Self::Filter, Self::Description, Self::Contexts];
}

/// Editing one saved filter (or a new one).
#[derive(Debug, Clone)]
pub struct Editor {
    /// Which filters.
    pub screen: FilterScreen,
    /// The label being edited (`None`: a new filter).
    pub original: Option<String>,
    /// Declared in configuration: shown, not saved.
    pub read_only: bool,
    /// The label.
    pub label: TextField,
    /// The filter text.
    pub filter: TextField,
    /// The description.
    pub description: TextField,
    /// The contexts it is limited to.
    pub contexts: TextField,
    /// The field with the keyboard (`None`: none; a click or tab picks one).
    pub focus: Option<EditorField>,
    /// Why the last save was refused.
    pub error: Option<String>,
    /// What the filter selects (`3 of 4 pods`).
    pub preview: String,
    /// What the filter can't use.
    pub problems: Vec<String>,
    /// Opened from the panel (cancel returns there).
    pub from_panel: bool,
}

impl Editor {
    /// The focused field.
    pub const fn field(&mut self) -> Option<&mut TextField> {
        match self.focus {
            Some(EditorField::Label) => Some(&mut self.label),
            Some(EditorField::Filter) => Some(&mut self.filter),
            Some(EditorField::Description) => Some(&mut self.description),
            Some(EditorField::Contexts) => Some(&mut self.contexts),
            None => None,
        }
    }
}

/// Contexts typed as `a, b c` (commas or spaces).
fn parse_contexts(text: &str) -> Vec<String> {
    text.split(|c: char| c == ',' || c.is_whitespace())
        .filter(|c| !c.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Something clickable in the panel or editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hit {
    /// A row (applies it).
    Row(usize),
    /// A row's edit button.
    Edit(usize),
    /// A row's delete button.
    Delete(usize),
    /// A new saved filter.
    New,
    /// An editor field.
    Field(EditorField),
    /// Save the editor.
    Save,
    /// Leave the editor.
    Cancel,
    /// Delete the filter in the editor.
    Remove,
}

impl App {
    /// Open the saved filters of this screen.
    pub(crate) fn open_saved_filters(&mut self) -> Update<Msg> {
        let Some(screen) = filter_screen(self.tab) else {
            self.toast(Tone::Info, "Saved filters are for resources and events");
            return Update::redraw();
        };
        self.stop_editing();
        let current = self.screen_filter(screen).value().to_owned();
        let label = self
            .favorite_matching(screen, &current)
            .map_or_default(|f| f.label);
        self.open_saved_filters_at(screen, &label)
    }

    fn panel_favorite(&self) -> Option<(FilterScreen, Favorite)> {
        let Some(Modal::Favorites(panel)) = &self.modal else {
            return None;
        };
        self.favorites(panel.screen)
            .get(panel.rows.selected)
            .cloned()
            .map(|f| (panel.screen, f))
    }

    /// Menu keys in the panel: move, apply, close.
    pub(crate) fn panel_menu(&mut self, action: Action, step: Option<isize>) -> Update<Msg> {
        let Some(Modal::Favorites(panel)) = &self.modal else {
            return Update::none();
        };
        let n = self.favorites(panel.screen).len();
        if let (Some(delta), Some(Modal::Favorites(panel))) = (step, self.modal.as_mut()) {
            panel.rows.move_by(delta, n, 10);
            panel.armed = None;
            return Update::redraw();
        }
        match action {
            Action::MenuConfirm | Action::ListMenuToggle => self
                .panel_favorite()
                .map_or_else(Update::none, |(screen, f)| {
                    self.apply_favorite(screen, &f.label)
                }),
            Action::MenuClose => {
                self.modal = None;
                Update::redraw()
            }
            _ => Update::none(),
        }
    }

    /// The panel's own keys: edit, delete, new.
    pub(crate) fn panel_action(&mut self, action: Action) -> Update<Msg> {
        let Some(Modal::Favorites(panel)) = &self.modal else {
            return Update::none();
        };
        let screen = panel.screen;
        match action {
            Action::SavedFilterEdit => self.panel_favorite().map_or_else(Update::none, |(_, f)| {
                self.open_editor(screen, Some(&f), true)
            }),
            Action::SavedFilterNew => self.open_editor(screen, None, true),
            Action::SavedFilterDelete => self.panel_delete(),
            _ => Update::none(),
        }
    }

    /// Delete the highlighted filter: the first press arms, the second
    /// deletes.
    fn panel_delete(&mut self) -> Update<Msg> {
        let Some((screen, favorite)) = self.panel_favorite() else {
            return Update::none();
        };
        if favorite.origin == Origin::Declared {
            self.toast(
                Tone::Info,
                format!(
                    "“{}” is declared in your configuration; remove it there",
                    favorite.label
                ),
            );
            return Update::redraw();
        }
        let Some(Modal::Favorites(panel)) = self.modal.as_mut() else {
            return Update::none();
        };
        if panel.armed.as_deref() == Some(favorite.label.as_str()) {
            panel.armed = None;
            let update = self.delete_filter(screen, &favorite.label);
            let n = self.favorites(screen).len();
            if let Some(Modal::Favorites(panel)) = self.modal.as_mut() {
                panel.rows.selected = panel.rows.selected.min(n.saturating_sub(1));
            }
            return update;
        }
        panel.armed = Some(favorite.label);
        Update::redraw()
    }

    /// Open the editor for `favorite` (or a new one from the screen's
    /// filter).
    pub(crate) fn open_editor(
        &mut self,
        screen: FilterScreen,
        favorite: Option<&Favorite>,
        from_panel: bool,
    ) -> Update<Msg> {
        let current = self.screen_filter(screen).value().trim().to_owned();
        let editor = favorite.map_or_else(
            || Editor {
                screen,
                original: None,
                read_only: false,
                label: TextField::new("a label, like crashing-web"),
                filter: TextField::new("the filter").with_value(&current),
                description: TextField::new("what it is for (optional)"),
                contexts: TextField::new("every context (or: staging, prod)"),
                // A new filter needs a label first.
                focus: Some(EditorField::Label),
                error: None,
                preview: String::new(),
                problems: Vec::new(),
                from_panel,
            },
            |f| Editor {
                screen,
                original: Some(f.label.clone()),
                read_only: f.origin == Origin::Declared,
                label: TextField::new("a label").with_value(&f.label),
                filter: TextField::new("the filter").with_value(&f.filter),
                description: TextField::new("what it is for (optional)")
                    .with_value(f.description.as_deref().unwrap_or_default()),
                contexts: TextField::new("every context (or: staging, prod)")
                    .with_value(&f.contexts.join(", ")),
                // Editing: nothing has the keyboard until a field is chosen.
                focus: None,
                error: None,
                preview: String::new(),
                problems: Vec::new(),
                from_panel,
            },
        );
        self.modal = Some(Modal::FilterEditor(Box::new(editor)));
        self.refresh_editor_preview();
        self.refresh_filter_help();
        Update::redraw()
    }

    /// Recompute the editor's preview of its filter.
    pub(crate) fn refresh_editor_preview(&mut self) {
        let Some(Modal::FilterEditor(editor)) = &self.modal else {
            return;
        };
        let screen = editor.screen;
        let parsed = self.parse_filter(screen, editor.filter.value());
        let preview = match screen {
            FilterScreen::Resources => self.resources.table.as_ref().map_or_else(
                || "nothing listed yet to count".to_owned(),
                |table| {
                    let noun = self
                        .resources
                        .resource
                        .as_ref()
                        .map_or_else(|| "rows".to_owned(), |r| r.plural.clone());
                    format!(
                        "{} of {} {noun} here",
                        self.resource_matches(&parsed).len(),
                        table.rows.len()
                    )
                },
            ),
            FilterScreen::Events => {
                if self.events.fetched.is_some() {
                    format!(
                        "{} of {} events here",
                        self.event_matches(&parsed).len(),
                        self.events.items.len()
                    )
                } else {
                    "nothing listed yet to count".to_owned()
                }
            }
        };
        if let Some(Modal::FilterEditor(editor)) = self.modal.as_mut() {
            editor.preview = preview;
            editor.problems = parsed.problems;
        }
    }

    /// Move the editor's keyboard to the next (or previous) field.
    pub(crate) fn editor_step(&mut self, delta: isize) -> Update<Msg> {
        if let Some(Modal::FilterEditor(editor)) = self.modal.as_mut() {
            if editor.read_only {
                return Update::none();
            }
            let order = EditorField::ORDER;
            let n = isize::try_from(order.len()).unwrap_or(1);
            // From no field: forward starts at the first, back at the last.
            let next = editor
                .focus
                .map_or(if delta > 0 { 0 } else { n - 1 }, |focus| {
                    let at = order.iter().position(|f| *f == focus).unwrap_or(0);
                    (isize::try_from(at).unwrap_or(0) + delta).rem_euclid(n)
                });
            editor.focus = Some(order[usize::try_from(next).unwrap_or(0)]);
            self.refresh_filter_help();
            return Update::redraw();
        }
        Update::none()
    }

    /// Save the editor: a new filter, an edit, or a rename (which follows
    /// `@references` in the other saved filters and the screen's filter).
    pub(crate) fn editor_save(&mut self) -> Update<Msg> {
        let Some(Modal::FilterEditor(editor)) = &self.modal else {
            return Update::none();
        };
        if editor.read_only {
            return self.editor_refuse(
                "This filter is declared in your configuration; edit it there".to_owned(),
            );
        }
        let screen = editor.screen;
        let original = editor.original.clone();
        let label = editor.label.value().trim().to_owned();
        let filter = editor.filter.value().trim().to_owned();
        let description =
            Some(editor.description.value().trim().to_owned()).filter(|d| !d.is_empty());
        let contexts = parse_contexts(editor.contexts.value());
        let from_panel = editor.from_panel;
        if let Err(problem) = check_label(&label) {
            return self.editor_refuse(problem);
        }
        if filter.is_empty() {
            return self.editor_refuse("The filter is empty".to_owned());
        }
        if self.config.filters.of(screen).contains_key(&label) {
            return self.editor_refuse(format!(
                "“{label}” is declared in your configuration; pick another label"
            ));
        }
        let taken = self
            .saved_filters
            .iter()
            .any(|s| s.screen == screen && s.label == label && Some(&label) != original.as_ref());
        if taken {
            return self.editor_refuse(format!("“{label}” is already a saved filter"));
        }
        let entry = StoredFilter {
            screen,
            label: label.clone(),
            filter,
            description,
            contexts,
        };
        let slot = original.as_ref().and_then(|old| {
            self.saved_filters
                .iter()
                .position(|s| s.screen == screen && s.label == *old)
        });
        match slot {
            Some(i) => self.saved_filters[i] = entry,
            None => self.saved_filters.push(entry),
        }
        // A rename: references follow.
        let followed = original
            .as_ref()
            .filter(|old| **old != label)
            .map_or(0, |old| self.rename_saved_references(screen, old, &label));
        self.store_saved_filters();
        let note = match (original.is_some(), followed) {
            (false, _) => format!("Saved ★ {label}"),
            (true, 0) => format!("Updated ★ {label}"),
            (true, 1) => format!("Updated ★ {label} and 1 filter that uses it"),
            (true, n) => format!("Updated ★ {label} and {n} filters that use it"),
        };
        self.toast(Tone::Success, note);
        let update = if from_panel {
            self.open_saved_filters_at(screen, &label)
        } else {
            self.modal = None;
            Update::redraw()
        };
        // The screen's filter may use it.
        let refilter = match screen {
            FilterScreen::Resources => {
                self.refilter_resources(true);
                self.sync_detail()
            }
            FilterScreen::Events => {
                self.refilter_events(true);
                Update::none()
            }
        };
        self.refresh_filter_help();
        update.merge(refilter)
    }

    /// Point `@old` references at `new` in the saved filters of `screen`
    /// and in the screen's filter; returns how many saved filters changed.
    pub(crate) fn rename_saved_references(
        &mut self,
        screen: FilterScreen,
        old: &str,
        new: &str,
    ) -> usize {
        let mut followed = 0;
        for s in self.saved_filters.iter_mut().filter(|s| s.screen == screen) {
            let renamed = rename_references(&s.filter, old, new);
            if renamed != s.filter {
                s.filter = renamed;
                followed += 1;
            }
        }
        let field = match screen {
            FilterScreen::Resources => &mut self.resources.list.filter,
            FilterScreen::Events => &mut self.events.list.filter,
        };
        let renamed = rename_references(field.value(), old, new);
        if renamed != field.value() {
            field.set(&renamed);
        }
        followed
    }

    fn editor_refuse(&mut self, why: String) -> Update<Msg> {
        if let Some(Modal::FilterEditor(editor)) = self.modal.as_mut() {
            editor.error = Some(why);
        }
        Update::redraw()
    }

    /// Escape in the editor: leave the focused field (closing the filter
    /// helper with it); with none focused, leave the editor.
    pub(crate) fn editor_escape(&mut self) -> Update<Msg> {
        if let Some(Modal::FilterEditor(editor)) = self.modal.as_mut()
            && editor.focus.is_some()
        {
            editor.focus = None;
            self.refresh_filter_help();
            return Update::redraw();
        }
        self.editor_cancel()
    }

    /// Leave the editor without saving (back to the panel it came from).
    pub(crate) fn editor_cancel(&mut self) -> Update<Msg> {
        let Some(Modal::FilterEditor(editor)) = &self.modal else {
            return Update::none();
        };
        let update = if editor.from_panel {
            let screen = editor.screen;
            let original = editor.original.clone().unwrap_or_default();
            self.open_saved_filters_at(screen, &original)
        } else {
            self.modal = None;
            Update::redraw()
        };
        self.refresh_filter_help();
        update
    }

    /// Delete the filter in the editor.
    pub(crate) fn editor_delete(&mut self) -> Update<Msg> {
        let Some(Modal::FilterEditor(editor)) = &self.modal else {
            return Update::none();
        };
        let (screen, from_panel) = (editor.screen, editor.from_panel);
        let Some(label) = editor.original.clone().filter(|_| !editor.read_only) else {
            return Update::none();
        };
        let update = self.delete_filter(screen, &label);
        if from_panel {
            return self.open_saved_filters_at(screen, "").merge(update);
        }
        self.modal = None;
        update
    }

    fn open_saved_filters_at(&mut self, screen: FilterScreen, label: &str) -> Update<Msg> {
        let selected = self
            .favorites(screen)
            .iter()
            .position(|f| f.label == label)
            .unwrap_or(0);
        let rows = UniformListState {
            selected,
            ..UniformListState::default()
        };
        self.modal = Some(Modal::Favorites(Panel {
            screen,
            rows,
            armed: None,
        }));
        Update::redraw()
    }

    /// A click in the panel or editor.
    pub(crate) fn favorites_click(&mut self, hit: Hit) -> Update<Msg> {
        match hit {
            Hit::Row(i) | Hit::Edit(i) | Hit::Delete(i) => {
                if let Some(Modal::Favorites(panel)) = self.modal.as_mut() {
                    if panel.rows.selected != i {
                        panel.armed = None;
                    }
                    panel.rows.selected = i;
                }
                match hit {
                    Hit::Row(_) => self.panel_menu(Action::MenuConfirm, None),
                    Hit::Edit(_) => self.panel_action(Action::SavedFilterEdit),
                    _ => self.panel_delete(),
                }
            }
            Hit::New => self.panel_action(Action::SavedFilterNew),
            Hit::Field(field) => {
                if let Some(Modal::FilterEditor(editor)) = self.modal.as_mut() {
                    editor.focus = Some(field);
                }
                self.refresh_filter_help();
                Update::redraw()
            }
            Hit::Save => self.editor_save(),
            Hit::Cancel => self.editor_cancel(),
            Hit::Remove => self.editor_delete(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contexts_split_at_commas_and_spaces() {
        assert_eq!(
            parse_contexts(" staging, prod  dev,"),
            ["staging", "prod", "dev"]
        );
        assert_eq!(parse_contexts("  "), Vec::<String>::new());
    }
}
