//! A health summary per object, worked out from its `status` the way
//! kubectl and k9s read it.

use b9s_kube_models::Object;
use serde_json::Value;

/// How an object is doing, worst last.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Health {
    /// Running as asked, or nothing to run.
    Ok,
    /// On its way: starting, rolling out, pending, terminating.
    Progressing,
    /// Running, but not as asked: some replicas missing, cordoned, under
    /// pressure, no endpoints.
    Warning,
    /// Not working: crash loops, image pulls, failed jobs, nodes not ready.
    Failed,
    /// Nothing to go on.
    #[default]
    Unknown,
}

impl Health {
    /// Whether it needs attention ([`Self::Warning`] or [`Self::Failed`]).
    #[must_use]
    pub const fn is_problem(self) -> bool {
        matches!(self, Self::Warning | Self::Failed)
    }

    /// A lowercase name (`ok`, `progressing`, `warning`, `failed`,
    /// `unknown`).
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Progressing => "progressing",
            Self::Warning => "warning",
            Self::Failed => "failed",
            Self::Unknown => "unknown",
        }
    }
}

/// What a card shows about an object.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Summary {
    /// The health.
    pub health: Health,
    /// A short status (`Running`, `CrashLoopBackOff`, `2/3 ready`).
    pub text: String,
    /// Ready out of wanted (containers for a Pod, replicas for workloads).
    pub ready: Option<(u32, u32)>,
    /// Container restarts (Pods).
    pub restarts: Option<u32>,
}

impl Summary {
    fn new(health: Health, text: impl Into<String>) -> Self {
        Self {
            health,
            text: text.into(),
            ready: None,
            restarts: None,
        }
    }

    const fn with_ready(mut self, ready: u32, wanted: u32) -> Self {
        self.ready = Some((ready, wanted));
        self
    }
}

/// Waiting reasons that mean a container cannot start.
const BAD_WAITING: &[&str] = &[
    "CrashLoopBackOff",
    "ImagePullBackOff",
    "ErrImagePull",
    "ErrImageNeverPull",
    "InvalidImageName",
    "CreateContainerConfigError",
    "CreateContainerError",
    "RunContainerError",
    "PreCreateHookError",
    "PostStartHookError",
];

fn count(object: &Object, pointer: &str) -> Option<u32> {
    object
        .pointer(pointer)
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
}

fn array<'a>(object: &'a Object, pointer: &str) -> &'a [Value] {
    object
        .pointer(pointer)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

fn text<'a>(value: &'a Value, pointer: &str) -> Option<&'a str> {
    value.pointer(pointer).and_then(Value::as_str)
}

/// `status.conditions[type=ty]`.
fn condition<'a>(object: &'a Object, ty: &str) -> Option<&'a Value> {
    array(object, "/status/conditions")
        .iter()
        .find(|c| text(c, "/type") == Some(ty))
}

fn condition_is(object: &Object, ty: &str, status: &str) -> bool {
    condition(object, ty).is_some_and(|c| text(c, "/status") == Some(status))
}

fn condition_reason<'a>(object: &'a Object, ty: &str) -> Option<&'a str> {
    condition(object, ty)
        .and_then(|c| text(c, "/reason"))
        .filter(|r| !r.is_empty())
}

