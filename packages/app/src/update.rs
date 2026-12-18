//! Input handling and message application.
//!
//! Adapted from bdag's `update.rs`: the same event routing (keys through the
//! keymap, the pointer through the panes, then the views' regions), with
//! b9s's screens; the cluster's results are applied in `browse`.

use b9s_theme::{Theme, Tone};
use bmux_tui::event::{Event, MouseButton, MouseEventKind};
use bmux_tui_runtime::Update;

use crate::msg::Msg;
use crate::overview::Problem;
use crate::state::{App, Focus, Modal, Screen};

/// Ticks per second (the tick timer fires every 125 ms).
pub const TICKS_PER_SEC: u64 = 8;

/// Move a plain cursor within `len`.
pub fn step_cursor(cursor: &mut usize, delta: isize, len: usize) {
    if len == 0 {
        *cursor = 0;
        return;
    }
    let max = isize::try_from(len - 1).unwrap_or(isize::MAX);
    let next = isize::try_from(*cursor).unwrap_or(0).saturating_add(delta);
    *cursor = usize::try_from(next.clamp(0, max)).unwrap_or(0);
}

impl App {
    /// The config files changed: apply what can change while running (key
    /// bindings, UI settings, the context's settings, the theme pin).
    pub fn config_reloaded(
        &mut self,
        result: Result<Box<b9s_config::Loaded>, String>,
    ) -> Update<Msg> {
        let loaded = match result {
            Ok(loaded) => loaded,
            Err(e) => {
                self.toast(Tone::Error, format!("Config not reloaded: {e}"));
                return Update::redraw();
            }
        };
        let loaded = *loaded;
        let config = loaded.config;
        let mut notes = Vec::new();
        match crate::keymap::Keymap::build(&config.keys, &config.commands, &config.hotkeys) {
            Ok(keymap) => self.keymap = keymap,
            Err(e) => notes.push(format!("key bindings: {e}")),
        }
        if config.ui != self.config.ui {
            let depth = self.output.depth;
            self.output = crate::output::Output::detect(&config.ui);
            // The encoder's color depth is fixed for the session.
            self.output.depth = if config.ui.color == b9s_config::ColorMode::None {
                bmux_tui::capabilities::TerminalColorDepth::Monochrome
            } else {
                depth
            };
        }
        if self.appearance.is_none() && config.theme != self.config.theme {
            self.theme = config
                .theme
                .as_deref()
                .map_or_else(Theme::default, Theme::by_name);
        }
        if let Some(name) = &self.context_name {
            self.context = config.context_settings(name);
        }
        self.config = config;
        // Views may have changed (and say their problems again).
        self.resources.view_warned.clear();
        self.refresh_view();
        // The context's access level may have changed.
        self.assistant_env_changed();
        notes.extend(loaded.warnings);
        if notes.is_empty() {
            self.toast(Tone::Success, "Config reloaded");
        } else {
            self.toast(
                Tone::Warning,
                format!("Config reloaded · {}", notes.join(" · ")),
            );
        }
        Update::redraw()
    }

