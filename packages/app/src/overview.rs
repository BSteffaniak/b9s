//! The overview (`4`): the current context and namespace at a glance.
//!
//! One feed ([`crate::source::Feed::Overview`]) runs a reflector per kind it
//! reads (nodes, pods, deployments, statefulsets, daemonsets, jobs,
//! persistent volume claims, and Warning events), the same reflectors the
//! tables use, and folds their snapshots into a [`Summary`] off the UI
//! thread: the nodes (ready, cordoned, allocatable, and what the pods in
//! scope request of them), pods by phase, what is wrong ([`Problem`]s:
//! workloads not fully available, crash-looping or image-pulling pods with
//! their restarts, failed jobs, pending claims, nodes not ready), and the
//! latest Warning events. Kinds the server forbids are left out and named.
//!
//! Metrics ([`crate::metrics`]) add each node's CPU and memory use, as bars
//! beside what is requested, with sparklines of the last samples; without
//! `metrics-server` the overview says "metrics unavailable".
//!
//! The problems are a list: `enter` (or a click) shows the object in its
//! table, `V` in the graph. The filter box narrows the list.

use std::collections::BTreeMap;
use std::sync::Arc;

use b9s_kube::models::{ApiResource, Object, Timestamp};
use b9s_theme::Tone;
use bmux_tui_runtime::Update;
use serde_json::Value;

use crate::graph_view::HiddenKind;
use crate::metrics::{Usage, node_allocatable, pod_resources};
use crate::msg::Msg;
use crate::source::GraphKind;
use crate::state::{App, Focus, ListState, Screen};

/// The kinds the overview reads: `(group, plural)`.
pub const OVERVIEW_KINDS: &[(&str, &str)] = &[
    ("", "nodes"),
    ("", "pods"),
    ("apps", "deployments"),
    ("apps", "statefulsets"),
    ("apps", "daemonsets"),
    ("batch", "jobs"),
    ("", "persistentvolumeclaims"),
    ("", "events"),
];

/// Warning events kept.
pub const MAX_WARNINGS: usize = 50;

/// How bad a problem is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    /// Broken: crash loops, failed jobs, nodes not ready.
    Error,
    /// Degraded or waiting.
    Warning,
}

impl Severity {
    /// Its tone.
    #[must_use]
    pub const fn tone(self) -> Tone {
        match self {
            Self::Error => Tone::Error,
            Self::Warning => Tone::Warning,
        }
    }
}

/// Something wrong with an object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    /// How bad.
    pub severity: Severity,
    /// Its API group.
    pub group: String,
    /// Its kind (`Deployment`).
    pub kind: String,
    /// Its namespace.
    pub namespace: Option<String>,
    /// Its name.
    pub name: String,
    /// What is wrong (`CrashLoopBackOff`, `1/3 available`).
    pub reason: String,
    /// Its containers' restarts (pods).
    pub restarts: Option<u64>,
    /// The object.
    pub object: Object,
}

impl Problem {
    /// `deploy/web`-style label (`deployment/web`).
    #[must_use]
    pub fn label(&self) -> String {
        format!("{}/{}", self.kind.to_ascii_lowercase(), self.name)
    }
}

/// A node as the overview shows it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NodeInfo {
    /// Its name.
    pub name: String,
    /// Its Ready condition is True.
    pub ready: bool,
    /// Unschedulable (cordoned).
    pub cordoned: bool,
    /// Its roles (`control-plane`), from `node-role.kubernetes.io/*`.
    pub roles: Vec<String>,
    /// Allocatable CPU and memory.
    pub allocatable: Usage,
    /// What the pods in scope on it request.
    pub requests: Usage,
    /// Pods in scope on it.
    pub pods: usize,
}

/// Pods by phase.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PodCounts {
    /// Running.
    pub running: usize,
    /// Pending.
    pub pending: usize,
    /// Succeeded.
    pub succeeded: usize,
    /// Failed.
    pub failed: usize,
    /// Unknown (or no phase).
    pub unknown: usize,
}