/// Summarize any object. Services get their endpoints from the graph
/// afterwards (see [`crate::ResourceGraph`]).
#[must_use]
pub fn summarize(object: &Object) -> Summary {
    if object
        .api_version()
        .is_some_and(|v| v.split('/').next() == Some(b9s_kube_models::argo::GROUP))
        && let Some(summary) = argo(object)
    {
        return summary;
    }
    match object.kind().unwrap_or_default() {
        "Pod" => pod(object),
        "Deployment" => deployment(object),
        "StatefulSet" => replicated(object, "/status/updatedReplicas"),
        "ReplicaSet" | "ReplicationController" => replicated(object, ""),
        "DaemonSet" => daemon_set(object),
        "Job" => job(object),
        "CronJob" => cron_job(object),
        "Node" => node(object),
        "PersistentVolumeClaim" => phase(
            object,
            &[
                ("Bound", Health::Ok),
                ("Pending", Health::Progressing),
                ("Lost", Health::Failed),
            ],
        ),
        "PersistentVolume" => phase(
            object,
            &[
                ("Bound", Health::Ok),
                ("Available", Health::Ok),
                ("Pending", Health::Progressing),
                ("Released", Health::Warning),
                ("Failed", Health::Failed),
            ],
        ),
        "Namespace" => phase(
            object,
            &[("Active", Health::Ok), ("Terminating", Health::Progressing)],
        ),
        "ConfigMap" | "Secret" => {
            let maps: Vec<&serde_json::Map<String, Value>> =
                ["/data", "/binaryData", "/stringData"]
                    .iter()
                    .filter_map(|p| object.pointer(p).and_then(Value::as_object))
                    .collect();
            let keys = maps.iter().map(|m| m.len()).sum::<usize>();
            Summary::new(
                Health::Ok,
                match keys {
                    // Listed as metadata only (b9s never pulls Secret contents for the
                    // graph), or empty: the count is not known, so none is claimed.
                    _ if maps.is_empty() => "metadata".to_owned(),
                    1 => "1 key".to_owned(),
                    _ => format!("{keys} keys"),
                },
            )
        }
        "Service" => Summary::new(
            Health::Ok,
            object.str_at("/spec/type").unwrap_or("ClusterIP"),
        ),
        "ServiceAccount"
        | "StorageClass"
        | "IngressClass"
        | "PriorityClass"
        | "Role"
        | "ClusterRole"
        | "RoleBinding"
        | "ClusterRoleBinding"
        | "NetworkPolicy"
        | "PodDisruptionBudget"
        | "Ingress"
        | "HTTPRoute"
        | "GRPCRoute"
        | "TCPRoute"
        | "TLSRoute"
        | "UDPRoute"
        | "Gateway"
        | "GatewayClass"
        | "EndpointSlice"
        | "Endpoints"
        | "LimitRange"
        | "ResourceQuota" => {
            let generic = conditions(object);
            if generic.health == Health::Unknown {
                Summary::new(Health::Ok, "")
            } else {
                generic
            }
        }
        "HorizontalPodAutoscaler" => hpa(object),
        "Release" => release(object),
        _ => conditions(object),
    }
}

/// Argo's kinds (`argoproj.io`): an `Application`'s health (its sync
/// beside it), a `Rollout`'s phase, an `AnalysisRun`'s phase, an
/// `ApplicationSet`'s error condition.
fn argo(object: &Object) -> Option<Summary> {
    use b9s_kube_models::{argo, rollouts};
    Some(match object.kind()? {
        argo::APPLICATION => {
            let app = argo::AppSummary::of(object);
            let health = match app.health.as_str() {
                "Healthy" => Health::Ok,
                "Progressing" => Health::Progressing,
                "Degraded" => Health::Failed,
                "Missing" | "Suspended" => Health::Warning,
                _ => Health::Unknown,
            };
            let health = match (health, app.operation.as_ref()) {
                (_, Some(op)) if op.failed() => Health::Failed,
                (Health::Ok, _) if app.sync == "OutOfSync" => Health::Warning,
                (h, _) => h,
            };
            Summary::new(health, format!("{} · {}", app.sync, app.health))
        }
        argo::APPLICATION_SET => {
            let error = object
                .pointer("/status/conditions")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .find(|c| {
                    text(c, "/type") == Some("ErrorOccurred") && text(c, "/status") == Some("True")
                });
            error.map_or_else(
                || Summary::new(Health::Ok, ""),
                |c| Summary::new(Health::Failed, text(c, "/reason").unwrap_or("Error")),
            )
        }
        rollouts::ROLLOUT => {
            let summary = rollouts::RolloutSummary::of(object);
            let health = match summary.phase.as_str() {
                "Healthy" => Health::Ok,
                "Progressing" => Health::Progressing,
                "Paused" => Health::Warning,
                "Degraded" | "Aborted" => Health::Failed,
                _ => Health::Unknown,
            };
            let ready = u32::try_from(summary.ready).unwrap_or(0);
            let wanted = u32::try_from(summary.desired).unwrap_or(0);
            let mut text = summary.phase.clone();
            if let Some((at, total)) = summary.step {
                text = format!("{text} {}/{total}", at.min(total));
            }
            Summary::new(health, text).with_ready(ready, wanted)
        }
        rollouts::ANALYSIS_RUN => {
            let phase = object.str_at("/status/phase").unwrap_or("Pending");
            let health = match phase {
                "Successful" => Health::Ok,
                "Pending" | "Running" => Health::Progressing,
                "Inconclusive" => Health::Warning,
                "Failed" | "Error" => Health::Failed,
                _ => Health::Unknown,
            };
            Summary::new(health, phase)
        }
        rollouts::ANALYSIS_TEMPLATE | rollouts::CLUSTER_ANALYSIS_TEMPLATE | argo::APP_PROJECT => {
            Summary::new(Health::Ok, "")
        }
        _ => return None,
    })
}