    /// Handle a runtime message.
    pub fn on_message(&mut self, msg: Msg) -> Update<Msg> {
        match msg {
            Msg::Start => {
                let watch = self.config_source.clone().map(crate::tasks::watch_config);
                let update = self.start();
                match watch {
                    Some(watch) => update.with_subscription(watch),
                    None => update,
                }
            }
            Msg::ConfigReloaded(result) => self.config_reloaded(result),
            Msg::Appearance => self.appearance_changed(),
            Msg::InputError(_) => Update::none(),
            Msg::Connected {
                generation,
                contexts,
                result,
            } => self.on_connected(generation, contexts, result),
            Msg::Feed(update) => {
                let update = self.on_feed(*update);
                if self.filter_help_open() {
                    let pick = self.filter_pick;
                    self.refresh_filter_help();
                    self.filter_pick = pick.min(self.filter_help.items.len());
                }
                update
            }
            Msg::SsoExpiry { generation, expiry } => self.on_sso_expiry(generation, expiry),
            Msg::SignInPaneDone { session } => self.sign_in_pane_done(session),
            Msg::Object { key, result } => self.on_object(&key, result),
            Msg::GraphLayout { graph, layout } => self.graph_layout_done(graph, layout),
            Msg::ObjectEvents { key, result } => self.on_object_events(&key, result),
            Msg::ArgoConfig { generation, result } => self.on_argo_config(generation, result),
            Msg::Related { key, result } => self.on_related(&key, result),
            Msg::LogsResolved { stream, result } => self.logs_resolved(stream, result),
            Msg::Logs { stream, event } => self.on_logs(stream, event),
            Msg::LogsReconnect { stream } => self.logs_reconnect(stream),
            Msg::LogsFollow => self.follow_logs(),
            Msg::Shell { session, event } => self.on_shell(session, event),
            Msg::Fetched {
                purpose,
                target,
                result,
            } => self.on_fetched(purpose, *target, result),
            Msg::ForwardStarted { id, result } => self.forward_started(id, result),
            Msg::Checked { id, checked } => self.on_checked(id, checked),
            Msg::UsedBy { target, result } => self.on_used_by(&target, result),
            Msg::Paged { result } => self.on_paged(result),
            Msg::NodeShellCreated { plan, result } => self.on_node_shell_created(*plan, result),
            Msg::NodeShellReady { plan, result } => self.on_node_shell_ready(*plan, result),
            Msg::NodeShellDeleted {
                namespace,
                pod,
                result,
            } => self.on_node_shell_deleted(&namespace, &pod, result),
            Msg::Written {
                write,
                outcomes,
                replies,
            } => self.on_written(&write, outcomes, replies),
            Msg::Followed { id, object } => self.on_followed(id, object.map(|o| *o)),
            Msg::WriteFetched {
                purpose,
                target,
                result,
            } => self.on_write_fetched(purpose, *target, result),
            Msg::Edited { session, result } => self.on_edited(*session, result),
            Msg::CommandFinished(finished) => self.command_finished(&finished),
            Msg::Metrics(update) => self.on_metrics(*update),
            Msg::Release {
                key,
                purpose,
                result,
            } => self.on_release(&key, purpose, result),
            Msg::Rbac { question, result } => self.on_rbac(&question, result),
            Msg::CanI { asked, result } => self.on_can_i(&asked, *result),
            Msg::ApplyLoaded { path, result } => self.on_apply_loaded(&path, result),
            Msg::Assistant(event) => self.on_assistant_event(event),
            #[cfg(feature = "assistant")]
            Msg::AssistantAttached(result) => self.assistant_attached(result),
            #[cfg(feature = "assistant")]
            Msg::AssistantPrepared {
                act,
                prepared,
                reply,
            } => self.on_assistant_prepared(act, prepared, reply),
            Msg::Executed { label, result } => self.on_executed(&label, result),
        }
    }

    /// First work after the runtime starts.
    pub fn start(&mut self) -> Update<Msg> {
        if self.context_name.is_none() {
            self.toast(
                Tone::Warning,
                "No kubeconfig context: set $KUBECONFIG or ~/.kube/config, or pass --context",
            );
            return Update::redraw();
        }
        self.connect()
    }

    /// Advance animations and expire toasts.
    pub fn on_tick(&mut self) -> Update<Msg> {
        self.tick += 1;
        let before = self.toasts.len();
        let tick = self.tick;
        self.toasts.retain(|t| t.expires_at > tick);
        let pulsing = tick.is_multiple_of(2) && self.graph_pulsing();
        self.sync_shell_sizes();
        // The forwards' counters and uptimes, once a second.
        let forwards = self.tab == Screen::PortForwards
            && !self.forwards.items.is_empty()
            && tick.is_multiple_of(TICKS_PER_SEC);
        let connecting = [self.logs.as_ref(), self.popped_logs.as_ref()]
            .into_iter()
            .flatten()
            .any(|l| {
                matches!(
                    l.status,
                    crate::logs::LogStatus::Resolving | crate::logs::LogStatus::Connecting
                )
            });
        // Save where things are now and then, so a closed terminal keeps it.
        if tick.is_multiple_of(5 * TICKS_PER_SEC) {
            self.save_session_if_changed();
        }
        let update =
            if before != self.toasts.len() || self.busy() || pulsing || forwards || connecting {
                Update::redraw()
            } else {
                Update::none()
            };
        let update = update.merge(self.writes_tick()).merge(self.sign_in_tick());
        // In the background: keep animations going only.
        if !self.terminal_focused {
            return update;
        }
        update.merge(self.graph_tick())
    }

