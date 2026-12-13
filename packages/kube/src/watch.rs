//! Streaming watches: `?watch=true` responses read chunk by chunk and split into one
//! [`WatchEvent`] per line.

use std::{
    fmt::Write as _,
    future::Future,
    pin::Pin,
    task::{Context, Poll},
    time::Duration,
};

use b9s_kube_models::{ApiResource, Object, WatchEvent, table::TABLE_ACCEPT};
use switchy_async::stream::Stream;

use crate::{ApiError, Client, Error, backoff::random_unit, client::push_query};

/// The server-side watch timeout before jitter; each watch asks for 90-110% of it so many
/// watches do not reconnect together.
pub const WATCH_TIMEOUT: Duration = Duration::from_secs(300);
/// How long past the server-side timeout the client waits before giving up on a silent
/// connection.
const WATCH_GRACE: Duration = Duration::from_secs(30);
/// The longest line (one event) buffered before the stream is declared broken.
const MAX_LINE: usize = 64 * 1024 * 1024;
/// `Accept` for a metadata-only list: a `PartialObjectMetadataList` (no plain JSON
/// fallback, so a server that cannot do it fails rather than sending whole objects).
pub const METADATA_LIST_ACCEPT: &str =
    "application/json;as=PartialObjectMetadataList;g=meta.k8s.io;v=v1";
/// `Accept` for a metadata-only watch: each event's object a `PartialObjectMetadata`.
pub const METADATA_ACCEPT: &str = "application/json;as=PartialObjectMetadata;g=meta.k8s.io;v=v1";

/// Keep only an object's `metadata`, typed as `resource` (`apiVersion` and `kind`
/// replace `meta.k8s.io/v1 PartialObjectMetadata`). Whatever else the server sent (a
/// server that ignored the `Accept` header could send a Secret's `data`) is dropped.
pub(crate) fn keep_metadata(object: &mut Object, api_version: &str, kind: &str) {
    let metadata = object
        .0
        .get_mut("metadata")
        .map_or(serde_json::Value::Null, serde_json::Value::take);
    *object = Object(serde_json::json!({
        "apiVersion": api_version,
        "kind": kind,
        "metadata": metadata,
    }));
}

/// What to watch.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct WatchParams<'a> {
    /// The namespace, or `None` for all namespaces (and cluster-scoped resources).
    pub(crate) namespace: Option<&'a str>,
    /// A label selector (`app=web`).
    pub(crate) label_selector: Option<&'a str>,
    /// A field selector (`status.phase=Running`).
    pub(crate) field_selector: Option<&'a str>,
    /// Where to start: a list's (or a previous event's) resource version. `None` or empty
    /// starts with a synthetic `ADDED` for every existing object.
    pub(crate) resource_version: Option<&'a str>,
    /// Send each object as a one-row `meta.k8s.io/v1` Table whose row carries the whole
    /// object (`includeObject=Object`), as `kubectl get --watch` does.
    pub(crate) as_table: bool,
    /// Send only each object's metadata (`PartialObjectMetadata`); wins over `as_table`.
    pub(crate) metadata_only: bool,
}

impl Client {
    /// Start a watch of `resource` in `namespace` (`None`: all namespaces, and
    /// cluster-scoped resources), filtered by the selectors, from `resource_version` (a
    /// list's or a previous event's; `None` or empty starts with a synthetic `ADDED` for every
    /// existing object). With `as_table` each object is a one-row `meta.k8s.io/v1` Table
    /// whose row carries the whole object (`includeObject=Object`), as `kubectl get --watch`
    /// asks for. The returned stream yields events until the server ends the watch
    /// (its `timeoutSeconds`, about five minutes) or the connection breaks; resume from the
    /// last event's (or bookmark's) resource version.
    ///
    /// Credentials, the 401 refresh-and-retry and error statuses are handled before the
    /// stream starts, as for unary requests. On the stream, an `ERROR` event with code 410
    /// (`Expired`: the version is too old) yields [`Error::Gone`]: re-list. Objects get
    /// `apiVersion` and `kind`; with `as_table` they are Tables instead.
    ///
    /// # Errors
    ///
    /// * As [`Client::request`]; [`Error::Gone`] if the resource version is too old
    pub async fn watch(
        &self,
        resource: &ApiResource,
        namespace: Option<&str>,
        label_selector: Option<&str>,
        field_selector: Option<&str>,
        resource_version: Option<&str>,
        as_table: bool,
    ) -> Result<WatchStream, Error> {
        let params = WatchParams {
            namespace,
            label_selector,
            field_selector,
            resource_version,
            as_table,
            metadata_only: false,
        };
        self.watch_with(resource, &params).await
    }

