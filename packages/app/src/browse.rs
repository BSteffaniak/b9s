//! The live browser: connecting, the feeds behind each screen, the kind,
//! namespace and context shown, filtering and sorting the rows, and loading
//! the selected object's detail.
//!
//! Everything that waits on the cluster is a runtime command or a feed
//! subscription ([`crate::source`]); results come back as [`Msg`]s and are
//! applied here. Results for an older connection, feed or selection are
//! dropped.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::time::Duration;

use b9s_kube::models::{ApiResource, Object, TableRow, Timestamp};
use b9s_theme::Tone;
use bmux_tui_runtime::{Command, CommandKey, Update};

use crate::cluster::{ConnectError, Connected, Reach};
use crate::filter::{self, Facts};
use crate::msg::Msg;
use crate::panes::PaneId;
use crate::source::{self, Feed, FeedSpec, FeedStatus, FeedUpdate, Snapshot};
use crate::state::{
    App, Column, Detail, DetailTab, EventsState, Loadable, ResourcesState, Screen, Sort,
};

/// Wait this long after the selection moves before fetching it (moving
/// through the list fetches only where it stops).
const DETAIL_DEBOUNCE: Duration = Duration::from_millis(150);

/// The connect command's key.
const CONNECT: &str = "connect";
/// The detail object's command key.
const DETAIL_OBJECT: &str = "detail-object";
/// The detail events' command key.
const DETAIL_EVENTS: &str = "detail-events";

/// The object the detail shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetailTarget {
    /// What identifies it (its uid, else its key).
    pub key: String,
    /// Its kind.
    pub resource: ApiResource,
    /// Its namespace.
    pub namespace: Option<String>,
    /// Its name.
    pub name: String,
    /// Its uid (its events are found by it).
    pub uid: Option<String>,
    /// The detail pane's title (`web-7d9f-abcde`, `deploy/web`).
    pub title: String,
}

/// What the filter reads of one row, owned (see [`FactsCache`]).
#[derive(Debug, Clone, Default)]
pub struct RowFacts {
    name: String,
    namespace: Option<String>,
    labels: BTreeMap<String, String>,
    status: Option<String>,
    node: Option<String>,
    restarts: Option<i64>,
    created: Option<i64>,
}

impl RowFacts {
    fn of(row: &TableRow, columns: Columns) -> Self {
        Self {
            name: row_name(row, columns.name),
            namespace: row.namespace().map(str::to_owned),
            labels: row
                .object
                .as_ref()
                .map_or_else(BTreeMap::new, Object::labels),
            status: columns.status.map(|c| row.cell_text(c)),
            node: columns.node.map(|c| row.cell_text(c)),
            restarts: columns
                .restarts
                .and_then(|c| filter::leading_number(&row.cell_text(c))),
            created: row
                .object
                .as_ref()
                .and_then(Object::creation_timestamp)
                .map(Timestamp::unix_seconds),
        }
    }

    fn facts(&self, now: i64) -> Facts<'_> {
        Facts {
            name: &self.name,
            namespace: self.namespace.as_deref(),
            labels: Some(&self.labels),
            status: self.status.as_deref(),
            node: self.node.as_deref(),
            restarts: self.restarts,
            age: self.created.map(|t| now - t),
            ..Facts::default()
        }
    }
}

/// Suggestion values: `field` → value → rows.
pub type Values = std::sync::Arc<BTreeMap<&'static str, BTreeMap<String, usize>>>;

/// What filtering reads of the table, kept per snapshot: each row's facts
/// (read once, so typing a filter matches without reading every row's
/// cells again), the last match keyed by (snapshot, filter, second), and
/// the filter helper's values.
#[derive(Debug, Clone, Default)]
pub struct FactsCache {
    /// Counts table snapshots: a new one invalidates everything here.
    pub table: u64,
    /// Counts recomputations of the visible rows (the view's width cache).
    pub visible: u64,
    /// The snapshot `rows` were read from.
    built: Option<u64>,
    /// Each row's facts.
    rows: Vec<RowFacts>,
    /// The last match: snapshot, the filter's clauses (saved filters
    /// expanded), the second it was taken at (ages move), and the rows.
    matched: Option<(u64, Vec<filter::Clause>, i64, Vec<usize>)>,
    /// The filter helper's values, and the snapshot they were read from.
    pub values: Option<(u64, Values)>,
}

/// Where the server's table keeps the columns the filter reads.
#[derive(Debug, Clone, Copy, Default)]
struct Columns {
    name: Option<usize>,
    status: Option<usize>,
    node: Option<usize>,
    restarts: Option<usize>,
}

impl Columns {
    fn of(table: &b9s_kube::models::Table) -> Self {
        Self {
            name: table.column_index("Name"),
            status: table
                .column_index("Status")
                .or_else(|| table.column_index("Phase")),
            node: table.column_index("Node"),
            restarts: table.column_index("Restarts"),
        }
    }
}

/// The row's name (from its metadata, else the Name column).
#[must_use]
pub fn row_name(row: &TableRow, name_column: Option<usize>) -> String {
    row.name()
        .filter(|n| !n.is_empty())
        .map_or_else(|| row.cell_text(name_column.unwrap_or(0)), str::to_owned)
}

/// A row's identity for marks: `(namespace, name)`.
#[must_use]
pub fn mark_key(row: &TableRow, name_column: Option<usize>) -> crate::state::MarkKey {
    (
        row.namespace().unwrap_or_default().to_owned(),
        row_name(row, name_column),
    )
}

/// What identifies a row's object: its uid, else `namespace/name`.
fn row_key(row: &TableRow, name_column: Option<usize>) -> String {
    row.object.as_ref().and_then(Object::uid).map_or_else(
        || {
            format!(
                "{}/{}",
                row.namespace().unwrap_or_default(),
                row_name(row, name_column)
            )
        },
        str::to_owned,
    )
}

/// When an event last happened.
#[must_use]
pub fn event_time(event: &Object) -> Option<Timestamp> {
    [
        "/lastTimestamp",
        "/eventTime",
        "/firstTimestamp",
        "/metadata/creationTimestamp",
    ]
    .iter()
    .find_map(|p| event.str_at(p).and_then(|t| Timestamp::parse(t).ok()))
}

/// Events newest first.
fn newest_first(events: &mut [Object]) {
    events.sort_by_key(|e| std::cmp::Reverse(event_time(e).map(Timestamp::unix_seconds)));
}

/// What a Secret's values show as until revealed.
pub const MASK: &str = "••••";

/// Whether `object` is a core Secret.
fn is_secret(object: &Object) -> bool {
    object.kind() == Some("Secret") && object.api_version() == Some("v1")
}

