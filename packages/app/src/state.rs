//! Application state. Pure data: no terminal access, no I/O.
//!
//! Adapted from bdag's `state.rs`: the same shell (tabs, focus, modals,
//! toasts, regions, history), with b9s's screens and the cluster's data.

use std::collections::VecDeque;
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use b9s_config::{Config, ContextSettings};
use b9s_theme::{Theme, Tone};
use bmux_tui::geometry::Rect;
use bmux_tui_components::uniform_list::UniformListState;
use bmux_tui_runtime::RuntimeHandle;
use serde::{Deserialize, Serialize};

use crate::field::TextField;
use crate::msg::Msg;

/// A late-bound handle to the runtime, for background producers.
pub type Hub = Arc<OnceLock<RuntimeHandle<Msg>>>;

/// A top-level screen (a tab).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Screen {
    /// Resource tables (any kind), with a namespace sidebar and a detail.
    Resources,
    /// Cluster events.
    Events,
    /// Port-forwards started from b9s.
    PortForwards,
    /// The context and namespace at a glance: nodes, pods, what is wrong.
    Overview,
}

/// Tabs in display order. The overview is the fourth (`4`): the first
/// three keep the keys they have had since the first milestones.
pub const TABS: [Screen; 4] = [
    Screen::Resources,
    Screen::Events,
    Screen::PortForwards,
    Screen::Overview,
];

/// Display label of a tab.
#[must_use]
pub const fn tab_label(screen: Screen) -> &'static str {
    match screen {
        Screen::Resources => "Resources",
        Screen::Events => "Events",
        Screen::PortForwards => "Port forwards",
        Screen::Overview => "Overview",
    }
}

/// Glyph of a tab.
#[must_use]
pub const fn tab_icon(screen: Screen) -> &'static str {
    match screen {
        Screen::Resources => "◇",
        Screen::Events => "▤",
        Screen::PortForwards => "⇄",
        Screen::Overview => "◎",
    }
}

/// Somewhere history can go back to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// A screen (Resources: its table, not a pod's containers).
    Screen(Screen),
    /// A pod's containers, on the Resources screen.
    Containers {
        /// The pod's namespace.
        namespace: String,
        /// The pod.
        pod: String,
    },
}

/// Which pane has the keyboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    /// The resources screen's namespace sidebar.
    Sidebar,
    /// The main list.
    List,
    /// The detail pane.
    Detail,
    /// The logs, popped out into their own pane (or, from
    /// [`App::keys_focus`], the detail pane's Logs tab).
    Logs,
    /// The shell sessions popped out into their own pane (or, from
    /// [`App::keys_focus`], the detail pane's Shell tab with a session).
    Shell,
    /// The assistant's dock.
    Assistant,
}

/// A screen's list: its filter and rows.
#[derive(Debug)]
pub struct ListState {
    /// The filter.
    pub filter: TextField,
    /// Typing into the filter.
    pub filter_editing: bool,
    /// List state.
    pub rows: UniformListState,
}

impl ListState {
    /// An empty list whose filter shows `placeholder`.
    #[must_use]
    pub fn new(placeholder: &str) -> Self {
        Self {
            filter: TextField::new(placeholder),
            filter_editing: false,
            rows: UniformListState::default(),
        }
    }
}

/// Something loaded in the background.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Loadable<T> {
    /// Not asked for.
    #[default]
    Idle,
    /// On its way.
    Loading,
    /// Here.
    Ready(T),
    /// Failed, with why.
    Failed(String),
}

impl<T> Loadable<T> {
    /// The value, when here.
    #[must_use]
    pub const fn ready(&self) -> Option<&T> {
        match self {
            Self::Ready(value) => Some(value),
            _ => None,
        }
    }
}

