//! The cluster side of logs, shells and port-forwards: what they act on,
//! and the runtime work that streams them.
//!
//! Like [`crate::source`], this is a seam: the app asks for work with plain
//! data ([`StreamTarget`], [`LogPlan`], [`ExecPlan`], [`ForwardPlan`]) and
//! hears back through [`Msg`]s. The two live connections the app holds
//! between messages are behind small traits, [`ShellIo`] (a session's
//! stdin and terminal size) and [`ForwardHandle`] (a running forward), so
//! tests drive every flow with fakes and no network.
//!
//! * Logs: [`resolve_pods`] turns objects into pods (a workload's or a
//!   Service's through its selector), then [`logs`] streams them as one
//!   subscription, merged by timestamp (`b9s_kube::merge_logs`) and sent in
//!   batches of at most [`LOG_BATCH`] lines every [`LOG_FLUSH`].
//! * Shells: [`exec`] runs `exec` or `attach` with a terminal, one
//!   subscription per session.
//! * Port-forwards: [`start_forward`] resolves the target
//!   (`b9s_kube::resolve_target`) and starts the listener.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use b9s_kube::models::{ApiResource, Object};
use b9s_kube::{
    AttachOptions, Client, ExecEvent, ExecInput, ExecOptions, LogLine, LogOptions, PortForward,
    PortForwardHandle, PortForwardStats, TargetKind, TargetPort,
};
use bmux_tui_runtime::{Command, CommandKey, Subscription, SubscriptionKey};
use serde_json::Value;

use crate::msg::Msg;

/// Lines sent to the app at most at once.
pub const LOG_BATCH: usize = 1_000;
/// How long the first line of a batch waits for others.
pub const LOG_FLUSH: Duration = Duration::from_millis(60);
/// Pods one logs pane streams at most.
pub const MAX_LOG_PODS: usize = 24;
/// The subscription key of logs stream `stream` (each stream its own, so
/// the Logs tab's and a popped-out pane's run side by side).
#[must_use]
pub fn logs_key(stream: u64) -> SubscriptionKey {
    SubscriptionKey::new(format!("logs-{stream}"))
}

/// One object a stream acts on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamTarget {
    /// Its kind.
    pub resource: ApiResource,
    /// Its namespace.
    pub namespace: String,
    /// Its name.
    pub name: String,
    /// The object whole, when the app already has it (the graph's, the
    /// detail's); else it is fetched.
    pub object: Option<Object>,
}

impl StreamTarget {
    /// `pod/web-7d9f-abcde`, `deployment/web`.
    #[must_use]
    pub fn label(&self) -> String {
        format!("{}/{}", self.resource.kind.to_ascii_lowercase(), self.name)
    }

    /// Whether it is a core Pod.
    #[must_use]
    pub fn is_pod(&self) -> bool {
        is_pod(&self.resource)
    }
}

/// Whether `resource` is the core Pod kind.
#[must_use]
pub fn is_pod(resource: &ApiResource) -> bool {
    resource.group.is_empty() && resource.kind == "Pod"
}

/// Whether logs can be shown for a kind: pods, and what selects pods.
#[must_use]
pub fn has_pods(resource: &ApiResource) -> bool {
    is_pod(resource)
        || matches!(
            (resource.group.as_str(), resource.kind.as_str()),
            ("", "Service" | "ReplicationController")
                | (
                    "apps",
                    "Deployment" | "StatefulSet" | "DaemonSet" | "ReplicaSet"
                )
                | ("batch", "Job" | "CronJob")
        )
        || b9s_kube::models::rollouts::is_rollout(&resource.group, &resource.kind)
}

/// A `CronJob`'s most recent Job among `jobs`: the newest one it owns (by
/// owner uid, else by name), by creation then start time.
#[must_use]
pub fn latest_job<'a>(cronjob: &Object, jobs: &'a [Object]) -> Option<&'a Object> {
    let uid = cronjob.uid().filter(|u| !u.is_empty());
    jobs.iter()
        .filter(|job| {
            job.owner_references().iter().any(|o| {
                o.kind == "CronJob"
                    && uid.map_or_else(|| o.name == cronjob.name(), |uid| o.uid == uid)
            })
        })
        .max_by_key(|job| {
            (
                job.creation_timestamp(),
                job.str_at("/status/startTime").map(str::to_owned),
                job.name().to_owned(),
            )
        })
}