    /// As [`Client::watch`] without `as_table`, asking for metadata only: each event's
    /// object keeps `apiVersion`, `kind` (the resource's) and `metadata`, and nothing else
    /// is kept even if the server sends it (see [`METADATA_ACCEPT`]).
    ///
    /// # Errors
    ///
    /// * As [`Client::watch`]
    pub async fn watch_metadata(
        &self,
        resource: &ApiResource,
        namespace: Option<&str>,
        label_selector: Option<&str>,
        field_selector: Option<&str>,
        resource_version: Option<&str>,
    ) -> Result<WatchStream, Error> {
        let params = WatchParams {
            namespace,
            label_selector,
            field_selector,
            resource_version,
            as_table: false,
            metadata_only: true,
        };
        self.watch_with(resource, &params).await
    }

    async fn watch_with(
        &self,
        resource: &ApiResource,
        params: &WatchParams<'_>,
    ) -> Result<WatchStream, Error> {
        let timeout_secs = jittered_timeout_secs();
        let path = watch_path(resource, params, timeout_secs);
        let accept = if params.metadata_only {
            METADATA_ACCEPT
        } else if params.as_table {
            TABLE_ACCEPT
        } else {
            "application/json"
        };
        let deadline = Duration::from_secs(timeout_secs) + WATCH_GRACE;
        let response = self.send_get(&path, accept, Some(deadline)).await?;
        log::debug!("watching {path}");
        Ok(WatchStream {
            reader: Some(Reader {
                response,
                buffer: Vec::new(),
                done: false,
                path,
                api_version: resource.api_version(),
                kind: resource.kind.clone(),
                metadata_only: params.metadata_only,
            }),
            pending: None,
        })
    }
}

fn jittered_timeout_secs() -> u64 {
    let base = WATCH_TIMEOUT.as_secs_f64();
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // 270..=330
    let secs = (base * random_unit().mul_add(0.2, 0.9)).round() as u64;
    secs
}

/// The watch URL path with its query.
pub(crate) fn watch_path(
    resource: &ApiResource,
    params: &WatchParams<'_>,
    timeout_secs: u64,
) -> String {
    let mut path = resource.collection_path(params.namespace);
    let _ = write!(
        path,
        "?watch=true&allowWatchBookmarks=true&timeoutSeconds={timeout_secs}"
    );
    push_query(
        &mut path,
        &[
            ("resourceVersion", params.resource_version),
            ("labelSelector", params.label_selector),
            ("fieldSelector", params.field_selector),
        ],
    );
    if params.as_table && !params.metadata_only {
        path.push_str("&includeObject=Object");
    }
    path
}

/// A running watch: a [`Stream`] of events (or `next().await` directly). Dropping it closes
/// the connection. After an error item it ends.
pub struct WatchStream {
    reader: Option<Reader>,
    pending: Option<ReadFuture>,
}

type WatchItem = Result<WatchEvent, Error>;
type ReadFuture = Pin<Box<dyn Future<Output = (Reader, Option<WatchItem>)> + Send>>;

// Never pinned in place: the reader only moves in and out of the boxed future.
impl Unpin for WatchStream {}

impl std::fmt::Debug for WatchStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WatchStream")
            .field("reading", &self.pending.is_some())
            .field("ended", &(self.reader.is_none() && self.pending.is_none()))
            .finish_non_exhaustive()
    }
}

impl WatchStream {
    /// The next event, `None` once the watch has ended. Cancel-safe: dropping the future
    /// keeps any partly read event for the next call.
    pub async fn next(&mut self) -> Option<WatchItem> {
        std::future::poll_fn(|cx| Pin::new(&mut *self).poll_next(cx)).await
    }
}