/// The detail pane's tabs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DetailTab {
    /// `kubectl describe`.
    #[default]
    Describe,
    /// The object as YAML.
    Yaml,
    /// Its events.
    Events,
    /// Its logs (pods and what runs or selects pods), following the
    /// selection.
    Logs,
    /// The shell sessions in the pod.
    Shell,
    /// A Helm release's revisions.
    History,
    /// A Helm release's values (the user's, or computed).
    Values,
    /// A Helm release's manifest.
    Manifest,
    /// A diff between two revisions of a Helm release.
    Diff,
    /// An Argo CD app's (or `ApplicationSet`'s, or `AppProject`'s) summary.
    ArgoSummary,
    /// What an Argo CD app manages (`status.resources`).
    ArgoResources,
    /// An Argo CD app's deployments (`status.history`).
    ArgoHistory,
    /// A `Rollout`'s canary steps.
    RolloutSteps,
    /// A `Rollout`'s `AnalysisRuns`.
    RolloutAnalysis,
}

impl DetailTab {
    /// Every tab, in order (Logs and Shell only where they apply:
    /// [`App::detail_tabs`]).
    pub const ALL: [Self; 5] = [
        Self::Describe,
        Self::Yaml,
        Self::Events,
        Self::Logs,
        Self::Shell,
    ];

    /// A Helm release's tabs, in order (Describe is its Summary).
    pub const RELEASE: [Self; 5] = [
        Self::Describe,
        Self::History,
        Self::Values,
        Self::Manifest,
        Self::Diff,
    ];

    /// Its label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Describe => "Describe",
            Self::Yaml => "YAML",
            Self::Events => "Events",
            Self::Logs => "Logs",
            Self::Shell => "Shell",
            Self::History | Self::ArgoHistory => "History",
            Self::Values => "Values",
            Self::Manifest => "Manifest",
            Self::Diff => "Diff",
            Self::ArgoSummary => "Summary",
            Self::ArgoResources => "Resources",
            Self::RolloutSteps => "Steps",
            Self::RolloutAnalysis => "Analysis",
        }
    }

    /// The action that shows it (Logs starts following, Shell opens a
    /// session in the pod when it has none).
    #[must_use]
    pub const fn action(self) -> crate::keymap::Action {
        match self {
            Self::Describe => crate::keymap::Action::Describe,
            Self::Yaml => crate::keymap::Action::Yaml,
            Self::Events => crate::keymap::Action::ObjectEvents,
            Self::Logs => crate::keymap::Action::Logs,
            Self::Shell => crate::keymap::Action::Shell,
            Self::History => crate::keymap::Action::HelmHistory,
            Self::Values => crate::keymap::Action::HelmValues,
            Self::Manifest => crate::keymap::Action::HelmManifest,
            Self::Diff => crate::keymap::Action::HelmDiff,
            Self::ArgoSummary => crate::keymap::Action::ArgoSummary,
            Self::ArgoResources => crate::keymap::Action::ArgoResources,
            Self::ArgoHistory => crate::keymap::Action::ArgoHistory,
            Self::RolloutSteps => crate::keymap::Action::RolloutSteps,
            Self::RolloutAnalysis => crate::keymap::Action::RolloutAnalysis,
        }
    }
}

/// The selected resource's detail.
#[derive(Debug, Default)]
pub struct Detail {
    /// The tab shown.
    pub tab: DetailTab,
    /// Lines scrolled.
    pub scroll: usize,
    /// The object shown (its uid, or `namespace/name`).
    pub key: Option<String>,
    /// The object, fetched whole.
    pub object: Loadable<b9s_kube::models::Object>,
    /// The object as YAML (`managedFields` left out), one entry a line.
    pub yaml: Vec<String>,
    /// Its events, newest first.
    pub events: Loadable<Vec<b9s_kube::models::Object>>,
    /// A Helm release's revisions, decoded (memory only, dropped when the
    /// selection moves).
    pub release: Loadable<crate::helm::ReleaseDetail>,
    /// Objects the detail lists beside the object: a `Rollout`'s
    /// `AnalysisRuns`, an `ApplicationSet`'s `Applications`.
    pub related: Loadable<Vec<b9s_kube::models::Object>>,
    /// The Argo CD Resources tab's cursor (and the History tab's).
    pub argo_cursor: usize,
    /// The Argo CD Resources tab's marked rows (a sync of these only).
    pub argo_marks: std::collections::BTreeSet<b9s_kube::models::argo::ObjectKey>,
}

/// How a table is sorted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sort {
    /// The column's name (`Namespace` for the namespace column).
    pub column: String,
    /// Largest first.
    pub descending: bool,
}

