//! Logs: a pod's, a workload's pods merged, or the marked rows', with
//! follow, wrap, timestamps, levels, queries and a bounded buffer.
//!
//! Logs live in the detail pane's Logs tab (pods and what runs or selects
//! pods). `l` shows the tab and resolves what is selected into pods
//! ([`crate::streams::resolve_pods`]) at once (the tab says what it is
//! waiting for). The tab follows the selection: [`FOLLOW_DEBOUNCE`] after
//! the selection last moved it streams the new object, so scrolling
//! through rows does not open a stream a row. Leaving the tab (another
//! tab, another screen, closing the detail) stops the stream. `alt+o` pops
//! the logs out into their own pane beside the detail, pinned to what they
//! show; closing that pane stops them, `alt+o` there puts them back.
//!
//! With several containers `l` asks which (or every one; a tab following
//! the selection streams every one); several sources get a colored prefix
//! each. Lines arrive in batches ([`Msg::Logs`]) and are kept
//! up to `[ui] log_lines` (older ones are dropped). Timestamps are always
//! asked for, so showing them is a toggle and merging orders by them.
//!
//! Each line is read once as it arrives ([`b9s_logs::Detector`], chosen
//! per container by `[[logs.formats]]`): its level (exact, never guessed),
//! its time, message and fields. The level shows in a gutter; JSON and
//! logfmt lines show compactly (`v` shows them raw), `enter` expands a line
//! into its fields.
//!
//! * Follow keeps the newest line in view; scrolling up pauses it, the end
//!   (`G`) or scrolling back down resumes it. Scrolling is in rows, so it
//!   works the same wrapped or not (`w`: off, soft, hard).
//! * `/` takes a query ([`b9s_logs::Query`]): matches are highlighted,
//!   `n`/`N` go to the next and previous, `m` shows only matching lines;
//!   `{`/`}` go to the previous and next warning or error.
//! * `p` (previous container), `c` (container) and `s` (since) restart the
//!   stream with the new flags.
//! * When the stream ends while following (the container restarted, the
//!   connection broke), b9s finds the pods again after a moment and goes on
//!   from the last line, below a divider (`— container restarted —`).
//! * Closing the pane (or leaving the tab) stops the stream.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use b9s_config::WrapMode;
use b9s_kube::LogLine;
use b9s_kube::models::Timestamp;
use b9s_logs::{Detector, Level, Query, Record};
use b9s_theme::Tone;
use bmux_tui::geometry::Rect;
use bmux_tui_components::uniform_list::UniformListState;
use bmux_tui_runtime::Update;

use crate::field::TextField;
use crate::msg::Msg;
use crate::state::{App, Focus, Modal};
use crate::streams::{LogEvent, LogPlan, LogSource, PodInfo, StreamTarget};

/// How long after a stream ends b9s looks for the pods again.
pub const RECONNECT: Duration = Duration::from_secs(2);
/// The divider between a stream and the one after a restart.
pub const RESTARTED: &str = "— container restarted —";
/// The divider after a stream broke and was opened again.
pub const RECONNECTED: &str = "— reconnected —";
/// How long the selection must stay put before the Logs tab follows it.
pub const FOLLOW_DEBOUNCE: Duration = Duration::from_millis(300);
/// The follow timer's command key (a newer move replaces the timer).
const FOLLOW_KEY: &str = "logs-follow";
/// Cells a sideways scroll moves.
pub const HSCROLL_STEP: usize = 16;
/// A scroll at least this far is a jump to the top or the end.
const JUMP: isize = 1 << 40;
/// Distinct values remembered per field for suggestions.
const VOCAB_VALUES: usize = 100;
/// Field keys remembered for suggestions.
const VOCAB_KEYS: usize = 200;
/// Longest field value remembered for suggestions.
const VOCAB_VALUE_LEN: usize = 60;

/// How far back a stream starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Since {
    /// The last lines.
    Tail(i64),
    /// Everything the node kept.
    All,
    /// The last seconds.
    Seconds(i64),
}

impl Since {
    /// The presets `s` offers, in order.
    pub const PRESETS: [Self; 5] = [
        Self::Tail(100),
        Self::Tail(1000),
        Self::All,
        Self::Seconds(300),
        Self::Seconds(3600),
    ];

    /// For the title and the picker (`tail 100`, `5m`).
    #[must_use]
    pub fn label(self) -> String {
        match self {
            Self::Tail(n) => format!("tail {n}"),
            Self::All => "everything".to_owned(),
            Self::Seconds(s) if s % 3600 == 0 => format!("{}h", s / 3600),
            Self::Seconds(s) => format!("{}m", s / 60),
        }
    }
}

/// Where the stream is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogStatus {
    /// Finding the pods.
    Resolving,
    /// Waiting for a container to be chosen.
    Choosing,
    /// Opening the streams.
    Connecting,
    /// Lines are coming.
    Streaming,
    /// The log ended (not following, or the previous container's).
    Ended,
    /// The stream ended; b9s looks again shortly.
    Reconnecting(String),
    /// Nothing could be streamed.
    Failed(String),
}

/// One line of the buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogEntry {
    /// Its position in the stream (stable while older lines are dropped).
    pub seq: u64,
    /// Its source's index (`None`: a divider or a note from b9s).
    pub source: Option<usize>,
    /// The text without escape sequences.
    pub text: String,
    /// The text as written, when it had escape sequences (colors).
    pub raw: Option<String>,
    /// When it was written.
    pub timestamp: Option<Timestamp>,
    /// What the line says about itself, read when it arrived.
    pub record: Record,
}

/// What the buffer has seen, for the query box's suggestions: counts of
/// levels, pods, containers, field keys and their frequent values.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Vocabulary {
    /// Lines per level name.
    pub levels: BTreeMap<String, usize>,
    /// Lines per pod.
    pub pods: BTreeMap<String, usize>,
    /// Lines per container.
    pub containers: BTreeMap<String, usize>,
    /// Field key → value → lines (values capped per key).
    pub fields: BTreeMap<String, BTreeMap<String, usize>>,
    /// Lines per field key.
    pub keys: BTreeMap<String, usize>,
}

fn bump(map: &mut BTreeMap<String, usize>, key: &str) {
    if let Some(n) = map.get_mut(key) {
        *n += 1;
    } else {
        map.insert(key.to_owned(), 1);
    }
}

impl Vocabulary {
    fn add(&mut self, record: &Record, pod: &str, container: &str) {
        if let Some(level) = record.level {
            bump(&mut self.levels, level.name());
        }
        if !pod.is_empty() {
            bump(&mut self.pods, pod);
        }
        if !container.is_empty() {
            bump(&mut self.containers, container);
        }
        for field in &record.fields {
            if !self.keys.contains_key(&field.key) && self.keys.len() >= VOCAB_KEYS {
                continue;
            }
            bump(&mut self.keys, &field.key);
            if field.json.is_some() || field.value.chars().count() > VOCAB_VALUE_LEN {
                continue;
            }
            let values = self.fields.entry(field.key.clone()).or_default();
            if values.contains_key(&field.value) || values.len() < VOCAB_VALUES {
                bump(values, &field.value);
            }
        }
    }
}

/// Which lines match the query, kept up to date as lines arrive (each
/// line is tested once per query).
#[derive(Debug, Clone, Default)]
pub struct Matches {
    /// The matching lines' `seq`s, oldest first.
    pub hits: VecDeque<u64>,
    /// Lines before this `seq` were tested.
    pub upto: u64,
}

/// A source's pod and container, for queries.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SourceNames {
    /// The pod.
    pub pod: String,
    /// The container (empty: the pod's only one).
    pub container: String,
    /// Its side of an Argo Rollout (`stable`, `canary`; empty otherwise).
    pub revision: String,
}

