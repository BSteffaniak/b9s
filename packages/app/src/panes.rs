//! Panes: every panel of a screen with window behavior.
//!
//! Each screen has a BMUX [`PanelLayout`] keyed by [`PaneId`]: the namespace
//! sidebar, the list, the detail, popped-out logs and shells (stacked behind
//! tabs, to be dragged out and docked anywhere), and the assistant's dock on
//! the right of every screen. The layout keeps sizes, which panes are
//! minimized, maximized or closed, and where panes were moved; it is saved
//! per screen as a [`PanelSnapshot`].
//!
//! The view draws each layout with a
//! [`PanelLayoutComponent`](bmux_tui_components::panel_layout::PanelLayoutComponent)
//! (borders, titles, tabs, window controls, divider and title drags), after
//! painting each pane's content into the rectangle its layout gives it.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use bmux_tui::component::{
    ChildLayout, Component, Constraints, EventCx, LayoutCx, LayoutNode, LogicalSize,
};
use bmux_tui::event::{Event, EventOutcome, MouseButton, MouseEvent, MouseEventKind};
use bmux_tui::geometry::{Rect, Size as CellSize};
use bmux_tui_components::panel_chrome::PanelShape;
use bmux_tui_components::panel_group::{PanelDividerMode, PanelGroupAxis};
use bmux_tui_components::panel_layout::{
    CloseBehavior, Direction, Member, PanelCommand, PanelEvent, PanelLayout, PanelLayoutOptions,
    PanelRefusal, PanelSnapshot, PanelSpec, Size, panel, row, stack,
};
use bmux_tui_runtime::Update;
use serde::{Deserialize, Serialize};

use crate::msg::Msg;
use crate::state::{App, Focus, Screen};

/// Below this width a screen shows only its focused pane.
pub const NARROW: u16 = 96;
/// Below this width the namespace sidebar is left out.
pub const SIDEBAR_WIDTH: u16 = 110;
/// Below this width the assistant's dock is left out.
const ASSISTANT_WIDTH: u16 = 70;
/// Cells a resize key moves a divider.
const RESIZE_STEP: u16 = 4;
/// Every screen, each with its own layout.
const SCREENS: [Screen; 4] = [
    Screen::Resources,
    Screen::Events,
    Screen::PortForwards,
    Screen::Overview,
];

/// A pane. (`Default` only because deserializing a [`PanelSnapshot`] asks
/// for it.)
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum PaneId {
    /// Namespaces.
    Namespaces,
    /// The resource table (or graph).
    #[default]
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
    /// Name (strips, tabs, the layout menu).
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

    /// Its limits and what closing it does: popped-out logs and shells and
    /// the assistant close by ending what they show, which the app does.
    fn spec(self) -> PanelSpec {
        let spec = PanelSpec::new()
            .min(self.min_cells(), 3)
            .closable(self.closable());
        match self {
            Self::Namespaces => spec.hide_below(SIDEBAR_WIDTH).priority(1),
            Self::ResourceDetail | Self::EventDetail => spec.priority(3),
            Self::Logs | Self::Shell => spec.on_close(CloseBehavior::Request).priority(2),
            Self::Assistant => spec
                .on_close(CloseBehavior::Request)
                .hide_below(ASSISTANT_WIDTH)
                .priority(2),
            Self::Resources
            | Self::Events
            | Self::PortForwards
            | Self::Cluster
            | Self::Problems => spec,
        }
    }

    /// The screen whose layout has the pane (the Shell and the assistant
    /// are on every screen; this is the first).
    const fn screen(self) -> Screen {
        match self {
            Self::Events | Self::EventDetail => Screen::Events,
            Self::PortForwards => Screen::PortForwards,
            Self::Cluster | Self::Problems => Screen::Overview,
            Self::Namespaces
            | Self::Resources
            | Self::ResourceDetail
            | Self::Logs
            | Self::Shell
            | Self::Assistant => Screen::Resources,
        }
    }
}

/// The main pane of a screen (it takes the room others leave, and focus
/// when the focused pane goes away).
const fn main_pane(screen: Screen) -> PaneId {
    match screen {
        Screen::Resources => PaneId::Resources,
        Screen::Events => PaneId::Events,
        Screen::PortForwards => PaneId::PortForwards,
        Screen::Overview => PaneId::Problems,
    }
}