/// The port-forward target kind of `resource`, if it can be forwarded to.
#[must_use]
pub fn forward_kind(resource: &ApiResource) -> Option<TargetKind> {
    let kind = TargetKind::from_name(&resource.kind)?;
    let group = match kind {
        TargetKind::Pod | TargetKind::Service => "",
        TargetKind::Job => "batch",
        _ => "apps",
    };
    (resource.group == group).then_some(kind)
}

/// A pod as the streams need it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PodInfo {
    /// Its namespace.
    pub namespace: String,
    /// Its name.
    pub name: String,
    /// Its containers, in order.
    pub containers: Vec<String>,
    /// Its labels (`[[logs.formats]]` rules match on them).
    pub labels: std::collections::BTreeMap<String, String>,
}

impl PodInfo {
    /// The pod's name and containers from the whole object.
    #[must_use]
    pub fn of(pod: &Object) -> Self {
        Self {
            namespace: pod.namespace().unwrap_or_default().to_owned(),
            name: pod.name().to_owned(),
            containers: containers(pod),
            labels: pod.labels(),
        }
    }
}

/// A pod's container names (`spec.containers`).
#[must_use]
pub fn containers(pod: &Object) -> Vec<String> {
    pod.pointer("/spec/containers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|c| c.get("name").and_then(Value::as_str))
        .map(str::to_owned)
        .collect()
}

/// The label selector of the pods an object runs or selects (`None`: it
/// has none).
#[must_use]
pub fn pod_selector(object: &Object) -> Option<String> {
    if object.kind() == Some("Service") || object.kind() == Some("ReplicationController") {
        let map = object.pointer("/spec/selector")?.as_object()?;
        let parts: Vec<String> = map
            .iter()
            .filter_map(|(k, v)| v.as_str().map(|v| format!("{k}={v}")))
            .collect();
        return Some(parts.join(","));
    }
    object.pointer("/spec/selector")?;
    Some(b9s_kube::portforward::label_selector(
        object.pointer("/spec/selector"),
    ))
}

/// A port an object declares, to forward to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortChoice {
    /// The port (a Service's port, else a container port).
    pub port: u16,
    /// What it is (`http · TCP · web`).
    pub label: String,
}

/// The ports an object declares: a Service's ports, a pod's (or a pod
/// template's) container ports.
#[must_use]
pub fn ports(object: &Object) -> Vec<PortChoice> {
    let mut out = Vec::new();
    let port = |v: &Value, key: &str| {
        v.get(key)
            .and_then(Value::as_u64)
            .and_then(|p| u16::try_from(p).ok())
    };
    let describe = |v: &Value, extra: Option<&str>| {
        let mut parts = Vec::new();
        if let Some(name) = v.get("name").and_then(Value::as_str) {
            parts.push(name.to_owned());
        }
        parts.push(
            v.get("protocol")
                .and_then(Value::as_str)
                .unwrap_or("TCP")
                .to_owned(),
        );
        parts.extend(extra.map(str::to_owned));
        parts.join(" · ")
    };
    if object.kind() == Some("Service") {
        for p in object
            .pointer("/spec/ports")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if let Some(n) = port(p, "port") {
                out.push(PortChoice {
                    port: n,
                    label: describe(p, None),
                });
            }
        }
        return out;
    }
    let containers = object
        .pointer("/spec/containers")
        .or_else(|| object.pointer("/spec/template/spec/containers"))
        .or_else(|| object.pointer("/spec/jobTemplate/spec/template/spec/containers"))
        .and_then(Value::as_array);
    for c in containers.into_iter().flatten() {
        let name = c.get("name").and_then(Value::as_str);
        for p in c
            .get("ports")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if let Some(n) = port(p, "containerPort")
                && !out.iter().any(|o: &PortChoice| o.port == n)
            {
                out.push(PortChoice {
                    port: n,
                    label: describe(p, name),
                });
            }
        }
    }
    out
}

