//! Where the screens' lists come from: the one seam between the cluster and
//! the app's data.
//!
//! A screen asks for a [`Feed`] (the resource table, the namespaces, the
//! events) with a [`FeedSpec`]: which client, which kind, which namespace.
//! [`subscribe`] returns a runtime [`Subscription`] that keeps sending
//! [`FeedUpdate`]s, each a [`FeedStatus`] and, when there is new data, a
//! whole [`Snapshot`]. The app replaces what it shows with each snapshot and
//! never asks how it was produced.
//!
//! Each subscription runs a `b9s_kube` [`Reflector`] (list, then watch
//! with bookmarks, re-list on 410, reconnect with backoff) and turns its
//! coalesced snapshots into [`FeedUpdate`]s, its `Listing / Live /
//! Reconnecting / Failed` into [`FeedStatus`]. The app subscribes only what
//! is on screen, so a feed off screen stops its watch. The rest of the app
//! only sees [`FeedUpdate`]s: this module is the whole seam.
//!
//! The overview's feed ([`Feed::Overview`]) works the same way over the
//! kinds it reads, folding them into a summary instead of a graph.
//!
//! The graph's feed ([`Feed::Graph`]) runs one reflector per kind it
//! relates ([`GraphKind`]), lists them as whole objects (Secrets and
//! `ConfigMaps` as metadata only: their contents never reach the graph),
//! and combines their snapshots into one [`ResourceGraph`], rebuilt off the
//! UI thread at most every [`GRAPH_INTERVAL`]. A kind the server forbids
//! (403) or does not serve stops and is reported as hidden.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use b9s_graph::ResourceGraph;
use b9s_kube::models::{ApiResource, Object, Table, Timestamp};
use b9s_kube::{Client, Reflector, ReflectorParams, ReflectorStatus, ReflectorUpdate};
use bmux_tui_runtime::{Subscription, SubscriptionKey};

use crate::graph_view::HiddenKind;
use crate::msg::Msg;

/// A list the app keeps up to date.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Feed {
    /// The resources screen's table.
    Table,
    /// Namespaces (the sidebar and the namespace picker).
    Namespaces,
    /// The events screen.
    Events,
    /// Every kind the graph relates, combined into one graph.
    Graph,
    /// The kinds the overview reads, folded into one summary.
    Overview,
    /// Argo CD's Applications in every namespace (the `ARGO` column and
    /// write warnings).
    Argo,
}

impl Feed {
    /// Every feed.
    pub const ALL: [Self; 6] = [
        Self::Table,
        Self::Namespaces,
        Self::Events,
        Self::Graph,
        Self::Overview,
        Self::Argo,
    ];

    /// The feed's subscription key.
    #[must_use]
    pub fn key(self) -> SubscriptionKey {
        SubscriptionKey::new(match self {
            Self::Table => "feed-table",
            Self::Namespaces => "feed-namespaces",
            Self::Events => "feed-events",
            Self::Graph => "feed-graph",
            Self::Overview => "feed-overview",
            Self::Argo => "feed-argo",
        })
    }

    /// Whether the feed wants whole objects (events) or the server's table.
    const fn objects(self) -> bool {
        matches!(self, Self::Events | Self::Argo)
    }
}

/// What a feed lists.
#[derive(Debug, Clone)]
pub struct FeedSpec {
    /// Which feed.
    pub feed: Feed,
    /// The connection generation it belongs to.
    pub generation: u64,
    /// The client.
    pub client: Client,
    /// The kind.
    pub resource: ApiResource,
    /// The namespace (`None`: every namespace).
    pub namespace: Option<String>,
    /// The graph's (or the overview's, or a synthetic kind's) kinds
    /// ([`Feed::Graph`], [`Feed::Overview`] and synthetic tables only;
    /// `resource` is the first, or the synthetic kind).
    pub graph: Vec<GraphKind>,
    /// A synthetic kind ([`crate::synthetic`]): the table is folded from
    /// `graph`'s kinds.
    pub synthetic: Option<crate::synthetic::Synthetic>,
}

