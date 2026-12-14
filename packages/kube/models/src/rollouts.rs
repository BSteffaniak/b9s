//! Argo Rollouts' custom resources, read through the Kubernetes API. No I/O.
//!
//! * [`RolloutSummary`]: a `Rollout`'s strategy, phase and message (as
//!   `utils/rollout/rolloututil.go` `GetRolloutPhase` presents them), its
//!   step and weight, replicas, stable and canary hashes, and images.
//! * [`steps`]: the canary steps as a timeline with the current one marked.
//! * [`AnalysisSummary`]: an `AnalysisRun`'s metrics and measurements.
//! * The writes `kubectl argo rollouts` makes
//!   (`pkg/kubectl-argo-rollouts/cmd/*`), each a [`Patches`] or an
//!   object to store: promote (a step, or `--full`), abort, retry, pause,
//!   resume (the unpause promote sends), restart, set image and undo.

use serde_json::{Value, json};

use crate::{Object, Timestamp};

/// The `Rollout` kind.
pub const ROLLOUT: &str = "Rollout";
/// The `AnalysisRun` kind.
pub const ANALYSIS_RUN: &str = "AnalysisRun";
/// The `AnalysisTemplate` kind.
pub const ANALYSIS_TEMPLATE: &str = "AnalysisTemplate";
/// The `ClusterAnalysisTemplate` kind.
pub const CLUSTER_ANALYSIS_TEMPLATE: &str = "ClusterAnalysisTemplate";
/// The `Experiment` kind.
pub const EXPERIMENT: &str = "Experiment";
/// The label on a Rollout's `ReplicaSets`, pods and `AnalysisRuns` naming
/// the pod template's hash.
pub const POD_HASH: &str = "rollouts-pod-template-hash";
/// The annotation holding a `ReplicaSet`'s (or `AnalysisRun`'s) revision.
pub const REVISION: &str = "rollout.argoproj.io/revision";

/// Whether `group`/`kind` is Argo Rollouts' `Rollout`.
#[must_use]
pub fn is_rollout(group: &str, kind: &str) -> bool {
    group == crate::argo::GROUP && kind == ROLLOUT
}

fn text<'a>(value: &'a Value, pointer: &str) -> Option<&'a str> {
    value
        .pointer(pointer)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

fn items<'a>(value: &'a Value, pointer: &str) -> &'a [Value] {
    value
        .pointer(pointer)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

fn int(value: &Value, pointer: &str) -> Option<i64> {
    value.pointer(pointer).and_then(Value::as_i64)
}

/// The canary steps (`spec.strategy.canary.steps`).
fn canary_steps(rollout: &Value) -> &[Value] {
    items(rollout, "/spec/strategy/canary/steps")
}

/// The current step index (`status.currentStepIndex`, 0 when unset), as
/// `GetCurrentCanaryStep` reads it (`None`: no canary steps).
#[must_use]
pub fn current_step(rollout: &Value) -> Option<usize> {
    if canary_steps(rollout).is_empty() {
        return None;
    }
    Some(
        int(rollout, "/status/currentStepIndex")
            .and_then(|i| usize::try_from(i).ok())
            .unwrap_or(0),
    )
}

/// `canary` or `blueGreen` (empty: neither).
#[must_use]
pub fn strategy(rollout: &Value) -> &'static str {
    if rollout
        .pointer("/spec/strategy/blueGreen")
        .is_some_and(|v| !v.is_null())
    {
        "blueGreen"
    } else if rollout
        .pointer("/spec/strategy/canary")
        .is_some_and(|v| !v.is_null())
    {
        "canary"
    } else {
        ""
    }
}

/// The phase and message as `GetRolloutPhase` presents them.
///
/// Waiting for the controller to see a change, unpausing, else the controller's
/// `status.phase`/`message` (else the client-side calculation's main
/// cases).
#[must_use]
pub fn phase(rollout: &Value) -> (String, String) {
    let generation = int(rollout, "/metadata/generation");
    let observed = text(rollout, "/status/observedGeneration").and_then(|g| g.parse::<i64>().ok());
    if let (Some(generation), Some(observed)) = (generation, observed)
        && observed < generation
    {
        return (
            "Progressing".to_owned(),
            "waiting for rollout spec update to be observed".to_owned(),
        );
    }
    let pause_conditions = items(rollout, "/status/pauseConditions");
    let controller_pause = rollout
        .pointer("/status/controllerPause")
        .and_then(Value::as_bool)
        == Some(true);
    if controller_pause && pause_conditions.is_empty() {
        return (
            "Progressing".to_owned(),
            "waiting for rollout to unpause".to_owned(),
        );
    }
    if let Some(phase) = text(rollout, "/status/phase") {
        return (
            phase.to_owned(),
            text(rollout, "/status/message")
                .unwrap_or_default()
                .to_owned(),
        );
    }
    for condition in items(rollout, "/status/conditions") {
        let message = text(condition, "/message").unwrap_or_default();
        if text(condition, "/type") == Some("InvalidSpec") {
            return ("Degraded".to_owned(), format!("InvalidSpec: {message}"));
        }
        if let Some(reason @ ("RolloutAborted" | "ProgressDeadlineExceeded")) =
            text(condition, "/reason")
        {
            return ("Degraded".to_owned(), format!("{reason}: {message}"));
        }
    }
    if rollout.pointer("/spec/paused").and_then(Value::as_bool) == Some(true) {
        return ("Paused".to_owned(), "manually paused".to_owned());
    }
    if let Some(reason) = pause_conditions.first().and_then(|c| text(c, "/reason")) {
        return ("Paused".to_owned(), reason.to_owned());
    }
    ("Progressing".to_owned(), String::new())
}

