//! Mouse routing.
//!
//! Adapted from bdag's `mouse.rs`. Views record what they drew where in
//! [`Regions`] each frame; a click is matched against those rectangles, most
//! specific first, and turned into the same state changes the keyboard
//! makes: a row click moves the cursor the way the arrow keys do, a double
//! click presses enter, buttons and key hints press their key. The wheel
//! scrolls whatever is under the pointer.
//!
//! [`Regions`]: crate::state::Regions

use std::time::{Duration, Instant};

use bmux_tui::event::{MouseButton, MouseEvent, MouseEventKind};
use bmux_tui::geometry::Rect;
use bmux_tui_runtime::Update;

use crate::keymap::Action;
use crate::msg::Msg;
use crate::state::{App, ListKind, ListRegion, Modal};

/// Two clicks on one cell within this make a double click.
const DOUBLE_CLICK: Duration = Duration::from_millis(400);
/// Rows per wheel notch.
const WHEEL_ROWS: isize = 3;

const fn contains(r: Rect, x: u16, y: u16) -> bool {
    x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height
}

impl App {
    /// Pane chrome: window controls, title rows (double-click maximizes),
    /// minimized strips, and divider drags. Returns the update when the event
    /// was consumed, and a redraw to merge when only the hover changed.
    pub fn on_pane_mouse(&mut self, mouse: &MouseEvent) -> (Option<Update<Msg>>, Update<Msg>) {
        let (x, y) = (mouse.position.x, mouse.position.y);
        if self.modal.is_some() {
            return (None, Update::none());
        }
        match mouse.kind {
            MouseEventKind::Drag(MouseButton::Left) if self.panes.drag.is_some() => {
                return (Some(self.drag_divider(x)), Update::none());
            }
            MouseEventKind::Up(_) if self.panes.drag.is_some() => {
                return (Some(self.end_divider_drag()), Update::none());
            }
            MouseEventKind::Down(MouseButton::Left) => {}
            MouseEventKind::Move => {
                let regions = self.regions.borrow().clone();
                let control = regions
                    .window_controls
                    .iter()
                    .find(|(_, _, r)| contains(*r, x, y))
                    .map(|(pane, control, _)| (*pane, *control));
                let hover = control.map_or_else(
                    || self.panes.pane_at(x, y).map(|f| (f.id, None)),
                    |(pane, control)| Some((pane, Some(control))),
                );
                if hover == self.panes.hover {
                    return (None, Update::none());
                }
                self.panes.hover = hover;
                return (None, Update::redraw());
            }
            _ => return (None, Update::none()),
        }
        let regions = self.regions.borrow().clone();
        if let Some(divider) = self.panes.dividers.iter().find(|d| contains(d.rect, x, y)) {
            let index = divider.index;
            self.start_divider_drag(index, x);
            return (Some(Update::redraw()), Update::none());
        }
        if let Some((pane, control, _)) = regions
            .window_controls
            .iter()
            .find(|(_, _, r)| contains(*r, x, y))
        {
            return (
                Some(self.window_command(*pane, control.command())),
                Update::none(),
            );
        }
        if let Some((pane, _)) = regions.strips.iter().find(|(_, r)| contains(*r, x, y)) {
            let pane = *pane;
            return (
                Some(self.window_command(
                    pane,
                    bmux_tui_components::panel_window::WindowCommand::Minimize,
                )),
                Update::none(),
            );
        }
        if let Some((pane, _)) = regions.titles.iter().find(|(_, r)| contains(*r, x, y)) {
            let pane = *pane;
            self.focus = pane.focus();
            if self.panes.title_clicks.press(pane) {
                return (
                    Some(self.window_command(
                        pane,
                        bmux_tui_components::panel_window::WindowCommand::Maximize,
                    )),
                    Update::none(),
                );
            }
            return (Some(Update::redraw()), Update::none());
        }
        (None, Update::none())
    }