/// A kind the graph lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphKind {
    /// The kind.
    pub resource: ApiResource,
    /// List metadata only (Secrets and `ConfigMaps`: the graph needs their
    /// names and labels, never their contents).
    pub metadata_only: bool,
    /// Only objects matching this field selector (the overview's Warning
    /// events).
    pub field_selector: Option<String>,
    /// Only objects matching this label selector (Helm's storage,
    /// `owner=helm`).
    pub label_selector: Option<String>,
    /// Listed in every namespace, whatever the feed's (Argo CD's
    /// Applications live in `argocd`, not where they deploy).
    pub all_namespaces: bool,
}

impl GraphKind {
    /// `resource`, as metadata only when it is a Secret or `ConfigMap` of
    /// the core group.
    #[must_use]
    pub fn new(resource: ApiResource) -> Self {
        let metadata_only =
            resource.group.is_empty() && matches!(resource.kind.as_str(), "Secret" | "ConfigMap");
        Self {
            resource,
            metadata_only,
            field_selector: None,
            label_selector: None,
            all_namespaces: false,
        }
    }
}

impl FeedSpec {
    /// What makes two specs the same feed (a changed identity resubscribes).
    #[must_use]
    pub fn identity(&self) -> String {
        let mut identity = format!(
            "{}|{}/{}|{}",
            self.generation,
            self.resource.group,
            self.resource.plural,
            self.namespace.as_deref().unwrap_or("*")
        );
        for kind in &self.graph {
            let _ = write!(
                identity,
                "|{}/{}",
                kind.resource.group, kind.resource.plural
            );
            if let Some(selector) = &kind.field_selector {
                let _ = write!(identity, "?{selector}");
            }
            if let Some(selector) = &kind.label_selector {
                let _ = write!(identity, "?{selector}");
            }
            if kind.all_namespaces {
                identity.push_str("@*");
            }
        }
        identity
    }
}

/// A feed's state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FeedStatus {
    /// The first list is in flight.
    Listing,
    /// Up to date.
    Live,
    /// The data shown is stale: the last refresh failed, b9s keeps trying.
    Reconnecting(String),
    /// Nothing could be listed (b9s keeps trying).
    Failed(String),
}

/// A feed's data.
#[derive(Debug, Clone)]
pub enum Snapshot {
    /// The server's table.
    Table(Table),
    /// Whole objects.
    Objects(Vec<Object>),
    /// The graph of every kind listed.
    Graph(GraphSnapshot),
    /// The overview's summary.
    Overview(Arc<crate::overview::Summary>),
}

/// What the graph's feed delivers.
#[derive(Debug, Clone)]
pub struct GraphSnapshot {
    /// The graph of every object listed so far.
    pub graph: Arc<ResourceGraph>,
    /// Kinds that could not be listed, and why.
    pub hidden: Vec<HiddenKind>,
}

impl GraphSnapshot {
    /// A snapshot of `objects` with nothing hidden (tests, the live preview).
    #[must_use]
    pub fn of(objects: Vec<Object>) -> Self {
        Self {
            graph: Arc::new(ResourceGraph::new(objects)),
            hidden: Vec::new(),
        }
    }
}

/// What a feed reports.
#[derive(Debug, Clone)]
pub struct FeedUpdate {
    /// Which feed.
    pub feed: Feed,
    /// The spec's identity (stale updates are dropped).
    pub identity: String,
    /// Its state.
    pub status: FeedStatus,
    /// New data, when there is any.
    pub snapshot: Option<Snapshot>,
    /// When it was taken.
    pub at: Timestamp,
    /// The context's sign-in expired (the error behind a failing status says so).
    pub sign_in: Option<b9s_kube::SignInRequired>,
}

/// The least time between two updates of a feed.
const INTERVAL: Duration = Duration::from_millis(250);
/// The least time between two rebuilds of the graph.
pub const GRAPH_INTERVAL: Duration = Duration::from_millis(250);

impl FeedSpec {
    /// The reflector's parameters for this feed.
    fn params(&self) -> ReflectorParams {
        let mut params = ReflectorParams::new(self.resource.clone());
        params.namespace.clone_from(&self.namespace);
        params.as_table = !self.feed.objects();
        params.interval = INTERVAL;
        params
    }