/// A `Rollout` at a glance.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RolloutSummary {
    /// `canary` or `blueGreen`.
    pub strategy: String,
    /// `Healthy`, `Progressing`, `Paused`, `Degraded` (`Aborted` when
    /// `status.abort` is set: Argo Rollouts shows it as `Degraded` with
    /// `RolloutAborted`).
    pub phase: String,
    /// What it says.
    pub message: String,
    /// The current step (0-based) and the number of steps (canary).
    pub step: Option<(usize, usize)>,
    /// The canary's weight now (`status.canary.weights.canary.weight`,
    /// else the last `setWeight` reached).
    pub weight: Option<i64>,
    /// `spec.replicas` (default 1).
    pub desired: i64,
    /// Ready replicas.
    pub ready: i64,
    /// Updated replicas.
    pub updated: i64,
    /// Available replicas.
    pub available: i64,
    /// The stable `ReplicaSet`'s hash (`status.stableRS`).
    pub stable: String,
    /// The current pod template's hash (`status.currentPodHash`).
    pub canary: String,
    /// The pod template's images.
    pub images: Vec<String>,
    /// `spec.paused`.
    pub paused: bool,
    /// `status.abort`.
    pub aborted: bool,
    /// Pause conditions: `(reason, started)`.
    pub pauses: Vec<(String, Option<Timestamp>)>,
}

impl RolloutSummary {
    /// A rollout's summary.
    #[must_use]
    pub fn of(object: &Object) -> Self {
        let rollout = object.value();
        let (mut phase, message) = phase(rollout);
        let aborted = rollout.pointer("/status/abort").and_then(Value::as_bool) == Some(true);
        if aborted && phase == "Degraded" {
            "Aborted".clone_into(&mut phase);
        }
        let steps = canary_steps(rollout);
        let step = current_step(rollout).map(|i| (i, steps.len()));
        let weight = int(rollout, "/status/canary/weights/canary/weight").or_else(|| {
            let (at, _) = step?;
            steps
                .iter()
                .take(at.min(steps.len()))
                .filter_map(|s| int(s, "/setWeight"))
                .next_back()
        });
        let images = ["initContainers", "containers"]
            .iter()
            .flat_map(|list| items(rollout, &format!("/spec/template/spec/{list}")))
            .filter_map(|c| text(c, "/image"))
            .map(str::to_owned)
            .collect();
        Self {
            strategy: strategy(rollout).to_owned(),
            phase,
            message,
            step,
            weight,
            desired: int(rollout, "/spec/replicas").unwrap_or(1),
            ready: int(rollout, "/status/readyReplicas").unwrap_or(0),
            updated: int(rollout, "/status/updatedReplicas").unwrap_or(0),
            available: int(rollout, "/status/availableReplicas").unwrap_or(0),
            stable: text(rollout, "/status/stableRS")
                .unwrap_or_default()
                .to_owned(),
            canary: text(rollout, "/status/currentPodHash")
                .unwrap_or_default()
                .to_owned(),
            images,
            paused: rollout.pointer("/spec/paused").and_then(Value::as_bool) == Some(true),
            aborted,
            pauses: items(rollout, "/status/pauseConditions")
                .iter()
                .map(|c| {
                    (
                        text(c, "/reason").unwrap_or_default().to_owned(),
                        text(c, "/startTime").and_then(|t| Timestamp::parse(t).ok()),
                    )
                })
                .collect(),
        }
    }

    /// `2/4` (canary steps; `-` without).
    #[must_use]
    pub fn step_text(&self) -> String {
        self.step.map_or_else(
            || "-".to_owned(),
            |(at, total)| format!("{}/{total}", at.min(total)),
        )
    }