/// The pods behind `targets`.
///
/// Pods as they are, a workload's or a Service's through its selector
/// (each fetched when not given whole). Several targets may share pods;
/// each is listed once, at most [`MAX_LOG_PODS`].
///
/// # Errors
///
/// Why a target could not be read, or has no pods.
pub async fn resolve_pods(
    client: &Client,
    targets: &[StreamTarget],
) -> Result<Vec<PodInfo>, String> {
    let mut pods: Vec<PodInfo> = Vec::new();
    for target in targets {
        let object = match &target.object {
            Some(object) if object.pointer("/spec").is_some() => object.clone(),
            _ => client
                .get(&target.resource, Some(&target.namespace), &target.name)
                .await
                .map_err(|e| format!("{}: {e}", target.label()))?,
        };
        if target.is_pod() {
            pods.push(PodInfo::of(&object));
            continue;
        }
        // A CronJob's logs are its most recent Job's (CronJob → Job → Pod).
        let object = if object.kind() == Some("CronJob") {
            let jobs = client
                .list(
                    &b9s_kube::builtin::jobs(),
                    Some(&target.namespace),
                    None,
                    None,
                )
                .await
                .map_err(|e| format!("{}: {e}", target.label()))?;
            latest_job(&object, &jobs)
                .cloned()
                .ok_or_else(|| format!("{} has run no Job yet", target.label()))?
        } else {
            object
        };
        let selector = pod_selector(&object)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("{} selects no pods", target.label()))?;
        let mut listed = client
            .list(
                &b9s_kube::builtin::pods(),
                Some(&target.namespace),
                Some(&selector),
                None,
            )
            .await
            .map_err(|e| format!("{}: {e}", target.label()))?;
        if listed.is_empty() {
            return Err(format!("{} has no pods", target.label()));
        }
        listed.sort_by(|a, b| a.name().cmp(b.name()));
        pods.extend(listed.iter().map(PodInfo::of));
    }
    let mut seen = std::collections::BTreeSet::new();
    pods.retain(|p| seen.insert((p.namespace.clone(), p.name.clone())));
    pods.truncate(MAX_LOG_PODS);
    Ok(pods)
}

/// Resolve the pods of `targets` (a runtime command; `stream` keys the
/// answer).
#[must_use]
pub fn resolve_logs(stream: u64, client: Client, targets: Vec<StreamTarget>) -> Command<Msg> {
    Command::replace(
        CommandKey::new(format!("logs-resolve-{stream}")),
        async move {
            let result = resolve_pods(&client, &targets).await;
            Some(Msg::LogsResolved { stream, result })
        },
    )
}

/// One log stream of a plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogSource {
    /// The pod's namespace.
    pub namespace: String,
    /// The pod.
    pub pod: String,
    /// The container.
    pub container: Option<String>,
}

/// What a logs pane streams.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogPlan {
    /// The streams, in the order their labels are numbered.
    pub sources: Vec<LogSource>,
    /// `kubectl logs` flags (timestamps always on: the pane shows them or
    /// not, and merging orders by them).
    pub options: LogOptions,
}

/// What a log subscription reports.
#[derive(Debug)]
pub enum LogEvent {
    /// The streams opened (some may have failed: [`LogEvent::SourceError`]).
    Opened,
    /// New lines, each with its source's index in the plan.
    Lines(Vec<(usize, LogLine)>),
    /// One source failed (the others go on).
    SourceError {
        /// Its index.
        source: usize,
        /// Why.
        error: String,
    },
    /// One source ended while following and was opened again (its
    /// container restarted): the others went on.
    SourceRestarted {
        /// Its index.
        source: usize,
    },
    /// Every stream ended (a container stopped, or no follow).
    Ended,
    /// Nothing could be streamed.
    Failed(String),
}

/// The longest a source that keeps ending waits before it is opened again.
const SOURCE_RETRY_MAX: Duration = Duration::from_secs(30);

/// Sources that ended while following, waiting to be opened again.
#[derive(Debug, Default)]
struct Reopening {
    /// When each source is opened again, by index.
    due: std::collections::BTreeMap<usize, Instant>,
    /// Ends in a row without a line in between, by index (the backoff).
    attempts: Vec<u32>,
    /// Each source's last line, where a reopened stream goes on from.
    last: Vec<Option<b9s_kube::models::Timestamp>>,
}

impl Reopening {
    fn new(sources: usize) -> Self {
        Self {
            due: std::collections::BTreeMap::new(),
            attempts: vec![0; sources],
            last: vec![None; sources],
        }
    }

    /// Source `i` ended: open it again after a backoff.
    fn ended(&mut self, i: usize) {
        let attempts = self.attempts.get(i).copied().unwrap_or(0);
        let delay =
            (crate::logs::RECONNECT * 2u32.saturating_pow(attempts.min(5))).min(SOURCE_RETRY_MAX);
        if let Some(a) = self.attempts.get_mut(i) {
            *a += 1;
        }
        self.due.insert(i, Instant::now() + delay);
    }

