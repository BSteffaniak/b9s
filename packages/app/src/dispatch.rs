//! Keys to actions to behavior.
//!
//! Adapted from bdag's `dispatch.rs`. Every key goes through the
//! [`Keymap`](crate::keymap::Keymap): the current state picks a stack of
//! scopes ([`App::scopes`], most specific first), the keymap resolves the key
//! (or a sequence such as `ctrl+w o`) to an [`Action`], and
//! [`App::run_action`] performs it. Keys nothing is bound to are typed into
//! the text box that has the keyboard, if any; printable keys always type
//! there, even ones bound to global actions.

use b9s_graph::EdgeKind;
use b9s_theme::Tone;
use bmux_keyboard::{KeyCode, KeyStroke};
use bmux_tui_components::panel_window::WindowCommand;
use bmux_tui_components::plane::Heading;
use bmux_tui_components::uniform_list::UniformListState;
use bmux_tui_runtime::Update;

use crate::field::FieldOutcome;
use crate::keymap::{Action, Resolved, Scope};
use crate::msg::Msg;
use crate::state::{App, DetailTab, Focus, Modal, PaletteTarget, Screen, Target};

/// Whether a stroke types a character (no ctrl or alt).
const fn printable(stroke: KeyStroke) -> Option<char> {
    match stroke.key {
        KeyCode::Char(c) if !stroke.modifiers.ctrl && !stroke.modifiers.alt => {
            // bmux reports Shift+letter as the lowercase letter with Shift.
            Some(if stroke.modifiers.shift {
                c.to_ascii_uppercase()
            } else {
                c
            })
        }
        KeyCode::Space if !stroke.modifiers.ctrl && !stroke.modifiers.alt => Some(' '),
        _ => None,
    }
}

impl App {
    /// The scopes keys resolve in now, most specific first.
    #[must_use]
    pub fn scopes(&self) -> Vec<Scope> {
        let mut scopes = vec![Scope::Always];
        match &self.modal {
            Some(Modal::Palette { .. }) => scopes.extend([Scope::Menu, Scope::Input]),
            Some(Modal::Layout { .. } | Modal::Context(_)) => {
                scopes.extend([Scope::ListMenu, Scope::Menu]);
            }
            Some(Modal::Appearance(_)) => {
                scopes.extend([Scope::Appearance, Scope::ListMenu, Scope::Menu]);
            }
            Some(Modal::Help { .. } | Modal::Text { .. }) => scopes.push(Scope::Pager),
            Some(Modal::Favorites(_)) => {
                scopes.extend([Scope::SavedFilters, Scope::ListMenu, Scope::Menu]);
            }
            // Typing the filter: the filter helper's keys first.
            Some(Modal::FilterEditor(_)) if self.filter_help_open() => {
                scopes.extend([Scope::Filter, Scope::FilterEditor, Scope::Input]);
            }
            Some(Modal::FilterEditor(_)) => scopes.extend([Scope::FilterEditor, Scope::Input]),
            None if self.editing() => scopes.extend([Scope::Filter, Scope::Input, Scope::Global]),
            None => scopes.extend(self.screen_scopes()),
        }
        scopes
    }

    fn screen_scopes(&self) -> Vec<Scope> {
        let mut scopes = match (self.tab, self.focus) {
            (Screen::Resources, Focus::List) if self.graph_active() => {
                vec![Scope::Graph, Scope::Resources]
            }
            (Screen::Resources, Focus::List | Focus::Detail) => vec![Scope::Resources],
            _ => Vec::new(),
        };
        scopes.extend([Scope::Navigation, Scope::Global]);
        scopes
    }

    /// Whether a text box has the keyboard (printable keys type into it).
    const fn typing(&self) -> bool {
        match &self.modal {
            Some(Modal::Palette { .. } | Modal::FilterEditor(_)) => true,
            Some(_) => false,
            None => self.editing(),
        }
    }

    /// Handle a key: `None` quits.
    pub fn on_key(&mut self, stroke: KeyStroke) -> Option<Update<Msg>> {
        let scopes = self.scopes();
        let resolved = self.keymap.feed(&scopes, stroke);
        let resolved = match resolved {
            // A printable key in a text box types, even if a global action
            // has it (unless configuration bound it in the text box).
            Resolved::Action(action)
                if self.typing()
                    && action.scope() == Scope::Global
                    && printable(stroke).is_some()
                    && !self.keymap.is_overridden(Scope::Input, stroke) =>
            {
                Resolved::Unbound
            }
            other => other,
        };
        match resolved {
            Resolved::Action(Action::Interrupt | Action::Quit) => {
                self.save_session();
                None
            }
            Resolved::Action(action) => Some(self.run_action(action)),
            Resolved::Pending => Some(Update::redraw()),
            Resolved::Unbound => Some(self.unbound(stroke)),
        }
    }