    /// A reflector update as a feed update.
    fn update(&self, update: &ReflectorUpdate) -> FeedUpdate {
        let status = match &update.status {
            ReflectorStatus::Listing => FeedStatus::Listing,
            ReflectorStatus::Live => FeedStatus::Live,
            ReflectorStatus::Reconnecting { error, .. } => {
                FeedStatus::Reconnecting(error.to_string())
            }
            ReflectorStatus::Failed(error) => FeedStatus::Failed(error.to_string()),
        };
        let snapshot = update.synced.then(|| {
            if self.feed.objects() {
                Snapshot::Objects(
                    update
                        .rows
                        .iter()
                        .filter_map(|r| r.object.clone())
                        .collect(),
                )
            } else {
                Snapshot::Table(Table {
                    column_definitions: update.columns.as_ref().clone(),
                    rows: update.rows.iter().map(|r| r.as_ref().clone()).collect(),
                    metadata: serde_json::json!({"resourceVersion": update.resource_version}),
                })
            }
        });
        FeedUpdate {
            feed: self.feed,
            identity: self.identity(),
            status,
            snapshot,
            at: Timestamp::now(),
            sign_in: update.status.error().and_then(|e| e.sign_in()).cloned(),
        }
    }
}

/// Keep `spec`'s feed up to date until the subscription is cancelled or
/// replaced: a reflector (list, then watch) whose coalesced snapshots
/// become [`FeedUpdate`]s.
#[must_use]
pub fn subscribe(spec: FeedSpec) -> Subscription<Msg> {
    if matches!(spec.feed, Feed::Graph | Feed::Overview) || spec.synthetic.is_some() {
        return subscribe_graph(spec);
    }
    Subscription::new(spec.feed.key(), move |sender| async move {
        // Dropping the handle (when the subscription ends) stops the reflector.
        let mut handle = Reflector::spawn(spec.client.clone(), spec.params());
        while let Some(update) = handle.recv().await {
            let update = spec.update(&update);
            if sender.send(Msg::Feed(Box::new(update))).await.is_err() {
                return;
            }
        }
    })
}

/// The reflector's parameters for one of the graph's kinds.
fn graph_params(kind: &GraphKind, namespace: Option<&String>) -> ReflectorParams {
    let mut params = ReflectorParams::new(kind.resource.clone());
    params.namespace = namespace
        .filter(|_| kind.resource.namespaced && !kind.all_namespaces)
        .cloned();
    params.as_table = false;
    params.metadata_only = kind.metadata_only;
    params.field_selector.clone_from(&kind.field_selector);
    params.label_selector.clone_from(&kind.label_selector);
    params.interval = INTERVAL;
    params
}

/// A synthetic kind's table from its kinds' reflectors; when none of them
/// could be listed, why.
fn synthetic_update(
    spec: &FeedSpec,
    updates: &BTreeMap<usize, ReflectorUpdate>,
    update: &mut FeedUpdate,
    table: Table,
) {
    let (kinds, hidden) = kinds_objects(spec, updates);
    if kinds.is_empty() && !hidden.is_empty() {
        update.status = FeedStatus::Failed(
            hidden
                .iter()
                .map(|h| format!("{}: {}", h.plural, h.reason))
                .collect::<Vec<_>>()
                .join(", "),
        );
    }
    update.snapshot = Some(Snapshot::Table(table));
}

/// Why a kind is left out of the graph, if its reflector says so: the
/// server forbids it or does not serve it (those reflectors are stopped).
fn hidden_reason(status: &ReflectorStatus) -> Option<&'static str> {
    match status.error()?.status_code()? {
        403 => Some("no access"),
        404 | 405 | 406 | 415 => Some("not served"),
        _ => None,
    }
}

