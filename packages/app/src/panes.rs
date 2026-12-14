// Copied from bdag (packages/app/src/panes.rs); keep in sync until the shared shell is extracted.
//! Panes: every panel of a screen with window behavior.
//!
//! Each screen lays its panes out side by side in one BMUX panel group
//! (`panel_group`, `panel_window`): the namespace sidebar, the list, the
//! detail, and the assistant's dock on the right of every screen. [`PanelWindows`] keeps which panes are minimized (to a strip) and
//! which is maximized; closed panes leave the layout until reopened. Sizes
//! are the user's (drag a divider, or `ctrl+w <` / `>`), saved per
//! arrangement of panes, as is the rest of the window state.
//!
//! Views paint each pane into the rectangle [`App::layout_panes`] gives it;
//! the window controls (`┤ ▾ ⤢ × ├`) are painted on the focused and hovered
//! panes' title rows afterwards.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use bmux_tui::geometry::Rect;
use bmux_tui_components::panel_group::{
    PanelDividerMode, PanelGroup, PanelGroupAxis, PanelGroupConstraints,
};
use bmux_tui_components::panel_window::{
    PanelMember, PanelShape, PanelTree, PanelTreeGroup, PanelWindows, TitleClicks, WindowCommand,
    WindowCommandOutcome, WindowControl,
};
use bmux_tui_runtime::Update;
use serde::{Deserialize, Serialize};

use crate::msg::Msg;
use crate::state::{App, Focus, Screen};

/// Below this width a screen shows only its focused pane.
pub const NARROW: u16 = 96;
/// Below this width the namespace sidebar is left out.
pub const SIDEBAR_WIDTH: u16 = 110;
/// Cells a resize key moves a divider.
const RESIZE_STEP: i32 = 4;

/// A pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PaneId {
    /// Namespaces.
    Namespaces,
    /// The resource table (or graph).
    Resources,
    /// The selected resource's detail.
    ResourceDetail,
    /// The events list.
    Events,
    /// The selected event's detail.
    EventDetail,
    /// Port-forwards.
    PortForwards,
    /// Logs popped out of the detail (on the resources screen, beside it).
    Logs,
    /// Terminal sessions: shells popped out of the detail, your commands'
    /// panes and the assistant's execs (every screen, while it has any).
    Shell,
    /// The overview's cluster summary: nodes, pods, usage.
    Cluster,
    /// The overview's problems and warnings.
    Problems,
    /// The assistant's dock (every screen, on the right, while open).
    Assistant,
}

impl PaneId {
    /// Name (strips, the layout menu).
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Namespaces => "Namespaces",
            Self::Resources => "Resources",
            Self::ResourceDetail => "Detail",
            Self::Events => "Events",
            Self::EventDetail => "Event detail",
            Self::PortForwards => "Port forwards",
            Self::Logs => "Logs",
            Self::Shell => "Shell",
            Self::Cluster => "Cluster",
            Self::Problems => "Problems",
            Self::Assistant => "Assistant",
        }
    }

    /// The keyboard focus that means this pane.
    #[must_use]
    pub const fn focus(self) -> Focus {
        match self {
            Self::Namespaces => Focus::Sidebar,
            Self::Resources | Self::Events | Self::PortForwards | Self::Problems => Focus::List,
            Self::ResourceDetail | Self::EventDetail | Self::Cluster => Focus::Detail,
            Self::Logs => Focus::Logs,
            Self::Shell => Focus::Shell,
            Self::Assistant => Focus::Assistant,
        }
    }

    /// Whether the pane can be closed (the main panes cannot).
    #[must_use]
    pub const fn closable(self) -> bool {
        !matches!(
            self,
            Self::Resources | Self::Events | Self::PortForwards | Self::Problems | Self::Cluster
        )
    }

    /// Fewest cells the pane is resized to.
    const fn min_cells(self) -> u16 {
        match self {
            Self::Namespaces => 18,
            Self::Assistant => 36,
            _ => 28,
        }
    }

    /// Every closable pane.
    pub const CLOSABLE: [Self; 3] = [Self::Namespaces, Self::ResourceDetail, Self::EventDetail];
}

/// A pane as laid out this frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaneFrame {
    /// Which pane.
    pub id: PaneId,
    /// Where.
    pub rect: Rect,
    /// How it is shown.
    pub shape: PanelShape,
}