    /// Whether it waits to be promoted (paused by a step or by hand).
    #[must_use]
    pub fn waiting(&self) -> bool {
        self.phase == "Paused"
    }
}

/// How far along a step is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepState {
    /// Done.
    Done,
    /// The current step.
    Current,
    /// Not yet.
    Pending,
}

/// One canary step, described.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    /// Its index.
    pub index: usize,
    /// `setWeight: 20`, `pause: 30s`, `analysis: success-rate`.
    pub text: String,
    /// Where it is.
    pub state: StepState,
    /// For the current pause with a duration: when it ends.
    pub until: Option<Timestamp>,
}

/// A pause duration (`30s`, `5m`, `1h`, or seconds as a number) in seconds.
#[must_use]
pub fn duration_seconds(value: &Value) -> Option<i64> {
    if let Some(n) = value.as_i64() {
        return Some(n);
    }
    let text = value.as_str()?.trim();
    let (number, unit) = text.split_at(text.find(|c: char| !c.is_ascii_digit())?);
    let n: i64 = number.parse().ok()?;
    Some(match unit {
        "s" => n,
        "m" => n * 60,
        "h" => n * 3600,
        _ => return None,
    })
}

fn templates(step: &Value) -> String {
    let names: Vec<String> = items(step, "/templates")
        .iter()
        .filter_map(|t| {
            let name = text(t, "/templateName")?;
            Some(
                if t.get("clusterScope").and_then(Value::as_bool) == Some(true) {
                    format!("{name} (cluster)")
                } else {
                    name.to_owned()
                },
            )
        })
        .collect();
    names.join(", ")
}

/// One step's text.
#[must_use]
pub fn step_text(step: &Value) -> String {
    if let Some(weight) = int(step, "/setWeight") {
        return format!("setWeight: {weight}%");
    }
    if let Some(pause) = step.get("pause") {
        return match pause.get("duration") {
            Some(duration) if !duration.is_null() => format!(
                "pause: {}",
                duration
                    .as_str()
                    .map_or_else(|| format!("{duration}s"), str::to_owned)
            ),
            _ => "pause: until promoted".to_owned(),
        };
    }
    if let Some(analysis) = step.get("analysis") {
        return format!("analysis: {}", templates(analysis));
    }
    if let Some(experiment) = step.get("experiment") {
        let count = items(experiment, "/templates").len();
        let duration =
            text(experiment, "/duration").map_or_else(String::new, |d| format!(" for {d}"));
        return format!("experiment: {count} templates{duration}");
    }
    if let Some(scale) = step.get("setCanaryScale") {
        if scale.get("matchTrafficWeight").and_then(Value::as_bool) == Some(true) {
            return "setCanaryScale: match traffic weight".to_owned();
        }
        if let Some(replicas) = int(scale, "/replicas") {
            return format!("setCanaryScale: {replicas} replicas");
        }
        if let Some(weight) = int(scale, "/weight") {
            return format!("setCanaryScale: {weight}%");
        }
        return "setCanaryScale".to_owned();
    }
    if let Some(route) = step.get("setHeaderRoute") {
        return format!("setHeaderRoute: {}", text(route, "/name").unwrap_or("?"));
    }
    if let Some(route) = step.get("setMirrorRoute") {
        return format!("setMirrorRoute: {}", text(route, "/name").unwrap_or("?"));
    }
    if let Some(plugin) = step.get("plugin") {
        return format!("plugin: {}", text(plugin, "/name").unwrap_or("?"));
    }
    "(unknown step)".to_owned()
}

/// The canary steps as a timeline: done, the current one (with when a
/// timed pause ends), pending.
#[must_use]
pub fn steps(rollout: &Value) -> Vec<Step> {
    let current = current_step(rollout).unwrap_or(0);
    let pause_start = items(rollout, "/status/pauseConditions")
        .iter()
        .find(|c| text(c, "/reason") == Some("CanaryPauseStep"))
        .and_then(|c| text(c, "/startTime"))
        .and_then(|t| Timestamp::parse(t).ok());
    canary_steps(rollout)
        .iter()
        .enumerate()
        .map(|(index, step)| {
            let state = match index.cmp(&current) {
                std::cmp::Ordering::Less => StepState::Done,
                std::cmp::Ordering::Equal => StepState::Current,
                std::cmp::Ordering::Greater => StepState::Pending,
            };
            let until = (state == StepState::Current)
                .then(|| {
                    let seconds = duration_seconds(step.pointer("/pause/duration")?)?;
                    Some(Timestamp::from_unix(pause_start?.unix_seconds() + seconds))
                })
                .flatten();
            Step {
                index,
                text: step_text(step),
                state,
                until,
            }
        })
        .collect()
}