/// A screen's default layout, left to right; `cells` overrides panes'
/// widths (from a file saved before per-screen layouts).
fn default_tree(screen: Screen, cells: &BTreeMap<PaneId, u16>) -> Member<PaneId> {
    let sized = |pane: PaneId, size: Size| {
        let member = panel(pane).size(cells.get(&pane).map_or(size, |c| Size::cells(*c)));
        if pane == main_pane(screen) {
            member.fill()
        } else {
            member
        }
    };
    let mut members = match screen {
        Screen::Resources => vec![
            sized(PaneId::Namespaces, Size::cells(26)),
            sized(PaneId::Resources, Size::weight(55)),
            sized(PaneId::ResourceDetail, Size::weight(45)),
            // Popped-out logs and shells share a place behind tabs.
            stack([PaneId::Logs, PaneId::Shell]).size(Size::weight(60)),
        ],
        Screen::Events => vec![
            sized(PaneId::Events, Size::weight(60)),
            sized(PaneId::EventDetail, Size::weight(40)),
            sized(PaneId::Shell, Size::weight(60)),
        ],
        Screen::PortForwards => vec![
            sized(PaneId::PortForwards, Size::weight(58)),
            sized(PaneId::Shell, Size::weight(60)),
        ],
        Screen::Overview => vec![
            sized(PaneId::Cluster, Size::weight(45)),
            sized(PaneId::Problems, Size::weight(55)),
            sized(PaneId::Shell, Size::weight(60)),
        ],
    };
    // The assistant docks on the right of every screen (as in bdag).
    members.push(sized(PaneId::Assistant, Size::cells(64)));
    row(members).keep_one_expanded()
}

/// A screen's layout with its panes' specs.
fn new_layout(screen: Screen, cells: &BTreeMap<PaneId, u16>) -> PanelLayout<PaneId> {
    let mut layout =
        PanelLayout::new(default_tree(screen, cells)).with_options(PanelLayoutOptions {
            divider_mode: PanelDividerMode::Overlay {
                before: 1,
                after: 1,
            },
            focus_only_below: Some(NARROW),
            ..PanelLayoutOptions::default()
        });
    for pane in layout.keys() {
        layout.set_spec(&pane, pane.spec());
    }
    layout.set_default(default_tree(screen, &BTreeMap::new()));
    let _ = layout.focus(&main_pane(screen));
    layout.drain_events();
    layout
}

/// A pane as laid out this frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaneFrame {
    /// Which pane.
    pub id: PaneId,
    /// Where (on the screen).
    pub rect: Rect,
    /// How it is shown.
    pub shape: PanelShape,
}

/// Window state saved between sessions: each screen's layout.
///
/// Files from before per-screen layouts kept closed and minimized panes and
/// widths per arrangement (`closed`, `minimized`, `lengths`); they are read
/// into the layouts and not written again.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedPanes {
    /// Each screen's layout.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub layouts: BTreeMap<Screen, PanelSnapshot<PaneId>>,
    /// Closed panes (old files).
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub closed: BTreeSet<PaneId>,
    /// Minimized panes (old files).
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub minimized: BTreeSet<PaneId>,
    /// Member widths per arrangement, `namespaces|resources|resource_detail`
    /// (old files).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub lengths: BTreeMap<String, Vec<u16>>,
}

impl SavedPanes {
    /// Widths an old file saved for `screen`'s panes (its main pane fills),
    /// from the arrangement with the most of them.
    fn old_cells(&self, screen: Screen) -> BTreeMap<PaneId, u16> {
        let main = main_pane(screen);
        let parse = |name: &str| {
            serde_json::from_value::<PaneId>(serde_json::Value::String(name.to_owned())).ok()
        };
        self.lengths
            .iter()
            .filter_map(|(key, lengths)| {
                let panes: Vec<PaneId> = key.split('|').filter_map(parse).collect();
                (panes.len() == lengths.len() && panes.contains(&main))
                    .then(|| panes.into_iter().zip(lengths.iter().copied()).collect())
            })
            .max_by_key(|cells: &Vec<(PaneId, u16)>| cells.len())
            .unwrap_or_default()
            .into_iter()
            .filter(|(pane, cells)| *pane != main && *cells > 0)
            .collect()
    }