    /// Run an action as from the keyboard (palette, clicks).
    pub fn dispatch_action(&mut self, action: Action) -> Update<Msg> {
        match action {
            Action::Interrupt | Action::Quit => {
                self.save_session();
                Update::exit()
            }
            other => self.run_action(other),
        }
    }

    /// A key no action has: type it, or (in scrollable text) close.
    fn unbound(&mut self, stroke: KeyStroke) -> Update<Msg> {
        if matches!(self.modal, Some(Modal::Help { .. } | Modal::Text { .. })) {
            self.modal = None;
            return Update::redraw();
        }
        let Some(c) = printable(stroke) else {
            return Update::none();
        };
        if let Some(field) = self.active_field() {
            field.type_char(c);
            return self.after_field_change();
        }
        Update::none()
    }

    /// Apply an editing action to the text box with the keyboard.
    fn edit_field(&mut self, action: Action) -> Update<Msg> {
        let Some(field) = self.active_field() else {
            return Update::none();
        };
        match field.edit(action) {
            FieldOutcome::Changed => self.after_field_change(),
            FieldOutcome::Ignored => Update::none(),
        }
    }

    /// Close the open dialog the way its cancel action would.
    pub fn close_modal(&mut self) -> Update<Msg> {
        let action = match &self.modal {
            Some(Modal::FilterEditor(_)) => return self.editor_cancel(),
            Some(Modal::Help { .. } | Modal::Text { .. }) => Action::PagerClose,
            Some(_) => Action::MenuClose,
            None => return Update::none(),
        };
        self.run_action(action)
    }

    /// Lines a movement action moves by in the focused list.
    fn movement(&self, action: Action) -> Option<isize> {
        let page = isize::try_from(self.viewport_rows.max(1)).unwrap_or(10);
        Some(match action {
            Action::Up => -1,
            Action::Down => 1,
            Action::PageUp => -page,
            Action::PageDown => page,
            Action::HalfPageUp => -page / 2,
            Action::HalfPageDown => page / 2,
            Action::Top => isize::MIN / 2,
            Action::Bottom => isize::MAX / 2,
            _ => return None,
        })
    }