    /// Handle a terminal event. Returns `None` to quit.
    pub fn on_event(&mut self, event: &Event) -> Option<Update<Msg>> {
        match event {
            // Escape drops a pane being dragged where it was.
            Event::Key(key)
                if key.key == bmux_keyboard::KeyCode::Escape && self.panes.cancel_drag() =>
            {
                Some(Update::redraw())
            }
            Event::Key(key) => self.on_key(*key),
            Event::Paste(text) => Some(self.on_paste(text)),
            // A right click opens a context menu (again, at a new spot).
            Event::Mouse(mouse)
                if mouse.kind == MouseEventKind::Down(MouseButton::Right)
                    && matches!(self.modal, None | Some(Modal::Context(_))) =>
            {
                Some(self.open_context_menu(mouse.position.x, mouse.position.y))
            }
            Event::Mouse(mouse) => {
                let (consumed, hover) = self.on_pane_mouse(mouse);
                Some(consumed.unwrap_or_else(|| {
                    self.on_graph_mouse(mouse)
                        .unwrap_or_else(|| self.on_mouse(mouse))
                        .merge(hover)
                }))
            }
            Event::Resize(_) => Some(Update::redraw()),
            Event::Focus(bmux_tui::event::FocusEvent::Lost) => {
                self.terminal_focused = false;
                Some(Update::none())
            }
            Event::Focus(bmux_tui::event::FocusEvent::Gained) => {
                self.terminal_focused = true;
                Some(Update::redraw())
            }
            _ => Some(Update::none()),
        }
    }

    fn on_paste(&mut self, text: &str) -> Update<Msg> {
        if self.shell_has_keys() {
            return self.shell_paste(text);
        }
        if let Some(field) = self.active_field() {
            field.insert_str(text.trim());
            return self.after_field_change();
        }
        Update::none()
    }

    /// Whether a screen's filter has the keyboard.
    #[must_use]
    pub fn editing(&self) -> bool {
        self.list().filter_editing || self.log_searching()
    }

    /// Whether the assistant's composer has the keyboard.
    #[must_use]
    pub fn assistant_typing(&self) -> bool {
        self.modal.is_none() && self.focus == Focus::Assistant && self.assistant.open
    }

    /// Whether the logs' search has the keyboard.
    #[must_use]
    pub fn log_searching(&self) -> bool {
        self.searching_slot().is_some()
    }

    pub(crate) fn active_field(&mut self) -> Option<&mut crate::field::TextField> {
        if self.modal.is_some() {
            return match &mut self.modal {
                Some(Modal::Palette { query, .. }) => Some(query),
                Some(Modal::FilterEditor(editor)) => editor.field(),
                Some(Modal::Confirm(confirm)) => confirm.typed.as_mut(),
                Some(Modal::Forward(dialog)) => Some(dialog.field_mut()),
                Some(Modal::Prompt { field, .. }) => Some(field),
                _ => None,
            };
        }
        if self.assistant_typing() {
            return Some(&mut self.assistant.composer);
        }
        if let Some(slot) = self.searching_slot() {
            return self.logs_view_mut(slot).map(|view| &mut view.search);
        }
        let list = self.list_mut();
        list.filter_editing.then_some(&mut list.filter)
    }

    /// React to a filter or query edit.
    pub(crate) fn after_field_change(&mut self) -> Update<Msg> {
        if matches!(self.modal, Some(Modal::Palette { .. })) {
            self.refresh_palette();
            return Update::redraw();
        }
        if let Some(Modal::FilterEditor(editor)) = self.modal.as_mut() {
            editor.error = None;
            self.refresh_editor_preview();
            self.refresh_filter_help();
            return Update::redraw();
        }
        if let Some(Modal::Forward(dialog)) = self.modal.as_mut() {
            dialog.edited();
            return Update::redraw();
        }
        if self.modal.is_some() || self.assistant_typing() {
            return Update::redraw();
        }
        if self.log_searching() {
            return self.log_search_changed();
        }
        self.refresh_filter_help();
        self.after_filter_change(false)
    }