/// A position in the lines shown: the line (`seq`) and a row of it.
pub type RowPos = (u64, usize);

/// A logs view (the Logs tab's, or a popped-out pane's).
#[derive(Debug)]
#[allow(clippy::struct_excessive_bools)] // independent toggles, each a key
pub struct LogsView {
    /// The current stream (messages for others are dropped).
    pub stream: u64,
    /// What was asked for.
    pub targets: Vec<StreamTarget>,
    /// The title (`deployment/web`, `3 objects`).
    pub title: String,
    /// The pods found.
    pub pods: Vec<PodInfo>,
    /// The container chosen (`None`: every container).
    pub container: Option<String>,
    /// Each source's label (`web-7d9f-abcde`, `web-7d9f-abcde/sidecar`),
    /// by index; empty for a single source.
    pub sources: Vec<String>,
    /// Each source's pod and container, by index.
    pub names: Vec<SourceNames>,
    /// How each source's lines are read, by index.
    pub detectors: Vec<Arc<Detector>>,
    /// The streams' namespaces and pods (for saving).
    pub plan: Option<LogPlan>,
    /// The lines, oldest first (`seq`s consecutive).
    pub lines: VecDeque<LogEntry>,
    /// Lines kept at most.
    pub cap: usize,
    /// The next line's `seq`.
    pub next_seq: u64,
    /// Lines dropped off the front.
    pub dropped: u64,
    /// Lines in the buffer per level ([`Level`] order).
    pub counts: [usize; 6],
    /// What the buffer has seen (suggestions).
    pub vocabulary: Vocabulary,
    /// Keep the newest line in view.
    pub follow: bool,
    /// How long lines are shown.
    pub wrap: WrapMode,
    /// Cells scrolled sideways (wrap off).
    pub hscroll: usize,
    /// Structured lines as written, not compact.
    pub raw: bool,
    /// Show each line's time.
    pub timestamps: bool,
    /// The previous container's logs.
    pub previous: bool,
    /// How far back.
    pub since: Since,
    /// The row at the top while not following.
    pub top: Option<RowPos>,
    /// The query as typed.
    pub search: TextField,
    /// The query, parsed when it was typed.
    pub query: Query,
    /// Which lines match it.
    pub matches: Matches,
    /// Typing the query.
    pub searching: bool,
    /// Only lines matching the query are shown.
    pub only_matching: bool,
    /// The match `n`/`N` went to.
    pub current: Option<u64>,
    /// The line picked (a click, a jump): `enter` expands it.
    pub cursor: Option<u64>,
    /// Lines expanded into their fields.
    pub expanded: BTreeSet<u64>,
    /// The stream's state.
    pub status: LogStatus,
    /// When the last line arrived (where a reconnect goes on from).
    pub last_line: Option<Timestamp>,
    /// Lines arrived since the stream (re)opened.
    pub received: bool,
    /// With several containers, ask which (`l`); a stream following the
    /// selection streams every one rather than open a picker a row.
    pub ask_container: bool,
    /// Layout write-back: what the last frame drew.
    pub drawn: Drawn,
}

/// What the last frame drew (layout write-back).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Drawn {
    /// The lines drawn, top first (`seq`s).
    pub lines: Vec<u64>,
    /// The line of each row of the body, top first.
    pub rows_seq: Vec<Option<u64>>,
    /// Where the top was (the first row drawn).
    pub top: Option<RowPos>,
    /// The top when following (the scroll's end).
    pub bottom_top: Option<RowPos>,
    /// Rows of lines the pane has.
    pub rows: usize,
    /// Cells a row has.
    pub width: usize,
    /// The body (clicks pick a line).
    pub body: Option<Rect>,
    /// The footer row (the query helper grows up from it).
    pub footer: Option<Rect>,
}

/// The lines shown: every line, or the matching ones (positions in
/// [`LogsView::lines`]).
#[derive(Debug, Clone, Copy)]
pub enum Visible<'a> {
    /// Every line.
    All(usize),
    /// The lines with these `seq`s; the first line's `seq` is `front`.
    Hits {
        /// The first line's `seq`.
        front: u64,
        /// The matching `seq`s.
        hits: &'a VecDeque<u64>,
    },
}

impl Visible<'_> {
    /// How many.
    #[must_use]
    pub fn len(&self) -> usize {
        match self {
            Self::All(n) => *n,
            Self::Hits { hits, .. } => hits.len(),
        }
    }

    /// Whether none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The `i`th shown line's position in the buffer.
    #[must_use]
    pub fn index(&self, i: usize) -> usize {
        match self {
            Self::All(_) => i,
            Self::Hits { front, hits } => {
                usize::try_from(hits[i].saturating_sub(*front)).unwrap_or(usize::MAX)
            }
        }
    }
}

impl LogsView {
    /// A pane for `targets`, its stream `stream`.
    #[must_use]
    pub fn new(stream: u64, targets: Vec<StreamTarget>, cap: usize) -> Self {
        let title = match targets.as_slice() {
            [one] => one.label(),
            many => format!("{} objects", many.len()),
        };
        // A container row's target names its container: no picker.
        let container = match targets.as_slice() {
            [one] => crate::containers::narrowed(one.object.as_ref()).map(str::to_owned),
            _ => None,
        };
        Self {
            stream,
            targets,
            title,
            pods: Vec::new(),
            container,
            sources: Vec::new(),
            names: Vec::new(),
            detectors: Vec::new(),
            plan: None,
            lines: VecDeque::new(),
            cap: cap.max(100),
            next_seq: 0,
            dropped: 0,
            counts: [0; 6],
            vocabulary: Vocabulary::default(),
            follow: true,
            wrap: WrapMode::default(),
            hscroll: 0,
            raw: false,
            timestamps: false,
            previous: false,
            since: Since::Tail(1000),
            top: None,
            search: TextField::new("search: words, level:warn, f.key:value, /regex/"),
            query: Query::default(),
            matches: Matches::default(),
            searching: false,
            only_matching: false,
            current: None,
            cursor: None,
            expanded: BTreeSet::new(),
            status: LogStatus::Resolving,
            last_line: None,
            received: false,
            ask_container: true,
            drawn: Drawn::default(),
        }
    }

    /// Every container name across the pods, in order.
    #[must_use]
    pub fn container_names(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for pod in &self.pods {
            for c in &pod.containers {
                if !out.contains(c) {
                    out.push(c.clone());
                }
            }
        }
        out
    }

    /// The streams for the pods and the container chosen, and their labels
    /// (none for a single stream).
    #[must_use]
    pub fn sources_for(&self) -> (Vec<LogSource>, Vec<String>) {
        let mut sources = Vec::new();
        let mut labels = Vec::new();
        let several_pods = self.pods.len() > 1;
        for pod in &self.pods {
            let containers: Vec<&String> = pod
                .containers
                .iter()
                .filter(|x| self.container.as_ref().is_none_or(|c| *x == c))
                .collect();
            let several_containers = containers.len() > 1;
            if containers.is_empty() && self.container.is_none() {
                sources.push(LogSource {
                    namespace: pod.namespace.clone(),
                    pod: pod.name.clone(),
                    container: None,
                });
                labels.push(pod.name.clone());
            }
            for c in containers {
                sources.push(LogSource {
                    namespace: pod.namespace.clone(),
                    pod: pod.name.clone(),
                    container: Some(c.clone()),
                });
                labels.push(match (several_pods, several_containers) {
                    (true, true) => format!("{}/{c}", pod.name),
                    (true, false) => pod.name.clone(),
                    _ => c.clone(),
                });
            }
        }
        if sources.len() <= 1 {
            labels.clear();
        }
        (sources, labels)
    }

