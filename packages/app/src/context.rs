//! Context menus: a right click (or the context-menu key) focuses what is
//! under the pointer, the way a left click would, then offers what can be
//! done with it.
//!
//! Adapted from bdag's `context.rs`. Every entry is an [`Action`] that works
//! right now ([`Action::available`]), so a menu never offers what its key
//! would refuse, and shows the key bound to it. Choosing an entry runs the
//! action exactly as the key does.

use bmux_tui::geometry::Rect;
use bmux_tui_components::uniform_list::UniformListState;
use bmux_tui_runtime::Update;

use crate::keymap::Action;
use crate::msg::Msg;
use crate::state::{App, Focus, Modal};

/// An open context menu.
#[derive(Debug, Clone)]
pub struct ContextMenu {
    /// What it is for (the frame's title).
    pub title: String,
    /// Its entries.
    pub items: Vec<ContextItem>,
    /// The highlighted entry.
    pub rows: UniformListState,
    /// Where it was opened (its top-left corner, when it fits).
    pub at: (u16, u16),
}

/// One entry: what it says, and the action it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextItem {
    /// What it says.
    pub label: String,
    /// What it does.
    pub action: Action,
}

/// What was under the pointer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    /// A pane's title row or window controls.
    PaneTitle,
    /// A pane.
    Pane(Focus),
    /// An object on the graph canvas.
    GraphNode,
    /// The graph canvas off any object.
    GraphCanvas,
    /// The header, tabs, or anything else.
    Anywhere,
}

const fn contains(r: Rect, x: u16, y: u16) -> bool {
    x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height
}

impl App {
    /// Open the context menu for what is at `(x, y)`.
    pub fn open_context_menu(&mut self, x: u16, y: u16) -> Update<Msg> {
        self.modal = None;
        let (place, update) = self.select_at(x, y);
        let items = self.context_items(place);
        if items.is_empty() {
            return update.merge(Update::redraw());
        }
        let title = match place {
            Place::PaneTitle | Place::Pane(_) => self.focused_pane().map(|p| p.name().to_owned()),
            Place::GraphNode => self
                .resources
                .graph
                .selected
                .as_ref()
                .map(crate::graph_input::object_name),
            Place::GraphCanvas => Some("Graph".to_owned()),
            Place::Anywhere => None,
        };
        self.modal = Some(Modal::Context(ContextMenu {
            title: title.unwrap_or_else(|| "b9s".to_owned()),
            items,
            rows: UniformListState::default(),
            at: (x, y),
        }));
        update.merge(Update::redraw())
    }

    /// Open the context menu for the focused pane, at its corner.
    pub(crate) fn open_context_menu_here(&mut self) -> Update<Msg> {
        if self.graph_active()
            && self.focus == Focus::List
            && let Some((x, y)) = self.graph_selection_point()
        {
            return self.open_context_menu(x, y);
        }
        let (x, y) = self
            .regions
            .borrow()
            .panes
            .iter()
            .find(|(f, _)| *f == self.focus)
            .map_or((2, 3), |(_, r)| (r.x + 2, r.y + 1));
        self.open_context_menu(x, y)
    }

    /// Focus what is at `(x, y)` as a left click would, without opening it.
    fn select_at(&mut self, x: u16, y: u16) -> (Place, Update<Msg>) {
        let regions = self.regions.borrow().clone();
        let title = regions
            .window_controls
            .iter()
            .map(|(pane, _, r)| (*pane, *r))
            .chain(regions.titles.iter().copied())
            .chain(regions.strips.iter().copied())
            .find(|(_, r)| contains(*r, x, y));
        if let Some((pane, _)) = title {
            self.focus = pane.focus();
            return (Place::PaneTitle, Update::none());
        }
        if regions.graph.is_some_and(|r| contains(r, x, y))
            && let Some((on_node, update)) = self.graph_select_at(x, y)
        {
            let place = if on_node {
                Place::GraphNode
            } else {
                Place::GraphCanvas
            };
            return (place, update);
        }
        if let Some((focus, _)) = regions.panes.iter().rev().find(|(_, r)| contains(*r, x, y)) {
            self.focus = *focus;
            return (Place::Pane(self.keys_focus()), Update::none());
        }
        (Place::Anywhere, Update::none())
    }

