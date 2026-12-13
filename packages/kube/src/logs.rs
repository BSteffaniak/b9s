//! Container logs: `GET /api/v1/namespaces/{ns}/pods/{pod}/log`, streamed line by line,
//! and [`merge_logs`] to interleave several pods' streams by timestamp.

use std::{
    future::Future,
    pin::Pin,
    task::{Context, Poll},
    time::{Duration, Instant},
};

use b9s_kube_models::Timestamp;
use switchy_async::{
    stream::Stream,
    sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel},
};

use crate::{Client, Error, builtin, client::Call};

/// The longest log line kept; the rest of a longer line is dropped and the line marked
/// [`LogLine::truncated`].
pub const MAX_LOG_LINE: usize = 64 * 1024;
/// How long [`merge_logs`] holds a line for lines from other pods with earlier timestamps.
pub const MERGE_WINDOW: Duration = Duration::from_millis(200);

/// What to read (`kubectl logs` flags).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LogOptions {
    /// The container (required when the pod has more than one).
    pub container: Option<String>,
    /// Keep streaming new lines (`-f`); the stream then has no deadline.
    pub follow: bool,
    /// The previous terminated container's logs (`-p`).
    pub previous: bool,
    /// Prefix each line with the RFC 3339 time it was written, parsed into
    /// [`LogLine::timestamp`].
    pub timestamps: bool,
    /// Only lines newer than this many seconds.
    pub since_seconds: Option<i64>,
    /// Only the last this many lines.
    pub tail_lines: Option<i64>,
    /// Stop after this many bytes.
    pub limit_bytes: Option<i64>,
}

impl LogOptions {
    /// The query string, starting with `?` (empty when nothing is set).
    #[must_use]
    pub fn query(&self) -> String {
        let mut params: Vec<(&str, String)> = Vec::new();
        if let Some(container) = self.container.as_deref().filter(|c| !c.is_empty()) {
            params.push(("container", container.to_owned()));
        }
        if self.follow {
            params.push(("follow", "true".to_owned()));
        }
        if self.previous {
            params.push(("previous", "true".to_owned()));
        }
        if self.timestamps {
            params.push(("timestamps", "true".to_owned()));
        }
        if let Some(since) = self.since_seconds {
            params.push(("sinceSeconds", since.to_string()));
        }
        if let Some(tail) = self.tail_lines {
            params.push(("tailLines", tail.to_string()));
        }
        if let Some(limit) = self.limit_bytes {
            params.push(("limitBytes", limit.to_string()));
        }
        query_string(&params)
    }
}

/// `?a=1&b=2` with values encoded; empty for no parameters.
pub(crate) fn query_string(params: &[(&str, String)]) -> String {
    let mut out = String::new();
    for (i, (name, value)) in params.iter().enumerate() {
        out.push(if i == 0 { '?' } else { '&' });
        out.push_str(name);
        out.push('=');
        out.push_str(&b9s_kube_models::resource::encode_query(value));
    }
    out
}

/// One log line, without its line ending.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LogLine {
    /// The text (invalid UTF-8 replaced), without the timestamp prefix when one was parsed.
    pub text: String,
    /// The time the line was written, with [`LogOptions::timestamps`].
    pub timestamp: Option<Timestamp>,
    /// Whether the line was longer than [`MAX_LOG_LINE`] and cut.
    pub truncated: bool,
}

impl LogLine {
    fn parse(raw: &[u8], timestamps: bool, truncated: bool) -> Self {
        let raw = raw.strip_suffix(b"\r").unwrap_or(raw);
        let text = String::from_utf8_lossy(raw);
        if timestamps && let Some((timestamp, rest)) = Timestamp::parse_prefix(&text) {
            return Self {
                text: rest.to_owned(),
                timestamp: Some(timestamp),
                truncated,
            };
        }
        Self {
            text: text.into_owned(),
            timestamp: None,
            truncated,
        }
    }
}

impl Client {
    /// Stream a container's log. With [`LogOptions::follow`] the stream has no deadline
    /// and ends only when the container stops or the connection breaks; without it the
    /// client's per-request deadline bounds the whole read.
    ///
    /// # Errors
    ///
    /// * As [`Client::request`]: [`Error::NotFound`] for a missing pod, [`Error::Api`]
    ///   (400) for a missing or ambiguous container
    pub async fn logs(
        &self,
        namespace: &str,
        pod: &str,
        options: &LogOptions,
    ) -> Result<LogStream, Error> {
        let path = format!(
            "{}/log{}",
            builtin::pods().object_path(Some(namespace), pod),
            options.query()
        );
        let timeout = (!options.follow).then(|| self.timeout());
        let response = self
            .send(&Call {
                accept: "*/*",
                timeout,
                ..Call::get(&path)
            })
            .await?;
        log::debug!("streaming {path}");
        Ok(LogStream {
            reader: Some(LineReader {
                response,
                buffer: Vec::new(),
                done: false,
                discarding: false,
                timestamps: options.timestamps,
                path,
            }),
            pending: None,
        })
    }
}