    /// How each of `sources` is read: the first `[[logs.formats]]` rule
    /// that matches its pod and container, else detection.
    pub fn read_with(&mut self, sources: &[LogSource], rules: &b9s_logs::Rules) {
        let empty = BTreeMap::new();
        self.names = sources
            .iter()
            .map(|s| SourceNames {
                pod: s.pod.clone(),
                container: s.container.clone().unwrap_or_default(),
                revision: String::new(),
            })
            .collect();
        // A rollout's pods: which side each is (`revision:` in the query,
        // and before each line's source).
        if let Some(rollout) = self.targets.iter().find_map(|t| {
            t.object.as_ref().filter(|o| {
                b9s_kube::models::argo::object_is(o, b9s_kube::models::rollouts::ROLLOUT)
            })
        }) {
            for (i, s) in sources.iter().enumerate() {
                let side = self
                    .pods
                    .iter()
                    .find(|p| (&p.namespace, &p.name) == (&s.namespace, &s.pod))
                    .and_then(|p| crate::argo::pod_side(rollout, &p.labels));
                if let Some(side) = side {
                    side.clone_into(&mut self.names[i].revision);
                    if let Some(label) = self.sources.get_mut(i) {
                        *label = format!("{side} {label}");
                    }
                }
            }
        }
        self.detectors = sources
            .iter()
            .map(|s| {
                let labels = self
                    .pods
                    .iter()
                    .find(|p| (&p.namespace, &p.name) == (&s.namespace, &s.pod))
                    .map_or(&empty, |p| &p.labels);
                rules.detector(&b9s_logs::SourceFacts {
                    namespace: &s.namespace,
                    pod: &s.pod,
                    container: s.container.as_deref(),
                    labels,
                })
            })
            .collect();
    }

    /// `kubectl logs` flags for the next stream; `resume` goes on from the
    /// last line (a reconnect).
    #[must_use]
    pub fn options(&self, resume: Option<i64>) -> b9s_kube::LogOptions {
        let mut options = b9s_kube::LogOptions {
            follow: !self.previous,
            previous: self.previous,
            timestamps: true,
            ..b9s_kube::LogOptions::default()
        };
        if let Some(seconds) = resume {
            options.since_seconds = Some(seconds.max(1));
            return options;
        }
        match self.since {
            Since::Tail(n) => options.tail_lines = Some(n),
            Since::All => {}
            Since::Seconds(s) => options.since_seconds = Some(s),
        }
        options
    }

    /// Append a batch (each line read once, here), dropping the oldest
    /// lines past the cap.
    pub fn push_lines(&mut self, batch: Vec<(usize, LogLine)>, now: Timestamp) {
        let auto = Detector::auto();
        for (source, line) in batch {
            let raw = crate::ansi::has_escapes(&line.text).then(|| line.text.clone());
            let text = if raw.is_some() {
                crate::ansi::strip(&line.text)
            } else {
                line.text
            };
            let record = self
                .detectors
                .get(source)
                .map_or(&auto, |d| d.as_ref())
                .parse(&text);
            if let Some(names) = self.names.get(source) {
                self.vocabulary.add(&record, &names.pod, &names.container);
            } else {
                self.vocabulary.add(&record, "", "");
            }
            self.push(LogEntry {
                seq: 0,
                source: Some(source),
                text,
                raw,
                timestamp: line.timestamp,
                record,
            });
        }
        self.last_line = Some(now);
        self.received = true;
        self.refresh_matches();
    }

    /// Append a line from b9s (a divider, an error).
    pub fn push_note(&mut self, text: impl Into<String>) {
        self.push(LogEntry {
            seq: 0,
            source: None,
            text: text.into(),
            raw: None,
            timestamp: None,
            record: Record::plain(),
        });
        self.refresh_matches();
    }

    fn push(&mut self, mut entry: LogEntry) {
        entry.seq = self.next_seq;
        self.next_seq += 1;
        if let Some(level) = entry.record.level {
            self.counts[level as usize] += 1;
        }
        self.lines.push_back(entry);
        while self.lines.len() > self.cap {
            if let Some(old) = self.lines.pop_front() {
                if let Some(level) = old.record.level {
                    self.counts[level as usize] -= 1;
                }
                self.expanded.remove(&old.seq);
            }
            self.dropped += 1;
        }
    }

    /// Forget every line (a new stream, or `ctrl+l`).
    pub fn clear(&mut self) {
        self.lines.clear();
        self.counts = [0; 6];
        self.vocabulary = Vocabulary::default();
        self.expanded.clear();
        self.top = None;
        self.current = None;
        self.cursor = None;
        self.follow = true;
        self.matches = Matches {
            hits: VecDeque::new(),
            upto: self.next_seq,
        };
    }

    /// Lines at `level` in the buffer.
    #[must_use]
    pub const fn count(&self, level: Level) -> usize {
        self.counts[level as usize]
    }

    /// Whether lines get a level gutter (some line in the buffer has a
    /// level).
    #[must_use]
    pub fn gutter(&self) -> bool {
        self.counts.iter().any(|n| *n > 0)
    }

    /// A new query: parse it, and test every line against it.
    pub fn set_query(&mut self, query: Query) {
        self.query = query;
        self.current = None;
        self.matches = Matches::default();
        self.refresh_matches();
    }

    /// Test the lines that arrived since, and forget dropped ones.
    pub fn refresh_matches(&mut self) {
        let front = self.lines.front().map_or(self.next_seq, |e| e.seq);
        while self.matches.hits.front().is_some_and(|s| *s < front) {
            self.matches.hits.pop_front();
        }
        if self.query.is_empty() {
            self.matches.hits.clear();
            self.matches.upto = self.next_seq;
            return;
        }
        let from = self.matches.upto.max(front);
        let start = usize::try_from(from - front).unwrap_or(usize::MAX);
        let empty = SourceNames::default();
        for entry in self.lines.iter().skip(start) {
            let names = entry
                .source
                .and_then(|s| self.names.get(s))
                .unwrap_or(&empty);
            let facts = b9s_logs::Facts {
                text: &entry.text,
                record: &entry.record,
                pod: &names.pod,
                container: &names.container,
                revision: &names.revision,
            };
            if self.query.matches(&facts) {
                self.matches.hits.push_back(entry.seq);
            }
        }
        self.matches.upto = self.next_seq;
    }

    /// Whether a line matches the query.
    #[must_use]
    pub fn matches(&self, entry: &LogEntry) -> bool {
        !self.query.is_empty() && self.matches.hits.binary_search(&entry.seq).is_ok()
    }

    /// The line with `seq`.
    #[must_use]
    pub fn entry(&self, seq: u64) -> Option<&LogEntry> {
        let front = self.lines.front()?.seq;
        self.lines
            .get(usize::try_from(seq.checked_sub(front)?).ok()?)
    }

