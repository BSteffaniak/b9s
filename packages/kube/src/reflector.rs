//! A reflector: a background task that lists a resource, then watches it, keeping an ordered
//! copy of every object and handing the consumer coalesced snapshots of it.
//!
//! The task lists (as a Table with whole objects, or as plain objects), then watches from the
//! list's resource version. When a watch ends it re-watches from the last version it saw
//! (events and bookmarks advance it); when the version has expired (410 `Gone`) it re-lists.
//! Failures back off exponentially with jitter (0.5 s to 30 s, starting over after a
//! healthy minute); rejected credentials (401, 403, a failing exec plugin) are reported and
//! retried no faster than every five seconds; an unservable resource (404, 405) or a broken
//! configuration ends it with [`ReflectorStatus::Failed`].
//!
//! Every update carries the whole latest state, so a consumer that only keeps the newest
//! message (a latest-value mailbox, a `watch` channel) never loses anything. Row changes are
//! delivered at most once per interval (100 ms by default); status changes at once.

use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use b9s_kube_models::{
    ApiResource, Object, Table, TableColumn, TableRow, WatchEvent, watch::event_resource_version,
};
use switchy_async::sync::watch;

use crate::{Client, Error, backoff::Backoff};

/// The default coalescing interval.
pub const DEFAULT_INTERVAL: Duration = Duration::from_millis(100);
/// The shortest delay between retries after rejected credentials.
const AUTH_RETRY_FLOOR: Duration = Duration::from_secs(5);
/// A watch that ends sooner than this without delivering anything counts as a failure, so a
/// server that closes watches at once is not hammered.
const MIN_WATCH: Duration = Duration::from_secs(1);

/// What a reflector watches and how it reports.
#[derive(Debug, Clone)]
pub struct ReflectorParams {
    /// The resource.
    pub resource: ApiResource,
    /// The namespace, or `None` for all namespaces (and cluster-scoped resources).
    pub namespace: Option<String>,
    /// A label selector.
    pub label_selector: Option<String>,
    /// A field selector.
    pub field_selector: Option<String>,
    /// Keep server-side Table rows (the columns kubectl prints, each row with its whole
    /// object); otherwise Name and Created At rows built here from plain objects.
    pub as_table: bool,
    /// List and watch metadata only (`PartialObjectMetadata`): each row's object keeps
    /// `apiVersion`, `kind` and `metadata`, nothing else (no Secret data). Wins over
    /// `as_table` (rows are Name and Created At).
    pub metadata_only: bool,
    /// The least time between two row updates.
    pub interval: Duration,
}

impl ReflectorParams {
    /// `resource` in all namespaces, unfiltered, as a Table, at [`DEFAULT_INTERVAL`].
    #[must_use]
    pub const fn new(resource: ApiResource) -> Self {
        Self {
            resource,
            namespace: None,
            label_selector: None,
            field_selector: None,
            as_table: true,
            metadata_only: false,
            interval: DEFAULT_INTERVAL,
        }
    }
}

/// Where the reflector is.
#[derive(Debug, Clone)]
pub enum ReflectorStatus {
    /// Listing (first, or again after the watch's version expired). Rows from before a
    /// re-list stay until it completes.
    Listing,
    /// Listed, and watching (or about to re-watch after a normal end).
    Live,
    /// The last list or watch failed; retrying after `retry_in`.
    Reconnecting {
        /// Consecutive failures (1 for the first).
        attempt: u32,
        /// The failure.
        error: Arc<Error>,
        /// The delay before the next try.
        retry_in: Duration,
    },
    /// Stopped for good: the resource cannot be listed or watched (404, 405) or the
    /// client's configuration is unusable.
    Failed(Arc<Error>),
}

impl ReflectorStatus {
    /// Whether the rows are current.
    #[must_use]
    pub const fn is_live(&self) -> bool {
        matches!(self, Self::Live)
    }

    /// The error behind a `Reconnecting` or `Failed` status.
    #[must_use]
    pub fn error(&self) -> Option<&Error> {
        match self {
            Self::Reconnecting { error, .. } | Self::Failed(error) => Some(error),
            Self::Listing | Self::Live => None,
        }
    }
}

/// The reflector's whole state at one moment. Cheap to clone.
#[derive(Debug, Clone)]
pub struct ReflectorUpdate {
    /// Where the reflector is.
    pub status: ReflectorStatus,
    /// The columns (from the list).
    pub columns: Arc<Vec<TableColumn>>,
    /// The rows, ordered by namespace then name; each row's `object` is the whole object.
    pub rows: Arc<Vec<Arc<TableRow>>>,
    /// The resource version the rows are current as of.
    pub resource_version: String,
    /// Whether a list has completed (before that, `rows` is empty because nothing is known
    /// yet, not because nothing exists).
    pub synced: bool,
    /// Counts updates from 1, so a consumer can tell a new one from a repeat.
    pub sequence: u64,
}