/// The graph's state from its kinds' reflectors (updates by kind).
fn graph_update(
    spec: &FeedSpec,
    updates: &BTreeMap<usize, ReflectorUpdate>,
    snapshot: Option<GraphSnapshot>,
) -> FeedUpdate {
    let mut listing = false;
    let mut trouble = None;
    let sign_in = updates
        .values()
        .find_map(|u| u.status.error().and_then(|e| e.sign_in()).cloned());
    for (i, kind) in spec.graph.iter().enumerate() {
        match updates.get(&i) {
            None => listing = true,
            Some(update) if hidden_reason(&update.status).is_some() => {}
            Some(update) => match &update.status {
                ReflectorStatus::Listing if !update.synced => listing = true,
                ReflectorStatus::Reconnecting { error, .. } | ReflectorStatus::Failed(error) => {
                    trouble = Some(format!("{}: {error}", kind.resource.plural));
                }
                _ => {}
            },
        }
    }
    let status = match (trouble, listing) {
        (Some(error), _) => FeedStatus::Reconnecting(error),
        (None, true) => FeedStatus::Listing,
        (None, false) => FeedStatus::Live,
    };
    FeedUpdate {
        feed: spec.feed,
        identity: spec.identity(),
        status,
        snapshot: snapshot.map(Snapshot::Graph),
        at: Timestamp::now(),
        sign_in,
    }
}

/// Every listed kind's objects, and the kinds hidden (the overview).
fn kinds_objects(
    spec: &FeedSpec,
    updates: &BTreeMap<usize, ReflectorUpdate>,
) -> (Vec<(ApiResource, Vec<Object>)>, Vec<HiddenKind>) {
    let mut kinds = Vec::new();
    let mut hidden = Vec::new();
    for (i, kind) in spec.graph.iter().enumerate() {
        let Some(update) = updates.get(&i) else {
            continue;
        };
        if let Some(reason) = hidden_reason(&update.status) {
            hidden.push(HiddenKind {
                plural: kind.resource.plural.clone(),
                reason: reason.to_owned(),
            });
            continue;
        }
        kinds.push((
            kind.resource.clone(),
            update
                .rows
                .iter()
                .filter_map(|r| r.object.clone())
                .collect(),
        ));
    }
    (kinds, hidden)
}

/// Every object listed so far, and the kinds hidden.
fn graph_objects(
    spec: &FeedSpec,
    updates: &BTreeMap<usize, ReflectorUpdate>,
) -> (Vec<Object>, Vec<HiddenKind>) {
    let mut objects = Vec::new();
    let mut hidden = Vec::new();
    for (i, kind) in spec.graph.iter().enumerate() {
        let Some(update) = updates.get(&i) else {
            continue;
        };
        if let Some(reason) = hidden_reason(&update.status) {
            hidden.push(HiddenKind {
                plural: kind.resource.plural.clone(),
                reason: reason.to_owned(),
            });
            continue;
        }
        objects.extend(update.rows.iter().filter_map(|r| r.object.clone()));
    }
    (objects, hidden)
}

/// The graph's (or the overview's) feed: a reflector per kind, their
/// snapshots combined into one [`ResourceGraph`] (or overview
/// [`crate::overview::Summary`]), built on a blocking task at most every
/// [`GRAPH_INTERVAL`]. Kinds the server forbids or does not serve are
/// stopped and reported as hidden.
fn subscribe_graph(spec: FeedSpec) -> Subscription<Msg> {
    Subscription::new(spec.feed.key(), move |sender| async move {
        let latest: Arc<Mutex<BTreeMap<usize, ReflectorUpdate>>> = Arc::default();
        let (notify, mut changed) = switchy_async::sync::watch::channel(0u64);
        let notify = Arc::new(notify);
        // Dropping a handle (a hidden kind, or the subscription ending)
        // stops its reflector.
        let mut handles: Vec<Option<b9s_kube::ReflectorHandle>> = spec
            .graph
            .iter()
            .enumerate()
            .map(|(i, kind)| {
                let latest = Arc::clone(&latest);
                let notify = Arc::clone(&notify);
                let params = graph_params(kind, spec.namespace.as_ref());
                Some(Reflector::spawn_with_callback(
                    spec.client.clone(),
                    params,
                    move |update| {
                        if let Ok(mut latest) = latest.lock() {
                            latest.insert(i, update);
                        }
                        notify.send_modify(|n| *n += 1);
                    },
                ))
            })
            .collect();
        loop {
            if changed.changed().await.is_err() {
                return;
            }
            // Let a burst settle: one rebuild per interval at most.
            switchy_async::time::sleep(GRAPH_INTERVAL).await;
            let _ = *changed.borrow_and_update();
            let updates = latest.lock().map_or_default(|l| l.clone());
            for (i, update) in &updates {
                if hidden_reason(&update.status).is_some()
                    && let Some(handle) = handles.get_mut(*i)
                {
                    *handle = None;
                }
            }
            let mut update = graph_update(&spec, &updates, None);
            if let Some(kind) = spec.synthetic {
                let (kinds, _) = kinds_objects(&spec, &updates);
                let now = Timestamp::now();
                let Ok(table) = switchy_async::task::spawn_blocking(move || {
                    crate::synthetic::table(kind, &kinds, now)
                })
                .await
                else {
                    return;
                };
                synthetic_update(&spec, &updates, &mut update, table);
            } else if spec.feed == Feed::Overview {
                let (kinds, hidden) = kinds_objects(&spec, &updates);
                let namespace = spec.namespace.clone();
                let Ok(summary) = switchy_async::task::spawn_blocking(move || {
                    crate::overview::summarize_at(
                        &kinds,
                        hidden,
                        namespace.as_deref(),
                        Timestamp::now(),
                    )
                })
                .await
                else {
                    return;
                };
                update.snapshot = Some(Snapshot::Overview(Arc::new(summary)));
            } else {
                let (objects, hidden) = graph_objects(&spec, &updates);
                let Ok(graph) =
                    switchy_async::task::spawn_blocking(move || ResourceGraph::new(objects)).await
                else {
                    return;
                };
                update.snapshot = Some(Snapshot::Graph(GraphSnapshot {
                    graph: Arc::new(graph),
                    hidden,
                }));
            }
            if sender.send(Msg::Feed(Box::new(update))).await.is_err() {
                return;
            }
        }
    })
}