/// A column of the table as shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Column {
    /// The namespace (when every namespace is shown).
    Namespace,
    /// The server's column at this index.
    Cell(usize),
    /// A column b9s adds from metrics.
    Metric(crate::metrics::Metric),
    /// A view's `JSONPath` column (its index among the view's columns).
    Custom(usize),
    /// The Argo CD app managing the row's object, and its sync status.
    Argo,
}

/// The resources screen.
#[derive(Debug)]
pub struct ResourcesState {
    /// The table.
    pub list: ListState,
    /// The namespace sidebar.
    pub sidebar: UniformListState,
    /// The kind asked for (`pods`, `deploy`, an alias).
    pub kind: String,
    /// The kind, once discovery found it.
    pub resource: Option<b9s_kube::models::ApiResource>,
    /// The latest table.
    pub table: Option<b9s_kube::models::Table>,
    /// The table's feed.
    pub status: Option<crate::source::FeedStatus>,
    /// When the table was listed.
    pub fetched: Option<b9s_kube::models::Timestamp>,
    /// Rows shown (indices into the table), filtered and sorted.
    pub visible: Vec<usize>,
    /// The sort.
    pub sort: Option<Sort>,
    /// Every column, not only the default ones.
    pub wide: bool,
    /// A row to select once it is listed (restored sessions).
    pub restore: Option<String>,
    /// The detail pane.
    pub detail: Detail,
    /// The filter's problems (shown with ⚠).
    pub problems: Vec<String>,
    /// Marked rows, by `(namespace, name)` (`""` for cluster-scoped
    /// objects), so they survive live updates and re-sorts.
    pub marks: std::collections::BTreeSet<MarkKey>,
    /// Where a range of marks starts (the last row marked or clicked).
    pub anchor: Option<MarkKey>,
    /// Only the marked rows are shown.
    pub only_marked: bool,
    /// A ctrl+drag over the rows started at this row.
    pub mark_drag: Option<usize>,
    /// The table or the graph.
    pub view: crate::graph_view::ResourceView,
    /// The graph.
    pub graph: crate::graph_view::GraphView,
    /// Each row's usage (aligned with the table's rows; empty without
    /// metrics for this kind), rebuilt when the table or metrics change.
    pub usage: Vec<crate::metrics::RowUsage>,
    /// What the filter reads of each row, and the snapshot it was taken
    /// from (rebuilt only when the table changes, so typing a filter
    /// filters without reading every row's cells again).
    pub facts: crate::browse::FactsCache,
    /// The columns' natural widths over the first rows, and what they were
    /// measured for (visible rows' generation, metrics' sequence, the
    /// columns), so a frame measures only the rows in view.
    pub natural: Option<NaturalWidths>,
    /// Helm releases' chart and app version by `(namespace, name,
    /// revision)`, from the releases decoded this session (the `:helm`
    /// table's Chart and App Version; nothing else of a release is kept).
    pub charts: std::collections::BTreeMap<(String, String, u32), (String, String)>,
    /// The pod whose containers the table shows (`None`: the kind's
    /// table), and the table it came from.
    pub containers: Option<crate::containers::ContainersOf>,
    /// The kind's custom columns (`[views]`), resolved when a table
    /// arrives (`None`: the table's own columns).
    pub columns_view: Option<std::sync::Arc<crate::views::ResolvedView>>,
    /// The view problems already said (once each).
    pub view_warned: std::collections::BTreeSet<String>,
    /// Each row's Argo CD app and sync (aligned with the table's rows;
    /// empty when no row is managed).
    pub argo_cells: Vec<Option<String>>,
}

/// The natural widths cache: what they were measured for, and the widths.
pub type NaturalWidths = ((u64, u64, Vec<Column>), Vec<usize>);

/// A row's identity for marks: `(namespace, name)`.
pub type MarkKey = (String, String);