/// What a blue-green rollout routes: `(active, preview)` Services.
#[must_use]
pub fn blue_green_services(rollout: &Value) -> Option<(String, Option<String>)> {
    let bg = rollout.pointer("/spec/strategy/blueGreen")?;
    Some((
        text(bg, "/activeService")?.to_owned(),
        text(bg, "/previewService").map(str::to_owned),
    ))
}

/// Every Service a rollout names, with its role: `(role, name)`
/// (`stable`, `canary`, `active`, `preview`, `root`).
#[must_use]
pub fn services(rollout: &Value) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    for (role, pointer) in [
        ("stable", "/spec/strategy/canary/stableService"),
        ("canary", "/spec/strategy/canary/canaryService"),
        ("active", "/spec/strategy/blueGreen/activeService"),
        ("preview", "/spec/strategy/blueGreen/previewService"),
        (
            "root",
            "/spec/strategy/canary/trafficRouting/alb/rootService",
        ),
        (
            "root",
            "/spec/strategy/canary/trafficRouting/smi/rootService",
        ),
    ] {
        if let Some(name) = text(rollout, pointer) {
            out.push((role, name.to_owned()));
        }
    }
    out
}

/// What a rollout's traffic routing names: `(group, kind, name)`.
///
/// Istio
/// `VirtualService`s and `DestinationRule`, NGINX and ALB Ingresses, the
/// SMI `TrafficSplit`, Ambassador `Mapping`s, the Traefik service, App
/// Mesh's virtual service, APISIX's route, and Gateway API routes the
/// plugin config names).
#[must_use]
pub fn traffic_refs(rollout: &Value) -> Vec<(&'static str, &'static str, String)> {
    let Some(routing) = rollout.pointer("/spec/strategy/canary/trafficRouting") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut push = |group: &'static str, kind: &'static str, name: Option<&str>| {
        if let Some(name) = name.filter(|n| !n.is_empty()) {
            out.push((group, kind, name.to_owned()));
        }
    };
    push(
        "networking.istio.io",
        "VirtualService",
        text(routing, "/istio/virtualService/name"),
    );
    for vs in items(routing, "/istio/virtualServices") {
        push("networking.istio.io", "VirtualService", text(vs, "/name"));
    }
    push(
        "networking.istio.io",
        "DestinationRule",
        text(routing, "/istio/destinationRule/name"),
    );
    push(
        "networking.k8s.io",
        "Ingress",
        text(routing, "/nginx/stableIngress"),
    );
    for name in items(routing, "/nginx/stableIngresses") {
        push("networking.k8s.io", "Ingress", name.as_str());
    }
    push(
        "networking.k8s.io",
        "Ingress",
        text(routing, "/alb/ingress"),
    );
    for name in items(routing, "/alb/ingresses") {
        push("networking.k8s.io", "Ingress", name.as_str());
    }
    push(
        "split.smi-spec.io",
        "TrafficSplit",
        text(routing, "/smi/trafficSplitName"),
    );
    for name in items(routing, "/ambassador/mappings") {
        push("getambassador.io", "Mapping", name.as_str());
    }
    push(
        "traefik.io",
        "TraefikService",
        text(routing, "/traefik/weightedTraefikServiceName"),
    );
    push(
        "appmesh.k8s.aws",
        "VirtualService",
        text(routing, "/appMesh/virtualService/name"),
    );
    push(
        "apisix.apache.org",
        "ApisixRoute",
        text(routing, "/apisix/route/name"),
    );
    if let Some(plugins) = routing.get("plugins").and_then(Value::as_object) {
        for (name, config) in plugins {
            if !name.contains("gatewayAPI") {
                continue;
            }
            for (field, kind) in [
                ("httpRoute", "HTTPRoute"),
                ("grpcRoute", "GRPCRoute"),
                ("tcpRoute", "TCPRoute"),
                ("tlsRoute", "TLSRoute"),
            ] {
                push(
                    "gateway.networking.k8s.io",
                    kind,
                    text(config, &format!("/{field}")),
                );
            }
            for route in items(config, "/httpRoutes") {
                push(
                    "gateway.networking.k8s.io",
                    "HTTPRoute",
                    text(route, "/name"),
                );
            }
        }
    }
    out
}