impl PodCounts {
    /// Every pod.
    #[must_use]
    pub const fn total(&self) -> usize {
        self.running + self.pending + self.succeeded + self.failed + self.unknown
    }
}

/// A Warning event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WarningEvent {
    /// When it last happened.
    pub at: Option<Timestamp>,
    /// Its namespace.
    pub namespace: Option<String>,
    /// What it is about (`pod/web-1`).
    pub object: String,
    /// Its reason (`BackOff`).
    pub reason: String,
    /// Its message.
    pub message: String,
    /// How many times.
    pub count: u64,
}

/// What the overview's feed delivers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Summary {
    /// Nodes, by name.
    pub nodes: Vec<NodeInfo>,
    /// Nodes were listed (else they are forbidden or not served).
    pub nodes_listed: bool,
    /// Pods by phase.
    pub pods: PodCounts,
    /// What is wrong, worst first.
    pub problems: Vec<Problem>,
    /// Warning events, newest first.
    pub warnings: Vec<WarningEvent>,
    /// Workloads (deployments, statefulsets, daemonsets) listed.
    pub workloads: usize,
    /// Kinds that could not be listed.
    pub hidden: Vec<HiddenKind>,
}

/// The overview screen.
#[derive(Debug)]
pub struct OverviewState {
    /// The problems list (its filter narrows it).
    pub list: ListState,
    /// The latest summary.
    pub summary: Option<Arc<Summary>>,
    /// The feed.
    pub status: Option<crate::source::FeedStatus>,
    /// When it was taken.
    pub fetched: Option<Timestamp>,
    /// Problems shown (indices into the summary's), filtered.
    pub visible: Vec<usize>,
    /// The cluster pane's scroll.
    pub scroll: usize,
}

impl Default for OverviewState {
    fn default() -> Self {
        Self {
            list: ListState::new("web  crashloop  deployment  shop"),
            summary: None,
            status: None,
            fetched: None,
            visible: Vec::new(),
            scroll: 0,
        }
    }
}

fn str_at<'a>(value: &'a Value, pointer: &str) -> Option<&'a str> {
    value.pointer(pointer).and_then(Value::as_str)
}

fn i64_at(value: &Value, pointer: &str) -> Option<i64> {
    value.pointer(pointer).and_then(Value::as_i64)
}

/// The condition of `type_` in `object`'s `status.conditions`.
fn condition<'a>(object: &'a Object, type_: &str) -> Option<&'a Value> {
    object
        .pointer("/status/conditions")
        .and_then(Value::as_array)?
        .iter()
        .find(|c| c.get("type").and_then(Value::as_str) == Some(type_))
}

fn condition_is(object: &Object, type_: &str, status: &str) -> bool {
    condition(object, type_)
        .is_some_and(|c| c.get("status").and_then(Value::as_str) == Some(status))
}

/// Container waiting reasons that mean a pod is broken.
const BROKEN_WAITING: &[&str] = &[
    "CrashLoopBackOff",
    "ImagePullBackOff",
    "ErrImagePull",
    "CreateContainerConfigError",
    "CreateContainerError",
    "InvalidImageName",
    "RunContainerError",
];