/// A Secret's value, decoded: its text, or `<binary, N bytes>`.
#[must_use]
pub fn secret_value(encoded: &str) -> String {
    let Ok(bytes) = b9s_kube::models::base64::decode(encoded.trim()) else {
        return "<not base64>".to_owned();
    };
    let len = bytes.len();
    String::from_utf8(bytes)
        .ok()
        .filter(|text| {
            !text
                .chars()
                .any(|c| c.is_control() && c != '\n' && c != '\t')
        })
        .unwrap_or_else(|| format!("<binary, {len} bytes>"))
}

/// A Secret's values, decoded (`data`, then `stringData`), by key.
#[must_use]
pub fn secret_values(object: &Object) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (field, encoded) in [("/data", true), ("/stringData", false)] {
        if let Some(map) = object.pointer(field).and_then(|m| m.as_object()) {
            for (k, v) in map {
                let raw = v.as_str().unwrap_or_default();
                out.push((
                    k.clone(),
                    if encoded {
                        secret_value(raw)
                    } else {
                        raw.to_owned()
                    },
                ));
            }
        }
    }
    out
}

/// An object as YAML lines, without `metadata.managedFields`; a Secret's
/// `data` and `stringData` values masked ([`MASK`]), or decoded when
/// `reveal`.
#[must_use]
pub fn yaml_lines_with(object: &Object, reveal: bool) -> Vec<String> {
    let mut value = object.value().clone();
    if let Some(meta) = value.get_mut("metadata").and_then(|m| m.as_object_mut()) {
        meta.remove("managedFields");
    }
    let secret = is_secret(object);
    if secret {
        for field in ["data", "stringData"] {
            if let Some(map) = value.get_mut(field).and_then(|m| m.as_object_mut()) {
                for v in map.values_mut() {
                    let shown = if !reveal {
                        MASK.to_owned()
                    } else if field == "data" {
                        secret_value(v.as_str().unwrap_or_default())
                    } else {
                        v.as_str().unwrap_or_default().to_owned()
                    };
                    *v = serde_json::Value::String(shown);
                }
            }
        }
    }
    let mut lines: Vec<String> = b9s_yaml::to_string(&value)
        .lines()
        .map(str::to_owned)
        .collect();
    if secret && reveal {
        lines.insert(
            0,
            "# revealed: data decoded (hidden again after 60 s)".to_owned(),
        );
    }
    lines
}

/// Compare two cells: numbers as numbers, the rest as text (ignoring
/// ASCII case, without allocating).
fn compare_cells(a: &str, b: &str) -> Ordering {
    match (a.trim().parse::<f64>(), b.trim().parse::<f64>()) {
        (Ok(x), Ok(y)) => x.partial_cmp(&y).unwrap_or(Ordering::Equal),
        _ => match (filter::leading_number(a), filter::leading_number(b)) {
            (Some(x), Some(y)) if a.starts_with(|c: char| c.is_ascii_digit()) => x.cmp(&y),
            _ => a
                .bytes()
                .map(|c| c.to_ascii_lowercase())
                .cmp(b.bytes().map(|c| c.to_ascii_lowercase())),
        },
    }
}

/// A row's sort key in one column.
enum SortKey {
    /// A number (metrics, ages as negated creation times); none sorts first.
    Number(Option<i64>),
    /// A cell's text, compared as [`compare_cells`] does.
    Text(String),
}

impl SortKey {
    fn cmp_key(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Number(a), Self::Number(b)) => a.cmp(b),
            (Self::Text(a), Self::Text(b)) => compare_cells(a, b),
            (Self::Number(_), Self::Text(_)) => Ordering::Less,
            (Self::Text(_), Self::Number(_)) => Ordering::Greater,
        }
    }
}

impl App {
    // -- Connecting ---------------------------------------------------------

    /// Connect to the current context (again).
    pub fn connect(&mut self) -> Update<Msg> {
        let cancel = self.stop_feeds();
        let Some(context) = self.context_name.clone() else {
            self.cluster.reach = Reach::Idle;
            return cancel.merge(Update::redraw());
        };
        self.cluster.generation += 1;
        self.cluster.reach = Reach::Connecting;
        self.cluster.client = None;
        let generation = self.cluster.generation;
        let sign_in = self.sign_in_settings().command;
        cancel
            .merge(Update::redraw())
            .cancel_subscription(bmux_tui_runtime::SubscriptionKey::new(
                crate::sign_in::SSO_EXPIRY,
            ))
            .with_command(Command::replace(CommandKey::new(CONNECT), async move {
                Some(crate::cluster::connect(context, generation, sign_in).await)
            }))
    }

    /// Connecting finished.
    pub fn on_connected(
        &mut self,
        generation: u64,
        contexts: Vec<String>,
        result: Result<Box<Connected>, ConnectError>,
    ) -> Update<Msg> {
        if generation != self.cluster.generation {
            return Update::none();
        }
        if !contexts.is_empty() {
            self.cluster.contexts = contexts;
        }
        let connected = match result {
            Ok(connected) => *connected,
            Err(error) => {
                let sign_in = error.sign_in.clone();
                self.cluster.reach = Reach::Error(error);
                return sign_in
                    .map_or_else(Update::none, |sign_in| self.note_sign_in(&sign_in))
                    .merge(Update::redraw());
            }
        };
        if !self.namespace_chosen {
            self.namespace = Some(connected.client.default_namespace().to_owned());
            self.namespace_chosen = true;
        }
        if connected.client.insecure() {
            self.toast(
                Tone::Warning,
                "This context skips TLS verification (insecure-skip-tls-verify)",
            );
        }
        self.cluster.client = Some(connected.client);
        self.cluster.version = Some(connected.version);
        self.cluster.resources = connected.resources;
        crate::synthetic::add(&mut self.cluster.resources);
        self.cluster.reach = Reach::Live;
        // The plugin ran: whatever sign-in was needed is done (one still running goes on).
        if self
            .cluster
            .sign_in
            .as_ref()
            .is_some_and(|n| n.running.is_none())
        {
            self.cluster.sign_in = None;
            if matches!(self.modal, Some(crate::state::Modal::SignIn(_))) {
                self.modal = None;
            }
        }
        self.resolve_kind();
        self.assistant_env_changed();
        self.sync_feeds()
            .merge(self.watch_sso())
            .merge(Update::redraw())
    }

    /// Find the kind asked for among the discovered ones (pods when it is
    /// not there).
    fn resolve_kind(&mut self) {
        // A pod's containers are no kind discovery finds.
        if self.in_containers() {
            return;
        }
        let found = self
            .cluster
            .find(&self.resources.kind, &self.config.aliases)
            .cloned();
        if found.is_none() && self.resources.kind != "pods" {
            self.toast(
                Tone::Warning,
                format!("No kind `{}` here; showing pods", self.resources.kind),
            );
            "pods".clone_into(&mut self.resources.kind);
            self.resources.resource = self.cluster.find("pods", &BTreeMap::new()).cloned();
            return;
        }
        self.resources.resource = found;
    }