/// Starts reflectors.
#[derive(Debug, Clone, Copy)]
pub struct Reflector;

impl Reflector {
    /// Start a reflector on the current `switchy_async` runtime; read its updates with
    /// [`ReflectorHandle::recv`]. Dropping the handle stops it.
    #[must_use]
    pub fn spawn(client: Client, params: ReflectorParams) -> ReflectorHandle {
        let (sender, receiver) = watch::channel(None);
        let mut handle = Self::spawn_with_callback(client, params, move |update| {
            let _ = sender.send(Some(update));
        });
        handle.updates = Some(receiver);
        handle
    }

    /// Start a reflector that calls `on_update` with each update, from its task (so keep it
    /// short: hand the update to a channel or mailbox). Dropping the handle stops it.
    #[must_use]
    pub fn spawn_with_callback(
        client: Client,
        params: ReflectorParams,
        on_update: impl FnMut(ReflectorUpdate) + Send + 'static,
    ) -> ReflectorHandle {
        let stopped = Arc::new(AtomicBool::new(false));
        let mut publisher = Publisher::new(Box::new(on_update));
        publisher.interval = params.interval;
        let task = Task {
            client,
            params,
            stopped: Arc::clone(&stopped),
            publisher,
            store: BTreeMap::new(),
            backoff: Backoff::default(),
        };
        let join = switchy_async::task::spawn(task.run());
        ReflectorHandle {
            join,
            stopped,
            updates: None,
        }
    }
}

/// A running reflector.
///
/// Dropping it (or [`Self::stop`]) stops the task at its next await, closing its
/// connection; no update is delivered after `stop` returns, except one the task
/// was delivering on another thread at that moment.
#[derive(Debug)]
pub struct ReflectorHandle {
    join: switchy_async::task::JoinHandle<()>,
    stopped: Arc<AtomicBool>,
    updates: Option<watch::Receiver<Option<ReflectorUpdate>>>,
}

impl ReflectorHandle {
    /// Wait for an update newer than the last one returned, and return the newest (updates
    /// in between are skipped: each carries the whole state). `None` once the reflector has
    /// ended (after delivering `Failed`) or was stopped, and always for a handle from
    /// [`Reflector::spawn_with_callback`].
    pub async fn recv(&mut self) -> Option<ReflectorUpdate> {
        let updates = self.updates.as_mut()?;
        loop {
            updates.changed().await.ok()?;
            let update = updates.borrow_and_update().clone();
            if update.is_some() {
                return update;
            }
        }
    }

    /// The newest update, if any has been delivered (for handles from [`Reflector::spawn`]).
    #[must_use]
    pub fn latest(&self) -> Option<ReflectorUpdate> {
        self.updates.as_ref()?.borrow().clone()
    }

    /// Stop the reflector.
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        self.join.abort();
    }

    /// Whether the task has ended (stopped, or `Failed`).
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.join.is_finished()
    }
}

impl Drop for ReflectorHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

type Key = (String, String);

struct Task {
    client: Client,
    params: ReflectorParams,
    stopped: Arc<AtomicBool>,
    publisher: Publisher,
    store: BTreeMap<Key, Arc<TableRow>>,
    backoff: Backoff,
}

/// Why a watch ended.
enum WatchEnd {
    /// Normally, or with a broken connection: re-watch from the last version.
    Rewatch,
    /// The version expired: re-list.
    Relist,
}

impl Task {
    async fn run(mut self) {
        let mut listed = false;
        loop {
            if !listed {
                self.set_status(ReflectorStatus::Listing);
                match self.list().await {
                    Ok(table) => {
                        self.replace(table);
                        listed = true;
                        self.set_status(ReflectorStatus::Live);
                    }
                    Err(error) => {
                        if !self.fail(error).await {
                            return;
                        }
                        continue;
                    }
                }
            }
            match self.watch().await {
                Ok(WatchEnd::Rewatch) => {}
                Ok(WatchEnd::Relist) | Err(Error::Gone(_)) => listed = false,
                Err(error) => {
                    if !self.fail(error).await {
                        return;
                    }
                }
            }
        }
    }

    fn label_selector(&self) -> Option<&str> {
        self.params.label_selector.as_deref()
    }

    fn field_selector(&self) -> Option<&str> {
        self.params.field_selector.as_deref()
    }