    /// Source `i` sent a line.
    fn line(&mut self, i: usize, line: &LogLine) {
        if let Some(a) = self.attempts.get_mut(i) {
            *a = 0;
        }
        if let (Some(slot), Some(t)) = (self.last.get_mut(i), line.timestamp) {
            *slot = Some(t);
        }
    }

    /// The sources due now.
    fn take_due(&mut self) -> Vec<usize> {
        let now = Instant::now();
        let due: Vec<usize> = self
            .due
            .iter()
            .filter(|(_, at)| **at <= now)
            .map(|(i, _)| *i)
            .collect();
        for i in &due {
            self.due.remove(i);
        }
        due
    }

    /// Time until the next source is due.
    fn next_in(&self) -> Option<Duration> {
        self.due
            .values()
            .min()
            .map(|at| at.saturating_duration_since(Instant::now()))
    }

    /// The options to open source `i` again with: from its last line (or
    /// a few seconds back), never the tail again.
    fn options(&self, i: usize, base: &LogOptions) -> LogOptions {
        let now = b9s_kube::models::Timestamp::now().unix_seconds();
        let since = self
            .last
            .get(i)
            .copied()
            .flatten()
            .map_or(5, |t| (now - t.unix_seconds() + 1).max(1));
        LogOptions {
            since_seconds: Some(since),
            tail_lines: None,
            ..base.clone()
        }
    }
}

/// Stream `plan` until the subscription is cancelled or replaced.
///
/// While following, a source whose stream ends (its container restarted,
/// or the connection broke) is opened again on its own, from its last
/// line, with a backoff while it keeps ending; the other sources go on.
/// The whole stream ends ([`LogEvent::Ended`]) only when every source has
/// ended and none can be opened again (the app then looks for the pods
/// again).
#[must_use]
#[allow(clippy::too_many_lines)] // one loop: lines, ends, reopening, batching
pub fn logs(stream: u64, client: Client, plan: LogPlan) -> Subscription<Msg> {
    Subscription::new(logs_key(stream), move |sender| async move {
        let send = |event: LogEvent| {
            let sender = sender.clone();
            async move { sender.send(Msg::Logs { stream, event }).await.is_ok() }
        };
        let source_options = |i: usize| LogOptions {
            container: plan.sources[i].container.clone(),
            ..plan.options.clone()
        };
        let mut opened = Vec::new();
        for (i, source) in plan.sources.iter().enumerate() {
            match client
                .logs(&source.namespace, &source.pod, &source_options(i))
                .await
            {
                Ok(s) => opened.push((i.to_string(), s)),
                Err(e) => {
                    if !send(LogEvent::SourceError {
                        source: i,
                        error: e.to_string(),
                    })
                    .await
                    {
                        return;
                    }
                }
            }
        }
        if opened.is_empty() {
            let _ = send(LogEvent::Failed("no log stream could be opened".to_owned())).await;
            return;
        }
        if !send(LogEvent::Opened).await {
            return;
        }
        let reopen = plan.options.follow && !plan.options.previous;
        let mut reopening = Reopening::new(plan.sources.len());
        let mut merged = b9s_kube::merge_logs(opened);
        let mut batch: Vec<(usize, LogLine)> = Vec::new();
        let mut since = Instant::now();
        loop {
            for i in reopening.take_due() {
                let source = &plan.sources[i];
                let options = reopening.options(i, &source_options(i));
                match client.logs(&source.namespace, &source.pod, &options).await {
                    Ok(s) => {
                        merged.add(i.to_string(), s);
                        if !send(LogEvent::SourceRestarted { source: i }).await {
                            return;
                        }
                    }
                    Err(e) => {
                        let error = LogEvent::SourceError {
                            source: i,
                            error: e.to_string(),
                        };
                        if !send(error).await {
                            return;
                        }
                    }
                }
            }
            let flush = (!batch.is_empty()).then(|| LOG_FLUSH.saturating_sub(since.elapsed()));
            let wait = match (flush, reopening.next_in()) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
            let next = match wait {
                None => merged.next_event().await,
                Some(left) => {
                    if let Ok(next) = switchy_async::time::timeout(left, merged.next_event()).await
                    {
                        next
                    } else {
                        if since.elapsed() >= LOG_FLUSH
                            && !batch.is_empty()
                            && !send(LogEvent::Lines(std::mem::take(&mut batch))).await
                        {
                            return;
                        }
                        continue;
                    }
                }
            };
            match next {
                // Every stream ended; one may yet be opened again.
                None if reopening.next_in().is_some() => {
                    if let Some(left) = reopening.next_in() {
                        switchy_async::time::sleep(left).await;
                    }
                }
                None => {
                    if !batch.is_empty() && !send(LogEvent::Lines(batch)).await {
                        return;
                    }
                    let _ = send(LogEvent::Ended).await;
                    return;
                }
                Some(b9s_kube::MergedEvent::Ended(label)) => {
                    if reopen && let Ok(i) = label.parse::<usize>() {
                        reopening.ended(i);
                    }
                }
                Some(b9s_kube::MergedEvent::Line(label, Ok(line))) => {
                    if batch.is_empty() {
                        since = Instant::now();
                    }
                    let i = label.parse().unwrap_or(0);
                    reopening.line(i, &line);
                    batch.push((i, line));
                    if batch.len() >= LOG_BATCH
                        && !send(LogEvent::Lines(std::mem::take(&mut batch))).await
                    {
                        return;
                    }
                }
                Some(b9s_kube::MergedEvent::Line(label, Err(e))) => {
                    let error = LogEvent::SourceError {
                        source: label.parse().unwrap_or(0),
                        error: e.to_string(),
                    };
                    if !send(error).await {
                        return;
                    }
                }
            }
        }
    })
}