/// What is wrong with a pod, if anything.
fn pod_problem(pod: &Object) -> Option<(Severity, String, Option<u64>)> {
    let value = pod.value();
    let statuses: Vec<&Value> = ["/status/initContainerStatuses", "/status/containerStatuses"]
        .iter()
        .filter_map(|p| value.pointer(p).and_then(Value::as_array))
        .flatten()
        .collect();
    let restarts: u64 = statuses
        .iter()
        .filter_map(|s| s.get("restartCount").and_then(Value::as_u64))
        .sum();
    for status in &statuses {
        if let Some(reason) = str_at(status, "/state/waiting/reason")
            && BROKEN_WAITING.contains(&reason)
        {
            return Some((Severity::Error, reason.to_owned(), Some(restarts)));
        }
    }
    let phase = str_at(value, "/status/phase").unwrap_or_default();
    let by_job = pod.controller().is_some_and(|o| o.kind == "Job");
    if phase == "Failed" && !by_job {
        let reason = str_at(value, "/status/reason").unwrap_or("Failed");
        return Some((Severity::Error, reason.to_owned(), Some(restarts)));
    }
    if phase == "Pending"
        && let Some(c) = condition(pod, "PodScheduled")
        && c.get("status").and_then(Value::as_str) == Some("False")
    {
        let reason = c.get("reason").and_then(Value::as_str).unwrap_or("Pending");
        return Some((Severity::Warning, reason.to_owned(), Some(restarts)));
    }
    if statuses
        .iter()
        .any(|s| str_at(s, "/lastState/terminated/reason") == Some("OOMKilled"))
        && restarts > 0
        && phase == "Running"
    {
        return Some((Severity::Warning, "OOMKilled".to_owned(), Some(restarts)));
    }
    None
}

/// What is wrong with a workload (deployment, statefulset, daemonset).
fn workload_problem(kind: &str, object: &Object) -> Option<(Severity, String)> {
    let value = object.value();
    if kind == "Deployment"
        && condition(object, "Progressing").is_some_and(|c| {
            c.get("reason").and_then(Value::as_str) == Some("ProgressDeadlineExceeded")
        })
    {
        return Some((Severity::Error, "ProgressDeadlineExceeded".to_owned()));
    }
    let (desired, ready, what) = match kind {
        "Deployment" => (
            i64_at(value, "/spec/replicas").unwrap_or(1),
            i64_at(value, "/status/availableReplicas").unwrap_or(0),
            "available",
        ),
        "StatefulSet" => (
            i64_at(value, "/spec/replicas").unwrap_or(1),
            i64_at(value, "/status/readyReplicas").unwrap_or(0),
            "ready",
        ),
        "DaemonSet" => (
            i64_at(value, "/status/desiredNumberScheduled").unwrap_or(0),
            i64_at(value, "/status/numberAvailable").unwrap_or(0),
            "available",
        ),
        _ => return None,
    };
    (desired > 0 && ready < desired).then(|| {
        let severity = if ready == 0 {
            Severity::Error
        } else {
            Severity::Warning
        };
        (severity, format!("{ready}/{desired} {what}"))
    })
}

/// Fold the overview's kinds' objects into a summary (now, every
/// namespace's Argo CD apps).
#[must_use]
pub fn summarize(kinds: &[(ApiResource, Vec<Object>)], hidden: Vec<HiddenKind>) -> Summary {
    summarize_at(kinds, hidden, None, Timestamp::now())
}