/// A divider between two panes, as laid out this frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DividerFrame {
    /// The divider (between member `index` and `index + 1`).
    pub index: usize,
    /// Its handle (the two borders it sits on).
    pub rect: Rect,
}

/// A divider being dragged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DividerDrag {
    /// The divider.
    pub index: usize,
    /// Where the press was (column).
    pub start: u16,
    /// Member lengths then.
    pub lengths: Vec<u16>,
}

/// Window state saved between sessions.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedPanes {
    /// Closed panes.
    pub closed: BTreeSet<PaneId>,
    /// Minimized panes.
    pub minimized: BTreeSet<PaneId>,
    /// Member lengths per arrangement (`namespaces|resources|resource_detail`).
    pub lengths: BTreeMap<String, Vec<u16>>,
}

/// The panes of every screen.
#[derive(Debug, Clone)]
pub struct Panes {
    windows: PanelWindows<PaneId>,
    /// Closed panes.
    pub closed: BTreeSet<PaneId>,
    /// Member lengths per arrangement.
    lengths: BTreeMap<String, Vec<u16>>,
    /// This frame's arrangement key and members.
    members: Vec<PaneId>,
    /// This frame's detail shows a stream (its Logs or Shell tab): sized
    /// apart, wider.
    streaming_detail: bool,
    /// This frame's panes (layout write-back).
    pub frames: Vec<PaneFrame>,
    /// This frame's dividers (layout write-back).
    pub dividers: Vec<DividerFrame>,
    /// The body the panes fill (layout write-back).
    pub body: Rect,
    /// The control under the pointer.
    pub hover: Option<(PaneId, Option<WindowControl>)>,
    /// Title-row double clicks.
    pub title_clicks: TitleClicks<PaneId>,
    /// A divider drag in progress.
    pub drag: Option<DividerDrag>,
    /// Where window state is saved (`None`: not saved, as in tests).
    pub state_file: Option<PathBuf>,
}

impl Default for Panes {
    fn default() -> Self {
        Self::new(SavedPanes::default(), None)
    }
}

impl Panes {
    /// Panes restored from `saved`, saving to `state_file`.
    #[must_use]
    pub fn new(saved: SavedPanes, state_file: Option<PathBuf>) -> Self {
        let mut windows = PanelWindows::new().with_minimized(saved.minimized.iter().copied());
        for pane in [
            PaneId::Resources,
            PaneId::Events,
            PaneId::PortForwards,
            PaneId::Cluster,
            PaneId::Problems,
        ] {
            windows = windows.with_closable(pane, false);
        }
        Self {
            windows,
            closed: saved.closed,
            lengths: saved.lengths,
            members: Vec::new(),
            streaming_detail: false,
            frames: Vec::new(),
            dividers: Vec::new(),
            body: Rect::new(0, 0, 0, 0),
            hover: None,
            title_clicks: TitleClicks::default(),
            drag: None,
            state_file,
        }
    }

    /// Load saved window state from `$XDG_STATE_HOME/b9s/state.toml`.
    #[must_use]
    pub fn load() -> Self {
        let path = b9s_config::state_dir().map(|dir| dir.join("state.toml"));
        let saved = path
            .as_ref()
            .map_or_default(|path| crate::session::read(path).panes);
        Self::new(saved, path)
    }

    /// The window state to save.
    #[must_use]
    pub fn saved(&self) -> SavedPanes {
        SavedPanes {
            closed: self.closed.clone(),
            minimized: self.windows.minimized_panels().collect(),
            lengths: self.lengths.clone(),
        }
    }

    /// Write the window state (best effort).
    pub fn save(&self) {
        let Some(path) = &self.state_file else {
            return;
        };
        let saved = self.saved();
        crate::session::update(path, |file| file.panes = saved);
    }

    /// How `pane` is shown.
    #[must_use]
    pub fn shape(&self, pane: PaneId) -> PanelShape {
        self.windows.shape(pane)
    }

    /// The window controls of `pane` as shown.
    #[must_use]
    pub fn controls(&self, pane: PaneId) -> bmux_tui_components::panel_window::WindowControls {
        self.windows.controls(pane)
    }