    /// The menu's entries for a place, leaving out what does not apply now.
    #[allow(clippy::too_many_lines)] // one table of entries for every place
    fn context_items(&self, place: Place) -> Vec<ContextItem> {
        use Action as A;
        let actions: &[Action] = match place {
            Place::PaneTitle => &[
                A::PaneMaximize,
                A::PaneMinimize,
                A::PaneClose,
                A::PaneLayout,
                A::PaneReset,
            ],
            Place::GraphNode => &[
                A::Describe,
                A::Yaml,
                A::ObjectEvents,
                A::Logs,
                A::Shell,
                A::Attach,
                A::PortForward,
                A::GraphFocus,
                A::GraphLineage,
                A::GraphTrace,
                A::GraphFold,
                A::GraphFoldNamespace,
                A::MarkToggle,
                A::Copy,
                A::Edit,
                A::Scale,
                A::RolloutRestart,
                A::SetImage,
                A::Label,
                A::Annotate,
                A::TriggerCronJob,
                A::SuspendCronJob,
                A::ResumeCronJob,
                A::Cordon,
                A::Uncordon,
                A::Drain,
                A::Evict,
                A::RevealSecret,
                A::UsedBy,
                A::Delete,
                A::Kill,
                A::ToggleGraph,
            ],
            Place::GraphCanvas => &[
                A::GraphFit,
                A::ZoomIn,
                A::ZoomOut,
                A::FindNode,
                A::GraphFoldAll,
                A::GraphEdgesOwns,
                A::GraphEdgesSelects,
                A::GraphEdgesRoutes,
                A::GraphEdgesUses,
                A::GraphNodes,
                A::Filter,
                A::ToggleGraph,
            ],
            Place::Pane(Focus::Sidebar) => {
                &[A::Namespace, A::AllNamespaces, A::PaneClose, A::PaneLayout]
            }
            Place::Pane(Focus::Logs) => &[
                A::LogsFollow,
                A::LogsWrap,
                A::LogsRaw,
                A::LogsExpand,
                A::LogsNextProblem,
                A::LogsTimestamps,
                A::LogsPrevious,
                A::LogsContainer,
                A::LogsSince,
                A::Filter,
                A::LogsOnlyMatching,
                A::LogsCopy,
                A::LogsSave,
                A::LogsClear,
                A::LogsPopOut,
                A::PaneMaximize,
                A::PaneClose,
            ],
            Place::Pane(Focus::Shell) => &[
                A::ShellRelease,
                A::ShellScroll,
                A::ShellNextSession,
                A::ShellPreviousSession,
                A::ShellPopOut,
                A::PaneMaximize,
                A::PaneClose,
            ],
            Place::Pane(Focus::List) if self.tab == crate::state::Screen::Overview => &[
                A::ProblemOpen,
                A::ProblemGraph,
                A::Copy,
                A::Filter,
                A::Refresh,
                A::Namespace,
                A::Palette,
            ],
            Place::Pane(_) if self.tab == crate::state::Screen::Overview => {
                &[A::Refresh, A::Namespace, A::Context, A::Palette]
            }
            Place::Pane(_) if self.tab == crate::state::Screen::PortForwards => &[
                A::ForwardOpen,
                A::ForwardCopyUrl,
                A::ForwardRestart,
                A::ForwardStop,
                A::Filter,
            ],
            Place::Pane(_) => &[
                A::Describe,
                A::Yaml,
                A::ObjectEvents,
                A::Logs,
                A::Shell,
                A::Attach,
                A::PortForward,
                A::Edit,
                A::Scale,
                A::RolloutRestart,
                A::SetImage,
                A::Label,
                A::Annotate,
                A::TriggerCronJob,
                A::SuspendCronJob,
                A::ResumeCronJob,
                A::Cordon,
                A::Uncordon,
                A::Drain,
                A::Evict,
                A::RevealSecret,
                A::Delete,
                A::Kill,
                A::SortNext,
                A::ToggleWide,
                A::ToggleGraph,
                A::Filter,
                A::Refresh,
                A::Copy,
                A::PaneMaximize,
                A::PaneClose,
                A::PaneLayout,
                A::Palette,
            ],
            Place::Anywhere => &[
                A::Context,
                A::Namespace,
                A::Refresh,
                A::Palette,
                A::HistoryBack,
                A::HistoryForward,
                A::Appearance,
                A::PaneLayout,
                A::Help,
            ],
        };
        let mut items: Vec<ContextItem> = actions
            .iter()
            .filter(|a| **a == A::Palette || a.available(self))
            .map(|a| ContextItem {
                label: a.label().to_owned(),
                action: *a,
            })
            .collect();
        // Your commands for what is selected (the kinds they apply to).
        let objects = matches!(place, Place::GraphNode)
            || (matches!(place, Place::Pane(Focus::List))
                && matches!(
                    self.tab,
                    crate::state::Screen::Resources | crate::state::Screen::Overview
                ));
        if objects {
            let at = items
                .iter()
                .position(|i| i.action == A::Copy || i.action == A::Edit)
                .unwrap_or(items.len());
            let mine: Vec<ContextItem> = self
                .user_commands_here()
                .into_iter()
                .map(|action| ContextItem {
                    label: format!("▸ {}", self.keymap.label(action)),
                    action,
                })
                .collect();
            items.splice(at..at, mine);
        }
        items
    }

    /// Run the highlighted entry.
    pub(crate) fn run_context_item(&mut self) -> Update<Msg> {
        let Some(Modal::Context(menu)) = self.modal.take() else {
            return Update::none();
        };
        menu.items
            .get(menu.rows.selected)
            .map(|i| i.action)
            .map_or_else(Update::redraw, |action| self.dispatch_action(action))
    }

    /// Highlight an entry (hover, wheel, arrows).
    pub(crate) fn highlight_context_item(&mut self, index: usize) -> Update<Msg> {
        let Some(Modal::Context(menu)) = self.modal.as_mut() else {
            return Update::none();
        };
        let index = index.min(menu.items.len().saturating_sub(1));
        if menu.rows.selected == index {
            return Update::none();
        }
        menu.rows.selected = index;
        Update::redraw()
    }
}