/// What is wrong with Argo's objects: apps Degraded, Missing or Unknown,
/// whose last sync failed, or `OutOfSync` (without automated sync, or with
/// it for longer than [`crate::argo::OUT_OF_SYNC_GRACE_SECS`] and no sync
/// running); `ApplicationSets` with an error; rollouts paused for
/// promotion, degraded or aborted; failed `AnalysisRuns`. Apps (and sets)
/// show when they deploy into `namespace`, or live there.
fn argo_problem(
    resource: &ApiResource,
    object: &Object,
    namespace: Option<&str>,
    now: Timestamp,
) -> Option<(Severity, String)> {
    use b9s_kube::models::{argo, rollouts};
    if resource.group != argo::GROUP {
        return None;
    }
    match resource.kind.as_str() {
        argo::APPLICATION => {
            let app = argo::AppSummary::of(object);
            if let Some(ns) = namespace
                && app.destination_namespace != ns
                && object.namespace() != Some(ns)
            {
                return None;
            }
            let op = app.operation.as_ref();
            if let Some(op) = op.filter(|o| o.failed()) {
                return Some((
                    Severity::Error,
                    format!("sync {}: {}", op.phase, op.message),
                ));
            }
            match app.health.as_str() {
                "Degraded" => return Some((Severity::Error, "Degraded".to_owned())),
                "Missing" | "Unknown" => {
                    return Some((Severity::Warning, app.health.clone()));
                }
                _ => {}
            }
            if app.sync == "OutOfSync" {
                let running = app.requested || op.is_some_and(argo::OperationState::running);
                if !app.policy.automated {
                    return Some((Severity::Warning, "OutOfSync (manual sync)".to_owned()));
                }
                let since = op
                    .and_then(|o| o.finished_at.or(o.started_at))
                    .or(app.last_sync);
                let long = since
                    .is_none_or(|t| t.seconds_until(now) > crate::argo::OUT_OF_SYNC_GRACE_SECS);
                if !running && long {
                    return Some((
                        Severity::Warning,
                        "OutOfSync (auto-sync not catching up)".to_owned(),
                    ));
                }
            }
            None
        }
        argo::APPLICATION_SET => {
            if let Some(ns) = namespace
                && object.namespace() != Some(ns)
                && object.str_at("/spec/template/spec/destination/namespace") != Some(ns)
            {
                return None;
            }
            crate::argo::appset_error(object.value()).map(|e| (Severity::Error, e))
        }
        rollouts::ROLLOUT => {
            let ro = rollouts::RolloutSummary::of(object);
            match ro.phase.as_str() {
                "Degraded" | "Aborted" => Some((
                    Severity::Error,
                    if ro.message.is_empty() {
                        ro.phase
                    } else {
                        format!("{}: {}", ro.phase, ro.message)
                    },
                )),
                "Paused" => Some((
                    Severity::Warning,
                    format!(
                        "Paused at step {}: {}",
                        ro.step_text(),
                        if ro.message.is_empty() {
                            "waiting for promotion"
                        } else {
                            &ro.message
                        }
                    ),
                )),
                _ => None,
            }
        }
        rollouts::ANALYSIS_RUN => {
            let run = rollouts::AnalysisSummary::of(object, 1);
            run.failed().then(|| {
                (
                    Severity::Error,
                    if run.message.is_empty() {
                        run.phase
                    } else {
                        format!("{}: {}", run.phase, run.message)
                    },
                )
            })
        }
        _ => None,
    }
}