    /// Perform an action.
    #[allow(clippy::too_many_lines)] // one table for every action
    pub fn run_action(&mut self, action: Action) -> Update<Msg> {
        if let Some(delta) = self.movement(action) {
            return self.move_focused(delta);
        }
        match action {
            Action::Interrupt | Action::Quit => {
                self.save_session();
                Update::exit()
            }
            Action::TabResources => self.open_target(Target::Screen(Screen::Resources)),
            Action::TabEvents => self.open_target(Target::Screen(Screen::Events)),
            Action::TabPortForwards => self.open_target(Target::Screen(Screen::PortForwards)),
            Action::Palette => self.open_palette(),
            Action::Help => {
                // Open at what is on screen.
                let section = self.help_scope().label();
                let scroll = crate::view::modals::help_lines(&self.keymap)
                    .iter()
                    .position(
                        |l| matches!(l, crate::view::modals::HelpLine::Section(s) if *s == section),
                    )
                    .unwrap_or(0);
                self.modal = Some(Modal::Help { scroll });
                Update::redraw()
            }
            Action::Context => self.open_palette_with("ctx "),
            Action::Namespace => self.open_palette_with("ns "),
            Action::AllNamespaces => self.set_namespace(None),
            Action::Appearance => self.open_appearance(),
            Action::Refresh => self.refresh(),
            Action::HistoryBack => self.go_back(),
            Action::HistoryForward => self.go_forward(),
            Action::Copy => self.yank(),
            Action::NextPane => self.cycle_focus(true),
            Action::PreviousPane => self.cycle_focus(false),
            Action::Filter => self.start_filter(),
            Action::PaneMaximize => self.on_focused_pane(WindowCommand::Maximize),
            Action::PaneMinimize => self.on_focused_pane(WindowCommand::Minimize),
            Action::PaneClose => self.on_focused_pane(WindowCommand::Close),
            Action::PaneWider => self.on_focused_pane(WindowCommand::Grow),
            Action::PaneNarrower => self.on_focused_pane(WindowCommand::Shrink),
            Action::ContextMenu => self.open_context_menu_here(),
            Action::PaneLayout => {
                self.modal = Some(Modal::Layout {
                    rows: UniformListState::default(),
                });
                Update::redraw()
            }
            Action::PaneReset => self.reset_panes(),
            Action::PaneTaller | Action::PaneShorter => {
                self.toast(Tone::Info, "No stacked panes here");
                Update::redraw()
            }
            Action::PaneLeft => self.focus_pane(-1),
            Action::PaneRight => self.focus_pane(1),
            Action::SaveFilter => self.prompt_save_filter(),
            Action::SavedFilters => self.open_saved_filters(),
            Action::SavedFilterEdit | Action::SavedFilterNew | Action::SavedFilterDelete => {
                self.panel_action(action)
            }
            Action::EditorNextField => self.editor_step(1),
            Action::EditorPreviousField => self.editor_step(-1),
            Action::EditorDelete => self.editor_delete(),

            Action::Left => self.navigate_side(false),
            Action::Right => self.navigate_side(true),
            Action::Open => self.open_focused(),
            Action::Escape => self.escape(),

            // Resources
            Action::ToggleGraph => self.toggle_graph(),
            Action::Describe => self.show_detail(DetailTab::Describe),
            Action::Yaml => self.show_detail(DetailTab::Yaml),
            Action::ObjectEvents => self.show_detail(DetailTab::Events),
            Action::SortNext => self.sort_next(1),
            Action::SortReverse => self.sort_reverse(),
            Action::ToggleWide => self.toggle_wide(),
            Action::MarkToggle if self.graph_active() => self.toggle_graph_mark(),
            Action::MarkRange if self.graph_active() => self.mark_graph_range(),
            Action::ShowMarked if self.graph_active() => self.toggle_graph_only_marked(),
            Action::MarkToggle => self.toggle_mark_cursor(),
            Action::MarkRange => self.mark_range_cursor(),
            Action::ShowMarked => self.toggle_only_marked(),

            // Graph
            Action::GraphLeft => self.graph_move(Heading::Left),
            Action::GraphRight => self.graph_move(Heading::Right),
            Action::GraphUp => self.graph_move(Heading::Up),
            Action::GraphDown => self.graph_move(Heading::Down),
            Action::PanLeft
            | Action::PanRight
            | Action::PanUp
            | Action::PanDown
            | Action::ZoomIn
            | Action::ZoomOut
            | Action::GraphFit
            | Action::GraphFocus
            | Action::GraphLineage
            | Action::GraphTrace
            | Action::GraphDetails => self.graph_action(action),
            Action::GraphFold => self.toggle_fold(false),
            Action::GraphFoldNamespace => self.toggle_fold(true),
            Action::GraphFoldAll => self.toggle_fold_all(),
            Action::FindNode => self.open_find(),
            Action::GraphEdgesOwns => self.toggle_edge_kind(EdgeKind::Owns),
            Action::GraphEdgesSelects => self.toggle_edge_kind(EdgeKind::Selects),
            Action::GraphEdgesRoutes => self.toggle_edge_kind(EdgeKind::Routes),
            Action::GraphEdgesUses => self.toggle_edge_kind(EdgeKind::Uses),
            Action::GraphNodes => self.toggle_nodes_layer(),

            // Dialogs
            Action::MenuUp
            | Action::MenuDown
            | Action::MenuPageUp
            | Action::MenuPageDown
            | Action::ListMenuUp
            | Action::ListMenuDown
            | Action::ListMenuToggle
            | Action::MenuConfirm
            | Action::MenuClose => self.menu_action(action),
            Action::ScrollUp
            | Action::ScrollDown
            | Action::ScrollPageUp
            | Action::ScrollPageDown
            | Action::ScrollTop
            | Action::ScrollBottom
            | Action::PagerCopy
            | Action::PagerClose => self.pager_action(action),
            Action::FollowBcode
            | Action::ContrastNext
            | Action::ContrastPrevious
            | Action::ContrastLower
            | Action::ContrastRaise
            | Action::ContrastReset => self.appearance_action(action),

            // Text boxes. In the saved filter editor, the helper's keys move
            // between fields when there is nothing to complete or choose.
            Action::InputSubmit => self.submit_field(),
            Action::FilterNextSuggestion
                if self.help_in_editor() && self.filter_help.items.is_empty() =>
            {
                self.editor_step(1)
            }
            Action::FilterComplete if self.help_in_editor() && !self.completion_changes() => {
                self.editor_step(1)
            }
            Action::FilterPreviousSuggestion if self.help_in_editor() && self.filter_pick == 0 => {
                self.editor_step(-1)
            }
            Action::FilterNextSuggestion => self.pick_suggestion(1),
            Action::FilterPreviousSuggestion => self.pick_suggestion(-1),
            Action::FilterComplete => self.complete_filter(),
            Action::InputCancel => self.cancel_field(),
            Action::InputLeft
            | Action::InputRight
            | Action::InputStart
            | Action::InputEnd
            | Action::InputBackspace
            | Action::InputDelete
            | Action::InputDeleteWord
            | Action::InputDeleteToStart
            | Action::InputDeleteToEnd => self.edit_field(action),

            // Nothing to confirm yet (writes come in a later milestone).
            Action::ConfirmYes
            | Action::ConfirmNo
            | Action::Up
            | Action::Down
            | Action::PageUp
            | Action::PageDown
            | Action::HalfPageUp
            | Action::HalfPageDown
            | Action::Top
            | Action::Bottom => Update::none(),
        }
    }