type LogItem = Result<LogLine, Error>;
type ReadFuture = Pin<Box<dyn Future<Output = (LineReader, Option<LogItem>)> + Send>>;

/// A streaming log: a [`Stream`] of lines (or `next().await` directly). Dropping it closes
/// the connection. After an error item it ends.
pub struct LogStream {
    reader: Option<LineReader>,
    pending: Option<ReadFuture>,
}

// Never pinned in place: the reader only moves in and out of the boxed future.
impl Unpin for LogStream {}

impl std::fmt::Debug for LogStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LogStream")
            .field("reading", &self.pending.is_some())
            .finish_non_exhaustive()
    }
}

impl LogStream {
    /// The next line, `None` once the log has ended. Cancel-safe: dropping the future keeps
    /// any partly read line for the next call.
    pub async fn next(&mut self) -> Option<LogItem> {
        std::future::poll_fn(|cx| Pin::new(&mut *self).poll_next(cx)).await
    }
}

impl Stream for LogStream {
    type Item = LogItem;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<LogItem>> {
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
                if item.as_ref().is_some_and(Result::is_ok) {
                    this.reader = Some(reader);
                }
                Poll::Ready(item)
            }
        }
    }
}

struct LineReader {
    response: switchy_http::native::Response,
    buffer: Vec<u8>,
    done: bool,
    /// Dropping the rest of an overlong line up to its newline.
    discarding: bool,
    timestamps: bool,
    path: String,
}

impl LineReader {
    async fn next(mut self) -> (Self, Option<LogItem>) {
        let item = self.next_line().await;
        (self, item)
    }

    async fn next_line(&mut self) -> Option<LogItem> {
        loop {
            if let Some(line) = self.take_line() {
                return Some(Ok(line));
            }
            if self.done {
                let rest = std::mem::take(&mut self.buffer);
                return (!rest.is_empty() && !self.discarding)
                    .then(|| Ok(LogLine::parse(&rest, self.timestamps, false)));
            }
            match self.response.chunk().await {
                Ok(Some(chunk)) => self.buffer.extend_from_slice(&chunk),
                Ok(None) => self.done = true,
                Err(source) => {
                    self.done = true;
                    self.buffer.clear();
                    return Some(Err(Error::Transport {
                        path: self.path.clone(),
                        source,
                    }));
                }
            }
        }
    }

    /// A complete (or overlong) line from the buffer.
    fn take_line(&mut self) -> Option<LogLine> {
        loop {
            match self.buffer.iter().position(|&b| b == b'\n') {
                Some(end) => {
                    let line: Vec<u8> = self.buffer.drain(..=end).collect();
                    if std::mem::take(&mut self.discarding) {
                        continue;
                    }
                    let content = &line[..line.len() - 1];
                    let truncated = content.len() > MAX_LOG_LINE;
                    let content = &content[..content.len().min(MAX_LOG_LINE)];
                    return Some(LogLine::parse(content, self.timestamps, truncated));
                }
                None if self.discarding => {
                    self.buffer.clear();
                    return None;
                }
                None if self.buffer.len() > MAX_LOG_LINE => {
                    let head: Vec<u8> = self.buffer.drain(..MAX_LOG_LINE).collect();
                    self.buffer.clear();
                    self.discarding = true;
                    return Some(LogLine::parse(&head, self.timestamps, true));
                }
                None => return None,
            }
        }
    }
}

/// What [`MergedLogs::next_event`] reports.
#[derive(Debug)]
pub enum MergedEvent {
    /// A line (or an error) from the stream with this label.
    Line(String, LogItem),
    /// The stream with this label ended (its container stopped or restarted); the others
    /// go on. [`MergedLogs::add`] can open it again under the same label.
    Ended(String),
}

/// Several log streams interleaved, ordered by line timestamp as well as the streams allow
/// (see [`merge_logs`]). Dropping it stops every stream.
#[derive(Debug)]
pub struct MergedLogs {
    labels: Vec<String>,
    sender: UnboundedSender<(usize, Option<LogItem>)>,
    receiver: UnboundedReceiver<(usize, Option<LogItem>)>,
    tasks: Vec<switchy_async::task::JoinHandle<()>>,
    held: Vec<Held>,
    last_timestamp: Vec<Option<Timestamp>>,
    open: usize,
    sequence: u64,
    window: Duration,
}

#[derive(Debug)]
struct Held {
    key: (Timestamp, u64),
    arrived: Instant,
    stream: usize,
    line: LogLine,
}

/// Merge several pods' (or containers') log streams, each with a label, into one stream of
/// `(label, line)`.
///
/// Ordering is best-effort: each line is held for up to
/// [`MERGE_WINDOW`] after it arrives, and the held line with the earliest timestamp goes
/// first; lines without a timestamp (streams opened without
/// [`LogOptions::timestamps`]) sort at their stream's previous line, or their arrival.
/// Errors are passed on at once, labelled; the other streams continue.
#[must_use]
pub fn merge_logs(streams: Vec<(String, LogStream)>) -> MergedLogs {
    merge_logs_with_window(streams, MERGE_WINDOW)
}