/// [`summarize`] at `now`, Argo CD's apps narrowed to those deploying into
/// `namespace` (`None`: every one).
#[must_use]
#[allow(clippy::too_many_lines)] // one pass over every kind, in one place
pub fn summarize_at(
    kinds: &[(ApiResource, Vec<Object>)],
    hidden: Vec<HiddenKind>,
    namespace: Option<&str>,
    now: Timestamp,
) -> Summary {
    let mut summary = Summary {
        hidden,
        ..Summary::default()
    };
    let mut nodes: BTreeMap<String, NodeInfo> = BTreeMap::new();
    let mut events: Vec<&Object> = Vec::new();
    let mut problem = |severity, resource: &ApiResource, object: &Object, reason, restarts| {
        summary.problems.push(Problem {
            severity,
            group: resource.group.clone(),
            kind: resource.kind.clone(),
            namespace: object.namespace().map(str::to_owned),
            name: object.name().to_owned(),
            reason,
            restarts,
            object: object.clone(),
        });
    };
    for (resource, objects) in kinds {
        let core = resource.group.is_empty();
        match (resource.group.as_str(), resource.kind.as_str()) {
            ("", "Node") => {
                summary.nodes_listed = true;
                for node in objects {
                    let ready = condition_is(node, "Ready", "True");
                    let roles = node
                        .labels()
                        .keys()
                        .filter_map(|k| k.strip_prefix("node-role.kubernetes.io/"))
                        .filter(|r| !r.is_empty())
                        .map(str::to_owned)
                        .collect();
                    let info = NodeInfo {
                        name: node.name().to_owned(),
                        ready,
                        cordoned: node
                            .pointer("/spec/unschedulable")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                        roles,
                        allocatable: node_allocatable(node),
                        requests: Usage::default(),
                        pods: 0,
                    };
                    if !ready {
                        problem(Severity::Error, resource, node, "NotReady".to_owned(), None);
                    }
                    nodes.insert(info.name.clone(), info);
                }
            }
            ("", "Pod") => {
                for pod in objects {
                    let phase = pod.str_at("/status/phase").unwrap_or_default();
                    let counts = &mut summary.pods;
                    match phase {
                        "Running" => counts.running += 1,
                        "Pending" => counts.pending += 1,
                        "Succeeded" => counts.succeeded += 1,
                        "Failed" => counts.failed += 1,
                        _ => counts.unknown += 1,
                    }
                    if let Some((severity, reason, restarts)) = pod_problem(pod) {
                        problem(severity, resource, pod, reason, restarts);
                    }
                }
            }
            ("apps", kind @ ("Deployment" | "StatefulSet" | "DaemonSet")) => {
                summary.workloads += objects.len();
                for object in objects {
                    if let Some((severity, reason)) = workload_problem(kind, object) {
                        problem(severity, resource, object, reason, None);
                    }
                }
            }
            ("batch", "Job") => {
                for job in objects {
                    if let Some(c) = condition(job, "Failed")
                        && c.get("status").and_then(Value::as_str) == Some("True")
                    {
                        let reason = c.get("reason").and_then(Value::as_str).unwrap_or("Failed");
                        problem(
                            Severity::Error,
                            resource,
                            job,
                            format!("Failed: {reason}"),
                            None,
                        );
                    }
                }
            }
            ("", "PersistentVolumeClaim") => {
                for claim in objects {
                    match claim.str_at("/status/phase") {
                        Some("Pending") => problem(
                            Severity::Warning,
                            resource,
                            claim,
                            "Pending".to_owned(),
                            None,
                        ),
                        Some("Lost") => {
                            problem(Severity::Error, resource, claim, "Lost".to_owned(), None);
                        }
                        _ => {}
                    }
                }
            }
            (b9s_kube::models::argo::GROUP, _) => {
                for object in objects {
                    if let Some((severity, reason)) = argo_problem(resource, object, namespace, now)
                    {
                        problem(severity, resource, object, reason, None);
                    }
                }
            }
            ("", "Event") if core => {
                events.extend(
                    objects
                        .iter()
                        .filter(|e| e.str_at("/type") == Some("Warning")),
                );
            }
            _ => {}
        }
    }
    // What the pods in scope request of each node.
    for (resource, objects) in kinds {
        if !(resource.group.is_empty() && resource.kind == "Pod") {
            continue;
        }
        for pod in objects {
            let done = matches!(pod.str_at("/status/phase"), Some("Succeeded" | "Failed"));
            let Some(node) = pod.str_at("/spec/nodeName").and_then(|n| nodes.get_mut(n)) else {
                continue;
            };
            if done {
                continue;
            }
            let (requests, _) = pod_resources(pod);
            node.requests.cpu += requests.cpu;
            node.requests.mem += requests.mem;
            node.pods += 1;
        }
    }
    summary.nodes = nodes.into_values().collect();
    summary.problems.sort_by(|a, b| {
        a.severity
            .cmp(&b.severity)
            .then_with(|| b.restarts.cmp(&a.restarts))
            .then_with(|| a.namespace.cmp(&b.namespace))
            .then_with(|| a.kind.cmp(&b.kind))
            .then_with(|| a.name.cmp(&b.name))
    });
    events.sort_by_key(|e| {
        std::cmp::Reverse(crate::browse::event_time(e).map(Timestamp::unix_seconds))
    });
    summary.warnings = events
        .into_iter()
        .take(MAX_WARNINGS)
        .map(|e| WarningEvent {
            at: crate::browse::event_time(e),
            namespace: e.namespace().map(str::to_owned),
            object: format!(
                "{}/{}",
                e.str_at("/involvedObject/kind")
                    .unwrap_or_default()
                    .to_ascii_lowercase(),
                e.str_at("/involvedObject/name").unwrap_or_default()
            ),
            reason: e.str_at("/reason").unwrap_or_default().to_owned(),
            message: e
                .str_at("/message")
                .unwrap_or_default()
                .trim()
                .replace('\n', " "),
            count: e.pointer("/count").and_then(Value::as_u64).unwrap_or(1),
        })
        .collect();
    summary
}