    /// The pane laid out at a cell.
    #[must_use]
    pub fn pane_at(&self, x: u16, y: u16) -> Option<PaneFrame> {
        self.frames
            .iter()
            .copied()
            .find(|f| f.rect.width > 0 && contains(f.rect, x, y))
    }

    /// The pane's frame this frame.
    #[must_use]
    pub fn frame(&self, pane: PaneId) -> Option<PaneFrame> {
        self.frames.iter().copied().find(|f| f.id == pane)
    }

    fn key(&self) -> String {
        let key = self
            .members
            .iter()
            .map(|m| {
                serde_json::to_value(m)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .unwrap_or_default()
            })
            .collect::<Vec<_>>()
            .join("|");
        if self.streaming_detail {
            format!("{key}|streaming")
        } else {
            key
        }
    }
}

/// A row of the layout menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutRow {
    /// Show or hide a pane.
    Pane(PaneId),
    /// Every pane open at its default size.
    Reset,
}

const fn contains(r: Rect, x: u16, y: u16) -> bool {
    x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height
}

impl App {
    /// The panes the current screen shows, left to right, and its main one.
    fn screen_panes(&self, body: Rect) -> (Vec<PaneId>, PaneId) {
        let closed = &self.panes.closed;
        let open = |pane: PaneId| !closed.contains(&pane);
        let mut panes = Vec::new();
        let main = match self.tab {
            Screen::Resources => {
                if open(PaneId::Namespaces) && body.width >= SIDEBAR_WIDTH {
                    panes.push(PaneId::Namespaces);
                }
                panes.push(PaneId::Resources);
                if open(PaneId::ResourceDetail) {
                    panes.push(PaneId::ResourceDetail);
                }
                // Logs popped out of the detail sit beside it.
                if self.popped_logs.is_some() {
                    panes.push(PaneId::Logs);
                }
                PaneId::Resources
            }
            Screen::Events => {
                panes.push(PaneId::Events);
                if open(PaneId::EventDetail) {
                    panes.push(PaneId::EventDetail);
                }
                PaneId::Events
            }
            Screen::PortForwards => {
                panes.push(PaneId::PortForwards);
                PaneId::PortForwards
            }
            Screen::Overview => {
                panes.push(PaneId::Cluster);
                panes.push(PaneId::Problems);
                PaneId::Problems
            }
        };
        // The Shell pane (shells popped out of the detail, your commands'
        // panes, the assistant's execs) is on every screen while it has
        // sessions: they keep running whatever is shown.
        if !self.popped_sessions().is_empty() {
            panes.push(PaneId::Shell);
        }
        // The assistant docks on the right of every screen (as in bdag).
        if self.assistant.open && body.width >= 70 {
            panes.push(PaneId::Assistant);
        }
        (panes, main)
    }

    /// The focused pane on this screen.
    #[must_use]
    pub fn focused_pane(&self) -> Option<PaneId> {
        self.panes
            .frames
            .iter()
            .map(|f| f.id)
            .find(|id| id.focus() == self.focus)
    }

    /// Default lengths for `panes` filling `width`.
    fn default_lengths(&self, panes: &[PaneId], main: PaneId, full: u16) -> Vec<u16> {
        let assistant = panes.contains(&PaneId::Assistant).then(|| {
            let max = full.saturating_mul(55) / 100;
            self.assistant.width.clamp(36, max.max(36))
        });
        let width = full.saturating_sub(assistant.unwrap_or(0));
        let sidebar = if panes.contains(&PaneId::Namespaces) {
            26
        } else {
            0
        };
        let share = match self.tab {
            Screen::Events => 40,
            Screen::Overview => 55,
            _ => 45,
        };
        // Popped-out logs and shells get the most room (two share it); the
        // detail narrows beside them.
        let streams = panes
            .iter()
            .filter(|p| matches!(p, PaneId::Logs | PaneId::Shell))
            .count();
        let share = match (streams, self.panes.streaming_detail) {
            (0, false) => share,
            // Logs or a shell in the detail: the room a stream gets.
            (0, true) => 62,
            _ => 28,
        };
        let detail_w = (width - sidebar) * share / 100;
        let stream_w = u16::try_from(streams)
            .ok()
            .filter(|n| *n > 0)
            .map_or(0, |n| (width - sidebar) * 42 / 100 / n);
        let other = |pane: &PaneId| match pane {
            PaneId::Namespaces => sidebar,
            PaneId::Logs | PaneId::Shell => stream_w,
            PaneId::Assistant => assistant.unwrap_or(0),
            _ => detail_w,
        };
        let others: u16 = panes.iter().filter(|p| **p != main).map(other).sum();
        panes
            .iter()
            .map(|pane| {
                if *pane == main {
                    full.saturating_sub(others)
                } else {
                    other(pane)
                }
            })
            .collect()
    }