    /// Switch to another kubeconfig context: remember where this one was,
    /// start over, and come back to where that one was left.
    pub fn switch_context(&mut self, name: &str) -> Update<Msg> {
        if self.context_name.as_deref() == Some(name) {
            return if matches!(self.cluster.reach, Reach::Error(_)) {
                self.connect()
            } else {
                Update::none()
            };
        }
        self.save_session();
        // Streams belong to the context they were opened in.
        let stopped = self.stop_forwards();
        if stopped > 0 {
            self.toast(
                Tone::Info,
                format!(
                    "Stopped {} (the context changed)",
                    crate::ui::plural(stopped, "port-forward", "port-forwards")
                ),
            );
        }
        let streams = self.close_logs().merge(self.close_shells());
        let contexts = std::mem::take(&mut self.cluster.contexts);
        let generation = self.cluster.generation;
        self.cluster = crate::cluster::Cluster {
            generation,
            contexts,
            ..crate::cluster::Cluster::default()
        };
        self.resources = ResourcesState::default();
        self.events = EventsState::default();
        self.overview = crate::overview::OverviewState::default();
        self.metrics = crate::metrics::MetricsState::default();
        self.namespaces.clear();
        self.context_name = Some(name.to_owned());
        self.context = self.config.context_settings(name);
        self.namespace.clone_from(&self.context.namespace);
        self.namespace_chosen = self.namespace.is_some();
        let saved = self.sessions.get(name).cloned().or_else(|| {
            self.panes
                .state_file
                .as_ref()
                .and_then(|path| crate::session::read(path).sessions.get(name).cloned())
        });
        if let Some(session) = saved {
            let tab = self.tab;
            self.restore_session(&session);
            self.tab = tab;
        }
        self.toast(Tone::Info, format!("Context {name}"));
        let update = streams.merge(self.connect());
        // The tools follow the context (with no cluster until it connects).
        self.assistant_env_changed();
        update
    }

    // -- Feeds --------------------------------------------------------------

    /// The feeds what is on screen needs.
    pub(crate) fn wanted_feeds(&self) -> Vec<FeedSpec> {
        let Some(client) = self.cluster.client.clone().filter(|_| self.cluster.live()) else {
            return Vec::new();
        };
        let generation = self.cluster.generation;
        let spec = |feed, resource: ApiResource, namespace: Option<String>| FeedSpec {
            feed,
            generation,
            client: client.clone(),
            resource,
            namespace,
            graph: Vec::new(),
            synthetic: None,
        };
        let none = BTreeMap::new();
        let mut out = Vec::new();
        if self.tab == Screen::Resources
            && let Some(resource) = self.resources.resource.clone()
        {
            let mut table = spec(Feed::Table, resource.clone(), self.namespace.clone());
            if let Some(kind) = crate::synthetic::of(&resource) {
                table.synthetic = Some(kind);
                table.graph = crate::synthetic::kinds(kind, &self.cluster.resources);
            }
            self.containers_feed(&mut table);
            out.push(table);
        }
        if let Some(namespaces) = self.cluster.find("namespaces", &none) {
            out.push(spec(Feed::Namespaces, namespaces.clone(), None));
        }
        if self.tab == Screen::Events
            && let Some(events) = self.cluster.find("events", &none)
        {
            out.push(spec(Feed::Events, events.clone(), self.namespace.clone()));
        }
        if self.graph_active() {
            let kinds = self.graph_kinds();
            if let Some(first) = kinds.first() {
                let mut graph = spec(Feed::Graph, first.resource.clone(), self.namespace.clone());
                graph.graph = kinds;
                out.push(graph);
            }
        }
        // Argo CD's Applications, for the `ARGO` column and write warnings
        // (only where Argo CD is served).
        if self.tab == Screen::Resources
            && let Some(apps) = self.argo_apps_resource()
        {
            out.push(spec(Feed::Argo, apps, None));
        }
        if self.tab == Screen::Overview {
            let kinds = self.overview_kinds();
            if let Some(first) = kinds.first() {
                let mut overview = spec(
                    Feed::Overview,
                    first.resource.clone(),
                    self.namespace.clone(),
                );
                overview.graph = kinds;
                out.push(overview);
            }
        }
        out
    }

    /// The metrics what is on screen shows: nodes on the overview, pods or
    /// nodes in their tables (`None`: none).
    fn wanted_metrics(&self) -> Option<crate::metrics::MetricsSpec> {
        let client = self
            .cluster
            .client
            .clone()
            .filter(|_| self.cluster.live())?;
        let kind = self
            .resources
            .resource
            .as_ref()
            .filter(|r| r.group.is_empty() && self.tab == Screen::Resources && !self.graph_active())
            .map(|r| r.kind.as_str());
        let pods = match &self.resources.containers {
            Some(of) if self.tab == Screen::Resources => Some(Some(of.namespace.clone())),
            _ => (kind == Some("Pod")).then(|| self.namespace.clone()),
        };
        let nodes = self.tab == Screen::Overview || kind == Some("Node");
        if pods.is_none() && !nodes {
            return None;
        }
        Some(crate::metrics::MetricsSpec {
            generation: self.cluster.generation,
            client,
            pods,
            nodes,
            every: Duration::from_secs(self.config.ui.metrics_secs.max(1)),
        })
    }

    /// Poll the metrics what is on screen shows, and stop when nothing does.
    fn sync_metrics(&mut self) -> Update<Msg> {
        let wanted = self.wanted_metrics();
        let identity = wanted.as_ref().map(crate::metrics::MetricsSpec::identity);
        if identity == self.metrics_feed {
            return Update::none();
        }
        self.metrics_feed.clone_from(&identity);
        wanted.map_or_else(
            || {
                Update::none().cancel_subscription(bmux_tui_runtime::SubscriptionKey::new(
                    crate::metrics::METRICS,
                ))
            },
            |spec| Update::none().with_subscription(crate::metrics::subscribe(spec)),
        )
    }

    /// Metrics arrived.
    pub fn on_metrics(&mut self, update: crate::metrics::MetricsUpdate) -> Update<Msg> {
        if self.metrics_feed.as_deref() != Some(update.identity.as_str()) {
            return Update::none();
        }
        let history = self.config.ui.metrics_history;
        let now = self.now();
        self.metrics.apply(update, history, now);
        self.refresh_usage();
        if self.resources.sort.as_ref().is_some_and(|s| {
            crate::metrics::Metric::PODS
                .iter()
                .chain(&crate::metrics::Metric::NODES)
                .any(|m| m.name() == s.column)
        }) {
            self.refilter_resources(true);
        }
        Update::redraw()
    }