impl App {
    /// The kinds the overview's feed lists: [`OVERVIEW_KINDS`] the server
    /// has (and can list and watch); events as Warnings only.
    #[must_use]
    pub fn overview_kinds(&self) -> Vec<GraphKind> {
        OVERVIEW_KINDS
            .iter()
            .filter_map(|(group, plural)| {
                let resource = self
                    .cluster
                    .resources
                    .iter()
                    .find(|r| r.group == *group && r.plural == *plural)
                    .filter(|r| r.supports("list") && r.supports("watch"))?;
                let mut kind = GraphKind {
                    resource: resource.clone(),
                    metadata_only: false,
                    field_selector: None,
                    label_selector: None,
                    all_namespaces: false,
                };
                if *plural == "events" {
                    kind.field_selector = Some("type=Warning".to_owned());
                }
                Some(kind)
            })
            .chain(crate::argo::overview_kinds(&self.cluster.resources))
            .collect()
    }

    /// A summary arrived.
    pub fn on_summary(&mut self, summary: Arc<Summary>, at: Timestamp) {
        self.overview.summary = Some(summary);
        self.overview.fetched = Some(at);
        self.refilter_overview(true);
    }

    /// Filter the problems again (keeping the selected one when `keep`).
    pub fn refilter_overview(&mut self, keep: bool) {
        let Some(summary) = self.overview.summary.clone() else {
            self.overview.visible.clear();
            return;
        };
        let selected = keep
            .then(|| {
                self.selected_problem()
                    .map(|p| (p.kind.clone(), p.namespace.clone(), p.name.clone()))
            })
            .flatten();
        let words: Vec<String> = self
            .overview
            .list
            .filter
            .value()
            .split_whitespace()
            .map(str::to_ascii_lowercase)
            .collect();
        self.overview.visible = summary
            .problems
            .iter()
            .enumerate()
            .filter(|(_, p)| {
                let text = format!(
                    "{} {} {} {}",
                    p.label(),
                    p.namespace.as_deref().unwrap_or_default(),
                    p.reason,
                    p.kind
                )
                .to_ascii_lowercase();
                words.iter().all(|w| text.contains(w.as_str()))
            })
            .map(|(i, _)| i)
            .collect();
        let position = selected.and_then(|(kind, ns, name)| {
            self.overview.visible.iter().position(|i| {
                let p = &summary.problems[*i];
                p.kind == kind && p.namespace == ns && p.name == name
            })
        });
        let len = self.overview.visible.len();
        let rows = self.viewport_rows;
        match position {
            Some(at) => self.overview.list.rows.select(at, len, rows),
            None => self.overview.list.rows.clamp(len, rows),
        }
    }

    /// The selected problem.
    #[must_use]
    pub fn selected_problem(&self) -> Option<&Problem> {
        let summary = self.overview.summary.as_ref()?;
        let index = *self
            .overview
            .visible
            .get(self.overview.list.rows.selected)?;
        summary.problems.get(index)
    }

    /// The selected problem's object, for your commands.
    #[must_use]
    pub fn overview_target(&self) -> Option<crate::writes::Target> {
        let problem = self.selected_problem()?;
        let resource = self
            .cluster
            .resources
            .iter()
            .find(|r| r.group == problem.group && r.kind == problem.kind)?
            .clone();
        Some(crate::writes::Target {
            resource,
            namespace: problem.namespace.clone(),
            name: problem.name.clone(),
            object: Some(problem.object.clone()),
        })
    }

    /// Show the selected problem's object: in its table, or in the graph.
    pub fn open_problem(&mut self, graph: bool) -> Update<Msg> {
        let Some(problem) = self.selected_problem().cloned() else {
            return Update::none();
        };
        self.jump_to(
            &problem.group,
            &problem.kind,
            problem.namespace,
            &problem.name,
            graph,
        )
    }