    async fn list(&self) -> Result<Table, Error> {
        let params = &self.params;
        let namespace = params.namespace.as_deref();
        if params.as_table && !params.metadata_only {
            self.client
                .list_table_with_objects(
                    &params.resource,
                    namespace,
                    self.label_selector(),
                    self.field_selector(),
                )
                .await
        } else {
            let (resource, labels, fields) = (
                &params.resource,
                self.label_selector(),
                self.field_selector(),
            );
            let (objects, version) = if params.metadata_only {
                self.client
                    .list_metadata_with_version(resource, namespace, labels, fields)
                    .await?
            } else {
                self.client
                    .list_with_version(resource, namespace, labels, fields)
                    .await?
            };
            Ok(Table {
                column_definitions: Table::fallback_columns(),
                rows: objects.into_iter().map(TableRow::fallback).collect(),
                metadata: serde_json::json!({ "resourceVersion": version }),
            })
        }
    }

    /// Watch from the current version until the watch ends.
    async fn watch(&mut self) -> Result<WatchEnd, Error> {
        let params = &self.params;
        let version = Some(self.publisher.resource_version.as_str()).filter(|v| !v.is_empty());
        let (resource, namespace) = (&params.resource, params.namespace.as_deref());
        let (labels, fields) = (self.label_selector(), self.field_selector());
        let mut stream = if params.metadata_only {
            self.client
                .watch_metadata(resource, namespace, labels, fields, version)
                .await?
        } else {
            self.client
                .watch(
                    resource,
                    namespace,
                    labels,
                    fields,
                    version,
                    params.as_table,
                )
                .await?
        };
        let connected = Instant::now();
        self.backoff.healthy(connected);
        if !matches!(self.publisher.status, ReflectorStatus::Live) {
            self.set_status(ReflectorStatus::Live);
        }
        let mut progressed = false;
        loop {
            // Deliver due rows, then wait for an event, or until pending rows are due.
            self.flush();
            let item = match self.publisher.flush_due(Instant::now()) {
                Some(wait) => match switchy_async::time::timeout(wait, stream.next()).await {
                    Ok(item) => item,
                    Err(_) => continue,
                },
                None => stream.next().await,
            };
            match item {
                Some(Ok(event)) => {
                    progressed |= !matches!(event, WatchEvent::Error(_));
                    self.apply(event);
                }
                Some(Err(Error::Gone(_))) => {
                    log::debug!("{}: watch version expired; re-listing", self.name());
                    return Ok(WatchEnd::Relist);
                }
                Some(Err(error)) => {
                    log::debug!("{}: watch broke: {error}", self.name());
                    break;
                }
                None => break,
            }
        }
        self.flush();
        if !progressed && connected.elapsed() < MIN_WATCH {
            let delay = self.backoff.failure(Instant::now());
            log::debug!(
                "{}: watch ended at once; re-watching in {delay:?}",
                self.name()
            );
            self.sleep(delay).await;
        }
        Ok(WatchEnd::Rewatch)
    }

    fn name(&self) -> String {
        format!("{}/{}", self.client.context(), self.params.resource.plural)
    }

    /// Report a failed list or watch and wait before the next try; `false` when it is
    /// permanent (the task ends).
    async fn fail(&mut self, error: Error) -> bool {
        let now = Instant::now();
        if is_permanent(&error) {
            log::warn!("{}: giving up: {error}", self.name());
            self.set_status(ReflectorStatus::Failed(Arc::new(error)));
            return false;
        }
        let mut delay = self.backoff.failure(now);
        if is_auth(&error) {
            delay = delay.max(AUTH_RETRY_FLOOR);
        }
        log::debug!("{}: {error}; retrying in {delay:?}", self.name());
        self.set_status(ReflectorStatus::Reconnecting {
            attempt: self.backoff.attempt(),
            error: Arc::new(error),
            retry_in: delay,
        });
        self.sleep(delay).await;
        true
    }

    async fn sleep(&mut self, delay: Duration) {
        self.flush();
        switchy_async::time::sleep(delay).await;
    }

    fn replace(&mut self, table: Table) {
        table
            .resource_version()
            .unwrap_or_default()
            .clone_into(&mut self.publisher.resource_version);
        self.store = table
            .rows
            .into_iter()
            .filter_map(|row| Some((row_key(&row)?, Arc::new(row))))
            .collect();
        self.publisher.columns = Arc::new(table.column_definitions);
        self.publisher.synced = true;
        self.publisher.rows_changed = true;
    }

    fn apply(&mut self, event: WatchEvent) {
        let (object, deleted) = match event {
            WatchEvent::Added(object) | WatchEvent::Modified(object) => (object, false),
            WatchEvent::Deleted(object) => (object, true),
            WatchEvent::Bookmark { resource_version } => {
                if !resource_version.is_empty() {
                    self.publisher.resource_version = resource_version;
                }
                return;
            }
            WatchEvent::Error(status) => {
                log::warn!(
                    "{}: watch error {} {}: {}",
                    self.name(),
                    status.code,
                    status.reason,
                    status.message
                );
                return;
            }
        };
        if let Some(version) = event_resource_version(&object) {
            version.clone_into(&mut self.publisher.resource_version);
        }
        let row = self.event_row(object);
        let Some(key) = row_key(&row) else {
            log::debug!("{}: event without a name", self.name());
            return;
        };
        if deleted {
            self.store.remove(&key);
        } else {
            self.store.insert(key, Arc::new(row));
        }
        self.publisher.rows_changed = true;
    }