    /// The current screen's filter changed: filter its rows again.
    pub(crate) fn after_filter_change(&mut self, keep: bool) -> Update<Msg> {
        match self.tab {
            Screen::Resources => {
                self.refilter_resources(keep);
                self.sync_graph()
                    .merge(self.sync_detail())
                    .merge(Update::redraw())
            }
            Screen::Events => {
                self.refilter_events(keep);
                self.events.scroll = 0;
                Update::redraw()
            }
            Screen::Overview => {
                self.refilter_overview(keep);
                Update::redraw()
            }
            Screen::PortForwards => {
                self.list_mut().rows.selected = 0;
                Update::redraw()
            }
        }
    }

    pub(crate) fn stop_editing(&mut self) {
        self.resources.list.filter_editing = false;
        self.events.list.filter_editing = false;
        self.port_forwards.filter_editing = false;
        self.overview.list.filter_editing = false;
        for view in [self.logs.as_mut(), self.popped_logs.as_mut()]
            .into_iter()
            .flatten()
        {
            view.searching = false;
        }
        self.refresh_filter_help();
    }

    pub(crate) fn switch_tab(&mut self, screen: Screen) -> Update<Msg> {
        if self.tab == screen {
            return Update::none();
        }
        let leaving = self.tab == Screen::Resources;
        self.tab = screen;
        self.stop_editing();
        if self.focus != Focus::Assistant {
            self.focus = Focus::List;
        }
        // The Logs tab streams only while it is on screen.
        let logs = if leaving {
            self.close_logs_in(crate::logs::LogsSlot::Tab)
        } else {
            self.follow_logs_soon()
        };
        self.sync_feeds()
            .merge(self.sync_detail())
            .merge(logs)
            .merge(Update::redraw())
    }

    pub(crate) fn cycle_focus(&mut self, forward: bool) -> Update<Msg> {
        let order: Vec<Focus> = self
            .panes
            .frames()
            .iter()
            .filter(|f| f.rect.width > 0 && !f.shape.minimized())
            .map(|f| f.id.focus())
            .collect();
        if order.is_empty() {
            return Update::none();
        }
        let i = order.iter().position(|f| *f == self.focus).unwrap_or(0);
        let next = if forward {
            (i + 1) % order.len()
        } else {
            (i + order.len() - 1) % order.len()
        };
        self.focus = order[next];
        Update::redraw()
    }

    /// Whether the namespace sidebar is visible at the last drawn width.
    #[must_use]
    pub const fn layout_has_sidebar(&self) -> bool {
        self.sidebar_rows > 0
    }

    /// Move the focused list's cursor (or scroll the detail).
    pub(crate) fn move_focused(&mut self, delta: isize) -> Update<Msg> {
        let rows = self.viewport_rows;
        match (self.tab, self.focus) {
            (_, Focus::Shell) => self.wheel_shell(delta),
            (_, Focus::Assistant) => {
                if delta < 0 {
                    self.assistant.scroll += delta.unsigned_abs();
                } else {
                    self.assistant.scroll =
                        self.assistant.scroll.saturating_sub(delta.unsigned_abs());
                }
            }
            (Screen::Resources, Focus::Sidebar) => {
                let rows = self.sidebar_rows;
                let len = self.sidebar_items().len();
                self.resources.sidebar.move_by(delta, len, rows);
            }
            (Screen::Resources, Focus::Detail) => match self.keys_focus() {
                Focus::Logs => {
                    if let Some(view) = self.logs.as_mut() {
                        let page = isize::try_from(view.drawn.rows.max(1)).unwrap_or(10);
                        view.scroll(delta.clamp(-page * 1000, page * 1000));
                    }
                }
                Focus::Shell => self.wheel_shell(delta),
                _ => {
                    let scroll = &mut self.resources.detail.scroll;
                    *scroll = scroll.saturating_add_signed(delta.clamp(-100_000, 100_000));
                }
            },
            (Screen::Events, Focus::Detail) => {
                let scroll = &mut self.events.scroll;
                *scroll = scroll.saturating_add_signed(delta.clamp(-100_000, 100_000));
            }
            (Screen::Resources, Focus::Logs) => {
                if let Some(view) = self.popped_logs.as_mut() {
                    let page = isize::try_from(view.drawn.rows.max(1)).unwrap_or(10);
                    view.scroll(delta.clamp(-page * 1000, page * 1000));
                }
            }
            (Screen::Overview, Focus::Detail) => {
                let scroll = &mut self.overview.scroll;
                *scroll = scroll.saturating_add_signed(delta.clamp(-100_000, 100_000));
            }
            (Screen::Overview, _) => {
                let len = self.overview.visible.len();
                self.overview.list.rows.move_by(delta, len, rows);
            }
            (Screen::PortForwards, _) => {
                let len = self.visible_forwards().len();
                self.port_forwards.rows.move_by(delta, len, rows);
            }
            (Screen::Resources, _) => {
                let len = self.resources.visible.len();
                self.resources.list.rows.move_by(delta, len, rows);
                return self.sync_detail().merge(Update::redraw());
            }
            (Screen::Events, _) => {
                let len = self.events.visible.len();
                self.events.list.rows.move_by(delta, len, rows);
                self.events.scroll = 0;
            }
        }
        Update::redraw()
    }