/// A Helm release (b9s's synthetic object): its latest revision's status.
fn release(object: &Object) -> Summary {
    let status = object.str_at("/status/status").unwrap_or_default();
    let health = match status {
        "deployed" => Health::Ok,
        "failed" => Health::Failed,
        "superseded" | "uninstalled" => Health::Warning,
        s if b9s_kube_models::helm::status::in_progress(s) => Health::Progressing,
        _ => Health::Unknown,
    };
    let revision = object
        .pointer("/status/revision")
        .and_then(Value::as_u64)
        .map_or_else(String::new, |r| format!(" (v{r})"));
    Summary::new(health, format!("{status}{revision}"))
}

fn pod(object: &Object) -> Summary {
    let statuses = array(object, "/status/containerStatuses");
    let init = array(object, "/status/initContainerStatuses");
    let wanted = u32::try_from(array(object, "/spec/containers").len().max(statuses.len()))
        .unwrap_or(u32::MAX);
    let ready = u32::try_from(
        statuses
            .iter()
            .filter(|c| c.get("ready").and_then(Value::as_bool) == Some(true))
            .count(),
    )
    .unwrap_or(u32::MAX);
    let restarts = statuses
        .iter()
        .chain(init)
        .filter_map(|c| c.get("restartCount").and_then(Value::as_u64))
        .map(|n| u32::try_from(n).unwrap_or(u32::MAX))
        .fold(0u32, u32::saturating_add);
    let summary = pod_state(object, statuses, init, ready, wanted);
    Summary {
        ready: Some((ready, wanted)),
        restarts: Some(restarts),
        ..summary
    }
}