    /// The row for an event object, its cells in the list's column order.
    fn event_row(&self, object: Object) -> TableRow {
        if object.kind() != Some("Table") {
            return TableRow::fallback(object);
        }
        let table: Table = serde_json::from_value(object.0).unwrap_or_default();
        let mut row = table.rows.into_iter().next().unwrap_or_default();
        let columns = &self.publisher.columns;
        let same = table.column_definitions.is_empty()
            || (table.column_definitions.len() == columns.len()
                && table
                    .column_definitions
                    .iter()
                    .zip(columns.iter())
                    .all(|(a, b)| a.name == b.name));
        if !same {
            let mut cells = std::mem::take(&mut row.cells);
            row.cells = columns
                .iter()
                .map(|column| {
                    table
                        .column_definitions
                        .iter()
                        .position(|c| c.name == column.name)
                        .and_then(|i| cells.get_mut(i).map(serde_json::Value::take))
                        .unwrap_or_default()
                })
                .collect();
        }
        row
    }

    fn set_status(&mut self, status: ReflectorStatus) {
        self.publisher.status = status;
        self.publisher.status_changed = true;
        self.flush();
    }

    /// Deliver an update if one is due.
    fn flush(&mut self) {
        if self.stopped.load(Ordering::SeqCst) {
            return;
        }
        self.publisher.publish(&self.store, Instant::now());
    }
}

fn row_key(row: &TableRow) -> Option<Key> {
    let name = row.name().filter(|n| !n.is_empty())?;
    Some((
        row.namespace().unwrap_or_default().to_owned(),
        name.to_owned(),
    ))
}

const fn is_auth(error: &Error) -> bool {
    matches!(
        error,
        Error::Auth(_) | Error::Unauthorized(_) | Error::Forbidden(_)
    )
}

fn is_permanent(error: &Error) -> bool {
    matches!(
        error,
        Error::NotFound(_)
            | Error::Kubeconfig(_)
            | Error::Tls(_)
            | Error::InvalidServer(_)
            | Error::InvalidProxy(_)
    ) || error.status_code() == Some(405)
}

type Sink = Box<dyn FnMut(ReflectorUpdate) + Send>;

/// The consumer side: the state last delivered and when.
struct Publisher {
    // A mutex only to make the task `Sync` (it is borrowed across awaits); never contended.
    sink: Mutex<Sink>,
    status: ReflectorStatus,
    columns: Arc<Vec<TableColumn>>,
    rows: Arc<Vec<Arc<TableRow>>>,
    resource_version: String,
    synced: bool,
    sequence: u64,
    status_changed: bool,
    rows_changed: bool,
    last_rows: Option<Instant>,
    interval: Duration,
}

impl Publisher {
    fn new(sink: Sink) -> Self {
        Self {
            sink: Mutex::new(sink),
            status: ReflectorStatus::Listing,
            columns: Arc::new(Vec::new()),
            rows: Arc::new(Vec::new()),
            resource_version: String::new(),
            synced: false,
            sequence: 0,
            status_changed: false,
            rows_changed: false,
            last_rows: None,
            interval: DEFAULT_INTERVAL,
        }
    }

    /// How long until pending row changes may be delivered: `None` when nothing is pending,
    /// zero when they are due now.
    fn flush_due(&self, now: Instant) -> Option<Duration> {
        if !self.rows_changed {
            return None;
        }
        Some(self.last_rows.map_or(Duration::ZERO, |last| {
            (last + self.interval).saturating_duration_since(now)
        }))
    }

    /// Deliver an update for a status change, or for row changes once the interval since
    /// the last row update has passed.
    fn publish(&mut self, store: &BTreeMap<Key, Arc<TableRow>>, now: Instant) {
        let rows_due = self.flush_due(now) == Some(Duration::ZERO);
        if !(self.status_changed || rows_due) {
            return;
        }
        if self.rows_changed {
            // Deliver rows with a status change too: they are never older than the status.
            self.rows = Arc::new(store.values().cloned().collect());
            self.rows_changed = false;
            self.last_rows = Some(now);
        }
        self.status_changed = false;
        self.sequence += 1;
        let sink = self
            .sink
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        sink(ReflectorUpdate {
            status: self.status.clone(),
            columns: Arc::clone(&self.columns),
            rows: Arc::clone(&self.rows),
            resource_version: self.resource_version.clone(),
            synced: self.synced,
            sequence: self.sequence,
        });
    }
}