    /// The lines shown: every line, or those matching.
    #[must_use]
    pub fn visible(&self) -> Visible<'_> {
        if self.only_matching && !self.query.is_empty() {
            return Visible::Hits {
                front: self.lines.front().map_or(0, |e| e.seq),
                hits: &self.matches.hits,
            };
        }
        Visible::All(self.lines.len())
    }

    /// The position in `visible` of the first line at or after `seq`.
    pub(crate) fn position(&self, visible: &Visible<'_>, seq: u64) -> usize {
        let (mut lo, mut hi) = (0, visible.len());
        while lo < hi {
            let mid = usize::midpoint(lo, hi);
            if self.lines[visible.index(mid)].seq < seq {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo.min(visible.len().saturating_sub(1))
    }

    /// Rows the `i`th shown line takes at the width last drawn.
    fn rows_at(&self, visible: &Visible<'_>, i: usize) -> usize {
        crate::log_layout::count(self, &self.lines[visible.index(i)], self.drawn.width)
    }

    /// Scroll by `delta` rows: up pauses following; reaching the end
    /// follows again.
    pub fn scroll(&mut self, delta: isize) {
        let visible = self.visible();
        if visible.is_empty() {
            return;
        }
        if delta <= -JUMP {
            let first = self.lines[visible.index(0)].seq;
            self.follow = false;
            self.top = Some((first, 0));
            return;
        }
        if delta >= JUMP {
            self.follow = true;
            self.top = None;
            return;
        }
        let at = |pos: Option<RowPos>| pos.map(|(seq, row)| (self.position(&visible, seq), row));
        let end = at(self.drawn.bottom_top).unwrap_or((visible.len() - 1, 0));
        let (mut i, mut row) = if self.follow {
            end
        } else {
            at(self.top.or(self.drawn.top)).unwrap_or((0, 0))
        };
        let mut remaining = delta.unsigned_abs();
        if delta > 0 {
            loop {
                let n = self.rows_at(&visible, i);
                if row + remaining < n {
                    row += remaining;
                    break;
                }
                remaining -= n - row;
                if i + 1 >= visible.len() {
                    row = n - 1;
                    break;
                }
                i += 1;
                row = 0;
            }
            if (i, row) >= end {
                self.follow = true;
                self.top = None;
                return;
            }
        } else {
            loop {
                if remaining <= row {
                    row -= remaining;
                    break;
                }
                remaining -= row;
                if i == 0 {
                    row = 0;
                    break;
                }
                i -= 1;
                row = self.rows_at(&visible, i);
            }
        }
        let seq = self.lines[visible.index(i)].seq;
        self.follow = false;
        self.top = Some((seq, row));
    }

    /// Put the line `seq` in view a few lines below the top, the cursor on
    /// it.
    fn reveal(&mut self, seq: u64) {
        let visible = self.visible();
        if visible.is_empty() {
            return;
        }
        let pos = self.position(&visible, seq);
        let context = (self.drawn.rows / 3).min(pos);
        let top = self.lines[visible.index(pos - context)].seq;
        self.follow = false;
        self.cursor = Some(seq);
        self.top = Some((top, 0));
    }

    /// Where a search starts: the current match, else the cursor.
    fn search_from(&self) -> Option<u64> {
        self.current.or(self.cursor)
    }

    /// Go to the next (or previous) match after the current one, or after
    /// the top line. `false`: none.
    pub fn find(&mut self, forward: bool) -> bool {
        let hits = &self.matches.hits;
        // From the current match; the first search starts at the oldest
        // line (`n`) or the newest (`N`).
        let found = match (self.search_from(), forward) {
            (Some(from), true) => hits.iter().copied().find(|s| *s > from),
            (Some(from), false) => hits.iter().copied().rfind(|s| *s < from),
            (None, true) => hits.front().copied(),
            (None, false) => hits.back().copied(),
        };
        let Some(seq) = found else {
            return false;
        };
        self.current = Some(seq);
        self.reveal(seq);
        true
    }

    /// Go to the next (or previous) warning or worse shown. `false`: none.
    pub fn find_problem(&mut self, forward: bool) -> bool {
        let visible = self.visible();
        let problem = |i: usize| {
            let entry = &self.lines[visible.index(i)];
            entry
                .record
                .level
                .is_some_and(Level::is_problem)
                .then_some(entry.seq)
        };
        let from = self
            .cursor
            .or(self.current)
            .map(|seq| self.position(&visible, seq));
        let found = match (from, forward) {
            (Some(p), true) => (p + 1..visible.len()).find_map(problem),
            (Some(p), false) => (0..p).rev().find_map(problem),
            (None, true) => (0..visible.len()).find_map(problem),
            (None, false) => (0..visible.len()).rev().find_map(problem),
        };
        let Some(seq) = found else {
            return false;
        };
        self.reveal(seq);
        true
    }

    /// Expand the cursor's line into its fields, or fold it back (no
    /// cursor: the last line drawn). `false`: it has none.
    pub fn toggle_expanded(&mut self) -> bool {
        let Some(seq) = self
            .cursor
            .or(self.current)
            .or_else(|| self.drawn.lines.last().copied())
        else {
            return false;
        };
        if self.expanded.remove(&seq) {
            return true;
        }
        if !self.entry(seq).is_some_and(crate::log_layout::expandable) {
            return false;
        }
        self.cursor = Some(seq);
        self.expanded.insert(seq);
        true
    }

    /// A line as shown (as saved and copied): its time and source when
    /// they are shown, then its text.
    #[must_use]
    pub fn plain(&self, entry: &LogEntry) -> String {
        let mut out = String::new();
        if self.timestamps
            && let Some(t) = entry.timestamp
        {
            out.push_str(&t.to_rfc3339());
            out.push(' ');
        }
        if let Some(label) = entry.source.and_then(|s| self.sources.get(s)) {
            out.push_str(label);
            out.push(' ');
        }
        out.push_str(&entry.text);
        out
    }
}

/// Where `ctrl+s` saves: `<dir>/<context>-<namespace>-<name>-<time>.log`.
#[must_use]
pub fn default_log_path(
    dir: &Path,
    context: &str,
    namespace: &str,
    name: &str,
    now: Timestamp,
) -> PathBuf {
    let clean = |s: &str| -> String {
        s.chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                    c
                } else {
                    '-'
                }
            })
            .collect()
    };
    let time: String = now
        .to_rfc3339()
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect();
    dir.join(format!(
        "{}-{}-{}-{time}.log",
        clean(context),
        clean(namespace),
        clean(name)
    ))
}

/// What a choice menu chooses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChoicePurpose {
    /// The logs' container (`None`: every one), by row.
    LogsContainer(LogsSlot, Vec<Option<String>>),
    /// How far back the logs go, by row.
    LogsSince(LogsSlot),
    /// A session's container, by row.
    SessionContainer {
        /// Exec or attach.
        kind: crate::streams::SessionKind,
        /// The pod's namespace.
        namespace: String,
        /// The pod.
        pod: String,
        /// The containers, by row.
        containers: Vec<String>,
    },
    /// The container whose image to set, by row (with its image).
    ImageContainer {
        /// What to set it on.
        targets: Vec<crate::writes::Target>,
        /// The containers and their images, by row.
        containers: Vec<(String, String)>,
    },
    /// The revision to roll a Helm release back to, by row.
    HelmRollback(Vec<u32>),
    /// The deployment to roll an Argo CD app back to, by row (its ids).
    ArgoRollback {
        /// The app.
        target: Box<crate::writes::Target>,
        /// The history ids, by row.
        ids: Vec<i64>,
    },
    /// The revision to diff a Helm release's latest with, by row.
    HelmDiff(Vec<u32>),
    /// What uses an object: where each row jumps (the first: the graph).
    UsedBy(Vec<crate::used_by_ui::Jump>),
    /// The saved files, by row.
    SavedFiles(Vec<std::path::PathBuf>),
    /// Your background commands' past runs, by row (their ids).
    CommandRuns(Vec<u64>),
}

/// A menu of choices (containers, presets).
#[derive(Debug, Clone)]
pub struct Choice {
    /// Its title.
    pub title: String,
    /// Each row's label and hint.
    pub items: Vec<(String, String)>,
    /// The highlighted row.
    pub rows: UniformListState,
    /// What choosing does.
    pub purpose: ChoicePurpose,
}

/// Where a logs view is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogsSlot {
    /// The detail pane's Logs tab: it follows the selection.
    Tab,
    /// Its own pane beside the detail, pinned to what it shows.
    Popped,
}