/// As [`merge_logs`], holding lines for `window` (zero: arrival order).
#[must_use]
pub fn merge_logs_with_window(streams: Vec<(String, LogStream)>, window: Duration) -> MergedLogs {
    let (sender, receiver) = unbounded_channel();
    let mut labels = Vec::with_capacity(streams.len());
    let mut tasks = Vec::with_capacity(streams.len());
    for (index, (label, stream)) in streams.into_iter().enumerate() {
        labels.push(label);
        tasks.push(switchy_async::task::spawn(pump(
            index,
            stream,
            sender.clone(),
        )));
    }
    MergedLogs {
        last_timestamp: vec![None; labels.len()],
        open: labels.len(),
        labels,
        sender,
        receiver,
        tasks,
        held: Vec::new(),
        sequence: 0,
        window,
    }
}

async fn pump(
    index: usize,
    mut stream: LogStream,
    sender: UnboundedSender<(usize, Option<LogItem>)>,
) {
    loop {
        let item = stream.next().await;
        let end = item.is_none();
        if sender.send((index, item)).is_err() || end {
            return;
        }
    }
}

impl MergedLogs {
    /// The next `(label, line)`; `None` once every stream has ended.
    pub async fn next(&mut self) -> Option<(String, LogItem)> {
        loop {
            match self.next_event().await? {
                MergedEvent::Line(label, item) => return Some((label, item)),
                MergedEvent::Ended(_) => {}
            }
        }
    }

    /// Add a stream under `label` (a source opened again after it ended; its lines merge
    /// with the others').
    pub fn add(&mut self, label: String, stream: LogStream) {
        let index = self.labels.len();
        self.labels.push(label);
        self.last_timestamp.push(None);
        self.open += 1;
        self.tasks.push(switchy_async::task::spawn(pump(
            index,
            stream,
            self.sender.clone(),
        )));
    }

    /// The next line, or a stream's end; `None` once every stream has ended. Held lines of
    /// an ended stream still come out in order around its end.
    pub async fn next_event(&mut self) -> Option<MergedEvent> {
        loop {
            let oldest = self.held.iter().map(|h| h.arrived).min();
            let received = match oldest {
                Some(arrived) => {
                    let due = arrived + self.window;
                    let now = Instant::now();
                    if self.open == 0 || now >= due {
                        let (label, item) = self.release();
                        return Some(MergedEvent::Line(label, item));
                    }
                    match switchy_async::time::timeout(due - now, self.receiver.recv()).await {
                        Ok(received) => received,
                        Err(_) => continue,
                    }
                }
                None if self.open == 0 => return None,
                None => self.receiver.recv().await,
            };
            let Some((stream, item)) = received else {
                self.open = 0;
                continue;
            };
            match item {
                None => {
                    self.open = self.open.saturating_sub(1);
                    return Some(MergedEvent::Ended(self.labels[stream].clone()));
                }
                Some(Err(error)) => {
                    return Some(MergedEvent::Line(self.labels[stream].clone(), Err(error)));
                }
                Some(Ok(line)) => {
                    let timestamp = line
                        .timestamp
                        .or(self.last_timestamp[stream])
                        .unwrap_or_else(Timestamp::now);
                    self.last_timestamp[stream] = Some(timestamp);
                    self.sequence += 1;
                    self.held.push(Held {
                        key: (timestamp, self.sequence),
                        arrived: Instant::now(),
                        stream,
                        line,
                    });
                }
            }
        }
    }

    fn release(&mut self) -> (String, LogItem) {
        let index = self
            .held
            .iter()
            .enumerate()
            .min_by_key(|(_, h)| h.key)
            .map_or(0, |(i, _)| i);
        let held = self.held.swap_remove(index);
        (self.labels[held.stream].clone(), Ok(held.line))
    }
}

impl Drop for MergedLogs {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_query() {
        assert_eq!(LogOptions::default().query(), "");
        let options = LogOptions {
            container: Some("app".into()),
            follow: true,
            previous: true,
            timestamps: true,
            since_seconds: Some(60),
            tail_lines: Some(5),
            limit_bytes: Some(1024),
        };
        assert_eq!(
            options.query(),
            "?container=app&follow=true&previous=true&timestamps=true&sinceSeconds=60&tailLines=5&limitBytes=1024"
        );
    }

    #[test]
    fn parses_lines() {
        let line = LogLine::parse(b"2024-01-02T03:04:05.1Z hello\r", true, false);
        assert_eq!(line.text, "hello");
        assert_eq!(line.timestamp.unwrap().unix_seconds(), 1_704_164_645);
        let line = LogLine::parse(b"2024-01-02T03:04:05.1Z hello", false, false);
        assert_eq!(line.text, "2024-01-02T03:04:05.1Z hello");
        let line = LogLine::parse(b"no stamp \xff", true, false);
        assert_eq!(line.text, "no stamp \u{fffd}");
        assert!(line.timestamp.is_none());
    }
}
