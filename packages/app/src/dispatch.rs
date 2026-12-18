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
use bmux_tui_components::panel_group::PanelGroupAxis;
use bmux_tui_components::panel_layout::{Direction, PanelCommand};
use bmux_tui_components::plane::Heading;
use bmux_tui_components::uniform_list::UniformListState;
use bmux_tui_runtime::Update;

use crate::field::FieldOutcome;
use crate::keymap::{Action, Resolved, Scope};
use crate::msg::Msg;
use crate::state::{App, DetailTab, Focus, Modal, PaletteTarget, Screen, Target};

/// `~/…` with the home directory.
pub fn expand_home(path: &str) -> std::path::PathBuf {
    match (path.strip_prefix("~/"), std::env::var_os("HOME")) {
        (Some(rest), Some(home)) => std::path::PathBuf::from(home).join(rest),
        _ => std::path::PathBuf::from(path),
    }
}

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
            Some(Modal::Confirm(confirm)) if confirm.typed.is_some() => {
                scopes.extend([Scope::ConfirmOptions, Scope::Input]);
            }
            Some(Modal::Confirm(_)) => scopes.extend([Scope::Confirm, Scope::ConfirmOptions]),
            Some(Modal::SignIn(_)) => scopes.push(Scope::SignIn),
            Some(Modal::Choice(choice))
                if matches!(choice.purpose, crate::logs::ChoicePurpose::SavedFiles(_)) =>
            {
                scopes.extend([Scope::Files, Scope::ListMenu, Scope::Menu]);
            }
            Some(Modal::Choice(_)) => scopes.extend([Scope::ListMenu, Scope::Menu]),
            Some(Modal::Forward(_)) => scopes.extend([Scope::Dialog, Scope::Menu, Scope::Input]),
            Some(Modal::Prompt { .. }) => scopes.push(Scope::Input),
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
            None if self.focus == Focus::Assistant && self.assistant.open => {
                if self.assistant.pending_permission().is_some() {
                    scopes.extend([Scope::Permission, Scope::Global]);
                } else {
                    scopes.extend([Scope::Assistant, Scope::Input, Scope::Global]);
                }
            }
            None if self.log_searching() => {
                scopes.extend([Scope::Filter, Scope::Input, Scope::Global]);
            }
            None if self.editing() => scopes.extend([Scope::Filter, Scope::Input, Scope::Global]),
            None => scopes.extend(self.screen_scopes()),
        }
        scopes
    }

    /// The focus as the keys see it: the detail pane showing logs (or a
    /// shell session) is [`Focus::Logs`] (or [`Focus::Shell`]), as a
    /// popped-out pane is.
    #[must_use]
    pub fn keys_focus(&self) -> Focus {
        if self.tab == Screen::Resources && self.focus == Focus::Detail {
            match self.detail_tab() {
                DetailTab::Logs if self.logs.is_some() => return Focus::Logs,
                DetailTab::Shell if self.tab_session().is_some() => return Focus::Shell,
                _ => {}
            }
        }
        self.focus
    }

    fn screen_scopes(&self) -> Vec<Scope> {
        // The detail's Logs and Shell tabs keep the detail's keys below
        // their own.
        let in_detail = self.focus == Focus::Detail;
        let mut scopes = match (self.tab, self.keys_focus()) {
            // Scroll mode: the pager's keys, then the session's.
            (_, Focus::Shell) if self.shell_scrolling() => {
                vec![Scope::ShellScroll, Scope::Pager, Scope::Shell]
            }
            (Screen::Resources, Focus::List) if self.graph_active() => {
                let mut scopes = vec![Scope::Graph];
                scopes.extend(self.argo_scope());
                scopes.push(Scope::Resources);
                scopes
            }
            // Argo's keys sit above the generic ones on their kinds.
            (Screen::Resources, Focus::List | Focus::Detail) => {
                let mut scopes: Vec<Scope> = self.argo_scope().into_iter().collect();
                scopes.push(Scope::Resources);
                scopes
            }
            (Screen::Resources, Focus::Logs) if in_detail => vec![Scope::Logs, Scope::Resources],
            (Screen::Resources, Focus::Logs) => vec![Scope::Logs],
            (Screen::Resources, Focus::Shell) if in_detail => {
                vec![Scope::Shell, Scope::Resources]
            }
            (_, Focus::Shell) => vec![Scope::Shell],
            (Screen::PortForwards, _) => vec![Scope::PortForwards],
            (Screen::Overview, Focus::List) => vec![Scope::Overview],
            _ => Vec::new(),
        };
        scopes.extend([Scope::Navigation, Scope::Global]);
        scopes
    }

    /// Whether a text box has the keyboard (printable keys type into it).
    fn typing(&self) -> bool {
        match &self.modal {
            Some(
                Modal::Palette { .. }
                | Modal::FilterEditor(_)
                | Modal::Forward(_)
                | Modal::Prompt { .. },
            ) => true,
            Some(Modal::Confirm(confirm)) => confirm.typed.is_some(),
            Some(_) => false,
            None => {
                self.editing()
                    || (self.assistant_typing() && self.assistant.pending_permission().is_none())
            }
        }
    }

    /// Handle a key: `None` quits.
    pub fn on_key(&mut self, stroke: KeyStroke) -> Option<Update<Msg>> {
        // A running shell takes every key but its release keys.
        if self.shell_has_keys() {
            return Some(self.shell_key(stroke));
        }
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
                self.quitting();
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
                self.quitting();
                Update::exit()
            }
            other => self.run_action(other),
        }
    }

    /// b9s is quitting: save where things are, stop forwards and shells.
    pub fn quitting(&mut self) {
        self.save_session();
        self.stop_forwards();
        let _ = self.close_shells();
        let _ = self.close_logs();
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
            Some(Modal::Confirm(_)) => return self.cancel_action(),
            Some(Modal::SignIn(_)) => return self.sign_in_later(),
            Some(Modal::Prompt { .. } | Modal::Forward(_)) => {
                self.modal = None;
                return Update::redraw();
            }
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
            // The Argo Resources and History tabs have a cursor.
            if self.argo_cursor_tab() && self.modal.is_none() {
                return self.argo_move(delta);
            }
            return self.move_focused(delta);
        }
        // The Argo Resources tab: marks, jumps.
        if self.modal.is_none()
            && self.argo_cursor_tab()
            && self.detail_tab() == DetailTab::ArgoResources
        {
            match action {
                Action::MarkToggle => return self.argo_toggle_mark(),
                Action::Open => return self.argo_jump(false),
                Action::ToggleGraph => return self.argo_jump(true),
                _ => {}
            }
        }
        match action {
            Action::Interrupt | Action::Quit => {
                self.quitting();
                Update::exit()
            }
            Action::TabResources => self.open_target(Target::Screen(Screen::Resources)),
            Action::TabEvents => self.open_target(Target::Screen(Screen::Events)),
            Action::TabPortForwards => self.open_target(Target::Screen(Screen::PortForwards)),
            Action::TabOverview => self.open_target(Target::Screen(Screen::Overview)),
            Action::ProblemOpen => self.open_problem(false),
            Action::ProblemGraph => self.open_problem(true),
            Action::CommandOutput => self.show_command_output(),
            Action::WhoCan | Action::WhatCan | Action::CanI => self.rbac_action(action),
            Action::Apply => self.open_palette_with("apply "),
            Action::SignIn => self.sign_in_action(),
            Action::SignInConfirm => self.sign_in_confirm(false),
            Action::SignInAlways => self.sign_in_confirm(true),
            Action::SignInLater => self.sign_in_later(),
            Action::Assistant => self.toggle_assistant(),
            Action::AssistantSend
            | Action::AssistantEscape
            | Action::AssistantNew
            | Action::AssistantHistory
            | Action::AssistantModel
            | Action::AssistantEffort
            | Action::AssistantThinking
            | Action::AssistantOpen
            | Action::AssistantWider
            | Action::AssistantNarrower
            | Action::AssistantScrollUp
            | Action::AssistantScrollDown
            | Action::PermissionAllow
            | Action::PermissionAlways
            | Action::PermissionDeny
            | Action::PermissionNever => self.assistant_action(action),
            Action::HelmHistory
            | Action::HelmValues
            | Action::HelmManifest
            | Action::HelmDiff
            | Action::HelmComputedValues
            | Action::HelmDiffValues
            | Action::HelmDiffRevision
            | Action::HelmUninstall
            | Action::HelmRollback => self.helm_action(action),
            Action::ArgoSummary
            | Action::ArgoResources
            | Action::ArgoHistory
            | Action::ArgoSync
            | Action::ArgoRefresh
            | Action::ArgoRollback
            | Action::ArgoAutoSync
            | Action::ArgoSelfHeal
            | Action::ArgoAutoPrune
            | Action::ArgoTerminate
            | Action::RolloutSteps
            | Action::RolloutAnalysis
            | Action::RolloutPromote
            | Action::RolloutPromoteFull
            | Action::RolloutAbort
            | Action::RolloutRetry
            | Action::RolloutPause
            | Action::RolloutResume
            | Action::RolloutUndo => self.argo_action(action),
            Action::User(_) => self.run_user_command(action),
            Action::Hotkey(_) => self.run_hotkey(action),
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
            Action::Copy
                if self.focus == Focus::Detail
                    && self.tab == Screen::Resources
                    && self.secret_revealed() =>
            {
                self.request_copy_secret()
            }
            Action::Copy => self.yank(),
            Action::NextPane => self.cycle_focus(true),
            Action::PreviousPane => self.cycle_focus(false),
            Action::Filter => self.start_filter(),
            Action::PaneMaximize => self.pane_command(PanelCommand::ToggleMaximize),
            Action::PaneMinimize => self.pane_command(PanelCommand::ToggleMinimize),
            Action::PaneClose => self.pane_command(PanelCommand::Close),
            Action::PaneWider => self.resize_pane(PanelGroupAxis::Horizontal, true),
            Action::PaneNarrower => self.resize_pane(PanelGroupAxis::Horizontal, false),
            Action::PaneTaller => self.resize_pane(PanelGroupAxis::Vertical, true),
            Action::PaneShorter => self.resize_pane(PanelGroupAxis::Vertical, false),
            Action::ContextMenu => self.open_context_menu_here(),
            Action::PaneLayout => {
                self.modal = Some(Modal::Layout {
                    rows: UniformListState::default(),
                });
                Update::redraw()
            }
            Action::PaneReset => self.reset_panes(),
            Action::PaneLeft => self.focus_pane(Direction::Left),
            Action::PaneRight => self.focus_pane(Direction::Right),
            Action::PaneUp => self.focus_pane(Direction::Up),
            Action::PaneDown => self.focus_pane(Direction::Down),
            Action::PaneNextTab => self.pane_command(PanelCommand::NextTab),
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
            Action::Logs => self.open_logs(),
            // A Node's shell is the node shell.
            Action::Shell => match self.selected_k8s_node() {
                Some(node) => self.open_node_shell(&node),
                None => self.open_session(crate::streams::SessionKind::Exec),
            },
            Action::Attach => self.open_session(crate::streams::SessionKind::Attach),
            Action::PortForward => self.open_forward(),
            Action::UsedBy => self.used_by(),
            Action::SaveTable => self.save_table(),
            Action::SavedFiles => self.open_saved_files(),
            Action::SavedFileView
            | Action::SavedFileOpen
            | Action::SavedFileDelete
            | Action::SavedFileCopyPath => self.saved_file_action(action),
            Action::Delete
            | Action::Kill
            | Action::Edit
            | Action::Scale
            | Action::RolloutRestart
            | Action::SetImage
            | Action::Label
            | Action::Annotate
            | Action::TriggerCronJob
            | Action::SuspendCronJob
            | Action::ResumeCronJob
            | Action::Cordon
            | Action::Uncordon
            | Action::Drain
            | Action::Evict
            | Action::RevealSecret => self.write_action(action),

            // Logs, shells, port-forwards
            Action::LogsFollow
            | Action::LogsWrap
            | Action::LogsRaw
            | Action::LogsExpand
            | Action::LogsNextProblem
            | Action::LogsPreviousProblem
            | Action::LogsScrollLeft
            | Action::LogsScrollRight
            | Action::LogsTimestamps
            | Action::LogsPrevious
            | Action::LogsContainer
            | Action::LogsSince
            | Action::LogsNextMatch
            | Action::LogsPreviousMatch
            | Action::LogsOnlyMatching
            | Action::LogsClear
            | Action::LogsSave
            | Action::LogsSaveAs
            | Action::LogsCopy
            | Action::LogsPopOut => self.logs_action(action),
            Action::ShellRelease
            | Action::ShellPopOut
            | Action::ShellNextSession
            | Action::ShellPreviousSession
            | Action::ShellReconnect
            | Action::ShellScroll
            | Action::ShellClose => self.shell_action(action),
            Action::ShellScrollSearch | Action::ShellScrollNext | Action::ShellScrollPrevious => {
                self.shell_scroll_action(action)
            }
            Action::ForwardStop
            | Action::ForwardRestart
            | Action::ForwardCopyUrl
            | Action::ForwardOpen => self.forward_action(action),
            Action::DialogNextField | Action::DialogPreviousField => {
                self.forward_dialog_action(action)
            }
            Action::ConfirmYes => self.confirm_action(),
            Action::ConfirmNo => self.cancel_action(),
            Action::ConfirmScrollUp
            | Action::ConfirmScrollDown
            | Action::ConfirmPageUp
            | Action::ConfirmPageDown => self.scroll_confirm(action),
            Action::ConfirmPropagation => self.change_write(|kind| match kind {
                crate::writes::WriteKind::Delete(choice) => {
                    *choice = choice.next_propagation();
                    true
                }
                _ => false,
            }),
            Action::ConfirmGrace => self.change_write(|kind| match kind {
                crate::writes::WriteKind::Delete(choice) if !choice.force => {
                    *choice = choice.next_grace();
                    true
                }
                _ => false,
            }),
            Action::ConfirmForce => self.change_write(|kind| match kind {
                crate::writes::WriteKind::Apply { force, .. } => {
                    *force = !*force;
                    true
                }
                crate::writes::WriteKind::Delete(choice) => {
                    choice.force = !choice.force;
                    true
                }
                crate::writes::WriteKind::Drain(options) => {
                    options.force = !options.force;
                    true
                }
                crate::writes::WriteKind::Argo(write) => crate::argo_writes::toggle_force(write),
                _ => false,
            }),
            Action::ConfirmPrune
            | Action::ConfirmDryRun
            | Action::ConfirmApplyOnly
            | Action::ConfirmHard => {
                self.change_write(|kind| crate::argo_writes::toggle(kind, action))
            }
            Action::ConfirmRevision => self.prompt_argo_revision(),
            Action::ConfirmEmptyDir => self.change_write(|kind| match kind {
                crate::writes::WriteKind::Drain(options) => {
                    options.delete_empty_dir_data = !options.delete_empty_dir_data;
                    true
                }
                _ => false,
            }),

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
            Action::MenuDelete => self.delete_highlighted_conversation(),
            Action::MenuEffort => self.picker_effort(),
            Action::ScrollUp
            | Action::ScrollDown
            | Action::ScrollPageUp
            | Action::ScrollPageDown
            | Action::ScrollTop
            | Action::ScrollBottom
            | Action::PagerCopy
            | Action::PagerClose
                if self.modal.is_none() && self.shell_scrolling() =>
            {
                self.shell_scroll_action(action)
            }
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

            Action::Up
            | Action::Down
            | Action::PageUp
            | Action::PageDown
            | Action::HalfPageUp
            | Action::HalfPageDown
            | Action::Top
            | Action::Bottom => Update::none(),
        }
    }

    /// Start typing into the current screen's filter (the logs' search
    /// in the logs pane).
    fn start_filter(&mut self) -> Update<Msg> {
        if self.keys_focus() == Focus::Logs && self.focused_logs().is_some() {
            return self.start_log_search();
        }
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
        match &self.modal {
            Some(Modal::FilterEditor(_)) => return self.editor_save(),
            Some(Modal::Confirm(_)) => return self.confirm_action(),
            Some(Modal::Forward(_)) => return self.submit_forward(),
            Some(Modal::Prompt { .. }) => return self.submit_prompt(),
            Some(_) => return Update::none(),
            None => {}
        }
        self.stop_editing();
        Update::redraw()
    }

    /// Cancel the filter: it clears.
    fn cancel_field(&mut self) -> Update<Msg> {
        match &self.modal {
            Some(Modal::FilterEditor(_)) => return self.editor_escape(),
            Some(Modal::Confirm(_)) => return self.cancel_action(),
            Some(Modal::Forward(_) | Modal::Prompt { .. }) => {
                self.modal = None;
                return Update::redraw();
            }
            Some(_) => return Update::none(),
            None => {}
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
        self.focus_pane(if right {
            Direction::Right
        } else {
            Direction::Left
        })
    }

    /// Open what the focused pane has selected: a namespace, or the
    /// selected row's detail (at the tab it shows).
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
            // A pod drills into its containers; anything else (a
            // container too) opens its detail.
            (Screen::Resources, Focus::List) if self.selected_pod().is_some() => {
                self.open_containers()
            }
            // A workload jumps to its own kind.
            (Screen::Resources, Focus::List) if self.in_workloads() && !self.graph_active() => {
                self.open_workload()
            }
            (Screen::Resources, Focus::List) => self.show_detail(self.detail_tab()),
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
        if matches!(self.focus, Focus::Logs | Focus::Shell) {
            self.focus = Focus::List;
            return Update::redraw();
        }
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
        // Out of a pod's containers, back to the table it came from.
        if self.tab == Screen::Resources && self.in_containers() {
            return if self.back.last() == Some(&Target::Screen(Screen::Resources)) {
                self.go_back()
            } else {
                self.open_target(Target::Screen(Screen::Resources))
            };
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
        if matches!(self.modal, Some(Modal::Forward(_))) {
            return self.forward_dialog_action(action);
        }
        if matches!(self.modal, Some(Modal::Choice(_))) {
            return self.choice_action(action, step);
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
                            Some(PaletteTarget::Apply(path)) => self.load_apply(&path),
                            Some(PaletteTarget::Model(index)) => self.choose_model(index),
                            Some(PaletteTarget::Conversation(id)) => self.assistant_open(id),
                            Some(PaletteTarget::NewConversation) => self.assistant_new(),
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

    /// A choice menu's keys.
    fn choice_action(&mut self, action: Action, step: Option<isize>) -> Update<Msg> {
        if let (Some(delta), Some(Modal::Choice(choice))) = (step, self.modal.as_mut()) {
            choice.rows.move_by(delta, choice.items.len(), 10);
            return Update::redraw();
        }
        if !matches!(
            action,
            Action::MenuConfirm | Action::ListMenuToggle | Action::MenuClose
        ) {
            return Update::none();
        }
        let Some(Modal::Choice(choice)) = self.modal.take() else {
            return Update::none();
        };
        if action == Action::MenuClose {
            self.choice_cancelled(&choice)
        } else {
            self.choose(choice)
        }
    }

    /// Scroll a confirmation's list.
    fn scroll_confirm(&mut self, action: Action) -> Update<Msg> {
        let Some(Modal::Confirm(confirm)) = self.modal.as_mut() else {
            return Update::none();
        };
        let delta = match action {
            Action::ConfirmScrollUp => -1,
            Action::ConfirmScrollDown => 1,
            Action::ConfirmPageUp => -10,
            _ => 10,
        };
        // The view clamps it to what is drawn.
        let len = crate::view::modals::confirm_len(confirm);
        crate::update::step_cursor(&mut confirm.scroll, delta, len);
        Update::redraw()
    }

    /// Help and other scrollable text.
    fn pager_action(&mut self, action: Action) -> Update<Msg> {
        let help_len = crate::view::modals::help_lines(&self.keymap).len();
        let (scroll, len, text) = match self.modal.as_mut() {
            Some(Modal::Help { scroll }) => (scroll, help_len, None),
            Some(Modal::Text { scroll, lines, .. }) => {
                let len = lines.len();
                let text = lines
                    .iter()
                    .map(|l| {
                        if crate::ansi::has_escapes(l) {
                            crate::ansi::strip(l)
                        } else {
                            l.clone()
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                (scroll, len, Some(text))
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

impl App {
    /// The assistant dock's actions (copied from bdag's `dispatch.rs`).
    fn assistant_action(&mut self, action: Action) -> Update<Msg> {
        if let Some(request_id) = self.assistant.pending_permission() {
            let answer = match action {
                Action::PermissionAllow => Some((true, false)),
                Action::PermissionAlways => Some((true, true)),
                Action::PermissionDeny => Some((false, false)),
                Action::PermissionNever => Some((false, true)),
                _ => None,
            };
            return answer.map_or_else(Update::none, |(approve, remember)| {
                self.assistant_resolve(request_id, approve, remember)
            });
        }
        match action {
            Action::AssistantSend => {
                let text = self.assistant.composer.value().trim().to_owned();
                if text.is_empty() {
                    return Update::none();
                }
                self.assistant.composer.clear();
                self.assistant.scroll = 0;
                self.assistant_submit(text)
            }
            Action::AssistantEscape => {
                if self.assistant.busy() && self.assistant.composer.is_empty() {
                    return self.assistant_cancel();
                }
                self.focus = Focus::List;
                Update::redraw()
            }
            Action::AssistantNew => self.assistant_new(),
            Action::AssistantHistory => self.assistant_history(),
            Action::AssistantModel => self.open_model_picker(),
            Action::AssistantEffort => self.cycle_effort(),
            Action::AssistantThinking => {
                self.assistant.show_reasoning = !self.assistant.show_reasoning;
                self.assistant.reasoning_open.clear();
                Update::redraw()
            }
            Action::AssistantOpen => {
                let id = self.assistant.composer.take();
                self.assistant_open(id.trim().to_owned())
            }
            Action::AssistantWider => {
                self.assistant.width = self.assistant.width.saturating_add(4).min(140);
                Update::redraw()
            }
            Action::AssistantNarrower => {
                self.assistant.width = self.assistant.width.saturating_sub(4).max(36);
                Update::redraw()
            }
            Action::AssistantScrollUp => {
                self.assistant.scroll += 10;
                Update::redraw()
            }
            Action::AssistantScrollDown => {
                self.assistant.scroll = self.assistant.scroll.saturating_sub(10);
                Update::redraw()
            }
            _ => Update::none(),
        }
    }
}