/// Whether two lists of targets are the same objects.
fn same_targets(a: &[StreamTarget], b: &[StreamTarget]) -> bool {
    let key = |t: &StreamTarget| {
        (
            t.resource.group.clone(),
            t.resource.kind.clone(),
            t.namespace.clone(),
            t.name.clone(),
            crate::containers::narrowed(t.object.as_ref()).map(str::to_owned),
        )
    };
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| key(x) == key(y))
}

impl App {
    /// A new stream id.
    pub const fn next_stream(&mut self) -> u64 {
        self.streams += 1;
        self.streams
    }

    /// The logs view in `slot`.
    #[must_use]
    pub const fn logs_view(&self, slot: LogsSlot) -> Option<&LogsView> {
        match slot {
            LogsSlot::Tab => self.logs.as_ref(),
            LogsSlot::Popped => self.popped_logs.as_ref(),
        }
    }

    /// The logs view in `slot`, to change.
    pub const fn logs_view_mut(&mut self, slot: LogsSlot) -> Option<&mut LogsView> {
        match slot {
            LogsSlot::Tab => self.logs.as_mut(),
            LogsSlot::Popped => self.popped_logs.as_mut(),
        }
    }

    /// The slot whose view streams `stream`.
    fn slot_of(&self, stream: u64) -> Option<LogsSlot> {
        [LogsSlot::Tab, LogsSlot::Popped]
            .into_iter()
            .find(|slot| self.logs_view(*slot).is_some_and(|v| v.stream == stream))
    }

    /// The logs the keys act on: the popped-out pane's while it has the
    /// keyboard, else the Logs tab's.
    #[must_use]
    pub fn logs_slot(&self) -> LogsSlot {
        if self.focus == Focus::Logs {
            LogsSlot::Popped
        } else {
            LogsSlot::Tab
        }
    }

    /// The logs the keys act on.
    #[must_use]
    pub fn focused_logs(&self) -> Option<&LogsView> {
        self.logs_view(self.logs_slot())
    }

    /// What logs can be shown for now: the selected (or marked) objects
    /// that have pods.
    fn log_targets(&self) -> Vec<StreamTarget> {
        self.stream_targets()
            .into_iter()
            .filter(|t| crate::streams::has_pods(&t.resource))
            .collect()
    }

    /// Show the logs of what is selected in the detail pane's Logs tab
    /// (`l`, or a click on the tab).
    pub fn open_logs(&mut self) -> Update<Msg> {
        let targets = self.log_targets();
        if targets.is_empty() {
            self.toast(
                Tone::Info,
                "Logs come from pods, workloads and services: select one",
            );
            return Update::redraw();
        }
        if self.cluster.client.is_none() {
            self.toast(Tone::Warning, "Not connected");
            return Update::redraw();
        }
        let update = self.set_detail_tab(crate::state::DetailTab::Logs);
        // Already streaming these: just show them.
        if self.logs.as_ref().is_some_and(|v| {
            same_targets(&v.targets, &targets) && !matches!(v.status, LogStatus::Failed(_))
        }) {
            return update;
        }
        update.merge(self.start_logs(targets, true))
    }

    /// Start the Logs tab's stream for `targets`; `ask`: with several
    /// containers, ask which (a stream that follows the selection streams
    /// every one instead).
    fn start_logs(&mut self, targets: Vec<StreamTarget>, ask: bool) -> Update<Msg> {
        let Some(client) = self.cluster.client.clone() else {
            return Update::none();
        };
        let stream = self.next_stream();
        let cap = self.config.ui.log_lines;
        let mut view = LogsView::new(stream, targets.clone(), cap);
        view.ask_container = ask;
        view.wrap = self.config.logs.wrap;
        if let Some(old) = self.logs.as_ref().or(self.popped_logs.as_ref()) {
            view.wrap = old.wrap;
            view.raw = old.raw;
            view.timestamps = old.timestamps;
            view.since = old.since;
        }
        let cancel = self.close_logs_in(LogsSlot::Tab);
        self.logs = Some(view);
        cancel
            .merge(Update::redraw())
            .with_command(crate::streams::resolve_logs(stream, client, targets))
    }

    /// Whether the detail pane shows (or is about to show) the Logs tab.
    fn logs_tab_open(&self) -> bool {
        self.tab == crate::state::Screen::Resources
            && self.pane_open(crate::panes::PaneId::ResourceDetail)
            && self.resources.detail.tab == crate::state::DetailTab::Logs
    }

    /// Follow the selection once it settles: the Logs tab switches to it
    /// [`FOLLOW_DEBOUNCE`] after the last move ([`Msg::LogsFollow`]).
    #[must_use]
    pub fn follow_logs_soon(&self) -> Update<Msg> {
        if !self.logs_tab_open() {
            return Update::none();
        }
        Update::none().with_command(crate::streams::later(
            FOLLOW_KEY,
            FOLLOW_DEBOUNCE,
            Msg::LogsFollow,
        ))
    }

    /// The Logs tab streams what is selected now: a new stream when that
    /// changed, none when nothing selected has logs.
    pub fn follow_logs(&mut self) -> Update<Msg> {
        if !self.logs_tab_open() {
            return Update::none();
        }
        let targets = self.log_targets();
        if targets.is_empty() {
            return self.close_logs_in(LogsSlot::Tab);
        }
        if self
            .logs
            .as_ref()
            .is_some_and(|v| same_targets(&v.targets, &targets))
        {
            return Update::none();
        }
        self.start_logs(targets, false)
    }

    /// The pods were found (or not).
    pub fn logs_resolved(
        &mut self,
        stream: u64,
        result: Result<Vec<PodInfo>, String>,
    ) -> Update<Msg> {
        let Some(slot) = self.slot_of(stream) else {
            return Update::none();
        };
        let Some(view) = self.logs_view_mut(slot) else {
            return Update::none();
        };
        let reconnecting = matches!(view.status, LogStatus::Reconnecting(_));
        match result {
            Err(e) if reconnecting => {
                view.status = LogStatus::Reconnecting(e);
                let msg = Msg::LogsReconnect { stream };
                return Update::redraw().with_command(crate::streams::later(
                    &format!("logs-reconnect-{stream}"),
                    RECONNECT * 2,
                    msg,
                ));
            }
            Err(e) => {
                view.status = LogStatus::Failed(e);
                return Update::redraw();
            }
            Ok(pods) if pods.is_empty() => {
                view.status = LogStatus::Failed("no pods".to_owned());
                return Update::redraw();
            }
            Ok(pods) => view.pods = pods,
        }
        if reconnecting {
            return self.restart_logs(slot, true);
        }
        // Several containers: which one (or every one)?
        let names = view.container_names();
        if names.len() > 1 && view.container.is_none() && view.ask_container {
            view.status = LogStatus::Choosing;
            return self.choose_logs_container(slot);
        }
        self.restart_logs(slot, false)
    }

    /// Offer the containers (and every one).
    pub fn choose_logs_container(&mut self, slot: LogsSlot) -> Update<Msg> {
        let Some(view) = self.logs_view(slot) else {
            return Update::none();
        };
        let names = view.container_names();
        if names.len() <= 1 {
            self.toast(Tone::Info, "Only one container");
            return Update::redraw();
        }
        let mut items = vec![(
            "every container".to_owned(),
            format!("{} merged", names.len()),
        )];
        let mut values = vec![None];
        for name in &names {
            let pods = view
                .pods
                .iter()
                .filter(|p| p.containers.contains(name))
                .count();
            items.push((name.clone(), crate::ui::plural(pods, "pod", "pods")));
            values.push(Some(name.clone()));
        }
        let selected = values
            .iter()
            .position(|v| *v == view.container)
            .unwrap_or(0);
        let rows = UniformListState {
            selected,
            ..UniformListState::default()
        };
        self.modal = Some(Modal::Choice(Choice {
            title: "Container".to_owned(),
            items,
            rows,
            purpose: ChoicePurpose::LogsContainer(slot, values),
        }));
        Update::redraw()
    }