impl Default for ResourcesState {
    fn default() -> Self {
        Self {
            list: ListState::new("name:*api*  label:app=web  status:crashloop  ns:shop"),
            sidebar: UniformListState::default(),
            kind: "pods".to_owned(),
            resource: None,
            table: None,
            status: None,
            fetched: None,
            visible: Vec::new(),
            sort: None,
            wide: false,
            restore: None,
            detail: Detail::default(),
            problems: Vec::new(),
            marks: std::collections::BTreeSet::new(),
            anchor: None,
            only_marked: false,
            mark_drag: None,
            view: crate::graph_view::ResourceView::default(),
            graph: crate::graph_view::GraphView::default(),
            usage: Vec::new(),
            facts: crate::browse::FactsCache::default(),
            natural: None,
            charts: std::collections::BTreeMap::new(),
            containers: None,
            columns_view: None,
            view_warned: std::collections::BTreeSet::new(),
            argo_cells: Vec::new(),
        }
    }
}

/// The events screen.
#[derive(Debug)]
pub struct EventsState {
    /// The list.
    pub list: ListState,
    /// Every event listed.
    pub items: Vec<b9s_kube::models::Object>,
    /// The feed.
    pub status: Option<crate::source::FeedStatus>,
    /// When they were listed.
    pub fetched: Option<b9s_kube::models::Timestamp>,
    /// Shown (indices into `items`), newest first.
    pub visible: Vec<usize>,
    /// The detail's scroll.
    pub scroll: usize,
    /// The filter's problems.
    pub problems: Vec<String>,
}

impl Default for EventsState {
    fn default() -> Self {
        Self {
            list: ListState::new("type:warning  reason:BackOff  kind:Pod  obj:web"),
            items: Vec::new(),
            status: None,
            fetched: None,
            visible: Vec::new(),
            scroll: 0,
            problems: Vec::new(),
        }
    }
}

/// A palette entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaletteItem {
    /// What it opens.
    pub target: PaletteTarget,
    /// Main text.
    pub label: String,
    /// Dim text after the label.
    pub hint: String,
    /// The key bound to the same action (commands).
    pub key: Option<String>,
}

/// What a palette entry does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaletteTarget {
    /// Run an action.
    Command(crate::keymap::Action),
    /// Show a kind (its plural, or `plural.group`).
    Kind(String),
    /// Switch to a kubeconfig context.
    Context(String),
    /// Show a namespace (`None`: every namespace).
    Namespace(Option<String>),
    /// Go to an object in the graph.
    Node(b9s_graph::NodeKey),
    /// Apply the manifests at a path.
    Apply(String),
    /// Apply a saved filter.
    Favorite {
        /// Which filter.
        screen: b9s_config::FilterScreen,
        /// Its label.
        label: String,
    },
    /// Use an assistant model (`None`: Bcode's default).
    Model(Option<usize>),
    /// Open a saved conversation.
    Conversation(String),
    /// Start a new conversation.
    NewConversation,
}

/// What the palette lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PaletteMode {
    /// Kinds, contexts, namespaces and commands.
    #[default]
    Commands,
    /// Objects in the graph, to go to.
    Find,
    /// The assistant's models.
    Models,
    /// The assistant's saved conversations.
    Conversations,
}

/// A modal overlay.
#[derive(Debug)]
pub enum Modal {
    /// Every command and key.
    Help {
        /// Scroll offset.
        scroll: usize,
    },
    /// Run a command.
    Palette {
        /// Query.
        query: TextField,
        /// Matching items.
        items: Vec<PaletteItem>,
        /// Selection.
        rows: UniformListState,
        /// What it lists.
        mode: PaletteMode,
    },
    /// The appearance picker.
    Appearance(Box<crate::appearance::Picker>),
    /// Panes of this screen: reopen closed ones, reset the layout.
    Layout {
        /// Selection.
        rows: UniformListState,
    },
    /// What can be done with the thing under the pointer (right click).
    Context(crate::context::ContextMenu),
    /// The saved filters of a screen.
    Favorites(crate::favorites_ui::Panel),
    /// Editing a saved filter.
    FilterEditor(Box<crate::favorites_ui::Editor>),
    /// Confirm an action (typed for protected contexts).
    Confirm(Box<crate::actions::Confirm>),
    /// Choose one of several (a container, how far back).
    Choice(crate::logs::Choice),
    /// The port-forward dialog.
    Forward(Box<crate::forwards::ForwardDialog>),
    /// A line of text to enter (where to save the logs, how many
    /// replicas, an image, labels).
    Prompt {
        /// Title.
        title: String,
        /// The text.
        field: TextField,
        /// What submitting does.
        purpose: crate::write_ui::PromptFor,
    },
    /// "Sign in again?": what signing in runs ([`crate::sign_in`]).
    SignIn(Box<b9s_kube::SignInRequired>),
    /// A scrollable text.
    Text {
        /// Title.
        title: String,
        /// Lines.
        lines: Vec<String>,
        /// Scroll offset.
        scroll: usize,
    },
}