    /// `screen`'s layout as saved.
    fn layout(&self, screen: Screen) -> PanelLayout<PaneId> {
        if let Some(snapshot) = self.layouts.get(&screen) {
            let mut layout = new_layout(screen, &BTreeMap::new());
            layout.restore(snapshot.clone());
            return layout;
        }
        // An old file (or none): its widths, closed and minimized panes.
        let mut layout = new_layout(screen, &self.old_cells(screen));
        for pane in layout.keys() {
            if self.closed.contains(&pane) && pane.screen() == screen {
                let _ = layout.close(&pane);
            }
            if self.minimized.contains(&pane) {
                let _ = layout.set_minimized(&pane, true);
            }
        }
        layout
    }
}

/// The panes of every screen.
#[derive(Debug, Clone)]
pub struct Panes {
    /// Each screen's layout (the component drawing it borrows it).
    layouts: BTreeMap<Screen, RefCell<PanelLayout<PaneId>>>,
    /// The screen laid out last.
    screen: Screen,
    /// The body the panes fill (layout write-back).
    pub body: Rect,
    /// Where window state is saved (`None`: not saved, as in tests).
    pub state_file: Option<PathBuf>,
}

impl Default for Panes {
    fn default() -> Self {
        Self::new(&SavedPanes::default(), None)
    }
}