    /// Rebuild each row's usage (after the table or the metrics changed).
    pub fn refresh_usage(&mut self) {
        let usage = match (&self.resources.table, &self.resources.resource) {
            (Some(table), Some(resource))
                if !crate::metrics::columns_for(&resource.group, &resource.kind).is_empty()
                    && self.metrics_shown(resource) =>
            {
                crate::metrics::row_usage(&table.rows, &resource.kind, &self.metrics)
            }
            _ => Vec::new(),
        };
        self.resources.usage = usage;
    }

    /// Whether metrics are had for a table of `resource`.
    fn metrics_shown(&self, resource: &ApiResource) -> bool {
        match resource.kind.as_str() {
            "Pod" | crate::containers::KIND => self.metrics.pods.is_some(),
            "Node" => self.metrics.nodes.is_some(),
            _ => false,
        }
    }

    /// Subscribe the feeds the screen needs and cancel the rest.
    pub fn sync_feeds(&mut self) -> Update<Msg> {
        let wanted = self.wanted_feeds();
        let mut update = self.sync_metrics();
        for feed in Feed::ALL {
            let spec = wanted.iter().find(|s| s.feed == feed);
            match (spec, self.feeds.get(&feed)) {
                (Some(spec), Some(identity)) if *identity == spec.identity() => {}
                (Some(spec), _) => {
                    self.feeds.insert(feed, spec.identity());
                    match feed {
                        Feed::Table => self.resources.status = Some(FeedStatus::Listing),
                        Feed::Events => self.events.status = Some(FeedStatus::Listing),
                        Feed::Graph => self.resources.graph.status = Some(FeedStatus::Listing),
                        Feed::Overview => self.overview.status = Some(FeedStatus::Listing),
                        Feed::Namespaces | Feed::Argo => {}
                    }
                    update = update.with_subscription(source::subscribe(spec.clone()));
                }
                (None, Some(_)) => {
                    self.feeds.remove(&feed);
                    update = update.cancel_subscription(source::cancel(feed));
                }
                (None, None) => {}
            }
        }
        update
    }

    /// Cancel every feed.
    fn stop_feeds(&mut self) -> Update<Msg> {
        let mut update = Update::none();
        if self.metrics_feed.take().is_some() {
            update = update.cancel_subscription(bmux_tui_runtime::SubscriptionKey::new(
                crate::metrics::METRICS,
            ));
        }
        for feed in std::mem::take(&mut self.feeds).into_keys() {
            update = update.cancel_subscription(source::cancel(feed));
        }
        update
    }

    /// A feed has news.
    pub fn on_feed(&mut self, mut update: FeedUpdate) -> Update<Msg> {
        if self.feeds.get(&update.feed) != Some(&update.identity) {
            return Update::none();
        }
        if let Some(sign_in) = update.sign_in.take() {
            return self.note_sign_in(&sign_in).merge(self.on_feed_news(update));
        }
        self.on_feed_news(update)
    }

    /// A current feed's news.
    fn on_feed_news(&mut self, update: FeedUpdate) -> Update<Msg> {
        match update.feed {
            Feed::Table => {
                self.resources.status = Some(update.status);
                if let Some(Snapshot::Table(table)) = update.snapshot {
                    // Argo's kinds get b9s's columns.
                    let table = self
                        .resources
                        .resource
                        .as_ref()
                        .and_then(|r| crate::argo::decorate(r, &table, self.now()))
                        .unwrap_or(table);
                    self.resources.table = Some(table);
                    self.refresh_view();
                    self.refresh_argo_cells();
                    self.fill_release_cells();
                    self.resources.facts.table += 1;
                    self.resources.fetched = Some(update.at);
                    self.prune_marks();
                    self.refresh_usage();
                    self.refilter_resources(true);
                }
                return self.sync_detail().merge(Update::redraw());
            }
            Feed::Namespaces => {
                if let Some(Snapshot::Table(table)) = update.snapshot {
                    let name = table.column_index("Name");
                    let mut names: Vec<String> =
                        table.rows.iter().map(|r| row_name(r, name)).collect();
                    names.sort();
                    self.namespaces = names;
                }
            }
            Feed::Argo => {
                match (update.snapshot, update.status) {
                    (Some(Snapshot::Objects(apps)), _) => {
                        return self.on_argo_apps(apps).merge(Update::redraw());
                    }
                    (None, FeedStatus::Failed(why) | FeedStatus::Reconnecting(why)) => {
                        self.on_argo_problem(why);
                    }
                    _ => {}
                }
                return Update::none();
            }
            Feed::Events => {
                self.events.status = Some(update.status);
                if let Some(Snapshot::Objects(mut items)) = update.snapshot {
                    newest_first(&mut items);
                    self.events.items = items;
                    self.events.fetched = Some(update.at);
                    self.refilter_events(true);
                }
            }
            Feed::Overview => {
                self.overview.status = Some(update.status);
                if let Some(Snapshot::Overview(summary)) = update.snapshot {
                    self.on_summary(summary, update.at);
                }
            }
            Feed::Graph => {
                let view = &mut self.resources.graph;
                view.status = Some(update.status);
                if let Some(Snapshot::Graph(snapshot)) = update.snapshot {
                    view.graph = Some(snapshot.graph);
                    view.hidden = snapshot.hidden;
                    return self
                        .sync_graph()
                        .merge(self.sync_detail())
                        .merge(Update::redraw());
                }
            }
        }
        Update::redraw()
    }

    /// Refresh: list again now (reconnect after an error).
    pub fn refresh(&mut self) -> Update<Msg> {
        match self.cluster.reach {
            Reach::Idle if self.context_name.is_none() => {
                self.toast(Tone::Warning, "No kubeconfig context to connect to");
                Update::redraw()
            }
            Reach::Idle | Reach::Error(_) => self.connect(),
            Reach::Connecting => Update::none(),
            Reach::Live => {
                let cancel = self.stop_feeds();
                self.resources.detail.key = None;
                cancel
                    .merge(self.sync_feeds())
                    .merge(self.sync_detail())
                    .merge(Update::redraw())
            }
        }
    }

    // -- Kind, namespace ----------------------------------------------------

    /// Show the kind `name` means.
    pub fn show_kind(&mut self, name: &str) -> Update<Msg> {
        let Some(resource) = self.cluster.find(name, &self.config.aliases).cloned() else {
            self.toast(Tone::Warning, format!("No kind `{name}` here"));
            return Update::redraw();
        };
        let to_tab = self.open_target(crate::state::Target::Screen(Screen::Resources));
        if self.resources.resource.as_ref() != Some(&resource) {
            self.resources.kind = self.kind_name(&resource);
            self.resources.resource = Some(resource);
            self.clear_table();
        }
        self.focus = crate::state::Focus::List;
        to_tab
            .merge(self.sync_feeds())
            .merge(self.sync_graph())
            .merge(Update::redraw())
    }