/// A list the mouse can pick rows from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListKind {
    /// Palette results.
    Palette,
    /// Appearance picker rows.
    Appearance,
    /// Appearance picker contrast rows (item = index in `ContrastRow::ALL`).
    Contrast,
    /// The layout menu.
    Layout,
    /// A context menu.
    Context,
    /// The resource table.
    Table,
    /// The namespace sidebar.
    Namespaces,
    /// The events list.
    Events,
    /// A choice menu.
    Choice,
    /// The port-forward dialog's ports.
    ForwardPorts,
    /// The port-forwards screen.
    Forwards,
    /// The overview's problems.
    Problems,
}

/// Rows of a list as drawn: row `i` of `rect` is item `first + i`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ListRegion {
    /// Which list.
    pub kind: ListKind,
    /// Its rows.
    pub rect: Rect,
    /// The item in the top row.
    pub first: usize,
    /// Items in the list.
    pub len: usize,
}

/// What the last frame drew where, for mouse routing (layout write-back).
#[derive(Debug, Default, Clone)]
pub struct Regions {
    /// Top-level tabs.
    pub tabs: Vec<(Screen, Rect)>,
    /// Buttons that run an action (key hints, header buttons).
    pub keys: Vec<(crate::keymap::Action, Rect)>,
    /// Focusable panes.
    pub panes: Vec<(Focus, Rect)>,
    /// Lists with one item per row.
    pub lists: Vec<ListRegion>,
    /// The open modal's frame (a press outside closes it).
    pub modal: Option<Rect>,
    /// Window controls on title rows.
    pub window_controls: Vec<(
        crate::panes::PaneId,
        bmux_tui_components::panel_window::WindowControl,
        Rect,
    )>,
    /// Pane title rows (double-click maximizes).
    pub titles: Vec<(crate::panes::PaneId, Rect)>,
    /// Minimized panes (a click restores).
    pub strips: Vec<(crate::panes::PaneId, Rect)>,
    /// The text box with the keyboard (a click moves its cursor).
    pub field: Option<FieldRegion>,
    /// Table column headers (a click sorts by the column).
    pub columns: Vec<(String, Rect)>,
    /// Filter suggestions (index 0 is the filter as typed).
    pub suggestions: Vec<(usize, Rect)>,
    /// The filter helper's frame.
    pub filter_help: Option<Rect>,
    /// The saved filters panel and editor's click targets.
    pub favorites: Vec<(crate::favorites_ui::Hit, Rect)>,
    /// The graph canvas (its pointer input goes to the plane).
    pub graph: Option<Rect>,
    /// Logs bodies (a click picks a line, a double click expands it).
    pub logs: Vec<(crate::logs::LogsSlot, Rect)>,
    /// The assistant's reasoning folds (transcript item index).
    pub reasoning: Vec<(usize, Rect)>,
}

/// Where a text box's text was drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FieldRegion {
    /// The first cell of the text.
    pub x: u16,
    /// Its row.
    pub y: u16,
    /// Cells it may take.
    pub width: u16,
    /// Cells of text before the cursor bar (`None`: no bar drawn).
    pub bar: Option<u16>,
}

/// A transient message.
#[derive(Debug, Clone)]
pub struct Toast {
    /// Tone.
    pub tone: Tone,
    /// Text.
    pub text: String,
    /// Tick at which it disappears.
    pub expires_at: u64,
}