    /// Lay out the current screen's panes in `body` (layout write-back:
    /// frames and dividers for painting and the mouse).
    pub fn layout_panes(&mut self, body: Rect) -> Vec<PaneFrame> {
        let (panes, main) = self.screen_panes(body);
        // Focus follows what is shown: a closed or missing pane gives it to
        // the main one; asking for a closed detail opens it.
        if self.focus == Focus::Detail && !panes.iter().any(|p| p.focus() == Focus::Detail) {
            let detail = match self.tab {
                Screen::Resources => Some(PaneId::ResourceDetail),
                Screen::Events => Some(PaneId::EventDetail),
                Screen::PortForwards | Screen::Overview => None,
            };
            if detail.is_some_and(|d| self.panes.closed.remove(&d)) {
                self.panes.save();
                return self.layout_panes(body);
            }
        }
        if !panes.iter().any(|p| p.focus() == self.focus) {
            self.focus = main.focus();
        }
        let main_index = panes.iter().position(|p| *p == main).unwrap_or(0);
        let tree = PanelTree::new(vec![
            PanelTreeGroup::new(
                PanelGroupAxis::Horizontal,
                panes.iter().map(|p| PanelMember::Panel(*p)).collect(),
            )
            .fill(main_index)
            .keep_one_expanded(true),
        ]);
        let _ = self.panes.windows.set_tree(tree);
        self.panes.members.clone_from(&panes);
        self.panes.streaming_detail = self.tab == Screen::Resources
            && panes.contains(&PaneId::ResourceDetail)
            && matches!(
                self.detail_tab(),
                crate::state::DetailTab::Logs | crate::state::DetailTab::Shell
            );
        let key = self.panes.key();
        let lengths = match self.panes.lengths.get(&key) {
            Some(saved) if saved.len() == panes.len() => fit(saved, body.width),
            _ => self.default_lengths(&panes, main, body.width),
        };
        let constraints: Vec<PanelGroupConstraints> = panes
            .iter()
            .map(|p| PanelGroupConstraints::new(p.min_cells().min(body.width / 3).max(4), None))
            .collect();
        let mut state = self.panes.windows.group_state(0, lengths, constraints);
        // Narrow terminals show only the focused pane (unless one is maximized).
        if body.width < NARROW && self.panes.windows.maximized().is_none() && panes.len() > 1 {
            let focused = panes
                .iter()
                .position(|p| p.focus() == self.focus)
                .unwrap_or(main_index);
            let _ = state.set_maximized(Some(focused));
        }
        let group =
            PanelGroup::new(PanelGroupAxis::Horizontal).divider_mode(PanelDividerMode::Overlay {
                before: 1,
                after: 1,
            });
        let layout = group.layout(body, &state);
        let frames: Vec<PaneFrame> = panes
            .iter()
            .zip(layout.panels.iter())
            .map(|(id, rect)| PaneFrame {
                id: *id,
                rect: *rect,
                shape: if body.width < NARROW && rect.width == body.width {
                    PanelShape::Normal
                } else {
                    self.panes.windows.shape(*id)
                },
            })
            .collect();
        let mut dividers = Vec::new();
        for (index, pair) in frames.windows(2).enumerate() {
            let (a, b) = (pair[0], pair[1]);
            if a.rect.width == 0 || b.rect.width == 0 || a.shape.minimized() || b.shape.minimized()
            {
                continue;
            }
            dividers.push(DividerFrame {
                index,
                rect: Rect::new(a.rect.right().saturating_sub(1), body.y, 2, body.height),
            });
        }
        self.panes.body = body;
        self.panes.frames.clone_from(&frames);
        self.panes.dividers = dividers;
        frames
    }

    /// The member lengths laid out this frame.
    fn current_lengths(&self) -> Vec<u16> {
        self.panes
            .members
            .iter()
            .map(|id| self.panes.frame(*id).map_or(0, |f| f.rect.width))
            .collect()
    }