    /// Handle a mouse event outside the pane chrome.
    pub fn on_mouse(&mut self, mouse: &MouseEvent) -> Update<Msg> {
        let (x, y) = (mouse.position.x, mouse.position.y);
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                let now = Instant::now();
                let double = self
                    .last_click
                    .is_some_and(|(t, cx, cy)| cx == x && cy == y && now - t < DOUBLE_CLICK);
                // A double click is consumed; a third click starts over.
                self.last_click = if double { None } else { Some((now, x, y)) };
                if self.modal.is_some() {
                    self.modal_click(x, y, double)
                } else if let Some(update) = self.select_click(mouse) {
                    update
                } else {
                    self.click(x, y, double)
                }
            }
            MouseEventKind::Up(MouseButton::Left) if self.resources.mark_drag.is_some() => {
                let start = self.resources.mark_drag.take().unwrap_or(0);
                let list = self
                    .regions
                    .borrow()
                    .lists
                    .iter()
                    .find(|l| l.kind == ListKind::Table)
                    .copied();
                let end = list.map_or(start, |l| {
                    let y = y.clamp(l.rect.y, l.rect.y + l.rect.height.saturating_sub(1));
                    row_at(&l, y).unwrap_or_else(|| l.len.saturating_sub(1))
                });
                self.toggle_rows(start, end)
            }
            MouseEventKind::Move if matches!(self.modal, Some(Modal::Context(_))) => {
                let row = self
                    .regions
                    .borrow()
                    .lists
                    .iter()
                    .find(|l| l.kind == ListKind::Context && contains(l.rect, x, y))
                    .and_then(|l| row_at(l, y));
                row.map_or_else(Update::none, |i| self.highlight_context_item(i))
            }
            MouseEventKind::ScrollUp => self.wheel(x, y, -WHEEL_ROWS),
            MouseEventKind::ScrollDown => self.wheel(x, y, WHEEL_ROWS),
            _ => Update::none(),
        }
    }

    /// Marking gestures on the resource table: ctrl+press starts a row
    /// range (released on the same row, it toggles that row), alt+click
    /// marks the rows from the anchor, and a plain click starts over.
    fn select_click(&mut self, mouse: &MouseEvent) -> Option<Update<Msg>> {
        let (x, y) = (mouse.position.x, mouse.position.y);
        let list = self
            .regions
            .borrow()
            .lists
            .iter()
            .find(|l| l.kind == ListKind::Table && contains(l.rect, x, y))
            .copied()?;
        let row = row_at(&list, y)?;
        if mouse.modifiers.ctrl {
            self.resources.mark_drag = Some(row);
            self.focus = crate::state::Focus::List;
            return Some(Update::redraw());
        }
        if mouse.modifiers.alt {
            let update = self.pick(ListKind::Table, row, false);
            return Some(update.merge(self.mark_range(row)));
        }
        if !self.resources.marks.is_empty() {
            let _ = self.clear_marks();
        }
        let table = self.resources.table.as_ref()?;
        let index = *self.resources.visible.get(row)?;
        let name = table.column_index("Name");
        self.resources.anchor = Some(crate::browse::mark_key(&table.rows[index], name));
        None
    }

    fn click(&mut self, x: u16, y: u16, double: bool) -> Update<Msg> {
        let regions = self.regions.borrow().clone();
        // The filter helper floats over the panes.
        if let Some((index, _)) = regions.suggestions.iter().find(|(_, r)| contains(*r, x, y)) {
            return self.use_suggestion(*index);
        }
        // Buttons first: some sit inside the filter's clickable stretch.
        if let Some((action, _)) = regions.keys.iter().find(|(_, r)| contains(*r, x, y)) {
            return self.dispatch_action(*action);
        }
        if let Some((column, _)) = regions.columns.iter().find(|(_, r)| contains(*r, x, y)) {
            let column = column.clone();
            return self.sort_by(&column, None);
        }
        if let Some(list) = regions.lists.iter().rev().find(|l| contains(l.rect, x, y))
            && let Some(index) = row_at(list, y)
        {
            return self.pick(list.kind, index, double);
        }
        if let Some(update) = self.field_click(regions.field, x, y) {
            return update;
        }
        if let Some((screen, _)) = regions.tabs.iter().find(|(_, r)| contains(*r, x, y)) {
            return self.open_target(crate::state::Target::Screen(*screen));
        }
        if let Some((item, _)) = regions.reasoning.iter().find(|(_, r)| contains(*r, x, y)) {
            let item = *item;
            if !self.assistant.reasoning_open.remove(&item) {
                self.assistant.reasoning_open.insert(item);
            }
            self.focus = crate::state::Focus::Assistant;
            return Update::redraw();
        }
        if let Some((focus, _)) = regions.panes.iter().rev().find(|(_, r)| contains(*r, x, y)) {
            self.focus = *focus;
        }
        if let Some((slot, rect)) = regions.logs.iter().rev().find(|(_, r)| contains(*r, x, y)) {
            return self.logs_click(*slot, usize::from(y - rect.y), double);
        }
        if regions.panes.iter().any(|(_, r)| contains(*r, x, y)) {
            return Update::redraw();
        }
        Update::none()
    }

    /// A click on a logs body's row `row`: the cursor goes to its line; a
    /// double click expands it into its fields (or folds it).
    fn logs_click(&mut self, slot: crate::logs::LogsSlot, row: usize, double: bool) -> Update<Msg> {
        let Some(view) = self.logs_view_mut(slot) else {
            return Update::redraw();
        };
        let Some(seq) = view.drawn.rows_seq.get(row).copied().flatten() else {
            return Update::redraw();
        };
        view.cursor = Some(seq);
        if double {
            let _ = view.toggle_expanded();
        }
        Update::redraw()
    }

    fn modal_click(&mut self, x: u16, y: u16, double: bool) -> Update<Msg> {
        let regions = self.regions.borrow().clone();
        // The editor's filter helper may reach outside the dialog.
        if let Some((index, _)) = regions.suggestions.iter().find(|(_, r)| contains(*r, x, y)) {
            return self.use_suggestion(*index);
        }
        if regions.filter_help.is_some_and(|r| contains(r, x, y)) {
            return Update::none();
        }
        if !regions.modal.is_some_and(|r| contains(r, x, y)) {
            return self.close_modal();
        }
        if let Some((hit, _)) = regions.favorites.iter().find(|(_, r)| contains(*r, x, y)) {
            return self.favorites_click(*hit);
        }
        if let Some(update) = self.field_click(regions.field, x, y) {
            return update;
        }
        if let Some((action, _)) = regions.keys.iter().find(|(_, r)| contains(*r, x, y)) {
            return self.dispatch_action(*action);
        }
        if let Some(list) = regions.lists.iter().rev().find(|l| contains(l.rect, x, y))
            && let Some(index) = row_at(list, y)
        {
            return self.pick(list.kind, index, double);
        }
        Update::none()
    }

    /// A click in a text box moves its cursor there (a filter that is not
    /// being edited starts editing first).
    fn field_click(
        &mut self,
        field: Option<crate::state::FieldRegion>,
        x: u16,
        y: u16,
    ) -> Option<Update<Msg>> {
        let field = field.filter(|f| y == f.y && x >= f.x && x < f.x + f.width)?;
        let mut column = x - field.x;
        if field.bar.is_some_and(|bar| column > bar) {
            column -= 1;
        }
        let mut update = Update::redraw();
        if self.modal.is_none() && !self.editing() {
            update = update.merge(self.run_action(Action::Filter));
        }
        let text = self.active_field()?;
        text.place_cursor(column);
        Some(update)
    }

    fn wheel(&mut self, x: u16, y: u16, delta: isize) -> Update<Msg> {
        if let Some(Modal::Appearance(_)) = self.modal.as_ref() {
            let contrast = self
                .regions
                .borrow()
                .lists
                .iter()
                .find(|l| l.kind == ListKind::Contrast && contains(l.rect, x, y))
                .and_then(|l| row_at(l, y));
            return match contrast.and_then(|i| {
                bcode_tui_theme::picker::contrast::ContrastRow::ALL
                    .get(i)
                    .copied()
            }) {
                Some(row) => self.appearance_contrast(row, Some(delta < 0)),
                None => self.appearance_step(delta.signum()),
            };
        }
        if matches!(self.modal, Some(Modal::Favorites(_))) {
            return self.panel_menu(Action::MenuDown, Some(delta.signum()));
        }
        if let Some(modal) = self.modal.as_ref() {
            return match modal {
                Modal::Palette { .. } | Modal::Layout { .. } | Modal::Context(_) => {
                    let list = self.regions.borrow().lists.iter().rev().copied().next();
                    list.map_or_else(Update::none, |l| {
                        let index = shift(self.cursor(l.kind), delta, l.len);
                        self.pick(l.kind, index, false)
                    })
                }
                _ => {
                    let action = if delta < 0 {
                        Action::ScrollUp
                    } else {
                        Action::ScrollDown
                    };
                    let mut update = Update::none();
                    for _ in 0..delta.unsigned_abs() {
                        update = update.merge(self.run_action(action));
                    }
                    update
                }
            };
        }
        let regions = self.regions.borrow().clone();
        if let Some((focus, _)) = regions.panes.iter().rev().find(|(_, r)| contains(*r, x, y)) {
            self.focus = *focus;
        }
        self.move_focused(delta)
    }

    /// The cursor of a list.
    pub(crate) fn cursor(&self, kind: ListKind) -> usize {
        match (kind, &self.modal) {
            (ListKind::Palette, Some(Modal::Palette { rows, .. }))
            | (ListKind::Layout, Some(Modal::Layout { rows })) => rows.selected,
            (ListKind::Appearance, Some(Modal::Appearance(picker))) => picker.model.cursor(),
            (ListKind::Context, Some(Modal::Context(menu))) => menu.rows.selected,
            (ListKind::Choice, Some(Modal::Choice(menu))) => menu.rows.selected,
            (ListKind::ForwardPorts, Some(Modal::Forward(dialog))) => dialog.rows.selected,
            (ListKind::Forwards, _) => self.port_forwards.rows.selected,
            (ListKind::Problems, _) => self.overview.list.rows.selected,
            _ => 0,
        }
    }

    /// Move a list's cursor to `index` (as the arrow keys would), then press
    /// enter on a double click.
    pub(crate) fn pick(&mut self, kind: ListKind, index: usize, activate: bool) -> Update<Msg> {
        let update = match kind {
            // Context menus run an entry on a single click.
            ListKind::Context => {
                let _ = self.highlight_context_item(index);
                return self.run_context_item();
            }
            ListKind::Appearance => return self.appearance_pick(index, activate),
            // A choice is made with one click, as in context menus.
            ListKind::Choice => {
                if let Some(Modal::Choice(menu)) = self.modal.as_mut() {
                    menu.rows.selected = index.min(menu.items.len().saturating_sub(1));
                }
                return self.run_action(Action::MenuConfirm);
            }
            ListKind::ForwardPorts => {
                if let Some(Modal::Forward(dialog)) = self.modal.as_mut() {
                    dialog.pick(index);
                }
                if activate {
                    return self.submit_forward();
                }
                return Update::redraw();
            }
            ListKind::Forwards => {
                self.focus = crate::state::Focus::List;
                let len = self.visible_forwards().len();
                let rows = self.viewport_rows;
                self.port_forwards.rows.select(index, len, rows);
                if activate {
                    return self.run_action(Action::ForwardOpen);
                }
                return Update::redraw();
            }
            ListKind::Problems => {
                self.focus = crate::state::Focus::List;
                let len = self.overview.visible.len();
                let rows = self.viewport_rows;
                self.overview.list.rows.select(index, len, rows);
                if activate {
                    return self.open_problem(false);
                }
                return Update::redraw();
            }
            ListKind::Contrast => {
                let row = bcode_tui_theme::picker::contrast::ContrastRow::ALL
                    .get(index)
                    .copied();
                return row.map_or_else(Update::none, |row| self.appearance_contrast(row, None));
            }
            ListKind::Table | ListKind::Namespaces | ListKind::Events => {
                let (focus, rows) = match kind {
                    ListKind::Namespaces => (crate::state::Focus::Sidebar, self.sidebar_rows),
                    _ => (crate::state::Focus::List, self.viewport_rows),
                };
                self.focus = focus;
                let update = match kind {
                    ListKind::Table => {
                        let len = self.resources.visible.len();
                        self.resources.list.rows.select(index, len, rows);
                        self.sync_detail()
                    }
                    ListKind::Events => {
                        let len = self.events.visible.len();
                        self.events.list.rows.select(index, len, rows);
                        self.events.scroll = 0;
                        Update::none()
                    }
                    _ => {
                        let len = self.sidebar_items().len();
                        self.resources.sidebar.select(index, len, rows);
                        Update::none()
                    }
                };
                if activate {
                    return update.merge(self.run_action(Action::Open));
                }
                return update.merge(Update::redraw());
            }
            ListKind::Palette | ListKind::Layout => {
                if let Some(Modal::Palette { rows, .. } | Modal::Layout { rows }) =
                    self.modal.as_mut()
                {
                    rows.selected = index;
                }
                Update::redraw()
            }
        };
        if activate {
            return update.merge(self.run_action(Action::MenuConfirm));
        }
        update
    }
}

/// The item under row `y` of a list, if any.
fn row_at(list: &ListRegion, y: u16) -> Option<usize> {
    let index = list.first + usize::from(y - list.rect.y);
    (index < list.len).then_some(index)
}

/// `cursor + delta`, clamped to the list.
fn shift(cursor: usize, delta: isize, len: usize) -> usize {
    let max = isize::try_from(len.saturating_sub(1)).unwrap_or(0);
    usize::try_from(
        isize::try_from(cursor)
            .unwrap_or(0)
            .saturating_add(delta)
            .clamp(0, max),
    )
    .unwrap_or(0)
}