    /// Show an object in its kind's table (`graph`: in the graph), in its
    /// namespace when another is shown.
    pub fn jump_to(
        &mut self,
        group: &str,
        kind: &str,
        namespace: Option<String>,
        name: &str,
        graph: bool,
    ) -> Update<Msg> {
        let Some(resource) = self
            .cluster
            .resources
            .iter()
            .find(|r| r.group == group && r.kind == kind)
            .cloned()
        else {
            self.toast(Tone::Info, format!("{kind} is not served here"));
            return Update::redraw();
        };
        let problem = Problem {
            severity: Severity::Warning,
            group: group.to_owned(),
            kind: kind.to_owned(),
            namespace,
            name: name.to_owned(),
            reason: String::new(),
            restarts: None,
            object: Object::default(),
        };
        let name = self.kind_name(&resource);
        let mut update = self.show_kind(&name);
        // Somewhere the object shows: its namespace, or every namespace.
        if resource.namespaced && self.namespace.is_some() && self.namespace != problem.namespace {
            update = update.merge(self.set_namespace(problem.namespace.clone()));
        }
        if graph {
            if self.resources.view != crate::graph_view::ResourceView::Graph {
                update = update.merge(self.toggle_graph());
            }
            let key = b9s_graph::NodeKey::new(
                &resource.group,
                &resource.kind,
                problem.namespace.as_deref().filter(|_| resource.namespaced),
                &problem.name,
            );
            self.resources.graph.selected = Some(key);
            self.resources.graph.needs_framing = true;
        } else {
            if self.resources.view == crate::graph_view::ResourceView::Graph {
                update = update.merge(self.toggle_graph());
            }
            self.resources.list.filter.clear();
            self.resources.restore = Some(problem.name);
            self.refilter_resources(true);
        }
        self.focus = Focus::List;
        update.merge(self.sync_detail()).merge(Update::redraw())
    }