/// Send `msg` after `delay` (a reconnect's backoff).
#[must_use]
pub fn later(key: &str, delay: Duration, msg: Msg) -> Command<Msg> {
    Command::replace(CommandKey::new(key.to_owned()), async move {
        switchy_async::time::sleep(delay).await;
        Some(msg)
    })
}

// -- Shells ------------------------------------------------------------------

/// A shell session's input: what the app writes to it between messages.
pub trait ShellIo: Send + Sync + std::fmt::Debug {
    /// Send bytes to the session's stdin.
    ///
    /// # Errors
    ///
    /// Why the session no longer takes input.
    fn write(&self, bytes: &[u8]) -> Result<(), String>;
    /// Resize the session's terminal.
    fn resize(&self, cols: u16, rows: u16);
    /// End the session.
    fn close(&self);
}

impl ShellIo for ExecInput {
    fn write(&self, bytes: &[u8]) -> Result<(), String> {
        self.write_stdin(bytes).map_err(|e| e.to_string())
    }

    fn resize(&self, cols: u16, rows: u16) {
        let _ = Self::resize(self, cols, rows);
    }

    fn close(&self) {
        Self::close(self);
    }
}

/// Exec into a container, or attach to its main process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionKind {
    /// `kubectl exec -it` (the configured shell).
    Exec,
    /// `kubectl attach -it`.
    Attach,
}

impl SessionKind {
    /// `shell` or `attach`.
    #[must_use]
    pub const fn verb(self) -> &'static str {
        match self {
            Self::Exec => "shell",
            Self::Attach => "attach",
        }
    }
}

/// What a session runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecPlan {
    /// Exec or attach.
    pub kind: SessionKind,
    /// The pod's namespace.
    pub namespace: String,
    /// The pod.
    pub pod: String,
    /// The container.
    pub container: Option<String>,
    /// The command (exec only).
    pub command: Vec<String>,
}

/// What a shell subscription reports.
#[derive(Debug)]
pub enum ShellEvent {
    /// The session is up; this is its input.
    Opened(Arc<dyn ShellIo>),
    /// Output (stdout and stderr, as a terminal shows them).
    Output(Vec<u8>),
    /// The command ended.
    Exited {
        /// Its exit code (when it exited normally).
        code: Option<i32>,
        /// The server's message.
        message: String,
    },
    /// The session could not start, or broke.
    Failed(String),
}

/// A session's subscription key.
#[must_use]
pub fn shell_key(session: u64) -> SubscriptionKey {
    SubscriptionKey::new(format!("shell-{session}"))
}