    fn on_focused_pane(&mut self, command: WindowCommand) -> Update<Msg> {
        self.focused_pane()
            .map_or_else(Update::none, |pane| self.window_command(pane, command))
    }

    /// Start typing into the current screen's filter.
    fn start_filter(&mut self) -> Update<Msg> {
        self.list_mut().filter_editing = true;
        self.focus = Focus::List;
        self.refresh_filter_help();
        Update::redraw()
    }

    /// Leave the filter, keeping it (or use the highlighted suggestion).
    fn submit_field(&mut self) -> Update<Msg> {
        if self.filter_pick > 0 && self.filter_help_open() {
            return self.use_suggestion(self.filter_pick);
        }
        if matches!(self.modal, Some(Modal::FilterEditor(_))) {
            return self.editor_save();
        }
        if self.modal.is_some() {
            return Update::none();
        }
        self.stop_editing();
        Update::redraw()
    }

    /// Cancel the filter: it clears.
    fn cancel_field(&mut self) -> Update<Msg> {
        if matches!(self.modal, Some(Modal::FilterEditor(_))) {
            return self.editor_escape();
        }
        if self.modal.is_some() {
            return Update::none();
        }
        if let Some(field) = self.active_field() {
            field.clear();
        }
        let update = self.after_field_change();
        self.stop_editing();
        update.merge(Update::redraw())
    }

    /// Left/right between the panes shown.
    fn navigate_side(&mut self, right: bool) -> Update<Msg> {
        self.focus_pane(if right { 1 } else { -1 })
    }

    /// Open what the focused pane has selected: a namespace, or the
    /// selected row's detail.
    fn open_focused(&mut self) -> Update<Msg> {
        match (self.tab, self.focus) {
            (Screen::Resources, Focus::Sidebar) => {
                let item = self
                    .sidebar_items()
                    .get(self.resources.sidebar.selected)
                    .cloned();
                self.focus = Focus::List;
                item.map_or_else(Update::redraw, |ns| {
                    self.set_namespace(ns).merge(Update::redraw())
                })
            }
            (Screen::Resources, Focus::List) => {
                let tab = self.resources.detail.tab;
                self.show_detail(tab)
            }
            (Screen::Events, Focus::List) => {
                self.focus = Focus::Detail;
                Update::redraw()
            }
            _ => Update::none(),
        }
    }

    /// Back out of whatever is most specific: a docked detail, the marks,
    /// a filter.
    fn escape(&mut self) -> Update<Msg> {
        if self.focus == Focus::Detail {
            self.focus = Focus::List;
            return Update::redraw();
        }
        if self.graph_active() && !self.resources.graph.marked.is_empty() {
            return self.clear_graph_marks();
        }
        if self.tab == Screen::Resources && !self.graph_active() && !self.resources.marks.is_empty()
        {
            return self.clear_marks();
        }
        if !self.list().filter.is_empty() {
            self.list_mut().filter.clear();
            return self.after_field_change();
        }
        Update::none()
    }

