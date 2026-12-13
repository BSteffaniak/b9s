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

/// Compare two cells: numbers as numbers, the rest as text.
fn compare_cells(a: &str, b: &str) -> Ordering {
    match (a.trim().parse::<f64>(), b.trim().parse::<f64>()) {
        (Ok(x), Ok(y)) => x.partial_cmp(&y).unwrap_or(Ordering::Equal),
        _ => match (filter::leading_number(a), filter::leading_number(b)) {
            (Some(x), Some(y)) if a.starts_with(|c: char| c.is_ascii_digit()) => x.cmp(&y),
            _ => a.to_ascii_lowercase().cmp(&b.to_ascii_lowercase()),
        },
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
        cancel
            .merge(Update::redraw())
            .with_command(Command::replace(CommandKey::new(CONNECT), async move {
                Some(crate::cluster::connect(context, generation).await)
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
                self.cluster.reach = Reach::Error(error);
                return Update::redraw();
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
        self.cluster.reach = Reach::Live;
        self.resolve_kind();
        self.sync_feeds().merge(Update::redraw())
    }

    /// Find the kind asked for among the discovered ones (pods when it is
    /// not there).
    fn resolve_kind(&mut self) {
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
        streams.merge(self.connect())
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
        };
        let none = BTreeMap::new();
        let mut out = Vec::new();
        if self.tab == Screen::Resources
            && let Some(resource) = self.resources.resource.clone()
        {
            out.push(spec(Feed::Table, resource, self.namespace.clone()));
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
        out
    }

    /// Subscribe the feeds the screen needs and cancel the rest.
    pub fn sync_feeds(&mut self) -> Update<Msg> {
        let wanted = self.wanted_feeds();
        let mut update = Update::none();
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
                        Feed::Namespaces => {}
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
        for feed in std::mem::take(&mut self.feeds).into_keys() {
            update = update.cancel_subscription(source::cancel(feed));
        }
        update
    }

    /// A feed has news.
    pub fn on_feed(&mut self, update: FeedUpdate) -> Update<Msg> {
        if self.feeds.get(&update.feed) != Some(&update.identity) {
            return Update::none();
        }
        match update.feed {
            Feed::Table => {
                self.resources.status = Some(update.status);
                if let Some(Snapshot::Table(table)) = update.snapshot {
                    self.resources.table = Some(table);
                    self.resources.fetched = Some(update.at);
                    self.prune_marks();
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
            Feed::Events => {
                self.events.status = Some(update.status);
                if let Some(Snapshot::Objects(mut items)) = update.snapshot {
                    newest_first(&mut items);
                    self.events.items = items;
                    self.events.fetched = Some(update.at);
                    self.refilter_events(true);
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
    fn clear_table(&mut self) {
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
        self.clear_table();
        self.resources.graph.forget_graph();
        self.events.items.clear();
        self.events.visible.clear();
        self.events.status = None;
        self.events.list.rows.selected = 0;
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

    /// The table rows `filter` matches (indices, in table order).
    #[must_use]
    pub fn resource_matches(&self, filter: &filter::Filter) -> Vec<usize> {
        let Some(table) = &self.resources.table else {
            return Vec::new();
        };
        let columns = Columns::of(table);
        let now = self.now();
        let empty = BTreeMap::new();
        let mut out = Vec::new();
        for (i, row) in table.rows.iter().enumerate() {
            if filter.is_empty() {
                out.push(i);
                continue;
            }
            let labels = row.object.as_ref().map(Object::labels);
            let name = row_name(row, columns.name);
            let status = columns.status.map(|c| row.cell_text(c));
            let node = columns.node.map(|c| row.cell_text(c));
            let facts = Facts {
                name: &name,
                namespace: row.namespace(),
                labels: Some(labels.as_ref().unwrap_or(&empty)),
                status: status.as_deref(),
                node: node.as_deref(),
                restarts: columns
                    .restarts
                    .and_then(|c| filter::leading_number(&row.cell_text(c))),
                age: row
                    .object
                    .as_ref()
                    .and_then(Object::creation_timestamp)
                    .map(|t| t.seconds_until(now)),
                ..Facts::default()
            };
            if filter.matches(&facts) {
                out.push(i);
            }
        }
        out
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
        out
    }

    /// A column's header.
    #[must_use]
    pub fn column_name(&self, column: Column) -> String {
        match column {
            Column::Namespace => "Namespace".to_owned(),
            Column::Cell(i) => self
                .resources
                .table
                .as_ref()
                .and_then(|t| t.column_definitions.get(i))
                .map_or_default(|c| c.name.clone()),
        }
    }

    /// A row's text in a column.
    #[must_use]
    pub fn cell(row: &TableRow, column: Column) -> String {
        match column {
            Column::Namespace => row.namespace().unwrap_or_default().to_owned(),
            Column::Cell(i) => row.cell_text(i),
        }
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
        let mut visible = self.resource_matches(&filter);
        if self.resources.only_marked {
            let marks = &self.resources.marks;
            visible.retain(|i| marks.contains(&mark_key(&table.rows[*i], columns.name)));
        }
        if let Some(sort) = self.resources.sort.clone() {
            let column = self
                .columns()
                .into_iter()
                .find(|c| self.column_name(*c) == sort.column);
            let age = sort.column.eq_ignore_ascii_case("Age");
            if let Some(column) = column {
                let rows = &table.rows;
                visible.sort_by(|a, b| {
                    let (ra, rb) = (&rows[*a], &rows[*b]);
                    let order = if age {
                        let created = |r: &TableRow| {
                            r.object
                                .as_ref()
                                .and_then(Object::creation_timestamp)
                                .map(|t| std::cmp::Reverse(t.unix_seconds()))
                        };
                        created(ra).cmp(&created(rb))
                    } else {
                        compare_cells(&Self::cell(ra, column), &Self::cell(rb, column))
                    };
                    if sort.descending {
                        order.reverse()
                    } else {
                        order
                    }
                });
            }
        }
        let position = wanted.as_ref().and_then(|name| {
            visible
                .iter()
                .position(|i| row_name(&table.rows[*i], columns.name) == *name)
        });
        self.resources.problems = filter.problems;
        self.resources.visible = visible;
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
        Some(DetailTarget {
            key: row_key(row, name_column),
            resource: self.resources.resource.clone()?,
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
        detail.scroll = 0;
        let mut update = self.fetch_object(&target);
        if self.resources.detail.tab == DetailTab::Events {
            update = update.merge(self.fetch_object_events());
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

    /// Show a detail tab (opening and focusing the detail).
    pub fn show_detail(&mut self, tab: DetailTab) -> Update<Msg> {
        if self.tab != Screen::Resources {
            return Update::none();
        }
        if self.panes.closed.remove(&PaneId::ResourceDetail) {
            self.panes.save();
        }
        let changed = self.resources.detail.tab != tab;
        self.resources.detail.tab = tab;
        if changed {
            self.resources.detail.scroll = 0;
        }
        self.focus = crate::state::Focus::Detail;
        let mut update = self.sync_detail();
        if tab == DetailTab::Events && self.resources.detail.events == Loadable::Idle {
            update = update.merge(self.fetch_object_events());
        }
        update.merge(Update::redraw())
    }
}