    /// How a kind is named so that it finds itself again (`pods`, or
    /// `events.events.k8s.io` when another group's `events` wins).
    #[must_use]
    pub fn kind_name(&self, resource: &ApiResource) -> String {
        let plain = self.cluster.find(&resource.plural, &BTreeMap::new());
        if plain == Some(resource) || resource.group.is_empty() {
            resource.plural.clone()
        } else {
            format!("{}.{}", resource.plural, resource.group)
        }
    }

    /// Forget the table (a new kind or namespace).
    pub(crate) fn clear_table(&mut self) {
        let r = &mut self.resources;
        r.table = None;
        r.status = None;
        r.fetched = None;
        r.visible.clear();
        r.sort = None;
        r.list.rows.selected = 0;
        r.marks.clear();
        r.anchor = None;
        r.only_marked = false;
        r.mark_drag = None;
        r.usage.clear();
        r.facts.table += 1;
        let tab = r.detail.tab;
        r.detail = Detail {
            tab,
            ..Detail::default()
        };
    }

    /// Show `namespace` (`None`: every namespace).
    pub fn set_namespace(&mut self, namespace: Option<String>) -> Update<Msg> {
        self.namespace_chosen = true;
        if namespace == self.namespace {
            return Update::none();
        }
        self.namespace = namespace;
        self.assistant_env_changed();
        self.clear_table();
        self.resources.graph.forget_graph();
        self.events.items.clear();
        self.events.visible.clear();
        self.events.status = None;
        self.events.list.rows.selected = 0;
        self.overview.summary = None;
        self.overview.visible.clear();
        self.overview.status = None;
        self.overview.fetched = None;
        self.metrics.pods = None;
        self.sync_feeds().merge(Update::redraw())
    }

    /// The namespace sidebar's entries: every namespace (`None`), then each.
    #[must_use]
    pub fn sidebar_items(&self) -> Vec<Option<String>> {
        std::iter::once(None)
            .chain(self.namespaces.iter().cloned().map(Some))
            .collect()
    }

    // -- Rows -----------------------------------------------------------------

    /// `text` parsed as a filter for `screen`, its `@label` references
    /// expanded with this context's saved filters.
    #[must_use]
    pub fn parse_filter(&self, screen: b9s_config::FilterScreen, text: &str) -> filter::Filter {
        let favorites = self.favorites(screen);
        let lookup = |label: &str| {
            favorites
                .iter()
                .find(|f| f.label == label)
                .map(|f| f.filter.clone())
        };
        let scope = match screen {
            b9s_config::FilterScreen::Resources => filter::Scope::Resources,
            b9s_config::FilterScreen::Events => filter::Scope::Events,
        };
        filter::parse(text, scope, &lookup)
    }

    /// The resource filter, parsed.
    #[must_use]
    pub fn resource_filter(&self) -> filter::Filter {
        self.parse_filter(
            b9s_config::FilterScreen::Resources,
            self.resources.list.filter.value(),
        )
    }

    /// The events filter, parsed.
    #[must_use]
    pub fn events_filter(&self) -> filter::Filter {
        self.parse_filter(
            b9s_config::FilterScreen::Events,
            self.events.list.filter.value(),
        )
    }