impl Stream for WatchStream {
    type Item = WatchItem;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<WatchItem>> {
        let this = self.get_mut();
        if this.pending.is_none() {
            let Some(reader) = this.reader.take() else {
                return Poll::Ready(None);
            };
            this.pending = Some(Box::pin(reader.next()));
        }
        let Some(pending) = this.pending.as_mut() else {
            return Poll::Ready(None);
        };
        match pending.as_mut().poll(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready((reader, item)) => {
                this.pending = None;
                if item.is_some() {
                    this.reader = Some(reader);
                }
                Poll::Ready(item)
            }
        }
    }
}

struct Reader {
    response: switchy_http::native::Response,
    buffer: Vec<u8>,
    done: bool,
    path: String,
    api_version: String,
    kind: String,
    metadata_only: bool,
}

impl Reader {
    async fn next(mut self) -> (Self, Option<WatchItem>) {
        let item = self.next_event().await;
        (self, item)
    }

    async fn next_event(&mut self) -> Option<WatchItem> {
        loop {
            if let Some(end) = self.buffer.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = self.buffer.drain(..=end).collect();
                if let Some(item) = self.parse(&line) {
                    return Some(item);
                }
                continue;
            }
            if self.done {
                let rest = std::mem::take(&mut self.buffer);
                return self.parse(&rest);
            }
            if self.buffer.len() > MAX_LINE {
                self.fail();
                return Some(Err(Error::Decode {
                    path: self.path.clone(),
                    message: format!("watch event longer than {MAX_LINE} bytes"),
                }));
            }
            match self.response.chunk().await {
                Ok(Some(chunk)) => self.buffer.extend_from_slice(&chunk),
                Ok(None) => self.done = true,
                Err(source) => {
                    self.fail();
                    return Some(Err(Error::Transport {
                        path: self.path.clone(),
                        source,
                    }));
                }
            }
        }
    }

    fn fail(&mut self) {
        self.done = true;
        self.buffer.clear();
    }

    /// One line as an item; `None` for a blank line.
    fn parse(&mut self, line: &[u8]) -> Option<WatchItem> {
        let line = line.trim_ascii();
        if line.is_empty() {
            return None;
        }
        let event = match WatchEvent::from_line(line) {
            Ok(event) => event,
            Err(e) => {
                self.fail();
                return Some(Err(Error::Decode {
                    path: self.path.clone(),
                    message: e.to_string(),
                }));
            }
        };
        Some(Ok(match event {
            WatchEvent::Error(status)
                if status.code == 410 || matches!(status.reason.as_str(), "Expired" | "Gone") =>
            {
                self.fail();
                return Some(Err(Error::Gone(Box::new(ApiError {
                    code: 410,
                    path: self.path.clone(),
                    status,
                }))));
            }
            event => event.map(|mut object: Object| {
                if self.metadata_only {
                    keep_metadata(&mut object, &self.api_version, &self.kind);
                } else if object.kind() != Some("Table") {
                    object.fill_type(&self.api_version, &self.kind);
                }
                object
            }),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watch_paths() {
        let pods = ApiResource {
            version: "v1".into(),
            kind: "Pod".into(),
            plural: "pods".into(),
            namespaced: true,
            ..ApiResource::default()
        };
        let params = WatchParams {
            namespace: Some("shop"),
            label_selector: Some("app=web"),
            resource_version: Some("42"),
            as_table: true,
            ..WatchParams::default()
        };
        assert_eq!(
            watch_path(&pods, &params, 300),
            "/api/v1/namespaces/shop/pods?watch=true&allowWatchBookmarks=true&timeoutSeconds=300&resourceVersion=42&labelSelector=app%3Dweb&includeObject=Object"
        );
        assert_eq!(
            watch_path(&pods, &WatchParams::default(), 290),
            "/api/v1/pods?watch=true&allowWatchBookmarks=true&timeoutSeconds=290"
        );
    }

    #[test]
    fn timeouts_are_jittered() {
        for _ in 0..200 {
            assert!((270..=330).contains(&jittered_timeout_secs()));
        }
    }
}