    /// Whether the overview's list has a problem to open.
    #[must_use]
    pub fn problem_selected(&self) -> bool {
        self.tab == Screen::Overview && self.selected_problem().is_some()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn resource(group: &str, kind: &str, plural: &str) -> ApiResource {
        ApiResource {
            group: group.to_owned(),
            version: "v1".to_owned(),
            kind: kind.to_owned(),
            plural: plural.to_owned(),
            singular: kind.to_ascii_lowercase(),
            short_names: Vec::new(),
            namespaced: kind != "Node",
            verbs: vec!["list".to_owned(), "watch".to_owned()],
            categories: Vec::new(),
        }
    }

    #[test]
    #[allow(clippy::too_many_lines)] // one small cluster with every kind of problem
    fn summaries_count_phases_and_find_problems_worst_first() {
        let nodes = vec![
            Object::new(
                json!({"metadata": {"name": "node-a", "labels": {"node-role.kubernetes.io/control-plane": ""}},
                "spec": {}, "status": {"allocatable": {"cpu": "4", "memory": "8Gi"},
                "conditions": [{"type": "Ready", "status": "True"}]}}),
            ),
            Object::new(
                json!({"metadata": {"name": "node-b"}, "spec": {"unschedulable": true},
                "status": {"allocatable": {"cpu": "2", "memory": "4Gi"},
                "conditions": [{"type": "Ready", "status": "False"}]}}),
            ),
        ];
        let pods = vec![
            Object::new(json!({"metadata": {"name": "web-1", "namespace": "shop"},
                "spec": {"nodeName": "node-a", "containers": [{"resources": {"requests": {"cpu": "500m", "memory": "1Gi"}}}]},
                "status": {"phase": "Running", "containerStatuses": [
                    {"restartCount": 7, "state": {"waiting": {"reason": "CrashLoopBackOff"}}}]}})),
            Object::new(json!({"metadata": {"name": "web-2", "namespace": "shop"},
                "spec": {"nodeName": "node-a", "containers": [{"resources": {"requests": {"cpu": "250m"}}}]},
                "status": {"phase": "Running", "containerStatuses": [{"restartCount": 0, "state": {"running": {}}}]}})),
            Object::new(json!({"metadata": {"name": "api-1", "namespace": "shop"},
                "spec": {"containers": []},
                "status": {"phase": "Pending", "conditions": [
                    {"type": "PodScheduled", "status": "False", "reason": "Unschedulable"}]}})),
            Object::new(json!({"metadata": {"name": "batch-x", "namespace": "shop",
                "ownerReferences": [{"kind": "Job", "name": "batch", "controller": true}]},
                "spec": {"nodeName": "node-a", "containers": [{"resources": {"requests": {"cpu": "1"}}}]},
                "status": {"phase": "Failed"}})),
        ];
        let deployments = vec![
            Object::new(json!({"metadata": {"name": "web", "namespace": "shop"},
                "spec": {"replicas": 3}, "status": {"availableReplicas": 2}})),
            Object::new(json!({"metadata": {"name": "ok", "namespace": "shop"},
                "spec": {"replicas": 1}, "status": {"availableReplicas": 1}})),
        ];
        let jobs = vec![Object::new(
            json!({"metadata": {"name": "batch", "namespace": "shop"},
            "status": {"conditions": [{"type": "Failed", "status": "True", "reason": "BackoffLimitExceeded"}]}}),
        )];
        let claims = vec![Object::new(
            json!({"metadata": {"name": "data", "namespace": "shop"},
            "status": {"phase": "Pending"}}),
        )];
        let events = vec![
            Object::new(
                json!({"metadata": {"name": "e1", "namespace": "shop"}, "type": "Warning",
                "reason": "BackOff", "message": "Back-off restarting", "count": 12,
                "lastTimestamp": "2026-12-01T11:59:00Z",
                "involvedObject": {"kind": "Pod", "name": "web-1"}}),
            ),
            Object::new(
                json!({"metadata": {"name": "e2", "namespace": "shop"}, "type": "Warning",
                "reason": "FailedScheduling", "message": "0/2 nodes",
                "lastTimestamp": "2026-12-01T11:58:00Z",
                "involvedObject": {"kind": "Pod", "name": "api-1"}}),
            ),
        ];
        let summary = summarize(
            &[
                (resource("", "Node", "nodes"), nodes),
                (resource("", "Pod", "pods"), pods),
                (resource("apps", "Deployment", "deployments"), deployments),
                (resource("batch", "Job", "jobs"), jobs),
                (
                    resource("", "PersistentVolumeClaim", "persistentvolumeclaims"),
                    claims,
                ),
                (resource("", "Event", "events"), events),
            ],
            Vec::new(),
        );
        assert_eq!(summary.pods.running, 2);
        assert_eq!(summary.pods.pending, 1);
        assert_eq!(summary.pods.failed, 1);
        assert_eq!(summary.pods.total(), 4);
        let a = &summary.nodes[0];
        assert_eq!(a.roles, ["control-plane"]);
        assert_eq!(
            a.requests,
            Usage {
                cpu: 750,
                mem: 1 << 30
            },
            "the failed pod requests nothing"
        );
        assert_eq!(a.pods, 2);
        assert!(summary.nodes[1].cordoned && !summary.nodes[1].ready);
        let problems: Vec<String> = summary
            .problems
            .iter()
            .map(|p| format!("{:?} {} {}", p.severity, p.label(), p.reason))
            .collect();
        assert_eq!(
            problems,
            [
                "Error pod/web-1 CrashLoopBackOff",
                "Error node/node-b NotReady",
                "Error job/batch Failed: BackoffLimitExceeded",
                "Warning pod/api-1 Unschedulable",
                "Warning deployment/web 2/3 available",
                "Warning persistentvolumeclaim/data Pending",
            ]
        );
        assert_eq!(summary.problems[0].restarts, Some(7));
        assert_eq!(summary.warnings.len(), 2);
        assert_eq!(summary.warnings[0].reason, "BackOff", "newest first");
        assert_eq!(summary.warnings[0].object, "pod/web-1");
        assert_eq!(summary.workloads, 2);
    }
}