/// What the TUI was started with.
#[derive(Debug, Clone, Default)]
pub struct Launch {
    /// Merged config.
    pub config: Config,
    /// The kubeconfig context (`None`: no kubeconfig or no current context).
    pub context: Option<String>,
    /// The namespace asked for on the command line (over the context's).
    pub namespace: Option<String>,
    /// `--read-only`: refuse every write this session.
    pub read_only: bool,
    /// Config warnings to show once.
    pub warnings: Vec<String>,
    /// bcode's appearance for b9s (`None`: b9s's default theme).
    pub appearance: Option<crate::appearance::Appearance>,
    /// Saved window state (`None`: defaults, not saved).
    pub panes: Option<crate::panes::Panes>,
    /// Where the config came from, to reload it when it changes (`None`:
    /// not watched).
    pub config_source: Option<b9s_config::LoadOptions>,
    /// `--bcode`: an installed Bcode for the assistant.
    pub bcode: Option<String>,
}

/// The whole application.
#[derive(Debug)]
pub struct App {
    /// Config.
    pub config: Config,
    /// The kubeconfig context (`None`: none chosen).
    pub context_name: Option<String>,
    /// b9s's settings for the context.
    pub context: ContextSettings,
    /// The namespace shown (`None`: every namespace).
    pub namespace: Option<String>,
    /// `--read-only` was given.
    pub read_only_flag: bool,
    /// Colors.
    pub theme: Theme,
    /// How the terminal shows frames (colors, glyphs).
    pub output: crate::output::Output,
    /// Where the config came from (watched for changes).
    pub config_source: Option<b9s_config::LoadOptions>,
    /// Active tab.
    pub tab: Screen,
    /// Keyboard focus.
    pub focus: Focus,
    /// Animation ticks.
    pub tick: u64,
    /// The terminal window has focus.
    pub terminal_focused: bool,
    /// The resources screen.
    pub resources: ResourcesState,
    /// The events screen.
    pub events: EventsState,
    /// The port-forwards screen.
    pub port_forwards: ListState,
    /// The overview screen.
    pub overview: crate::overview::OverviewState,
    /// CPU and memory from `metrics-server`.
    pub metrics: crate::metrics::MetricsState,
    /// The metrics subscription's identity (`None`: not polling).
    pub metrics_feed: Option<String>,
    /// Open modal.
    pub modal: Option<Modal>,
    /// Toasts, oldest first.
    pub toasts: VecDeque<Toast>,
    /// Back stack.
    pub back: Vec<Target>,
    /// Forward stack.
    pub forward: Vec<Target>,
    /// List rows visible (layout write-back).
    pub viewport_rows: usize,
    /// Sidebar rows visible (layout write-back; 0 while it is not shown).
    pub sidebar_rows: usize,
    /// Late-bound runtime handle.
    pub hub: Hub,
    /// The session as last written (saved again only when it changes).
    pub saved_session: Option<crate::session::Session>,
    /// Clickable areas from the last frame.
    pub regions: std::cell::RefCell<Regions>,
    /// The last left click (time and cell), for double clicks.
    pub last_click: Option<(Instant, u16, u16)>,
    /// bcode's appearance for b9s.
    pub appearance: Option<crate::appearance::Appearance>,
    /// Pane layout and window state.
    pub panes: crate::panes::Panes,
    /// Key bindings (defaults under the `[keys]` table).
    pub keymap: crate::keymap::Keymap,
    /// The cluster.
    pub cluster: crate::cluster::Cluster,
    /// The feeds subscribed, by identity.
    pub feeds: std::collections::BTreeMap<crate::source::Feed, String>,
    /// Namespaces, as listed.
    pub namespaces: Vec<String>,
    /// Whether a namespace was chosen (on the command line, in settings, a
    /// saved session or by hand); otherwise the context's is used.
    pub namespace_chosen: bool,
    /// Sessions of contexts visited this run.
    pub sessions: std::collections::BTreeMap<String, crate::session::Session>,
    /// Suggestions for the filter being typed.
    pub filter_help: crate::suggest::Help,
    /// The highlighted suggestion (0: the filter as typed).
    pub filter_pick: usize,
    /// A fixed time for ages (tests and snapshots); `None`: the clock.
    pub clock: Option<b9s_kube::models::Timestamp>,
    /// Filters saved from the app (the state file's, shared by every
    /// context).
    pub saved_filters: Vec<crate::saved_filters::StoredFilter>,
    /// The detail pane's Logs tab (`None`: not streaming).
    pub logs: Option<crate::logs::LogsView>,
    /// Logs popped out into their own pane, pinned (`None`: none).
    pub popped_logs: Option<crate::logs::LogsView>,
    /// Shell sessions (`None`: none), in the detail pane's Shell tab or
    /// popped out into their own pane.
    pub shell: Option<crate::shell::ShellPane>,
    /// Your background commands' past runs (in memory only), oldest first.
    pub command_runs: Vec<crate::usercmd::PastRun>,
    /// Port-forwards started from b9s (they outlive screens).
    pub forwards: crate::forwards::Forwards,
    /// The last stream, session or forward id handed out.
    pub streams: u64,
    /// Lends the terminal to an editor (set once the TUI runs).
    pub terminal: Arc<OnceLock<Arc<crate::program::TerminalControl>>>,
    /// The requests writes make, when not the client's (tests' fakes).
    pub api: Option<Arc<dyn crate::writes::KubeApi>>,
    /// The editor command, when not `$KUBE_EDITOR`/`$EDITOR`/`vi` (tests).
    pub editor: Option<String>,
    /// What writes left running: followed rollouts, a revealed Secret.
    pub writes: crate::write_ui::Writes,
    /// The assistant's dock.
    pub assistant: crate::assistant::Panel,
    /// `--bcode`, for the assistant.
    pub launch_bcode: Option<String>,
    /// What the user did this session, newest first (for the assistant).
    pub activity: VecDeque<(b9s_kube::models::Timestamp, String)>,
    /// Node shells: their sessions and the pods not deleted yet.
    pub node_shells: crate::node_shell::NodeShells,
    /// Where saved tables and logs go, when not the state directory
    /// (tests).
    pub files_dir: Option<std::path::PathBuf>,
    /// Argo CD's Applications, for the objects they manage.
    pub argo: crate::argo::ArgoState,
    /// Where the AWS CLI's config and SSO cache are, when not the user's (tests).
    pub aws_files: Option<b9s_kube::aws_sso::AwsFiles>,
}