impl Panes {
    /// Panes restored from `saved`, saving to `state_file`.
    #[must_use]
    pub fn new(saved: &SavedPanes, state_file: Option<PathBuf>) -> Self {
        let layouts = SCREENS
            .into_iter()
            .map(|screen| {
                let mut layout = saved.layout(screen);
                layout.drain_events();
                (screen, RefCell::new(layout))
            })
            .collect();
        Self {
            layouts,
            screen: Screen::Resources,
            body: Rect::new(0, 0, 0, 0),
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
        Self::new(&saved, path)
    }

    /// The window state to save.
    #[must_use]
    pub fn saved(&self) -> SavedPanes {
        SavedPanes {
            layouts: self
                .layouts
                .iter()
                .map(|(screen, layout)| (*screen, layout.borrow().snapshot()))
                .collect(),
            ..SavedPanes::default()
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

    /// The layout of `screen`.
    #[must_use]
    pub fn layout(&self, screen: Screen) -> &RefCell<PanelLayout<PaneId>> {
        &self.layouts[&screen]
    }

    /// The layout of the screen laid out last.
    #[must_use]
    pub fn current(&self) -> &RefCell<PanelLayout<PaneId>> {
        self.layout(self.screen)
    }

    /// The panes laid out last, on the screen.
    #[must_use]
    pub fn frames(&self) -> Vec<PaneFrame> {
        let (x, y) = (self.body.x, self.body.y);
        self.current()
            .borrow()
            .arrangement()
            .map_or_else(Vec::new, |arrangement| {
                arrangement
                    .panels
                    .iter()
                    .map(|placed| PaneFrame {
                        id: placed.key,
                        rect: Rect::new(
                            placed.rect.x + x,
                            placed.rect.y + y,
                            placed.rect.width,
                            placed.rect.height,
                        ),
                        shape: placed.shape,
                    })
                    .collect()
            })
    }

    /// The pane's frame this frame.
    #[must_use]
    pub fn frame(&self, pane: PaneId) -> Option<PaneFrame> {
        self.frames().into_iter().find(|f| f.id == pane)
    }

    /// How `pane` is shown (normal when it is not).
    #[must_use]
    pub fn shape(&self, pane: PaneId) -> PanelShape {
        self.frame(pane).map_or(PanelShape::Normal, |f| f.shape)
    }

    /// The pane whose title row (or minimized strip) is at a cell.
    #[must_use]
    pub fn title_at(&self, x: u16, y: u16) -> Option<PaneId> {
        self.frames()
            .into_iter()
            .find(|f| contains(f.rect, x, y) && (f.shape.minimized() || y == f.rect.y))
            .map(|f| f.id)
    }

    /// Whether a cell is inside a pane's border, where its content takes
    /// the pointer.
    fn in_body(&self, x: u16, y: u16) -> bool {
        self.frames().into_iter().any(|f| {
            !f.shape.minimized()
                && x > f.rect.x
                && y > f.rect.y
                && x + 1 < f.rect.right()
                && y + 1 < f.rect.bottom()
        })
    }

    /// Stop dragging a pane. Returns whether one was dragged.
    #[must_use = "a redraw is due when a drag stopped"]
    pub fn cancel_drag(&self) -> bool {
        let mut layout = self.current().borrow_mut();
        let dragging = layout.dragging().is_some();
        layout.cancel_gesture();
        dragging
    }
}

/// A row of the layout menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutRow {
    /// Show or hide a pane.
    Pane(PaneId),
    /// Every pane open at its default size and place.
    Reset,
}

const fn contains(r: Rect, x: u16, y: u16) -> bool {
    x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height
}

impl App {
    /// Whether the app has `pane` right now (popped-out logs and shells
    /// while there are some, the assistant while it is open).
    fn pane_present(&self, pane: PaneId) -> bool {
        match pane {
            PaneId::Logs => self.popped_logs.is_some(),
            PaneId::Shell => !self.popped_sessions().is_empty(),
            PaneId::Assistant => self.assistant.open,
            _ => true,
        }
    }

    /// Bring the current screen's layout up to date before it is laid out
    /// in `body`: which panes the app has, and focus (a focused pane that
    /// is not shown gives focus to the main one; asking for a closed detail
    /// opens it).
    pub fn sync_panes(&mut self, body: Rect) {
        self.panes.screen = self.tab;
        self.panes.body = body;
        let mut layout = self.panes.current().borrow_mut();
        let present: Vec<PaneId> = layout
            .keys()
            .into_iter()
            .filter(|pane| self.pane_present(*pane))
            .collect();
        layout.retain_present(present.iter());
        let wanted = layout.keys().into_iter().find(|p| p.focus() == self.focus);
        if let Some(pane) = wanted {
            if self.focus == Focus::Detail && layout.is_closed(&pane) {
                let _ = layout.reopen(&pane);
            }
            if layout.is_open(&pane) {
                let _ = layout.focus(&pane);
            }
        }
        let shown = layout
            .arrange_in(Rect::new(0, 0, body.width, body.height))
            .panels
            .iter()
            .any(|placed| placed.key.focus() == self.focus);
        if !shown {
            let main = main_pane(self.tab);
            self.focus = main.focus();
            let _ = layout.focus(&main);
            let _ = layout.arrange_in(Rect::new(0, 0, body.width, body.height));
        }
        let changed = layout.has_layout_changes();
        layout.drain_events();
        drop(layout);
        if changed {
            self.panes.save();
        }
    }

    /// The focused pane on this screen.
    #[must_use]
    pub fn focused_pane(&self) -> Option<PaneId> {
        self.panes
            .frames()
            .into_iter()
            .map(|f| f.id)
            .find(|id| id.focus() == self.focus)
    }

    /// Route a pointer event to the panes' chrome: window controls, title
    /// rows (double-click maximizes, drag moves or stacks, tabs), minimized
    /// strips and divider drags. Returns the update when the event was
    /// consumed, and an update to merge when it was not.
    pub fn on_pane_mouse(&mut self, mouse: &MouseEvent) -> (Option<Update<Msg>>, Update<Msg>) {
        let (x, y) = (mouse.position.x, mouse.position.y);
        // Outside the panes only a drag in progress goes on.
        let continues = matches!(mouse.kind, MouseEventKind::Drag(_) | MouseEventKind::Up(_));
        if self.modal.is_some() || !(contains(self.panes.body, x, y) || continues) {
            return (None, Update::none());
        }
        let outcome = self.route_to_panes(&Event::Mouse(*mouse));
        let update = self.after_pane_events(None);
        // A press in a pane's content focuses the pane and selects there.
        let content_press = matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left))
            && self.panes.in_body(x, y);
        match outcome {
            EventOutcome::Ignored => (None, update),
            _ if mouse.kind == MouseEventKind::Move || content_press => {
                (None, update.merge(Update::redraw()))
            }
            _ => (Some(update.merge(Update::redraw())), Update::none()),
        }
    }

