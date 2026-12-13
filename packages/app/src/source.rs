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

use std::time::Duration;

use b9s_kube::models::{ApiResource, Object, Table, Timestamp};
use b9s_kube::{Client, Reflector, ReflectorParams, ReflectorStatus, ReflectorUpdate};
use bmux_tui_runtime::{Subscription, SubscriptionKey};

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
}

impl Feed {
    /// Every feed.
    pub const ALL: [Self; 3] = [Self::Table, Self::Namespaces, Self::Events];

    /// The feed's subscription key.
    #[must_use]
    pub fn key(self) -> SubscriptionKey {
        SubscriptionKey::new(match self {
            Self::Table => "feed-table",
            Self::Namespaces => "feed-namespaces",
            Self::Events => "feed-events",
        })
    }

    /// Whether the feed wants whole objects (events) or the server's table.
    const fn objects(self) -> bool {
        matches!(self, Self::Events)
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
}

impl FeedSpec {
    /// What makes two specs the same feed (a changed identity resubscribes).
    #[must_use]
    pub fn identity(&self) -> String {
        format!(
            "{}|{}/{}|{}",
            self.generation,
            self.resource.group,
            self.resource.plural,
            self.namespace.as_deref().unwrap_or("*")
        )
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
}

/// The least time between two updates of a feed.
const INTERVAL: Duration = Duration::from_millis(250);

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
        }
    }
}

/// Keep `spec`'s feed up to date until the subscription is cancelled or
/// replaced: a reflector (list, then watch) whose coalesced snapshots
/// become [`FeedUpdate`]s.
#[must_use]
pub fn subscribe(spec: FeedSpec) -> Subscription<Msg> {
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
    })
}

/// Stop a feed.
#[must_use]
pub fn cancel(feed: Feed) -> SubscriptionKey {
    feed.key()
}