    /// Menus: the palette, the layout menu, context menus, the appearance
    /// picker.
    fn menu_action(&mut self, action: Action) -> Update<Msg> {
        let step: Option<isize> = match action {
            Action::MenuUp | Action::ListMenuUp => Some(-1),
            Action::MenuDown | Action::ListMenuDown => Some(1),
            Action::MenuPageUp => Some(-10),
            Action::MenuPageDown => Some(10),
            _ => None,
        };
        if matches!(self.modal, Some(Modal::Favorites(_))) {
            return self.panel_menu(action, step);
        }
        if matches!(self.modal, Some(Modal::Appearance(_))) {
            return match (action, step) {
                (_, Some(delta)) => self.appearance_menu_step(delta),
                (Action::MenuConfirm | Action::ListMenuToggle, _) => self.apply_appearance(),
                (Action::MenuClose, _) => self.cancel_appearance(),
                _ => Update::none(),
            };
        }
        let layout_rows = self.layout_rows();
        match self.modal.as_mut() {
            Some(Modal::Palette { items, rows, .. }) => {
                if let Some(delta) = step {
                    rows.move_by(delta, items.len(), 12);
                    return Update::redraw();
                }
                match action {
                    Action::MenuConfirm => {
                        let item = items.get(rows.selected).cloned();
                        self.modal = None;
                        match item.map(|i| i.target) {
                            Some(PaletteTarget::Command(command)) => self.run_command(command),
                            Some(PaletteTarget::Kind(kind)) => self.show_kind(&kind),
                            Some(PaletteTarget::Context(name)) => self.switch_context(&name),
                            Some(PaletteTarget::Namespace(ns)) => {
                                self.set_namespace(ns).merge(Update::redraw())
                            }
                            Some(PaletteTarget::Favorite { screen, label }) => {
                                self.apply_favorite(screen, &label)
                            }
                            Some(PaletteTarget::Node(key)) => self.go_to_node(key),
                            None => Update::redraw(),
                        }
                    }
                    Action::MenuClose => {
                        self.modal = None;
                        Update::redraw()
                    }
                    _ => Update::none(),
                }
            }
            Some(Modal::Context(menu)) => {
                if let Some(delta) = step {
                    menu.rows.move_by(delta, menu.items.len(), 10);
                    return Update::redraw();
                }
                match action {
                    Action::MenuConfirm | Action::ListMenuToggle => self.run_context_item(),
                    Action::MenuClose => {
                        self.modal = None;
                        Update::redraw()
                    }
                    _ => Update::none(),
                }
            }
            Some(Modal::Layout { rows }) => {
                if let Some(delta) = step {
                    rows.move_by(delta, layout_rows.len(), 10);
                    return Update::redraw();
                }
                match action {
                    Action::MenuConfirm | Action::ListMenuToggle => {
                        let row = layout_rows.get(rows.selected).copied();
                        row.map_or_else(Update::none, |row| self.layout_row(row))
                    }
                    Action::MenuClose => {
                        self.modal = None;
                        Update::redraw()
                    }
                    _ => Update::none(),
                }
            }
            _ => Update::none(),
        }
    }

    /// Help and other scrollable text.
    fn pager_action(&mut self, action: Action) -> Update<Msg> {
        let help_len = crate::view::modals::help_lines(&self.keymap).len();
        let (scroll, len, text) = match self.modal.as_mut() {
            Some(Modal::Help { scroll }) => (scroll, help_len, None),
            Some(Modal::Text { scroll, lines, .. }) => {
                let len = lines.len();
                (scroll, len, Some(lines.join("\n")))
            }
            _ => return Update::none(),
        };
        let delta = match action {
            Action::ScrollUp => -1,
            Action::ScrollDown => 1,
            Action::ScrollPageUp => -20,
            Action::ScrollPageDown => 20,
            Action::ScrollTop => isize::MIN / 2,
            Action::ScrollBottom => isize::MAX / 2,
            Action::PagerCopy => {
                if let Some(text) = text {
                    match crate::outside::copy(&text) {
                        Ok(()) => self.toast(Tone::Success, "Copied"),
                        Err(e) => self.toast(Tone::Error, format!("Clipboard: {e}")),
                    }
                }
                return Update::redraw();
            }
            _ => {
                self.modal = None;
                return Update::redraw();
            }
        };
        crate::update::step_cursor(scroll, delta, len);
        Update::redraw()
    }
}