    /// Route `event` to the current layout's component, laid out where it
    /// was drawn.
    fn route_to_panes(&self, event: &Event) -> EventOutcome {
        let body = self.panes.body;
        let component = crate::view::panes_component(self, self.panes.current());
        let size = CellSize::new(body.width, body.height);
        let node = component.layout(Constraints::tight(size), &mut LayoutCx::new());
        let root = LayoutNode::with_children(
            "b9s.screen".into(),
            LogicalSize::new(u64::from(body.right()), u64::from(body.bottom())),
            vec![ChildLayout::new(u64::from(body.x), u64::from(body.y), node)],
        );
        let mut cx = EventCx::new(&root);
        let child = &root.children[0];
        cx.with_child(child, |cx| component.event(event, &child.node, cx))
    }

    /// React to what the current layout reports: focus moves, closing panes
    /// that close by ending what they show, refusals (about `pane` when a
    /// key asked), and saving.
    fn after_pane_events(&mut self, pane: Option<PaneId>) -> Update<Msg> {
        let (events, refusal, changed) = {
            let mut layout = self.panes.current().borrow_mut();
            let changed = layout.has_layout_changes();
            (layout.drain_events(), layout.take_refusal(), changed)
        };
        let mut update = Update::none();
        for event in events {
            match event {
                PanelEvent::Focused(Some(pane)) => self.focus = pane.focus(),
                PanelEvent::Minimized(pane, true) if self.focus == pane.focus() => {
                    // Focus moves to the main pane while this one is a strip.
                    let main = main_pane(self.tab);
                    self.focus = main.focus();
                    let mut layout = self.panes.current().borrow_mut();
                    let _ = layout.focus(&main);
                    layout.drain_events();
                }
                PanelEvent::CloseRequested(pane) => update = update.merge(self.end_pane(pane)),
                // The detail's Logs tab stops with the detail, and streams
                // again when it is back.
                PanelEvent::Closed(PaneId::ResourceDetail) => {
                    update = update.merge(self.close_logs_in(crate::logs::LogsSlot::Tab));
                }
                PanelEvent::Reopened(_) => update = update.merge(self.follow_logs_soon()),
                _ => {}
            }
        }
        if let Some(refusal) = refusal {
            self.pane_refused(refusal, pane);
        }
        if changed {
            self.panes.save();
        }
        update
    }

    /// Say why a pane command did nothing.
    fn pane_refused(&mut self, refusal: PanelRefusal, pane: Option<PaneId>) {
        let name = pane.map_or("This pane", PaneId::name);
        let text = match refusal {
            PanelRefusal::Unchanged | PanelRefusal::Hidden | PanelRefusal::NoNeighbor => return,
            PanelRefusal::NotClosable => format!("{name} can't be closed"),
            PanelRefusal::KeepOneExpanded => {
                format!("{name} stays open while nothing takes its room")
            }
            PanelRefusal::NotResizable => "Nothing to resize against".to_owned(),
            other => other.message().to_owned(),
        };
        self.toast(b9s_theme::Tone::Info, text);
    }

    /// Close a pane that closes by ending what it shows: popped-out logs
    /// and shells stop, the assistant's dock closes.
    fn end_pane(&mut self, pane: PaneId) -> Update<Msg> {
        match pane {
            PaneId::Assistant => {
                self.assistant.open = false;
                if self.focus == Focus::Assistant {
                    self.focus = Focus::List;
                }
                Update::redraw()
            }
            PaneId::Logs => self.close_logs_in(crate::logs::LogsSlot::Popped),
            PaneId::Shell => self.close_popped_sessions(),
            _ => Update::none(),
        }
    }

    /// Run a pane command on the focused pane.
    pub fn pane_command(&mut self, command: PanelCommand) -> Update<Msg> {
        let pane = self.focused_pane();
        let result = {
            let mut layout = self.panes.current().borrow_mut();
            if let Some(pane) = pane {
                let _ = layout.focus(&pane);
            }
            layout.command(command)
        };
        if let Err(refusal) = result {
            self.pane_refused(refusal, pane);
        }
        self.after_pane_events(pane).merge(Update::redraw())
    }

    /// Grow (`true`) or shrink the focused pane along `axis`.
    pub fn resize_pane(&mut self, axis: PanelGroupAxis, grow: bool) -> Update<Msg> {
        self.pane_command(if grow {
            PanelCommand::Grow(Some(axis), RESIZE_STEP)
        } else {
            PanelCommand::Shrink(Some(axis), RESIZE_STEP)
        })
    }