/// Run `plan` as session `session` until it ends or is cancelled.
#[must_use]
pub fn exec(session: u64, client: Client, plan: ExecPlan) -> Subscription<Msg> {
    Subscription::new(shell_key(session), move |sender| async move {
        let send = |event: ShellEvent| {
            let sender = sender.clone();
            async move { sender.send(Msg::Shell { session, event }).await.is_ok() }
        };
        let opened = match plan.kind {
            SessionKind::Exec => {
                let options = ExecOptions {
                    container: plan.container.clone(),
                    command: plan.command.clone(),
                    tty: true,
                    stdin: true,
                };
                client.exec(&plan.namespace, &plan.pod, &options).await
            }
            SessionKind::Attach => {
                let options = AttachOptions {
                    container: plan.container.clone(),
                    tty: true,
                    stdin: true,
                };
                client.attach(&plan.namespace, &plan.pod, &options).await
            }
        };
        let session = match opened {
            Ok(session) => session,
            Err(e) => {
                let _ = send(ShellEvent::Failed(e.to_string())).await;
                return;
            }
        };
        let (input, mut output) = session.split();
        if !send(ShellEvent::Opened(Arc::new(input))).await {
            return;
        }
        while let Some(event) = output.next().await {
            let event = match event {
                Ok(ExecEvent::Stdout(bytes) | ExecEvent::Stderr(bytes)) => {
                    ShellEvent::Output(bytes)
                }
                Ok(ExecEvent::Exit(status)) => ShellEvent::Exited {
                    code: status.code,
                    message: status.message,
                },
                Err(e) => ShellEvent::Failed(e.to_string()),
            };
            let end = !matches!(event, ShellEvent::Output(_));
            if !send(event).await || end {
                return;
            }
        }
        let _ = send(ShellEvent::Exited {
            code: None,
            message: "the connection closed".to_owned(),
        })
        .await;
    })
}

/// Fetch an object whole (a shell's pod for its containers, a forward's
/// target for its ports).
#[must_use]
pub fn fetch(client: Client, target: StreamTarget, purpose: Fetch) -> Command<Msg> {
    Command::replace(CommandKey::new("stream-fetch"), async move {
        let result = client
            .get(&target.resource, Some(&target.namespace), &target.name)
            .await
            .map(Box::new)
            .map_err(|e| format!("{}: {e}", target.label()));
        Some(Msg::Fetched {
            purpose,
            target: Box::new(target),
            result,
        })
    })
}

/// Why an object was fetched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fetch {
    /// A shell or attach session (its containers).
    Session(SessionKind),
    /// A port-forward (its ports).
    Forward,
}

// -- Port-forwards -----------------------------------------------------------

/// A running forward, as the app holds it.
pub trait ForwardHandle: Send + Sync + std::fmt::Debug {
    /// The local address it listens on.
    fn local_addr(&self) -> SocketAddr;
    /// Its traffic so far.
    fn stats(&self) -> PortForwardStats;
    /// Stop it.
    fn stop(&self);
    /// Whether it was stopped.
    fn is_stopped(&self) -> bool;
}

impl ForwardHandle for PortForwardHandle {
    fn local_addr(&self) -> SocketAddr {
        Self::local_addr(self)
    }

    fn stats(&self) -> PortForwardStats {
        Self::stats(self)
    }

    fn stop(&self) {
        Self::stop(self);
    }

    fn is_stopped(&self) -> bool {
        Self::is_stopped(self)
    }
}

/// What to forward.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForwardPlan {
    /// The target's kind.
    pub kind: TargetKind,
    /// Its namespace.
    pub namespace: String,
    /// Its name.
    pub name: String,
    /// The remote port (a Service's port or a container port, by number or name).
    pub remote: TargetPort,
    /// Where to listen.
    pub local: SocketAddr,
    /// When the local port is taken, listen on any free one instead.
    pub local_auto: bool,
}

/// A forward that started.
#[derive(Debug, Clone)]
pub struct Started {
    /// The pod it forwards to.
    pub pod: String,
    /// The pod's port.
    pub pod_port: u16,
    /// The listener.
    pub handle: Arc<dyn ForwardHandle>,
}

/// Resolve `plan`'s target and start listening (forward `id`).
#[must_use]
pub fn start_forward(id: u64, client: Client, plan: ForwardPlan) -> Command<Msg> {
    Command::concurrent(async move {
        let result = async {
            let (pod, port) = b9s_kube::resolve_target(
                &client,
                plan.kind,
                &plan.namespace,
                &plan.name,
                &plan.remote,
            )
            .await
            .map_err(|e| e.to_string())?;
            let handle =
                match PortForward::start(&client, &plan.namespace, &pod, port, plan.local).await {
                    Ok(handle) => handle,
                    Err(_) if plan.local_auto && plan.local.port() != 0 => {
                        let any = SocketAddr::new(plan.local.ip(), 0);
                        PortForward::start(&client, &plan.namespace, &pod, port, any)
                            .await
                            .map_err(|e| e.to_string())?
                    }
                    Err(e) => return Err(e.to_string()),
                };
            let handle: Arc<dyn ForwardHandle> = Arc::new(handle);
            Ok(Started {
                pod,
                pod_port: port,
                handle,
            })
        }
        .await;
        Some(Msg::ForwardStarted { id, result })
    })
}