    // -- Modals -----------------------------------------------------------

    pub(crate) fn open_palette(&mut self) -> Update<Msg> {
        self.open_palette_with("")
    }

    /// Open the palette with `text` typed (`ctx `, `ns `).
    pub(crate) fn open_palette_with(&mut self, text: &str) -> Update<Msg> {
        self.modal = Some(Modal::Palette {
            query: crate::field::TextField::new("a kind (po, deploy), ctx, ns, or a command…")
                .with_value(text),
            items: Vec::new(),
            rows: bmux_tui_components::uniform_list::UniformListState::default(),
            mode: crate::state::PaletteMode::Commands,
        });
        self.refresh_palette();
        Update::redraw()
    }

    /// Rebuild palette matches for the current query.
    pub fn refresh_palette(&mut self) {
        let (query, mode) = match &self.modal {
            Some(Modal::Palette { query, mode, .. }) => (query.value().to_owned(), *mode),
            _ => return,
        };
        let items = match mode {
            crate::state::PaletteMode::Find => self.find_items(&query),
            crate::state::PaletteMode::Commands => crate::commands::palette_items(self, &query),
            crate::state::PaletteMode::Models => self.model_items(&query),
            crate::state::PaletteMode::Conversations => self.conversation_items(&query),
        };
        if let Some(Modal::Palette {
            items: slot, rows, ..
        }) = self.modal.as_mut()
        {
            *slot = items;
            rows.selected = 0;
        }
    }

    /// What copying copies: the marked rows (`kind/name` per line), the
    /// selected row's name (an event's object), else the context's name.
    #[must_use]
    pub fn copy_text(&self) -> Option<String> {
        if self.graph_active() {
            let names = self.graph_marked_names();
            if !names.is_empty() {
                return Some(names.join("\n"));
            }
            return self
                .resources
                .graph
                .selected
                .as_ref()
                .map(crate::graph_input::object_name)
                .or_else(|| self.context_name.clone());
        }
        if self.tab == Screen::Resources && !self.resources.marks.is_empty() {
            let names = self.marked_names();
            if !names.is_empty() {
                return Some(names.join("\n"));
            }
        }
        let row = match self.tab {
            Screen::Resources => self.selected_row_name(),
            Screen::Events => self.selected_event().map(|e| {
                format!(
                    "{}/{}",
                    e.str_at("/involvedObject/kind").unwrap_or_default(),
                    e.str_at("/involvedObject/name").unwrap_or_default()
                )
            }),
            Screen::Overview => self.selected_problem().map(Problem::label),
            Screen::PortForwards => None,
        };
        row.or_else(|| self.context_name.clone())
    }

    /// Copy the selected row's name (or the context's).
    pub(crate) fn yank(&mut self) -> Update<Msg> {
        let Some(text) = self.copy_text() else {
            return Update::none();
        };
        let lines = text.lines().count();
        let what = if lines > 1 {
            format!("{lines} names")
        } else {
            text.clone()
        };
        match crate::outside::copy(&text) {
            Ok(()) => self.toast(Tone::Success, format!("Copied {what}")),
            Err(e) => self.toast(Tone::Error, format!("Clipboard: {e}")),
        }
        Update::redraw()
    }

    /// Use a theme (tests).
    pub const fn set_theme(&mut self, theme: Theme) {
        self.theme = theme;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_steps_clamp() {
        let mut c = 0;
        step_cursor(&mut c, 5, 3);
        assert_eq!(c, 2);
        step_cursor(&mut c, isize::MIN / 2, 3);
        assert_eq!(c, 0);
        step_cursor(&mut c, 1, 0);
        assert_eq!(c, 0);
    }
}