    /// Offer how far back.
    pub fn choose_logs_since(&mut self, slot: LogsSlot) -> Update<Msg> {
        let Some(view) = self.logs_view(slot) else {
            return Update::none();
        };
        let items = Since::PRESETS
            .iter()
            .map(|s| {
                let hint = match s {
                    Since::Tail(_) => "lines",
                    Since::All => "all the node kept",
                    Since::Seconds(_) => "of time",
                };
                (s.label(), hint.to_owned())
            })
            .collect();
        let rows = UniformListState {
            selected: Since::PRESETS
                .iter()
                .position(|s| *s == view.since)
                .unwrap_or(0),
            ..UniformListState::default()
        };
        self.modal = Some(Modal::Choice(Choice {
            title: "Since".to_owned(),
            items,
            rows,
            purpose: ChoicePurpose::LogsSince(slot),
        }));
        Update::redraw()
    }

    /// (Re)open the stream with the view's flags: a fresh buffer, or, on a
    /// reconnect, a divider and the lines since the last one.
    pub fn restart_logs(&mut self, slot: LogsSlot, reconnect: bool) -> Update<Msg> {
        let Some(client) = self.cluster.client.clone() else {
            return Update::none();
        };
        let now = self.now();
        let stream = self.next_stream();
        let (rules, _) = b9s_logs::Rules::compile(&self.config.logs.formats);
        let Some(view) = self.logs_view_mut(slot) else {
            return Update::none();
        };
        let cancel = Update::redraw().cancel_subscription(crate::streams::logs_key(view.stream));
        view.stream = stream;
        let resume = if reconnect {
            let divider = match &view.status {
                LogStatus::Reconnecting(why) if why.is_empty() => RESTARTED,
                _ => RECONNECTED,
            };
            if view.received {
                view.push_note(divider);
            }
            Some(
                view.last_line
                    .map_or(1, |t| now.unix_seconds() - t.unix_seconds() + 1),
            )
        } else {
            view.clear();
            None
        };
        let (sources, labels) = view.sources_for();
        if sources.is_empty() {
            view.status = LogStatus::Failed("no such container in these pods".to_owned());
            return cancel;
        }
        view.sources = labels;
        view.read_with(&sources, &rules);
        view.received = false;
        view.status = LogStatus::Connecting;
        let plan = LogPlan {
            sources,
            options: view.options(resume),
        };
        view.plan = Some(plan.clone());
        cancel.with_subscription(crate::streams::logs(stream, client, plan))
    }

    /// News from a stream.
    pub fn on_logs(&mut self, stream: u64, event: LogEvent) -> Update<Msg> {
        let now = self.now();
        let Some(view) = self
            .slot_of(stream)
            .and_then(|slot| self.logs_view_mut(slot))
        else {
            return Update::none();
        };
        match event {
            LogEvent::Opened => view.status = LogStatus::Streaming,
            LogEvent::Lines(batch) => {
                view.status = LogStatus::Streaming;
                view.push_lines(batch, now);
            }
            LogEvent::SourceError { source, error } => {
                let label = view
                    .sources
                    .get(source)
                    .map_or_else(String::new, |l| format!("{l}: "));
                view.push_note(format!("✗ {label}{error}"));
            }
            LogEvent::SourceRestarted { source } => {
                let label = view.sources.get(source).cloned().or_else(|| {
                    let plan = view.plan.as_ref()?;
                    plan.sources.get(source).map(|s| s.pod.clone())
                });
                let label = label.unwrap_or_else(|| "the container".to_owned());
                view.push_note(format!("— {label} restarted —"));
            }
            LogEvent::Ended | LogEvent::Failed(_) if view.previous => {
                view.status = match event {
                    LogEvent::Failed(e) => LogStatus::Failed(e),
                    _ => LogStatus::Ended,
                };
            }
            LogEvent::Ended | LogEvent::Failed(_) => {
                // A container restarted (or the connection broke): look again.
                view.status = LogStatus::Reconnecting(match event {
                    LogEvent::Failed(e) => e,
                    _ => String::new(),
                });
                return Update::redraw().with_command(crate::streams::later(
                    &format!("logs-reconnect-{stream}"),
                    RECONNECT,
                    Msg::LogsReconnect { stream },
                ));
            }
        }
        Update::redraw()
    }

    /// Time to look for the pods again.
    pub fn logs_reconnect(&mut self, stream: u64) -> Update<Msg> {
        let Some(client) = self.cluster.client.clone() else {
            return Update::none();
        };
        let Some(view) = self
            .slot_of(stream)
            .and_then(|slot| self.logs_view_mut(slot))
        else {
            return Update::none();
        };
        if !matches!(view.status, LogStatus::Reconnecting(_)) {
            return Update::none();
        }
        Update::redraw().with_command(crate::streams::resolve_logs(
            stream,
            client,
            view.targets.clone(),
        ))
    }

    /// Stop the logs in `slot` (a popped-out pane closes).
    pub fn close_logs_in(&mut self, slot: LogsSlot) -> Update<Msg> {
        let view = match slot {
            LogsSlot::Tab => self.logs.take(),
            LogsSlot::Popped => self.popped_logs.take(),
        };
        let Some(view) = view else {
            return Update::none();
        };
        if slot == LogsSlot::Popped && self.focus == Focus::Logs {
            self.focus = Focus::List;
        }
        Update::redraw().cancel_subscription(crate::streams::logs_key(view.stream))
    }

    /// Stop every logs stream (the context changed, b9s quits).
    pub fn close_logs(&mut self) -> Update<Msg> {
        self.close_logs_in(LogsSlot::Tab)
            .merge(self.close_logs_in(LogsSlot::Popped))
    }

    /// Pop the logs the keys act on out into their own pane, pinned to
    /// what they show (the detail goes back to Describe); popped out, back
    /// into the detail's Logs tab, which follows the selection again.
    pub fn pop_logs(&mut self) -> Update<Msg> {
        match self.logs_slot() {
            LogsSlot::Tab => {
                if self.logs.is_none() {
                    return Update::none();
                }
                // One pinned pane: an older one stops.
                let update = self.close_logs_in(LogsSlot::Popped);
                self.popped_logs = self.logs.take();
                self.resources.detail.tab = crate::state::DetailTab::Describe;
                self.resources.detail.scroll = 0;
                self.focus = Focus::Logs;
                update.merge(Update::redraw())
            }
            LogsSlot::Popped => {
                let Some(view) = self.popped_logs.take() else {
                    return Update::none();
                };
                let update = self.close_logs_in(LogsSlot::Tab);
                self.logs = Some(view);
                update
                    .merge(self.set_detail_tab(crate::state::DetailTab::Logs))
                    .merge(self.follow_logs_soon())
            }
        }
    }