    /// The table rows `filter` matches (indices, in table order), from
    /// the facts cache when it holds this snapshot.
    #[must_use]
    pub fn resource_matches(&self, filter: &filter::Filter) -> Vec<usize> {
        let Some(table) = &self.resources.table else {
            return Vec::new();
        };
        if filter.is_empty() {
            return (0..table.rows.len()).collect();
        }
        let now = self.now().unix_seconds();
        let cache = &self.resources.facts;
        if cache.built == Some(cache.table) && cache.rows.len() == table.rows.len() {
            return cache
                .rows
                .iter()
                .enumerate()
                .filter(|(_, f)| filter.matches(&f.facts(now)))
                .map(|(i, _)| i)
                .collect();
        }
        let columns = Columns::of(table);
        table
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| filter.matches(&RowFacts::of(row, columns).facts(now)))
            .map(|(i, _)| i)
            .collect()
    }

    /// The rows the resource filter matches, cached by (snapshot, filter,
    /// second): re-sorting, marking or a repeated refilter reuse it.
    fn cached_matches(&mut self, filter: &filter::Filter) -> Vec<usize> {
        let Some(table) = &self.resources.table else {
            return Vec::new();
        };
        if filter.is_empty() {
            return (0..table.rows.len()).collect();
        }
        let now = self.now().unix_seconds();
        let seq = self.resources.facts.table;
        if let Some((s, clauses, at, rows)) = &self.resources.facts.matched
            && *s == seq
            && *clauses == filter.clauses
            && *at == now
        {
            return rows.clone();
        }
        if self.resources.facts.built != Some(seq) {
            let columns = Columns::of(table);
            let rows = table
                .rows
                .iter()
                .map(|r| RowFacts::of(r, columns))
                .collect();
            let cache = &mut self.resources.facts;
            cache.rows = rows;
            cache.built = Some(seq);
        }
        let matched = self.resource_matches(filter);
        self.resources.facts.matched = Some((seq, filter.clauses.clone(), now, matched.clone()));
        matched
    }

    /// The filter helper's values for the table (`ns`, `status`, `node`,
    /// `label`), read once per snapshot.
    pub(crate) fn resource_values(&mut self) -> Values {
        let seq = self.resources.facts.table;
        if let Some((s, values)) = &self.resources.facts.values
            && *s == seq
        {
            return std::sync::Arc::clone(values);
        }
        let mut src = crate::suggest::Sources::default();
        if let Some(table) = &self.resources.table {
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
                if let Some(labels) = row
                    .object
                    .as_ref()
                    .and_then(|o| o.pointer("/metadata/labels"))
                    .and_then(serde_json::Value::as_object)
                {
                    for (k, v) in labels {
                        src.add("label", &format!("{k}={}", v.as_str().unwrap_or_default()));
                    }
                }
            }
        }
        let values = src.values;
        self.resources.facts.values = Some((seq, std::sync::Arc::clone(&values)));
        values
    }

    /// The events `filter` matches (indices into the events listed).
    #[must_use]
    pub fn event_matches(&self, filter: &filter::Filter) -> Vec<usize> {
        let now = self.now();
        let mut out = Vec::new();
        for (i, e) in self.events.items.iter().enumerate() {
            let facts = Facts {
                name: e.str_at("/involvedObject/name").unwrap_or_default(),
                namespace: e.namespace(),
                kind_of_event: e.str_at("/type"),
                reason: e.str_at("/reason"),
                object_kind: e.str_at("/involvedObject/kind"),
                object_name: e.str_at("/involvedObject/name"),
                message: Some(e.str_at("/message").unwrap_or_default()),
                age: event_time(e).map(|t| t.seconds_until(now)),
                ..Facts::default()
            };
            if filter.matches(&facts) {
                out.push(i);
            }
        }
        out
    }

    /// The columns shown, in order.
    #[must_use]
    pub fn columns(&self) -> Vec<Column> {
        let Some(table) = &self.resources.table else {
            return Vec::new();
        };
        if let Some(view) = &self.resources.columns_view {
            return self.view_columns(view, table);
        }
        let mut out = Vec::new();
        let namespaced = self
            .resources
            .resource
            .as_ref()
            .is_none_or(|r| r.namespaced);
        if self.namespace.is_none() && namespaced {
            out.push(Column::Namespace);
        }
        out.extend(
            table
                .column_definitions
                .iter()
                .enumerate()
                .filter(|(_, c)| self.resources.wide || c.priority == 0)
                .map(|(i, _)| Column::Cell(i)),
        );
        // b9s's metrics columns go before Age (else last), as k9s has them.
        if !self.resources.usage.is_empty()
            && let Some(resource) = &self.resources.resource
        {
            let metrics = crate::metrics::columns_for(&resource.group, &resource.kind);
            let at = out
                .iter()
                .position(|c| {
                    matches!(c, Column::Cell(i)
                        if table.column_definitions[*i].name.eq_ignore_ascii_case("Age"))
                })
                .unwrap_or(out.len());
            out.splice(at..at, metrics.iter().map(|m| Column::Metric(*m)));
        }
        // The Argo CD app managing a row's object, before Age.
        if !self.resources.argo_cells.is_empty() {
            let at = out
                .iter()
                .position(|c| {
                    matches!(c, Column::Cell(i)
                        if table.column_definitions[*i].name.eq_ignore_ascii_case("Age"))
                })
                .unwrap_or(out.len());
            out.insert(at, Column::Argo);
        }
        out
    }

    /// A column's header.
    #[must_use]
    pub fn column_name(&self, column: Column) -> String {
        match column {
            Column::Namespace => "Namespace".to_owned(),
            Column::Metric(metric) => metric.name().to_owned(),
            Column::Argo => "Argo".to_owned(),
            Column::Custom(i) => self
                .resources
                .columns_view
                .as_ref()
                .and_then(|v| v.columns.get(i))
                .map_or_default(|c| c.spec.header.clone()),
            Column::Cell(i) => self
                .resources
                .table
                .as_ref()
                .and_then(|t| t.column_definitions.get(i))
                .map_or_default(|c| c.name.clone()),
        }
    }

    /// A row's text in a column (`index`: the row's index in the table,
    /// for b9s's own columns).
    #[must_use]
    pub fn cell(&self, index: usize, row: &TableRow, column: Column) -> String {
        match column {
            Column::Namespace => row.namespace().unwrap_or_default().to_owned(),
            Column::Cell(i) => row.cell_text(i),
            Column::Metric(metric) => self
                .resources
                .usage
                .get(index)
                .map_or_else(String::new, |u| u.text(metric)),
            Column::Custom(i) => self.custom_cell(row, i),
            Column::Argo => self
                .resources
                .argo_cells
                .get(index)
                .cloned()
                .flatten()
                .unwrap_or_default(),
        }
    }

    /// A view's `JSONPath` column for `row` (a Secret's values masked).
    #[must_use]
    pub fn custom_cell(&self, row: &TableRow, i: usize) -> String {
        let secret = self
            .resources
            .resource
            .as_ref()
            .is_some_and(|r| crate::writes::is(r, "", "Secret"));
        self.resources
            .columns_view
            .as_ref()
            .and_then(|v| v.columns.get(i))
            .and_then(|c| c.path.as_ref())
            .map_or_else(String::new, |path| {
                crate::views::path_text(path, row, secret)
            })
    }

    /// The selected row.
    #[must_use]
    pub fn selected_row(&self) -> Option<&TableRow> {
        let index = *self
            .resources
            .visible
            .get(self.resources.list.rows.selected)?;
        self.resources.table.as_ref()?.rows.get(index)
    }

    /// The selected row's name.
    #[must_use]
    pub fn selected_row_name(&self) -> Option<String> {
        let name = self.resources.table.as_ref()?.column_index("Name");
        self.selected_row().map(|r| row_name(r, name))
    }

    /// The selected event.
    #[must_use]
    pub fn selected_event(&self) -> Option<&Object> {
        let index = *self.events.visible.get(self.events.list.rows.selected)?;
        self.events.items.get(index)
    }

    /// Filter and sort the table again, keeping the selected row (when
    /// `keep`) or a row a restored session asked for.
    pub fn refilter_resources(&mut self, keep: bool) {
        let Some(table) = &self.resources.table else {
            self.resources.visible.clear();
            return;
        };
        let columns = Columns::of(table);
        let wanted = self
            .resources
            .restore
            .clone()
            .or_else(|| keep.then(|| self.selected_row_name()).flatten());
        let filter = self.resource_filter();
        let mut visible = self.cached_matches(&filter);
        let Some(table) = &self.resources.table else {
            return;
        };
        if self.resources.only_marked {
            let marks = &self.resources.marks;
            visible.retain(|i| marks.contains(&mark_key(&table.rows[*i], columns.name)));
        }
        if let Some(sort) = self.resources.sort.clone() {
            let column = self
                .columns()
                .into_iter()
                .find(|c| self.column_name(*c) == sort.column);
            // A Helm release's Updated is its latest revision's time.
            let age = sort.column.eq_ignore_ascii_case("Age")
                || (sort.column == "Updated"
                    && self
                        .resources
                        .resource
                        .as_ref()
                        .is_some_and(b9s_kube::models::helm::is_release));
            if let Some(column) = column {
                // Each row's key once (not two cells per comparison).
                let rows = &table.rows;
                let usage = &self.resources.usage;
                let numeric = self.column_spec(column).is_some_and(|s| s.numeric);
                let key = |i: usize| -> SortKey {
                    if let Column::Metric(metric) = column {
                        return SortKey::Number(usage.get(i).and_then(|u| u.value(metric)));
                    }
                    if numeric {
                        return SortKey::Number(filter::leading_number(
                            &self.cell(i, &rows[i], column),
                        ));
                    }
                    if age {
                        return SortKey::Number(
                            rows[i]
                                .object
                                .as_ref()
                                .and_then(Object::creation_timestamp)
                                .map(|t| -t.unix_seconds()),
                        );
                    }
                    SortKey::Text(self.cell(i, &rows[i], column))
                };
                let mut keyed: Vec<(SortKey, usize)> =
                    visible.iter().map(|i| (key(*i), *i)).collect();
                keyed.sort_by(|(a, _), (b, _)| {
                    let order = a.cmp_key(b);
                    if sort.descending {
                        order.reverse()
                    } else {
                        order
                    }
                });
                visible = keyed.into_iter().map(|(_, i)| i).collect();
            }
        }
        let position = wanted.as_ref().and_then(|name| {
            visible
                .iter()
                .position(|i| row_name(&table.rows[*i], columns.name) == *name)
        });
        self.resources.problems = filter.problems;
        self.resources.visible = visible;
        self.resources.facts.visible += 1;
        if self.resources.restore.is_some() {
            self.resources.restore = None;
        }
        let len = self.resources.visible.len();
        let rows = self.viewport_rows;
        match position {
            Some(at) => self.resources.list.rows.select(at, len, rows),
            None if keep => self.resources.list.rows.clamp(len, rows),
            None => self.resources.list.rows.select(0, len, rows),
        }
    }

    /// Filter the events again.
    pub fn refilter_events(&mut self, keep: bool) {
        let filter = self.events_filter();
        let selected = keep
            .then(|| {
                self.selected_event()
                    .and_then(Object::uid)
                    .map(str::to_owned)
            })
            .flatten();
        let visible = self.event_matches(&filter);
        let position = selected.and_then(|uid| {
            visible
                .iter()
                .position(|i| self.events.items[*i].uid() == Some(uid.as_str()))
        });
        self.events.problems = filter.problems;
        self.events.visible = visible;
        let len = self.events.visible.len();
        let rows = self.viewport_rows;
        match position {
            Some(at) => self.events.list.rows.select(at, len, rows),
            None if keep => self.events.list.rows.clamp(len, rows),
            None => self.events.list.rows.select(0, len, rows),
        }
    }

    // -- Sorting, columns -----------------------------------------------------

    /// Sort by the next column (ascending).
    pub fn sort_next(&mut self, step: isize) -> Update<Msg> {
        let names: Vec<String> = self
            .columns()
            .into_iter()
            .map(|c| self.column_name(c))
            .collect();
        if names.is_empty() {
            return Update::none();
        }
        let at = self
            .resources
            .sort
            .as_ref()
            .and_then(|s| names.iter().position(|n| *n == s.column));
        let len = isize::try_from(names.len()).unwrap_or(1);
        let next = at.map_or(0, |i| {
            usize::try_from((isize::try_from(i).unwrap_or(0) + step).rem_euclid(len)).unwrap_or(0)
        });
        self.sort_by(&names[next].clone(), Some(false))
    }

    /// Sort by `column`; `descending: None` flips it when it is already the
    /// sort.
    pub fn sort_by(&mut self, column: &str, descending: Option<bool>) -> Update<Msg> {
        let flipped = self
            .resources
            .sort
            .as_ref()
            .filter(|s| s.column == column)
            .is_some_and(|s| !s.descending);
        self.resources.sort = Some(Sort {
            column: column.to_owned(),
            descending: descending.unwrap_or(flipped),
        });
        self.refilter_resources(true);
        Update::redraw()
    }

    /// Reverse the sort (by the first column when there is none).
    pub fn sort_reverse(&mut self) -> Update<Msg> {
        if let Some(sort) = self.resources.sort.clone() {
            return self.sort_by(&sort.column, Some(!sort.descending));
        }
        let first = self.columns().first().map(|c| self.column_name(*c));
        first.map_or_else(Update::none, |name| self.sort_by(&name, Some(true)))
    }

    /// Show every column, or the default ones.
    pub fn toggle_wide(&mut self) -> Update<Msg> {
        self.resources.wide = !self.resources.wide;
        self.toast(
            Tone::Info,
            if self.resources.wide {
                "Every column (wide)"
            } else {
                "Default columns"
            },
        );
        Update::redraw()
    }

    // -- Detail ---------------------------------------------------------------

    /// What the detail shows: the graph's selection in the graph, else the
    /// table's cursor.
    #[must_use]
    pub fn detail_target(&self) -> Option<DetailTarget> {
        if self.graph_active() {
            let node = self.selected_node()?;
            let gk = &node.key.group_kind;
            let resource = self
                .cluster
                .resources
                .iter()
                .find(|r| r.group == gk.group && r.kind == gk.kind && r.supports("get"))?
                .clone();
            return Some(DetailTarget {
                key: node.uid.clone().unwrap_or_else(|| node.key.to_string()),
                resource,
                namespace: node.namespace().map(str::to_owned),
                name: node.name().to_owned(),
                uid: node.uid.clone(),
                title: node.label(),
            });
        }
        let row = self.selected_row()?;
        let name_column = self
            .resources
            .table
            .as_ref()
            .and_then(|t| t.column_index("Name"));
        let name = row_name(row, name_column);
        let mut resource = self.resources.resource.clone()?;
        // A container's detail is its pod.
        if crate::containers::is_containers(&resource) {
            let object = row.object.as_ref()?;
            let (pod, uid) = crate::containers::pod_of(object)?;
            return Some(DetailTarget {
                key: row_key(row, name_column),
                resource: self
                    .cluster
                    .resources
                    .iter()
                    .find(|r| crate::streams::is_pod(r))?
                    .clone(),
                namespace: row.namespace().map(str::to_owned),
                uid: uid.map(str::to_owned),
                title: format!("{pod} · {name}"),
                name: pod.to_owned(),
            });
        }
        // A workload's detail is the object's own.
        if crate::workloads::is_workloads(&resource) {
            resource = row
                .object
                .as_ref()
                .and_then(|o| crate::workloads::row_resource(&self.cluster.resources, o))?;
        }
        // An `:rbac` row's detail is its role.
        if crate::rbac_ui::is_rules(&resource) {
            resource = row
                .object
                .as_ref()
                .and_then(|o| crate::rbac_ui::role_resource(&self.cluster.resources, o))?;
        }
        Some(DetailTarget {
            key: row_key(row, name_column),
            resource,
            namespace: row.namespace().map(str::to_owned),
            uid: row.object.as_ref().and_then(Object::uid).map(str::to_owned),
            title: name.clone(),
            name,
        })
    }

    /// Load the selected object's detail when the selection changed.
    pub fn sync_detail(&mut self) -> Update<Msg> {
        if self.tab != Screen::Resources || !self.pane_open(PaneId::ResourceDetail) {
            return Update::none();
        }
        let Some(target) = self.detail_target() else {
            if self.resources.detail.key.is_some() {
                let tab = self.resources.detail.tab;
                self.resources.detail = Detail {
                    tab,
                    ..Detail::default()
                };
                return self.follow_logs_soon();
            }
            return Update::none();
        };
        if self.resources.detail.key.as_deref() == Some(target.key.as_str()) {
            return Update::none();
        }
        self.hide_secret();
        let detail = &mut self.resources.detail;
        detail.key = Some(target.key.clone());
        detail.object = Loadable::Loading;
        detail.yaml.clear();
        detail.events = Loadable::Idle;
        detail.release = Loadable::Idle;
        detail.related = Loadable::Idle;
        detail.argo_cursor = 0;
        detail.argo_marks.clear();
        detail.scroll = 0;
        if b9s_kube::models::helm::is_release(&target.resource) {
            let Some((key, release)) = self.release_target() else {
                return Update::none();
            };
            return self.fetch_release(key, release, crate::helm::Purpose::Detail);
        }
        let mut update = self.fetch_object(&target).merge(self.follow_logs_soon());
        if self.resources.detail.tab == DetailTab::Events {
            update = update.merge(self.fetch_object_events());
        }
        // A rollout's analysis runs, an ApplicationSet's apps.
        if (self.detail_tab() == DetailTab::RolloutAnalysis
            && crate::argo::is(&target.resource, b9s_kube::models::rollouts::ROLLOUT))
            || crate::argo::is(&target.resource, b9s_kube::models::argo::APPLICATION_SET)
        {
            update = update.merge(self.fetch_argo_related());
        }
        update
    }

    /// Fetch the selected object whole.
    fn fetch_object(&self, target: &DetailTarget) -> Update<Msg> {
        let Some(client) = self.cluster.client.clone() else {
            return Update::none();
        };
        let DetailTarget {
            key,
            resource,
            namespace,
            name,
            ..
        } = target.clone();
        Update::none().with_command(Command::replace(
            CommandKey::new(DETAIL_OBJECT),
            async move {
                switchy_async::time::sleep(DETAIL_DEBOUNCE).await;
                let result = client
                    .get(&resource, namespace.as_deref(), &name)
                    .await
                    .map(Box::new)
                    .map_err(|e| e.to_string());
                Some(Msg::Object { key, result })
            },
        ))
    }

    /// Fetch the selected object's events.
    fn fetch_object_events(&mut self) -> Update<Msg> {
        self.resources.detail.events = Loadable::Loading;
        let (Some(client), Some(events), Some(target)) = (
            self.cluster.client.clone(),
            self.cluster.find("events", &BTreeMap::new()).cloned(),
            self.detail_target(),
        ) else {
            return Update::none();
        };
        let Some(uid) = target.uid else {
            self.resources.detail.events = Loadable::Failed("the object has no uid".to_owned());
            return Update::none();
        };
        let (key, namespace) = (target.key, target.namespace);
        Update::none().with_command(Command::replace(
            CommandKey::new(DETAIL_EVENTS),
            async move {
                let selector = format!("involvedObject.uid={uid}");
                let result = client
                    .list(&events, namespace.as_deref(), None, Some(&selector))
                    .await
                    .map_err(|e| e.to_string());
                Some(Msg::ObjectEvents { key, result })
            },
        ))
    }

    /// The selected object arrived.
    pub fn on_object(&mut self, key: &str, result: Result<Box<Object>, String>) -> Update<Msg> {
        if self.resources.detail.key.as_deref() != Some(key) {
            return Update::none();
        }
        self.resources.detail.object = match result {
            Ok(object) => {
                self.resources.detail.yaml = yaml_lines_with(&object, self.secret_revealed());
                Loadable::Ready(*object)
            }
            Err(e) => Loadable::Failed(e),
        };
        Update::redraw()
    }

    /// The selected object's events arrived.
    pub fn on_object_events(
        &mut self,
        key: &str,
        result: Result<Vec<Object>, String>,
    ) -> Update<Msg> {
        if self.resources.detail.key.as_deref() != Some(key) {
            return Update::none();
        }
        self.resources.detail.events = match result {
            Ok(mut events) => {
                newest_first(&mut events);
                Loadable::Ready(events)
            }
            Err(e) => Loadable::Failed(e),
        };
        Update::redraw()
    }

    /// The detail's tabs for what it shows: Logs for pods and what runs or
    /// selects pods, Shell for pods.
    #[must_use]
    pub fn detail_tabs(&self) -> Vec<DetailTab> {
        let resource = self.detail_target().map(|t| t.resource);
        if resource
            .as_ref()
            .is_some_and(b9s_kube::models::helm::is_release)
        {
            return DetailTab::RELEASE.to_vec();
        }
        if let Some(tabs) = resource.as_ref().and_then(Self::argo_tabs) {
            return tabs;
        }
        DetailTab::ALL
            .into_iter()
            .filter(|tab| match tab {
                DetailTab::Logs => resource.as_ref().is_some_and(crate::streams::has_pods),
                DetailTab::Shell => resource.as_ref().is_some_and(crate::streams::is_pod),
                _ => true,
            })
            .collect()
    }

    /// The tab the detail shows: the one chosen, or Describe where that
    /// one does not apply (Shell on a deployment).
    #[must_use]
    pub fn detail_tab(&self) -> DetailTab {
        let tab = self.resources.detail.tab;
        if tab != DetailTab::Describe && !self.detail_tabs().contains(&tab) {
            DetailTab::Describe
        } else {
            tab
        }
    }

    /// Show a detail tab (opening and focusing the detail): Logs streams
    /// what is selected now, Shell shows the pod's session (or which keys
    /// open one).
    pub fn show_detail(&mut self, tab: DetailTab) -> Update<Msg> {
        let update = self.set_detail_tab(tab);
        if tab == DetailTab::Logs {
            return update.merge(self.follow_logs());
        }
        update
    }

    /// Switch the detail to `tab`, opening and focusing it; leaving the
    /// Logs tab stops its stream.
    pub fn set_detail_tab(&mut self, tab: DetailTab) -> Update<Msg> {
        if self.tab != Screen::Resources {
            return Update::none();
        }
        if self.panes.closed.remove(&PaneId::ResourceDetail) {
            self.panes.save();
        }
        let changed = self.resources.detail.tab != tab;
        let mut update = if changed && self.resources.detail.tab == DetailTab::Logs {
            self.close_logs_in(crate::logs::LogsSlot::Tab)
        } else {
            Update::none()
        };
        self.resources.detail.tab = tab;
        if changed {
            self.resources.detail.scroll = 0;
        }
        self.focus = crate::state::Focus::Detail;
        update = update.merge(self.sync_detail());
        if tab == DetailTab::Events && self.resources.detail.events == Loadable::Idle {
            update = update.merge(self.fetch_object_events());
        }
        update.merge(Update::redraw())
    }
}