    /// Store member lengths for this arrangement.
    fn set_lengths(&mut self, lengths: Vec<u16>) {
        let key = self.panes.key();
        self.panes.lengths.insert(key, lengths);
    }

    /// Move divider `index` by `delta` cells from `lengths`, within minimums.
    fn move_divider(&mut self, index: usize, delta: i32, mut lengths: Vec<u16>) -> Update<Msg> {
        let (Some(a), Some(b)) = (
            self.panes.members.get(index).copied(),
            self.panes.members.get(index + 1).copied(),
        ) else {
            return Update::none();
        };
        let (la, lb) = (i32::from(lengths[index]), i32::from(lengths[index + 1]));
        let delta = delta.clamp(i32::from(a.min_cells()) - la, lb - i32::from(b.min_cells()));
        if delta == 0 {
            return Update::none();
        }
        lengths[index] = u16::try_from(la + delta).unwrap_or(lengths[index]);
        lengths[index + 1] = u16::try_from(lb - delta).unwrap_or(lengths[index + 1]);
        self.set_lengths(lengths);
        Update::redraw()
    }

    /// Run a window command on a pane.
    pub fn window_command(&mut self, pane: PaneId, command: WindowCommand) -> Update<Msg> {
        let outcome = self
            .panes
            .windows
            .command(pane, command, command.delta(None, RESIZE_STEP));
        let update = match outcome {
            WindowCommandOutcome::Maximized(_) | WindowCommandOutcome::Minimized(_) => {
                if command == WindowCommand::Minimize && self.focused_pane() == Some(pane) {
                    // Focus moves to the main pane while this one is a strip.
                    if let Some(main) = self.panes.members.iter().find(|p| !p.closable()) {
                        self.focus = main.focus();
                    }
                }
                Update::redraw()
            }
            WindowCommandOutcome::CloseRequested => self.close_pane(pane),
            WindowCommandOutcome::Resize(resize) => {
                let lengths = self.current_lengths();
                self.move_divider(resize.divider, resize.delta, lengths)
            }
            WindowCommandOutcome::ResetSizeRequested => {
                let key = self.panes.key();
                self.panes.lengths.remove(&key);
                Update::redraw()
            }
            WindowCommandOutcome::Refused(reason) => {
                use bmux_tui_components::panel_window::WindowRefusal;
                let text = match reason {
                    WindowRefusal::NotClosable => format!("{} can't be closed", pane.name()),
                    WindowRefusal::KeepExpanded => {
                        format!("{} stays open while nothing takes its room", pane.name())
                    }
                    WindowRefusal::NotResizable => "Nothing to resize against".to_owned(),
                    WindowRefusal::NotShown => return Update::none(),
                };
                self.toast(b9s_theme::Tone::Info, text);
                Update::redraw()
            }
        };
        self.panes.save();
        update
    }

    /// Hide a pane (popped-out logs and shells close: their streams stop;
    /// the detail's Logs tab stops with the detail).
    fn close_pane(&mut self, pane: PaneId) -> Update<Msg> {
        let update = match pane {
            PaneId::Assistant => {
                self.assistant.open = false;
                if self.focus == Focus::Assistant {
                    self.focus = Focus::List;
                }
                return Update::redraw();
            }
            PaneId::Logs => return self.close_logs_in(crate::logs::LogsSlot::Popped),
            PaneId::Shell => return self.close_popped_sessions(),
            PaneId::ResourceDetail => self.close_logs_in(crate::logs::LogsSlot::Tab),
            _ => Update::none(),
        };
        self.panes.closed.insert(pane);
        if self.focus == pane.focus() {
            self.focus = Focus::List;
        }
        update.merge(Update::redraw())
    }

    /// Show a closed pane again.
    pub fn reopen_pane(&mut self, pane: PaneId) -> Update<Msg> {
        self.panes.closed.remove(&pane);
        self.panes.windows.forget(pane);
        self.panes.save();
        // A detail back on its Logs tab streams again.
        Update::redraw().merge(self.follow_logs_soon())
    }