    /// Focus the pane `direction` of the focused one.
    pub fn focus_pane(&mut self, direction: Direction) -> Update<Msg> {
        self.pane_command(PanelCommand::Focus(direction))
    }

    /// Reset the layout: every pane open at its default size and place.
    pub fn reset_panes(&mut self) -> Update<Msg> {
        {
            let mut layout = self.panes.current().borrow_mut();
            layout.reset();
            for pane in layout.closed_panels() {
                let _ = layout.reopen(&pane);
            }
        }
        let update = self.after_pane_events(None);
        self.toast(b9s_theme::Tone::Info, "Layout reset");
        update.merge(Update::redraw())
    }

    /// Open `pane` where it was closed, on its screen.
    pub fn open_pane(&mut self, pane: PaneId) {
        let reopened = {
            let mut layout = self.panes.layout(pane.screen()).borrow_mut();
            let reopened = layout.reopen(&pane).is_ok();
            layout.drain_events();
            reopened
        };
        if reopened {
            self.panes.save();
        }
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
        !self.panes.layout(pane.screen()).borrow().is_closed(&pane)
    }

    /// Run a layout menu row: toggle a pane, or reset.
    pub fn layout_row(&mut self, row: LayoutRow) -> Update<Msg> {
        let LayoutRow::Pane(pane) = row else {
            return self.reset_panes();
        };
        self.panes.screen = self.tab;
        let open = self.pane_open(pane);
        let result = {
            let mut layout = self.panes.current().borrow_mut();
            if open {
                layout.close(&pane)
            } else {
                layout.reopen(&pane)
            }
        };
        if let Err(refusal) = result {
            self.pane_refused(refusal, Some(pane));
        }
        self.after_pane_events(Some(pane)).merge(Update::redraw())
    }
}

#[cfg(test)]
mod tests {
    use bmux_tui_components::panel_layout::Node;

    use super::*;

    #[test]
    fn layouts_save_as_names_and_load_back() {
        let panes = Panes::default();
        {
            let layout = panes.layout(Screen::Resources);
            let mut layout = layout.borrow_mut();
            layout.close(&PaneId::Namespaces).unwrap();
            layout.set_minimized(&PaneId::ResourceDetail, true).unwrap();
        }
        let text = toml::to_string(&crate::session::StateFile {
            panes: panes.saved(),
            ..crate::session::StateFile::default()
        })
        .unwrap();
        assert!(text.contains("namespaces"), "{text}");
        let back: crate::session::StateFile = toml::from_str(&text).unwrap();
        assert_eq!(back.panes, panes.saved());
        let panes = Panes::new(&back.panes, None);
        let layout = panes.layout(Screen::Resources);
        assert!(layout.borrow().is_closed(&PaneId::Namespaces));
        assert!(layout.borrow().is_minimized(&PaneId::ResourceDetail));
    }

    #[test]
    fn old_files_load_into_the_layouts() {
        let text = "[panes]\nclosed = [\"namespaces\", \"event_detail\"]\nminimized = \
                    [\"resource_detail\"]\n\n[panes.lengths]\n\
                    \"namespaces|resources|resource_detail\" = [20, 80, 40]\n";
        let file: crate::session::StateFile = toml::from_str(text).unwrap();
        let panes = Panes::new(&file.panes, None);
        let resources = panes.layout(Screen::Resources);
        let resources = resources.borrow();
        assert!(resources.is_closed(&PaneId::Namespaces));
        assert!(resources.is_minimized(&PaneId::ResourceDetail));
        let events = panes.layout(Screen::Events);
        assert!(events.borrow().is_closed(&PaneId::EventDetail));
        // The detail keeps its width; the list fills the rest.
        let Node::Group(group) = resources.root() else {
            panic!("a row");
        };
        let detail = group
            .members()
            .iter()
            .find(|m| *m.node() == Node::Panel(PaneId::ResourceDetail))
            .unwrap();
        assert_eq!(detail.requested(), Size::cells(40));
        // Saved again, only the layouts are written.
        let saved = panes.saved();
        assert!(saved.closed.is_empty() && saved.lengths.is_empty());
        assert_eq!(saved.layouts.len(), 4);
    }
}