impl App {
    /// A new app for `launch` (no cluster yet).
    #[must_use]
    #[allow(clippy::too_many_lines)] // every field of the app, set once
    pub fn new(launch: Launch) -> Self {
        let theme = launch.appearance.as_ref().map_or_else(
            || {
                launch
                    .config
                    .theme
                    .as_deref()
                    .map_or_else(Theme::default, Theme::by_name)
            },
            crate::appearance::Appearance::theme,
        );
        let context = launch
            .context
            .as_deref()
            .map_or_else(ContextSettings::default, |name| {
                launch.config.context_settings(name)
            });
        let namespace_chosen = launch.namespace.is_some() || context.namespace.is_some();
        let namespace = launch.namespace.or_else(|| context.namespace.clone());
        let assistant = crate::assistant::Panel::new(&launch.config);
        let mut app = Self {
            assistant,
            launch_bcode: launch.bcode,
            activity: VecDeque::new(),
            config: launch.config,
            context_name: launch.context,
            context,
            namespace,
            read_only_flag: launch.read_only,
            theme,
            output: crate::output::Output::default(),
            config_source: launch.config_source,
            tab: Screen::Resources,
            focus: Focus::List,
            tick: 0,
            terminal_focused: true,
            resources: ResourcesState::default(),
            events: EventsState::default(),
            port_forwards: ListState::new("name or port"),
            overview: crate::overview::OverviewState::default(),
            metrics: crate::metrics::MetricsState::default(),
            metrics_feed: None,
            modal: None,
            toasts: VecDeque::new(),
            back: Vec::new(),
            forward: Vec::new(),
            viewport_rows: 20,
            sidebar_rows: 20,
            hub: Arc::new(OnceLock::new()),
            saved_session: None,
            regions: std::cell::RefCell::new(Regions::default()),
            last_click: None,
            appearance: None,
            panes: launch.panes.unwrap_or_default(),
            keymap: crate::keymap::Keymap::default(),
            cluster: crate::cluster::Cluster::default(),
            feeds: std::collections::BTreeMap::new(),
            namespaces: Vec::new(),
            namespace_chosen,
            sessions: std::collections::BTreeMap::new(),
            filter_help: crate::suggest::Help::default(),
            filter_pick: 0,
            clock: None,
            saved_filters: Vec::new(),
            logs: None,
            popped_logs: None,
            shell: None,
            command_runs: Vec::new(),
            forwards: crate::forwards::Forwards::default(),
            streams: 0,
            terminal: Arc::new(OnceLock::new()),
            api: None,
            editor: None,
            writes: crate::write_ui::Writes::default(),
            node_shells: crate::node_shell::NodeShells::default(),
            files_dir: None,
            argo: crate::argo::ArgoState::default(),
            aws_files: None,
        };
        match crate::keymap::Keymap::build(
            &app.config.keys,
            &app.config.commands,
            &app.config.hotkeys,
        ) {
            Ok(keymap) => app.keymap = keymap,
            Err(error) => app.toast(
                Tone::Warning,
                format!("Key bindings: {error} (using the defaults)"),
            ),
        }
        // Back where this context was left.
        if let Some(path) = app.panes.state_file.clone() {
            let file = crate::session::read(&path);
            app.saved_filters.clone_from(&file.filters);
            app.assistant.remembered.clone_from(&file.assistant);
            if let Some(session) = file.sessions.get(app.session_key()) {
                app.restore_session(session);
            }
            app.first_run_tip(file.tip_shown);
        }
        for warning in launch.warnings {
            app.toast(Tone::Warning, warning);
        }
        if let Some(appearance) = launch.appearance {
            for problem in &appearance.diagnostics {
                app.toast(Tone::Warning, problem.clone());
            }
            app.appearance = Some(appearance);
        }
        app
    }