    /// Reset the layout: every pane open at its default size.
    pub fn reset_panes(&mut self) -> Update<Msg> {
        let file = self.panes.state_file.take();
        self.panes = Panes::new(SavedPanes::default(), file);
        self.panes.save();
        self.toast(b9s_theme::Tone::Info, "Layout reset");
        Update::redraw()
    }

    /// Focus the pane left (`-1`) or right (`1`) of the focused one.
    pub fn focus_pane(&mut self, step: isize) -> Update<Msg> {
        let shown: Vec<PaneId> = self
            .panes
            .frames
            .iter()
            .filter(|f| f.rect.width > 0 && !f.shape.minimized())
            .map(|f| f.id)
            .collect();
        let Some(i) = shown.iter().position(|p| p.focus() == self.focus) else {
            return Update::none();
        };
        let next = isize::try_from(i).unwrap_or(0) + step;
        if let Some(pane) = usize::try_from(next).ok().and_then(|n| shown.get(n)) {
            self.focus = pane.focus();
        }
        Update::redraw()
    }

    /// The layout menu's rows for this screen.
    #[must_use]
    pub fn layout_rows(&self) -> Vec<LayoutRow> {
        let panes = match self.tab {
            Screen::Resources => vec![PaneId::Namespaces, PaneId::ResourceDetail],
            Screen::Events => vec![PaneId::EventDetail],
            Screen::PortForwards | Screen::Overview => Vec::new(),
        };
        let mut rows: Vec<LayoutRow> = panes.into_iter().map(LayoutRow::Pane).collect();
        rows.push(LayoutRow::Reset);
        rows
    }

    /// Whether a closable pane is open (it may still be left out when narrow).
    #[must_use]
    pub fn pane_open(&self, pane: PaneId) -> bool {
        !self.panes.closed.contains(&pane)
    }

    /// Run a layout menu row: toggle a pane, or reset.
    pub fn layout_row(&mut self, row: LayoutRow) -> Update<Msg> {
        match row {
            LayoutRow::Reset => self.reset_panes(),
            LayoutRow::Pane(pane) if self.pane_open(pane) => {
                let update = self.close_pane(pane);
                self.panes.save();
                update
            }
            LayoutRow::Pane(pane) => self.reopen_pane(pane),
        }
    }

    /// Start dragging divider `index` from column `x`.
    pub fn start_divider_drag(&mut self, index: usize, x: u16) {
        self.panes.drag = Some(DividerDrag {
            index,
            start: x,
            lengths: self.current_lengths(),
        });
    }

    /// Continue a divider drag at column `x`.
    pub fn drag_divider(&mut self, x: u16) -> Update<Msg> {
        let Some(drag) = self.panes.drag.clone() else {
            return Update::none();
        };
        let delta = i32::from(x) - i32::from(drag.start);
        self.move_divider(drag.index, delta, drag.lengths)
    }

    /// End a divider drag.
    pub fn end_divider_drag(&mut self) -> Update<Msg> {
        if self.panes.drag.take().is_some() {
            self.panes.save();
        }
        Update::redraw()
    }
}

/// `saved` lengths scaled to fill `width`.
fn fit(saved: &[u16], width: u16) -> Vec<u16> {
    let total: u32 = saved.iter().map(|l| u32::from(*l)).sum::<u32>().max(1);
    let mut out: Vec<u16> = saved
        .iter()
        .map(|l| u16::try_from(u32::from(*l) * u32::from(width) / total).unwrap_or(*l))
        .collect();
    let used: u16 = out.iter().sum();
    if let Some(last) = out.iter_mut().max() {
        *last = last.saturating_add(width.saturating_sub(used));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_lengths_scale_to_the_width() {
        assert_eq!(fit(&[30, 70], 200), vec![60, 140]);
        assert_eq!(fit(&[1, 1, 1], 10).iter().sum::<u16>(), 10);
    }

    #[test]
    fn pane_ids_serialize_as_names() {
        let saved = SavedPanes {
            closed: BTreeSet::from([PaneId::Namespaces]),
            ..SavedPanes::default()
        };
        let text = toml::to_string(&crate::session::StateFile {
            panes: saved.clone(),
            ..crate::session::StateFile::default()
        })
        .unwrap();
        assert!(text.contains("namespaces"), "{text}");
        let back: crate::session::StateFile = toml::from_str(&text).unwrap();
        assert_eq!(back.panes, saved);
    }
}