impl crate::state::App {
    /// What logs, shells and forwards act on: the graph's marked objects
    /// (else its selection), or the table's marked rows (else the cursor's
    /// row). Cluster-scoped kinds have no pods to stream.
    #[must_use]
    pub fn stream_targets(&self) -> Vec<StreamTarget> {
        if self.tab != crate::state::Screen::Resources {
            return Vec::new();
        }
        if self.graph_active() {
            let view = &self.resources.graph;
            let Some(graph) = view.graph.as_ref() else {
                return Vec::new();
            };
            let keys: Vec<&b9s_graph::NodeKey> = if view.marked.is_empty() {
                view.selected.iter().collect()
            } else {
                view.marked.iter().collect()
            };
            return keys
                .into_iter()
                .filter_map(|key| {
                    let node = graph.node(graph.index(key)?);
                    let gk = &node.key.group_kind;
                    let resource = self
                        .cluster
                        .resources
                        .iter()
                        .find(|r| r.group == gk.group && r.kind == gk.kind)?
                        .clone();
                    Some(StreamTarget {
                        resource,
                        namespace: node.namespace()?.to_owned(),
                        name: node.name().to_owned(),
                        object: Some(node.object.clone()),
                    })
                })
                .collect();
        }
        let Some(resource) = self.resources.resource.clone() else {
            return Vec::new();
        };
        if !resource.namespaced {
            return Vec::new();
        }
        let name_column = self
            .resources
            .table
            .as_ref()
            .and_then(|t| t.column_index("Name"));
        let fallback = self.namespace.clone().unwrap_or_else(|| {
            self.cluster.client.as_ref().map_or_else(
                || "default".to_owned(),
                |c| c.default_namespace().to_owned(),
            )
        });
        // A container row is its pod, with only that container.
        if crate::containers::is_containers(&resource) {
            let pods = self
                .cluster
                .resources
                .iter()
                .find(|r| is_pod(r))
                .cloned()
                .unwrap_or_else(b9s_kube::builtin::pods);
            return self
                .selected_objects()
                .into_iter()
                .filter_map(|row| {
                    let object = crate::containers::stream_object(row.object.as_ref()?)?;
                    Some(StreamTarget {
                        resource: pods.clone(),
                        namespace: object
                            .namespace()
                            .map_or_else(|| fallback.clone(), str::to_owned),
                        name: object.name().to_owned(),
                        object: Some(object),
                    })
                })
                .collect();
        }
        let detail = self.resources.detail.object.ready();
        let workloads = crate::workloads::is_workloads(&resource);
        self.selected_objects()
            .into_iter()
            .map(|row| {
                // A workload row is its object's own kind.
                let resource = row
                    .object
                    .as_ref()
                    .filter(|_| workloads)
                    .and_then(|o| crate::workloads::row_resource(&self.cluster.resources, o))
                    .unwrap_or_else(|| resource.clone());
                let name = crate::browse::row_name(row, name_column);
                let namespace = row
                    .namespace()
                    .map_or_else(|| fallback.clone(), str::to_owned);
                let object = detail
                    .filter(|o| o.name() == name && o.namespace() == Some(namespace.as_str()))
                    .cloned();
                StreamTarget {
                    resource,
                    namespace,
                    name,
                    object,
                }
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn selectors_come_from_services_and_workloads() {
        let service = Object(json!({"kind": "Service", "spec": {"selector": {"app": "web"}}}));
        assert_eq!(pod_selector(&service).as_deref(), Some("app=web"));
        let deploy = Object(json!({
            "kind": "Deployment",
            "spec": {"selector": {"matchLabels": {"app": "web"}}}
        }));
        assert_eq!(pod_selector(&deploy).as_deref(), Some("app=web"));
        let cron = Object(json!({"kind": "CronJob", "spec": {}}));
        assert_eq!(pod_selector(&cron), None);
    }

    #[test]
    fn a_cronjobs_logs_are_its_latest_jobs() {
        assert!(has_pods(&b9s_kube::builtin::cron_jobs()));
        let cron =
            Object(json!({"kind": "CronJob", "metadata": {"name": "report", "uid": "cj-1"}}));
        let job = |name: &str, owner: &str, created: &str| {
            Object(json!({"kind": "Job", "metadata": {
                "name": name, "creationTimestamp": created,
                "ownerReferences": [{"apiVersion": "batch/v1", "kind": "CronJob", "name": "report", "uid": owner}]
            }, "spec": {"selector": {"matchLabels": {"batch.kubernetes.io/controller-uid": format!("uid-{name}")}}}}))
        };
        let jobs = [
            job("report-100", "cj-1", "2026-12-01T10:00:00Z"),
            job("report-300", "cj-1", "2026-12-01T12:00:00Z"),
            job("report-200", "cj-1", "2026-12-01T11:00:00Z"),
            // Another CronJob of the same name that was deleted and made again.
            job("report-999", "cj-0", "2026-12-01T13:00:00Z"),
        ];
        let latest = latest_job(&cron, &jobs).unwrap();
        assert_eq!(latest.name(), "report-300");
        assert_eq!(
            pod_selector(latest).as_deref(),
            Some("batch.kubernetes.io/controller-uid=uid-report-300")
        );
        assert!(latest_job(&cron, &jobs[3..]).is_none());
    }

    #[test]
    fn ports_come_from_services_pods_and_templates() {
        let service = Object(json!({"kind": "Service", "spec": {"ports": [
            {"name": "http", "port": 80, "targetPort": 8080, "protocol": "TCP"}
        ]}}));
        assert_eq!(ports(&service)[0].port, 80);
        assert_eq!(ports(&service)[0].label, "http · TCP");
        let deploy = Object(json!({"kind": "Deployment", "spec": {"template": {"spec": {
            "containers": [{"name": "web", "ports": [{"containerPort": 8080}, {"containerPort": 9090, "name": "metrics"}]}]
        }}}}));
        let found = ports(&deploy);
        assert_eq!(
            found.iter().map(|p| p.port).collect::<Vec<_>>(),
            vec![8080, 9090]
        );
        assert_eq!(found[1].label, "metrics · TCP · web");
    }

    #[test]
    fn kinds_that_stream() {
        let r = |group: &str, kind: &str| ApiResource {
            group: group.to_owned(),
            kind: kind.to_owned(),
            ..ApiResource::default()
        };
        assert!(has_pods(&r("", "Pod")));
        assert!(has_pods(&r("apps", "Deployment")));
        assert!(!has_pods(&r("", "ConfigMap")));
        assert_eq!(forward_kind(&r("", "Service")), Some(TargetKind::Service));
        assert_eq!(
            forward_kind(&r("apps", "StatefulSet")),
            Some(TargetKind::StatefulSet)
        );
        assert_eq!(forward_kind(&r("example.com", "Deployment")), None);
    }
}

#[cfg(test)]
mod reopening_tests {
    use super::*;

    #[test]
    fn an_ended_source_reopens_after_a_growing_backoff_from_its_last_line() {
        let mut reopening = Reopening::new(2);
        assert!(reopening.next_in().is_none());
        reopening.ended(1);
        let first = reopening.next_in().unwrap();
        assert!(first <= crate::logs::RECONNECT, "{first:?}");
        assert!(reopening.take_due().is_empty(), "not yet");
        // Ending again without a line in between waits longer.
        reopening.ended(1);
        assert!(reopening.next_in().unwrap() > crate::logs::RECONNECT);
        // A line resets the backoff and is where it goes on from.
        let at = b9s_kube::models::Timestamp::now();
        let line = LogLine {
            text: "x".to_owned(),
            timestamp: Some(at),
            truncated: false,
        };
        reopening.line(1, &line);
        assert_eq!(reopening.attempts[1], 0);
        let options = reopening.options(
            1,
            &LogOptions {
                tail_lines: Some(100),
                follow: true,
                ..LogOptions::default()
            },
        );
        assert!(options.since_seconds.is_some_and(|s| (1..=3).contains(&s)));
        assert_eq!(options.tail_lines, None, "never the tail again");
        assert!(options.follow);
        // Never seen a line: a few seconds back.
        assert_eq!(
            reopening.options(0, &LogOptions::default()).since_seconds,
            Some(5)
        );
    }
}