    /// A choice was made.
    pub fn choose(&mut self, choice: Choice) -> Update<Msg> {
        let index = choice.rows.selected;
        match choice.purpose {
            ChoicePurpose::LogsContainer(slot, values) => {
                let Some(value) = values.get(index).cloned() else {
                    return Update::redraw();
                };
                if let Some(view) = self.logs_view_mut(slot) {
                    view.container = value;
                }
                self.restart_logs(slot, false)
            }
            ChoicePurpose::LogsSince(slot) => {
                let Some(since) = Since::PRESETS.get(index).copied() else {
                    return Update::redraw();
                };
                if let Some(view) = self.logs_view_mut(slot) {
                    view.since = since;
                }
                self.restart_logs(slot, false)
            }
            ChoicePurpose::SessionContainer {
                kind,
                namespace,
                pod,
                containers,
            } => {
                let container = containers.get(index).cloned();
                self.request_session(kind, namespace, pod, container)
            }
            ChoicePurpose::ImageContainer {
                targets,
                containers,
            } => match containers.get(index).cloned() {
                Some((container, image)) => self.prompt_image(targets, container, &image),
                None => Update::redraw(),
            },
            ChoicePurpose::HelmRollback(revisions) => revisions
                .get(index)
                .map_or_else(Update::redraw, |revision| self.rollback_to(*revision)),
            ChoicePurpose::ArgoRollback { target, ids } => ids
                .get(index)
                .map_or_else(Update::redraw, |id| self.argo_rollback_chosen(*target, *id)),
            ChoicePurpose::HelmDiff(revisions) => revisions
                .get(index)
                .map_or_else(Update::redraw, |revision| self.diff_release_with(*revision)),
            ChoicePurpose::UsedBy(jumps) => self.used_by_jump(index, &jumps),
            ChoicePurpose::SavedFiles(_) => Update::redraw(),
            ChoicePurpose::CommandRuns(ids) => ids
                .get(index)
                .map_or_else(Update::redraw, |id| self.show_command_run(*id)),
        }
    }

    /// A choice menu closed without a choice: logs waiting for their
    /// container stream every one.
    pub fn choice_cancelled(&mut self, choice: &Choice) -> Update<Msg> {
        if let ChoicePurpose::LogsContainer(slot, _) = choice.purpose
            && self
                .logs_view(slot)
                .is_some_and(|v| v.status == LogStatus::Choosing)
        {
            return self.restart_logs(slot, false);
        }
        Update::redraw()
    }

    /// A logs action, on the logs the keys act on.
    #[allow(clippy::too_many_lines)] // one arm per action
    pub fn logs_action(&mut self, action: crate::keymap::Action) -> Update<Msg> {
        use crate::keymap::Action as A;
        let slot = self.logs_slot();
        if self.logs_view(slot).is_none() {
            return Update::none();
        }
        let restart = match action {
            A::LogsPopOut => return self.pop_logs(),
            A::LogsContainer => return self.choose_logs_container(slot),
            A::LogsSince => return self.choose_logs_since(slot),
            A::LogsSave => return self.save_logs(slot, None),
            A::LogsSaveAs => return self.prompt_save_logs(slot),
            A::LogsCopy => return self.copy_logs(slot),
            A::LogsPrevious => {
                let Some(view) = self.logs_view_mut(slot) else {
                    return Update::none();
                };
                view.previous = !view.previous;
                let text = if view.previous {
                    "The previous container's logs"
                } else {
                    "The current container's logs"
                };
                self.toast(Tone::Info, text);
                true
            }
            _ => false,
        };
        if restart {
            return self.restart_logs(slot, false);
        }
        let mut note = None;
        let Some(view) = self.logs_view_mut(slot) else {
            return Update::none();
        };
        match action {
            A::LogsFollow => {
                view.follow = !view.follow;
                if view.follow {
                    view.top = None;
                } else {
                    view.top = view.drawn.top;
                }
            }
            A::LogsWrap => {
                view.wrap = view.wrap.next();
                view.hscroll = 0;
                note = Some(
                    match view.wrap {
                        WrapMode::Off => "Long lines are cut (scroll sideways to see the rest)",
                        WrapMode::Soft => "Long lines wrap at words",
                        WrapMode::Hard => "Long lines wrap at the edge",
                    }
                    .to_owned(),
                );
            }
            A::LogsRaw => view.raw = !view.raw,
            A::LogsTimestamps => view.timestamps = !view.timestamps,
            A::LogsScrollLeft => view.hscroll = view.hscroll.saturating_sub(HSCROLL_STEP),
            A::LogsScrollRight => {
                if view.wrap == WrapMode::Off {
                    view.hscroll += HSCROLL_STEP;
                } else {
                    note = Some("Lines wrap: nothing to scroll sideways (w cuts them)".to_owned());
                }
            }
            A::LogsExpand => {
                if !view.toggle_expanded() {
                    note = Some("This line has no fields".to_owned());
                }
            }
            A::LogsNextProblem | A::LogsPreviousProblem => {
                if !view.find_problem(action == A::LogsNextProblem) {
                    note = Some(
                        if view.count(Level::Warn)
                            + view.count(Level::Error)
                            + view.count(Level::Fatal)
                            == 0
                        {
                            "No warnings or errors (levels come from JSON, logfmt, klog and [[logs.formats]])".to_owned()
                        } else {
                            "No more warnings or errors".to_owned()
                        },
                    );
                }
            }
            A::LogsNextMatch | A::LogsPreviousMatch => {
                if view.query.is_empty() {
                    note = Some("Search first (/)".to_owned());
                } else if !view.find(action == A::LogsNextMatch) {
                    note = Some(format!("No more matches for `{}`", view.search.value()));
                }
            }
            A::LogsOnlyMatching => {
                if view.query.is_empty() && !view.only_matching {
                    note = Some("Search first (/)".to_owned());
                } else {
                    view.only_matching = !view.only_matching;
                    view.top = None;
                    view.follow = true;
                }
            }
            A::LogsClear => view.clear(),
            _ => return Update::none(),
        }
        if let Some(note) = note {
            self.toast(Tone::Info, note);
        }
        Update::redraw()
    }

    /// Start typing the search of the logs the keys act on.
    pub fn start_log_search(&mut self) -> Update<Msg> {
        let slot = self.logs_slot();
        if let Some(view) = self.logs_view_mut(slot) {
            view.searching = true;
        }
        Update::redraw()
    }

    /// The logs whose search is being typed.
    #[must_use]
    pub fn searching_slot(&self) -> Option<LogsSlot> {
        if self.tab != crate::state::Screen::Resources {
            return None;
        }
        [LogsSlot::Tab, LogsSlot::Popped]
            .into_iter()
            .find(|slot| self.logs_view(*slot).is_some_and(|v| v.searching))
    }

    /// The logs' saved queries (`[filters.logs.<label>]`) for this
    /// context: `(label, query)`.
    #[must_use]
    pub fn saved_log_queries(&self) -> Vec<(String, String)> {
        let context = self.context_label();
        self.config
            .filters
            .logs
            .iter()
            .filter(|(_, f)| f.applies_to(context))
            .map(|(label, f)| (label.clone(), f.filter.clone()))
            .collect()
    }

    /// The query changed: parse it once, test the lines, and the first
    /// match from the top is current.
    pub fn log_search_changed(&mut self) -> Update<Msg> {
        let saved = self.saved_log_queries();
        let lookup = |label: &str| {
            saved
                .iter()
                .find(|(l, _)| l == label)
                .map(|(_, q)| q.clone())
        };
        if let Some(view) = self
            .searching_slot()
            .and_then(|slot| self.logs_view_mut(slot))
        {
            let query = Query::parse(view.search.value(), &lookup);
            view.set_query(query);
            if view.only_matching {
                view.top = None;
                view.follow = true;
            }
        }
        self.refresh_filter_help();
        Update::redraw()
    }

    /// The default file for the logs.
    fn log_path(&self, slot: LogsSlot) -> Option<PathBuf> {
        let view = self.logs_view(slot)?;
        let namespace = view.targets.first().map_or("all", |t| t.namespace.as_str());
        let dir = self.files_root()?.join("logs");
        Some(default_log_path(
            &dir,
            self.context_label(),
            namespace,
            &view.title,
            self.now(),
        ))
    }