/// The analysis templates a rollout uses (steps, background analysis,
/// blue-green pre and post promotion): `(name, cluster-scoped)`.
#[must_use]
pub fn analysis_templates(rollout: &Value) -> Vec<(String, bool)> {
    let mut lists: Vec<&[Value]> = vec![
        items(rollout, "/spec/strategy/canary/analysis/templates"),
        items(
            rollout,
            "/spec/strategy/blueGreen/prePromotionAnalysis/templates",
        ),
        items(
            rollout,
            "/spec/strategy/blueGreen/postPromotionAnalysis/templates",
        ),
    ];
    for step in canary_steps(rollout) {
        lists.push(items(step, "/analysis/templates"));
    }
    let mut out: Vec<(String, bool)> = lists
        .into_iter()
        .flatten()
        .filter_map(|t| {
            Some((
                text(t, "/templateName")?.to_owned(),
                t.get("clusterScope").and_then(Value::as_bool) == Some(true),
            ))
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

// -- Analysis --------------------------------------------------------------------

/// One metric of an `AnalysisRun`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MetricSummary {
    /// Its name.
    pub name: String,
    /// `Pending`, `Running`, `Successful`, `Failed`, `Error`,
    /// `Inconclusive`.
    pub phase: String,
    /// Measurements taken.
    pub count: i64,
    /// Successful ones.
    pub successful: i64,
    /// Failed ones.
    pub failed: i64,
    /// Inconclusive ones.
    pub inconclusive: i64,
    /// Errors.
    pub errors: i64,
    /// The last measurements' values, oldest first.
    pub values: Vec<String>,
    /// What it says (the metric's message, else the last measurement's).
    pub message: String,
}

/// An `AnalysisRun` at a glance.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AnalysisSummary {
    /// Its name.
    pub name: String,
    /// Its phase.
    pub phase: String,
    /// What it says.
    pub message: String,
    /// `Step`, `Background`, `PrePromotion`, `PostPromotion` (label
    /// `rollout-type`).
    pub kind: String,
    /// The step it ran for (label `step-index`).
    pub step: Option<String>,
    /// The revision (annotation).
    pub revision: Option<String>,
    /// When it started.
    pub started: Option<Timestamp>,
    /// Its metrics.
    pub metrics: Vec<MetricSummary>,
}

impl AnalysisSummary {
    /// A run's summary (`values` keeps the last few measurements).
    #[must_use]
    pub fn of(object: &Object, values: usize) -> Self {
        let run = object.value();
        let labels = object.labels();
        Self {
            name: object.name().to_owned(),
            phase: text(run, "/status/phase").unwrap_or("Pending").to_owned(),
            message: text(run, "/status/message").unwrap_or_default().to_owned(),
            kind: labels.get("rollout-type").cloned().unwrap_or_default(),
            step: labels.get("step-index").cloned(),
            revision: object.annotations().get(REVISION).cloned(),
            started: text(run, "/status/startedAt").and_then(|t| Timestamp::parse(t).ok()),
            metrics: items(run, "/status/metricResults")
                .iter()
                .map(|m| {
                    let measurements = items(m, "/measurements");
                    let count = |key: &str| m.get(key).and_then(Value::as_i64).unwrap_or(0);
                    MetricSummary {
                        name: text(m, "/name").unwrap_or_default().to_owned(),
                        phase: text(m, "/phase").unwrap_or_default().to_owned(),
                        count: count("count"),
                        successful: count("successful"),
                        failed: count("failed"),
                        inconclusive: count("inconclusive"),
                        errors: count("error"),
                        values: measurements
                            .iter()
                            .rev()
                            .take(values)
                            .rev()
                            .map(|x| text(x, "/value").unwrap_or("-").to_owned())
                            .collect(),
                        message: text(m, "/message")
                            .or_else(|| measurements.last().and_then(|x| text(x, "/message")))
                            .unwrap_or_default()
                            .to_owned(),
                    }
                })
                .collect(),
        }
    }

    /// Whether it failed (`Failed` or `Error`).
    #[must_use]
    pub fn failed(&self) -> bool {
        matches!(self.phase.as_str(), "Failed" | "Error")
    }
}

/// Whether `run` belongs to `rollout`: its controller is the rollout (by
/// uid, else by name).
#[must_use]
pub fn run_of(run: &Object, rollout: &Object) -> bool {
    run.owner_references().iter().any(|o| {
        o.kind == ROLLOUT
            && rollout
                .uid()
                .filter(|u| !u.is_empty())
                .map_or_else(|| o.name == rollout.name(), |uid| o.uid == uid)
    })
}

// -- Writes ----------------------------------------------------------------------

/// The merge patches a command sends.
///
/// `status` to the status subresource
/// first (a 404 there means the cluster's CRD has none, and `unified` goes
/// to the object instead), then `spec` to the object (`promote.go`
/// `PromoteRollout`; abort and retry patch `status` alone the same way).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Patches {
    /// For the object.
    pub spec: Option<Value>,
    /// For the `status` subresource.
    pub status: Option<Value>,
    /// For the object, when the CRD has no status subresource.
    pub unified: Option<Value>,
}

fn next_index(rollout: &Value) -> Option<usize> {
    let steps = canary_steps(rollout).len();
    let at = current_step(rollout)?;
    Some(if at < steps { at + 1 } else { at })
}