fn pod_state(
    object: &Object,
    statuses: &[Value],
    init: &[Value],
    ready: u32,
    wanted: u32,
) -> Summary {
    let phase = object.str_at("/status/phase").unwrap_or("Pending");
    if object.deletion_timestamp().is_some() {
        return Summary::new(Health::Progressing, "Terminating");
    }
    if phase == "Succeeded" {
        return Summary::new(Health::Ok, "Completed");
    }
    if phase == "Failed" {
        return Summary::new(
            Health::Failed,
            object.str_at("/status/reason").unwrap_or("Failed"),
        );
    }
    let total_init = init.len();
    for (i, c) in init.iter().enumerate() {
        if let Some(reason) = text(c, "/state/waiting/reason") {
            if BAD_WAITING.contains(&reason) {
                return Summary::new(Health::Failed, format!("Init:{reason}"));
            }
            if reason != "PodInitializing" {
                return Summary::new(Health::Progressing, format!("Init:{reason}"));
            }
        }
        if let Some(code) = c
            .pointer("/state/terminated/exitCode")
            .and_then(Value::as_i64)
            && code != 0
        {
            let reason = text(c, "/state/terminated/reason").unwrap_or("Error");
            return Summary::new(Health::Failed, format!("Init:{reason}"));
        }
        if c.pointer("/state/running").is_some() {
            return Summary::new(Health::Progressing, format!("Init:{i}/{total_init}"));
        }
    }
    let mut progressing: Option<&str> = None;
    for c in statuses {
        if let Some(reason) = text(c, "/state/waiting/reason") {
            if BAD_WAITING.contains(&reason) {
                return Summary::new(Health::Failed, reason);
            }
            progressing.get_or_insert(reason);
        }
        if let Some(code) = c
            .pointer("/state/terminated/exitCode")
            .and_then(Value::as_i64)
            && code != 0
        {
            return Summary::new(
                Health::Failed,
                text(c, "/state/terminated/reason").unwrap_or("Error"),
            );
        }
    }
    if phase == "Pending" {
        if condition_is(object, "PodScheduled", "False") {
            return Summary::new(
                Health::Warning,
                condition_reason(object, "PodScheduled").unwrap_or("Unschedulable"),
            );
        }
        return Summary::new(Health::Progressing, progressing.unwrap_or("Pending"));
    }
    if let Some(reason) = progressing {
        return Summary::new(Health::Progressing, reason);
    }
    if phase == "Running" {
        return if ready >= wanted {
            Summary::new(Health::Ok, "Running")
        } else {
            Summary::new(Health::Progressing, "Running")
        };
    }
    Summary::new(Health::Unknown, phase)
}

fn deployment(object: &Object) -> Summary {
    if condition_is(object, "ReplicaFailure", "True") {
        return Summary::new(
            Health::Failed,
            condition_reason(object, "ReplicaFailure").unwrap_or("ReplicaFailure"),
        );
    }
    if condition_reason(object, "Progressing") == Some("ProgressDeadlineExceeded") {
        let wanted = count(object, "/spec/replicas").unwrap_or(1);
        let ready = count(object, "/status/readyReplicas").unwrap_or(0);
        return Summary::new(Health::Failed, "ProgressDeadlineExceeded").with_ready(ready, wanted);
    }
    replicated(object, "/status/updatedReplicas")
}

/// Replicas wanted (`spec.replicas`, default 1) against ready and, when
/// `updated` names a field, updated ones.
fn replicated(object: &Object, updated: &str) -> Summary {
    let wanted = count(object, "/spec/replicas").unwrap_or(1);
    let ready = count(object, "/status/readyReplicas").unwrap_or(0);
    let current = count(object, "/status/replicas").unwrap_or(0);
    if object.deletion_timestamp().is_some() {
        return Summary::new(Health::Progressing, "Terminating").with_ready(ready, wanted);
    }
    if wanted == 0 && current == 0 {
        return Summary::new(Health::Ok, "Scaled to 0").with_ready(0, 0);
    }
    let rolling =
        !updated.is_empty() && count(object, updated).unwrap_or(0) < wanted || current > wanted;
    let summary = if rolling {
        Summary::new(Health::Progressing, "Updating")
    } else if ready >= wanted {
        Summary::new(Health::Ok, "Available")
    } else if ready == 0 {
        Summary::new(Health::Failed, "Unavailable")
    } else {
        Summary::new(Health::Warning, format!("{ready}/{wanted} ready"))
    };
    summary.with_ready(ready, wanted)
}

fn daemon_set(object: &Object) -> Summary {
    let wanted = count(object, "/status/desiredNumberScheduled").unwrap_or(0);
    let ready = count(object, "/status/numberReady").unwrap_or(0);
    let updated = count(object, "/status/updatedNumberScheduled").unwrap_or(0);
    let misscheduled = count(object, "/status/numberMisscheduled").unwrap_or(0);
    let summary = if updated < wanted {
        Summary::new(Health::Progressing, "Updating")
    } else if ready >= wanted && misscheduled == 0 {
        Summary::new(Health::Ok, "Available")
    } else if ready == 0 {
        Summary::new(Health::Failed, "Unavailable")
    } else {
        Summary::new(Health::Warning, format!("{ready}/{wanted} ready"))
    };
    summary.with_ready(ready, wanted)
}