    /// Ask where to save the logs.
    fn prompt_save_logs(&mut self, slot: LogsSlot) -> Update<Msg> {
        let path = self
            .log_path(slot)
            .map_or_default(|p| p.display().to_string());
        self.modal = Some(Modal::Prompt {
            title: "Save the logs to".to_owned(),
            field: TextField::new("a file path").with_value(&path),
            purpose: crate::write_ui::PromptFor::SaveLogs(slot),
        });
        Update::redraw()
    }

    /// Save every line kept (as shown: times and sources when shown) to
    /// `path`, or the default file.
    pub fn save_logs(&mut self, slot: LogsSlot, path: Option<PathBuf>) -> Update<Msg> {
        let Some(path) = path.or_else(|| self.log_path(slot)) else {
            self.toast(Tone::Error, "No state directory to save to");
            return Update::redraw();
        };
        let Some(view) = self.logs_view(slot) else {
            return Update::none();
        };
        let mut text = String::new();
        for entry in &view.lines {
            text.push_str(&view.plain(entry));
            text.push('\n');
        }
        let count = view.lines.len();
        let written = path
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::write(&path, text));
        match written {
            Ok(()) => self.toast(
                Tone::Success,
                format!(
                    "Saved {} to {}",
                    crate::ui::plural(count, "line", "lines"),
                    path.display()
                ),
            ),
            Err(e) => self.toast(Tone::Error, format!("{}: {e}", path.display())),
        }
        Update::redraw()
    }

    /// Copy the lines on screen.
    fn copy_logs(&mut self, slot: LogsSlot) -> Update<Msg> {
        let Some(view) = self.logs_view(slot) else {
            return Update::none();
        };
        let lines: Vec<String> = view
            .drawn
            .lines
            .iter()
            .filter_map(|seq| view.entry(*seq))
            .map(|e| view.plain(e))
            .collect();
        if lines.is_empty() {
            self.toast(Tone::Info, "No lines to copy");
            return Update::redraw();
        }
        let count = lines.len();
        match crate::outside::copy(&lines.join("\n")) {
            Ok(()) => self.toast(
                Tone::Success,
                format!("Copied {}", crate::ui::plural(count, "line", "lines")),
            ),
            Err(e) => self.toast(Tone::Error, format!("Clipboard: {e}")),
        }
        Update::redraw()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(text: &str) -> LogLine {
        LogLine {
            text: text.to_owned(),
            timestamp: None,
            truncated: false,
        }
    }

    fn view() -> LogsView {
        LogsView::new(1, Vec::new(), 100)
    }

    #[test]
    fn the_buffer_is_bounded() {
        let mut v = view();
        v.push_lines(
            (0..250).map(|i| (0, line(&format!("line {i}")))).collect(),
            Timestamp::from_unix(0),
        );
        assert_eq!(v.lines.len(), 100);
        assert_eq!(v.dropped, 150);
        assert_eq!(v.lines.front().unwrap().text, "line 150");
        assert_eq!(v.lines.back().unwrap().seq, 249);
    }

    #[test]
    fn levels_are_counted_and_matches_kept_as_lines_come_and_go() {
        let mut v = view();
        v.set_query(Query::parse("level:warn | boom", &|_| None));
        v.push_lines(
            (0..150)
                .map(|i| {
                    let text = match i % 3 {
                        0 => format!(r#"{{"level":"error","msg":"boom {i}"}}"#),
                        1 => format!("level=warn msg=slow n={i}"),
                        _ => format!("plain {i}"),
                    };
                    (0, line(&text))
                })
                .collect(),
            Timestamp::from_unix(0),
        );
        assert_eq!(v.lines.len(), 100, "capped");
        assert_eq!(v.count(Level::Error) + v.count(Level::Warn), 66);
        assert_eq!(v.count(Level::Info), 0);
        assert!(v.gutter());
        assert_eq!(v.matches.hits.len(), 66, "every error and warning");
        assert_eq!(
            *v.matches.hits.front().unwrap(),
            51,
            "dropped lines are forgotten"
        );
        assert!(v.matches(v.entry(51).unwrap()));
        assert!(!v.matches(v.entry(53).unwrap()));
        assert!(v.find_problem(true));
        assert_eq!(v.cursor, Some(51));
        // The vocabulary remembers what was seen.
        assert_eq!(v.vocabulary.levels["warn"], 50);
        assert!(v.vocabulary.keys.contains_key("n"));
        v.clear();
        assert_eq!(v.count(Level::Error), 0);
        assert!(v.matches.hits.is_empty());
    }

    #[test]
    fn scrolling_moves_in_rows_of_wrapped_lines() {
        let mut v = view();
        v.wrap = WrapMode::Hard;
        v.push_lines(
            (0..20)
                .map(|i| (0, line(&format!("{i:02} {}", "x".repeat(25)))))
                .collect(),
            Timestamp::from_unix(0),
        );
        // 28 cells at 10 a row: three rows a line.
        v.drawn.width = 10;
        v.drawn.rows = 6;
        v.drawn.bottom_top = Some((18, 0));
        v.follow = false;
        v.top = Some((0, 0));
        v.scroll(4);
        assert_eq!(
            v.top,
            Some((1, 1)),
            "four rows on: the second line's second row"
        );
        v.scroll(-2);
        assert_eq!(v.top, Some((0, 2)));
        v.scroll(-100);
        assert_eq!(v.top, Some((0, 0)));
        v.scroll(1000);
        assert!(v.follow, "the end follows again");
        v.scroll(-1);
        assert_eq!(v.top, Some((17, 2)), "one row above the bottom");
    }

    #[test]
    fn sources_are_labelled_only_when_several() {
        let mut v = view();
        v.pods = vec![PodInfo {
            namespace: "shop".to_owned(),
            name: "web-1".to_owned(),
            containers: vec!["web".to_owned()],
            ..PodInfo::default()
        }];
        let (sources, labels) = v.sources_for();
        assert_eq!(sources.len(), 1);
        assert_eq!(labels, Vec::<String>::new());
        v.pods.push(PodInfo {
            namespace: "shop".to_owned(),
            name: "web-2".to_owned(),
            containers: vec!["web".to_owned(), "proxy".to_owned()],
            ..PodInfo::default()
        });
        let (_, labels) = v.sources_for();
        assert_eq!(labels, vec!["web-1", "web-2/web", "web-2/proxy"]);
        v.container = Some("proxy".to_owned());
        let (sources, labels) = v.sources_for();
        assert_eq!(sources.len(), 1);
        assert_eq!(labels, Vec::<String>::new());
    }

    #[test]
    fn options_follow_the_flags() {
        let mut v = view();
        let o = v.options(None);
        assert!(o.follow && o.timestamps);
        assert_eq!(o.tail_lines, Some(1000));
        v.previous = true;
        v.since = Since::Seconds(300);
        let o = v.options(None);
        assert!(!o.follow && o.previous);
        assert_eq!(o.since_seconds, Some(300));
        assert_eq!(v.options(Some(7)).since_seconds, Some(7));
        assert_eq!(v.options(Some(7)).tail_lines, None);
    }

    #[test]
    fn saved_files_are_named_for_what_they_hold() {
        let path = default_log_path(
            Path::new("/state/logs"),
            "staging",
            "shop",
            "deployment/web",
            Timestamp::parse("2026-12-01T12:00:00Z").unwrap(),
        );
        assert_eq!(
            path,
            PathBuf::from("/state/logs/staging-shop-deployment-web-20261201T120000Z.log")
        );
    }

    #[test]
    fn since_labels() {
        assert_eq!(Since::Tail(100).label(), "tail 100");
        assert_eq!(Since::Seconds(300).label(), "5m");
        assert_eq!(Since::Seconds(3600).label(), "1h");
    }
}