    /// Show a toast for a few seconds.
    pub fn toast(&mut self, tone: Tone, text: impl Into<String>) {
        let secs = if tone == Tone::Error { 8 } else { 4 };
        self.toasts.push_back(Toast {
            tone,
            text: text.into(),
            expires_at: self.tick + secs * crate::update::TICKS_PER_SEC,
        });
        while self.toasts.len() > 4 {
            self.toasts.pop_front();
        }
    }

    /// The context's name for display (`no context` when none).
    #[must_use]
    pub fn context_label(&self) -> &str {
        self.context_name.as_deref().unwrap_or("no context")
    }

    /// The namespace for display (`all namespaces` when none).
    #[must_use]
    pub fn namespace_label(&self) -> &str {
        self.namespace.as_deref().unwrap_or("all namespaces")
    }

    /// The current screen's list.
    #[must_use]
    pub const fn list(&self) -> &ListState {
        match self.tab {
            Screen::Resources => &self.resources.list,
            Screen::Events => &self.events.list,
            Screen::PortForwards => &self.port_forwards,
            Screen::Overview => &self.overview.list,
        }
    }

    /// The current screen's list, to change.
    pub const fn list_mut(&mut self) -> &mut ListState {
        match self.tab {
            Screen::Resources => &mut self.resources.list,
            Screen::Events => &mut self.events.list,
            Screen::PortForwards => &mut self.port_forwards,
            Screen::Overview => &mut self.overview.list,
        }
    }

    /// The current target (for history).
    #[must_use]
    pub fn current_target(&self) -> Target {
        match (&self.resources.containers, self.tab) {
            (Some(of), Screen::Resources) => Target::Containers {
                namespace: of.namespace.clone(),
                pod: of.pod.clone(),
            },
            _ => Target::Screen(self.tab),
        }
    }

    /// Whether anything is loading (for the header spinner).
    #[must_use]
    pub const fn busy(&self) -> bool {
        matches!(self.cluster.reach, crate::cluster::Reach::Connecting)
            || matches!(
                (self.tab, &self.resources.status, &self.events.status),
                (
                    Screen::Resources,
                    Some(crate::source::FeedStatus::Listing),
                    _
                ) | (Screen::Events, _, Some(crate::source::FeedStatus::Listing))
            )
            || matches!(
                (self.tab, &self.overview.status),
                (Screen::Overview, Some(crate::source::FeedStatus::Listing))
            )
    }

    /// Now, for ages.
    #[must_use]
    pub fn now(&self) -> b9s_kube::models::Timestamp {
        self.clock.unwrap_or_else(b9s_kube::models::Timestamp::now)
    }

    /// Writes are refused: `--read-only`, or the context's `read_only`.
    #[must_use]
    pub const fn read_only(&self) -> bool {
        self.read_only_flag || self.context.read_only
    }
}