/// Run the graph's (or the overview's) reflectors until each has listed
/// (or failed) and report the graph (or summary) then (the live preview).
pub async fn first_graph(spec: &FeedSpec) -> FeedUpdate {
    let mut updates = BTreeMap::new();
    for (i, kind) in spec.graph.iter().enumerate() {
        let mut handle = Reflector::spawn(
            spec.client.clone(),
            graph_params(kind, spec.namespace.as_ref()),
        );
        while let Some(update) = handle.recv().await {
            let done = update.synced
                || matches!(update.status, ReflectorStatus::Failed(_))
                || hidden_reason(&update.status).is_some();
            updates.insert(i, update);
            if done {
                break;
            }
        }
    }
    if let Some(kind) = spec.synthetic {
        let (kinds, _) = kinds_objects(spec, &updates);
        let mut update = graph_update(spec, &updates, None);
        let table = crate::synthetic::table(kind, &kinds, Timestamp::now());
        synthetic_update(spec, &updates, &mut update, table);
        return update;
    }
    if spec.feed == Feed::Overview {
        let (kinds, hidden) = kinds_objects(spec, &updates);
        let mut update = graph_update(spec, &updates, None);
        update.snapshot = Some(Snapshot::Overview(Arc::new(crate::overview::summarize_at(
            &kinds,
            hidden,
            spec.namespace.as_deref(),
            Timestamp::now(),
        ))));
        return update;
    }
    let (objects, hidden) = graph_objects(spec, &updates);
    let snapshot = GraphSnapshot {
        graph: Arc::new(ResourceGraph::new(objects)),
        hidden,
    };
    graph_update(spec, &updates, Some(snapshot))
}

/// Run `spec`'s reflector until its first full list (or failure) and
/// report that (the live preview).
pub async fn first_update(spec: &FeedSpec) -> FeedUpdate {
    let mut handle = Reflector::spawn(spec.client.clone(), spec.params());
    let mut last = None;
    while let Some(update) = handle.recv().await {
        let done = update.synced || matches!(update.status, ReflectorStatus::Failed(_));
        last = Some(spec.update(&update));
        if done {
            break;
        }
    }
    last.unwrap_or_else(|| FeedUpdate {
        feed: spec.feed,
        identity: spec.identity(),
        status: FeedStatus::Failed("the reflector stopped".to_owned()),
        snapshot: None,
        at: Timestamp::now(),
        sign_in: None,
    })
}

/// Stop a feed.
#[must_use]
pub fn cancel(feed: Feed) -> SubscriptionKey {
    feed.key()
}