/// `kubectl argo rollouts promote` (`full`: `--full`): `getPatches`.
#[must_use]
pub fn promote(rollout: &Value, full: bool) -> Patches {
    let paused = rollout.pointer("/spec/paused").and_then(Value::as_bool) == Some(true);
    let unpause = json!({"spec": {"paused": false}});
    if full {
        let stable = text(rollout, "/status/stableRS");
        let current = text(rollout, "/status/currentPodHash");
        return Patches {
            spec: paused.then_some(unpause),
            status: (current != stable).then(|| json!({"status": {"promoteFull": true}})),
            unified: Some(json!({"spec": {"paused": false}, "status": {"promoteFull": true}})),
        };
    }
    let mut patches = Patches {
        spec: paused.then(|| unpause.clone()),
        status: None,
        unified: Some(json!({"spec": {"paused": false}, "status": {"pauseConditions": null}})),
    };
    let pause_conditions = !items(rollout, "/status/pauseConditions").is_empty();
    let controller_pause = rollout
        .pointer("/status/controllerPause")
        .and_then(Value::as_bool)
        == Some(true);
    let canary = rollout
        .pointer("/spec/strategy/canary")
        .is_some_and(|c| !c.is_null());
    let inconclusive = canary
        && text(
            rollout,
            "/status/canary/currentStepAnalysisRunStatus/status",
        ) == Some("Inconclusive");
    if inconclusive && pause_conditions && controller_pause {
        if let Some(index) = next_index(rollout) {
            patches.status = Some(json!({"status": {"pauseConditions": null,
                "controllerPause": false, "currentStepIndex": index}}));
        }
    } else if pause_conditions {
        patches.status = Some(json!({"status": {"pauseConditions": null}}));
    } else if canary && let Some(index) = next_index(rollout) {
        patches.status =
            Some(json!({"status": {"pauseConditions": null, "currentStepIndex": index}}));
        patches.unified = Some(json!({"spec": {"paused": false},
            "status": {"pauseConditions": null, "currentStepIndex": index}}));
    }
    patches
}

/// `kubectl argo rollouts abort`: `status.abort = true`.
#[must_use]
pub fn abort() -> Patches {
    let body = json!({"status": {"abort": true}});
    Patches {
        spec: None,
        status: Some(body.clone()),
        unified: Some(body),
    }
}

/// `kubectl argo rollouts retry rollout`: `status.abort = false`.
#[must_use]
pub fn retry() -> Patches {
    let body = json!({"status": {"abort": false}});
    Patches {
        spec: None,
        status: Some(body.clone()),
        unified: Some(body),
    }
}

/// `kubectl argo rollouts pause`: `spec.paused = true`.
#[must_use]
pub fn pause() -> Patches {
    Patches {
        spec: Some(json!({"spec": {"paused": true}})),
        ..Patches::default()
    }
}

/// Resuming a paused rollout.
///
/// The plugin has no `resume`: `promote`
/// unpauses, and also clears pause conditions or moves a step on. This is
/// its unpause alone (`unpausePatch`), so a rollout paused by hand goes on
/// from where it stopped.
#[must_use]
pub fn resume() -> Patches {
    Patches {
        spec: Some(json!({"spec": {"paused": false}})),
        ..Patches::default()
    }
}

/// `kubectl argo rollouts restart`: `spec.restartAt = now` (RFC 3339).
#[must_use]
pub fn restart(now: &str) -> Patches {
    Patches {
        spec: Some(json!({"spec": {"restartAt": now}})),
        ..Patches::default()
    }
}

/// `kubectl argo rollouts set image` (`set_image.go`).
///
/// `container`'s image
/// (every container's for `*`) in the pod template's init, regular and
/// ephemeral containers. Returns the object to store (an Update) and the
/// images changed `(container, before)`.
///
/// # Errors
///
/// `unable to find container named "<container>"`.
pub fn set_image(
    object: &Value,
    container: &str,
    image: &str,
) -> Result<(Value, Vec<(String, String)>), String> {
    let mut out = object.clone();
    let mut changed = Vec::new();
    for list in ["initContainers", "containers", "ephemeralContainers"] {
        let Some(containers) = out
            .pointer_mut(&format!("/spec/template/spec/{list}"))
            .and_then(Value::as_array_mut)
        else {
            continue;
        };
        for c in containers {
            let name = c
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            if container == "*" || name == container {
                let before = c
                    .get("image")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                c["image"] = json!(image);
                changed.push((name, before));
            }
        }
    }
    if changed.is_empty() {
        return Err(format!("unable to find container named \"{container}\""));
    }
    if let Some(meta) = out.get_mut("metadata").and_then(Value::as_object_mut) {
        meta.remove("managedFields");
    }
    Ok((out, changed))
}