fn job(object: &Object) -> Summary {
    let wanted = count(object, "/spec/completions").unwrap_or(1);
    let succeeded = count(object, "/status/succeeded").unwrap_or(0);
    let summary = if condition_is(object, "Complete", "True") {
        Summary::new(Health::Ok, "Complete")
    } else if condition_is(object, "Failed", "True") {
        Summary::new(
            Health::Failed,
            condition_reason(object, "Failed").unwrap_or("Failed"),
        )
    } else if object.pointer("/spec/suspend").and_then(Value::as_bool) == Some(true) {
        Summary::new(Health::Ok, "Suspended")
    } else if count(object, "/status/active").unwrap_or(0) > 0 {
        Summary::new(Health::Progressing, "Running")
    } else {
        Summary::new(Health::Progressing, "Pending")
    };
    summary.with_ready(succeeded, wanted)
}

fn cron_job(object: &Object) -> Summary {
    if object.pointer("/spec/suspend").and_then(Value::as_bool) == Some(true) {
        Summary::new(Health::Ok, "Suspended")
    } else if !array(object, "/status/active").is_empty() {
        Summary::new(Health::Progressing, "Active")
    } else {
        Summary::new(Health::Ok, "Scheduled")
    }
}

fn node(object: &Object) -> Summary {
    let cordoned = object
        .pointer("/spec/unschedulable")
        .and_then(Value::as_bool)
        == Some(true);
    if !condition_is(object, "Ready", "True") {
        let text = if condition(object, "Ready").is_some() {
            "NotReady"
        } else {
            "Unknown"
        };
        return Summary::new(
            if text == "NotReady" {
                Health::Failed
            } else {
                Health::Unknown
            },
            text,
        );
    }
    if cordoned {
        return Summary::new(Health::Warning, "Ready,SchedulingDisabled");
    }
    for pressure in [
        "MemoryPressure",
        "DiskPressure",
        "PIDPressure",
        "NetworkUnavailable",
    ] {
        if condition_is(object, pressure, "True") {
            return Summary::new(Health::Warning, pressure);
        }
    }
    Summary::new(Health::Ok, "Ready")
}

fn phase(object: &Object, table: &[(&str, Health)]) -> Summary {
    let Some(phase) = object.str_at("/status/phase") else {
        return Summary::new(Health::Unknown, "");
    };
    let health = table
        .iter()
        .find(|(p, _)| *p == phase)
        .map_or(Health::Unknown, |(_, h)| *h);
    Summary::new(health, phase)
}

fn hpa(object: &Object) -> Summary {
    let current = count(object, "/status/currentReplicas").unwrap_or(0);
    let wanted = count(object, "/status/desiredReplicas").unwrap_or(current);
    for ty in ["AbleToScale", "ScalingActive"] {
        if condition_is(object, ty, "False") {
            return Summary::new(Health::Warning, condition_reason(object, ty).unwrap_or(ty))
                .with_ready(current, wanted);
        }
    }
    Summary::new(Health::Ok, format!("{current} replicas")).with_ready(current, wanted)
}

/// Any other kind: its `Ready` (else `Available`) condition.
fn conditions(object: &Object) -> Summary {
    for ty in ["Ready", "Available"] {
        let Some(c) = condition(object, ty) else {
            continue;
        };
        let reason = text(c, "/reason").filter(|r| !r.is_empty());
        return match text(c, "/status") {
            Some("True") => Summary::new(Health::Ok, ty),
            Some("False") => Summary::new(
                Health::Failed,
                reason.map_or_else(|| format!("Not{ty}"), str::to_owned),
            ),
            _ => Summary::new(Health::Progressing, reason.unwrap_or("Unknown")),
        };
    }
    Summary::new(Health::Unknown, "")
}