/// What undo does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Undo {
    /// Replace the template with revision `revision`'s (a JSON patch).
    Patch {
        /// The revision.
        revision: i64,
        /// The JSON patch.
        patch: Value,
    },
    /// The template already is that revision's.
    Unchanged(i64),
}

/// The template without the pod hash label (`undo.go` compares and stores
/// it so).
fn without_hash(template: &Value) -> Value {
    let mut template = template.clone();
    if let Some(labels) = template
        .pointer_mut("/metadata/labels")
        .and_then(Value::as_object_mut)
    {
        labels.remove(POD_HASH);
    }
    template
}

/// `kubectl argo rollouts undo` (`undo.go`): among the `ReplicaSets` the
/// rollout controls, revision `to` (0: the one before the latest), its
/// template (without the hash label) put back with a JSON patch.
///
/// # Errors
///
/// `no revision found for rollout "<name>"`, `unable to find specified
/// revision <n> in history`.
pub fn undo(rollout: &Object, replica_sets: &[Object], to: i64) -> Result<Undo, String> {
    let mut revisions: Vec<(i64, &Object)> = replica_sets
        .iter()
        .filter(|rs| {
            rs.controller().is_some_and(|o| {
                o.kind == ROLLOUT
                    && rollout
                        .uid()
                        .filter(|u| !u.is_empty())
                        .map_or_else(|| o.name == rollout.name(), |uid| o.uid == uid)
            })
        })
        .filter_map(|rs| Some((rs.annotations().get(REVISION)?.parse().ok()?, rs)))
        .collect();
    revisions.sort_by_key(|(r, _)| std::cmp::Reverse(*r));
    let chosen = if to == 0 {
        revisions
            .get(1)
            .ok_or_else(|| format!("no revision found for rollout \"{}\"", rollout.name()))?
    } else {
        revisions
            .iter()
            .find(|(r, _)| *r == to)
            .ok_or_else(|| format!("unable to find specified revision {to} in history"))?
    };
    let template = without_hash(chosen.1.pointer("/spec/template").unwrap_or(&Value::Null));
    let current = without_hash(rollout.pointer("/spec/template").unwrap_or(&Value::Null));
    if template == current {
        return Ok(Undo::Unchanged(chosen.0));
    }
    Ok(Undo::Patch {
        revision: chosen.0,
        patch: json!([{"op": "replace", "path": "/spec/template", "value": template}]),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A canary rollout paused at step 1 of 4 (after `setWeight: 20`).
    fn canary() -> Object {
        Object(json!({
            "apiVersion": "argoproj.io/v1alpha1", "kind": "Rollout",
            "metadata": {"name": "web", "namespace": "shop", "uid": "u1", "generation": 3},
            "spec": {"replicas": 5, "strategy": {"canary": {
                "canaryService": "web-canary", "stableService": "web-stable",
                "trafficRouting": {"istio": {"virtualService": {"name": "web"}}},
                "steps": [
                    {"setWeight": 20},
                    {"pause": {}},
                    {"analysis": {"templates": [{"templateName": "success-rate"}]}},
                    {"pause": {"duration": "30s"}}
                ]}},
                "template": {"spec": {"containers": [{"name": "web", "image": "registry.example.com/web:2"}]}}},
            "status": {"observedGeneration": "3", "phase": "Paused", "message": "CanaryPauseStep",
                "currentStepIndex": 1, "currentPodHash": "6b9f", "stableRS": "5c4d",
                "replicas": 6, "readyReplicas": 6, "updatedReplicas": 1, "availableReplicas": 6,
                "pauseConditions": [{"reason": "CanaryPauseStep", "startTime": "2026-12-14T10:00:00Z"}],
                "controllerPause": true,
                "canary": {"weights": {"canary": {"weight": 20, "podTemplateHash": "6b9f"}, "stable": {"weight": 80}}}}
        }))
    }

    #[test]
    fn rollouts_summarise() {
        let summary = RolloutSummary::of(&canary());
        assert_eq!(summary.strategy, "canary");
        assert_eq!(summary.phase, "Paused");
        assert_eq!(summary.step_text(), "1/4");
        assert_eq!(summary.weight, Some(20));
        assert_eq!(
            (summary.stable.as_str(), summary.canary.as_str()),
            ("5c4d", "6b9f")
        );
        assert!(summary.waiting());
        let mut aborted = canary().into_value();
        aborted["status"]["abort"] = json!(true);
        aborted["status"]["phase"] = json!("Degraded");
        assert_eq!(RolloutSummary::of(&Object(aborted)).phase, "Aborted");
        let mut stale = canary().into_value();
        stale["metadata"]["generation"] = json!(4);
        assert_eq!(
            phase(&stale).1,
            "waiting for rollout spec update to be observed"
        );
        let timeline = steps(canary().value());
        assert_eq!(timeline[0].state, StepState::Done);
        assert_eq!(timeline[1].state, StepState::Current);
        assert_eq!(timeline[1].text, "pause: until promoted");
        assert_eq!(timeline[2].text, "analysis: success-rate");
        assert_eq!(timeline[3].text, "pause: 30s");
        assert_eq!(services(canary().value()).len(), 2);
        assert_eq!(traffic_refs(canary().value())[0].2, "web");
        assert_eq!(
            analysis_templates(canary().value()),
            [("success-rate".to_owned(), false)]
        );
    }

    #[test]
    fn promote_matches_the_plugin() {
        // Paused by a step: clear the pause conditions.
        let patches = promote(canary().value(), false);
        assert_eq!(
            patches.status,
            Some(json!({"status": {"pauseConditions": null}}))
        );
        assert_eq!(patches.spec, None);
        // Mid-analysis, nothing paused: on to the next step.
        let mut running = canary().into_value();
        running["status"]["pauseConditions"] = json!([]);
        running["status"]["currentStepIndex"] = json!(2);
        let patches = promote(&running, false);
        assert_eq!(
            patches.status,
            Some(json!({"status": {"pauseConditions": null, "currentStepIndex": 3}}))
        );
        // Full.
        let full = promote(canary().value(), true);
        assert_eq!(full.status, Some(json!({"status": {"promoteFull": true}})));
        assert_eq!(abort().status, Some(json!({"status": {"abort": true}})));
        assert_eq!(retry().status, Some(json!({"status": {"abort": false}})));
        assert_eq!(pause().spec, Some(json!({"spec": {"paused": true}})));
        assert_eq!(
            restart("2026-12-14T10:00:00Z").spec,
            Some(json!({"spec": {"restartAt": "2026-12-14T10:00:00Z"}}))
        );
    }

    #[test]
    fn set_image_and_undo_mirror_the_plugin() {
        let (stored, changed) =
            set_image(canary().value(), "web", "registry.example.com/web:3").unwrap();
        assert_eq!(
            changed,
            [("web".to_owned(), "registry.example.com/web:2".to_owned())]
        );
        assert_eq!(
            stored.pointer("/spec/template/spec/containers/0/image"),
            Some(&json!("registry.example.com/web:3"))
        );
        assert!(
            set_image(canary().value(), "nope", "x")
                .unwrap_err()
                .contains("\"nope\"")
        );
        let rs = |revision: i64, image: &str| {
            Object(json!({"metadata": {"name": format!("web-{revision}"),
                "annotations": {REVISION: revision.to_string()},
                "ownerReferences": [{"kind": "Rollout", "name": "web", "uid": "u1", "controller": true}]},
                "spec": {"template": {"metadata": {"labels": {POD_HASH: "x"}},
                    "spec": {"containers": [{"name": "web", "image": image}]}}}}))
        };
        let sets = [
            rs(1, "registry.example.com/web:1"),
            rs(2, "registry.example.com/web:2"),
        ];
        match undo(&canary(), &sets, 0).unwrap() {
            Undo::Patch { revision, patch } => {
                assert_eq!(revision, 1);
                assert_eq!(patch[0]["path"], json!("/spec/template"));
                assert!(
                    patch[0]["value"]["metadata"]["labels"]
                        .get(POD_HASH)
                        .is_none()
                );
            }
            other @ Undo::Unchanged(_) => panic!("{other:?}"),
        }
        assert!(
            undo(&canary(), &sets, 7)
                .unwrap_err()
                .contains("revision 7")
        );
    }

    #[test]
    fn analysis_runs_summarise() {
        let run = Object(
            json!({"metadata": {"name": "web-6b9f-3-2", "labels": {"rollout-type": "Step", "step-index": "2"},
            "ownerReferences": [{"kind": "Rollout", "name": "web", "uid": "u1"}]},
            "status": {"phase": "Failed", "message": "metric \"success-rate\" assessed Failed",
                "metricResults": [{"name": "success-rate", "phase": "Failed", "count": 3, "failed": 2, "successful": 1,
                    "measurements": [{"value": "0.99"}, {"value": "0.81"}, {"value": "0.72", "message": "below 0.95"}]}]}}),
        );
        let summary = AnalysisSummary::of(&run, 2);
        assert!(summary.failed());
        assert_eq!(summary.metrics[0].values, ["0.81", "0.72"]);
        assert_eq!(summary.metrics[0].message, "below 0.95");
        assert!(run_of(&run, &canary()));
    }
}
