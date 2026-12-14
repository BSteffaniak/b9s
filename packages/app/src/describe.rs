//! `kubectl describe`, in-house: what an object is, its metadata, and a
//! summary of its spec and status for the common kinds. Pure: a function of
//! the object and the time.
//!
//! Every kind gets the metadata (name, namespace, labels, annotations
//! without the last-applied configuration, owners, when it was created).
//! `Pod`, `Deployment`, `StatefulSet`, `DaemonSet`, `ReplicaSet`, `Service`,
//! `Node`, `Job`, `CronJob` and `Event` get their own summary; any other
//! kind shows its conditions when it has them.

use std::fmt::Write as _;

use b9s_kube::models::{Object, Timestamp};
use b9s_theme::Tone;
use serde_json::Value;

/// The annotation `kubectl apply` keeps (long, and shown by YAML anyway).
const LAST_APPLIED: &str = "kubectl.kubernetes.io/last-applied-configuration";

/// One line of a description.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Line {
    /// A section title (`Containers`).
    Section(String),
    /// `key: value`, indented by `indent` levels, maybe tinted.
    Field {
        /// Nesting.
        indent: usize,
        /// The key.
        key: String,
        /// The value.
        value: String,
        /// A tint for the value.
        tone: Option<Tone>,
    },
    /// Text without a key (a list entry).
    Item {
        /// Nesting.
        indent: usize,
        /// The text.
        text: String,
        /// A tint.
        tone: Option<Tone>,
    },
}

/// The description as plain text (tests, copying).
#[must_use]
pub fn to_text(lines: &[Line]) -> String {
    let mut out = String::new();
    for line in lines {
        match line {
            Line::Section(title) => {
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str(title);
                out.push('\n');
            }
            Line::Field {
                indent, key, value, ..
            } => {
                out.push_str(&"  ".repeat(*indent));
                out.push_str(key);
                out.push(':');
                if !value.is_empty() {
                    out.push(' ');
                    out.push_str(value);
                }
                out.push('\n');
            }
            Line::Item { indent, text, .. } => {
                out.push_str(&"  ".repeat(*indent));
                out.push_str(text);
                out.push('\n');
            }
        }
    }
    out
}

/// The tone of a status word (`Running`, `CrashLoopBackOff`, `Pending`).
#[must_use]
pub fn status_tone(text: &str) -> Option<Tone> {
    const ERROR: [&str; 12] = [
        "crashloop",
        "error",
        "failed",
        "backoff",
        "errimage",
        "oomkilled",
        "evicted",
        "invalid",
        "notready",
        "lost",
        "warning",
        "unhealthy",
    ];
    const WARNING: [&str; 10] = [
        "degraded",
        "pending",
        "containercreating",
        "podinitializing",
        "terminating",
        "init:",
        "waiting",
        "unknown",
        "progressing",
        "suspended",
    ];
    const SUCCESS: [&str; 10] = [
        "running",
        "completed",
        "succeeded",
        "ready",
        "active",
        "bound",
        "true",
        "healthy",
        "available",
        "complete",
    ];
    let lower = text.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return None;
    }
    if ERROR.iter().any(|w| lower.contains(w)) {
        Some(Tone::Error)
    } else if WARNING.iter().any(|w| lower.contains(w)) {
        Some(Tone::Warning)
    } else if SUCCESS.contains(&lower.as_str()) {
        Some(Tone::Success)
    } else {
        None
    }
}

/// Describe `object` as of `now`.
#[must_use]
pub fn describe(object: &Object, now: Timestamp) -> Vec<Line> {
    describe_with(object, now, false)
}

/// Describe `object` as of `now`; a Secret's values decoded when `reveal`
/// (else their sizes only, as kubectl shows them).
#[must_use]
pub fn describe_with(object: &Object, now: Timestamp, reveal: bool) -> Vec<Line> {
    let mut d = Describer {
        lines: Vec::new(),
        now,
    };
    d.metadata(object);
    let v = object.value();
    match object.kind().unwrap_or_default() {
        "Pod" => d.pod(v),
        "Deployment" | "StatefulSet" | "DaemonSet" | "ReplicaSet" => d.workload(object),
        "Service" => d.service(v),
        "Node" => d.node(object),
        "Job" => d.job(v),
        "CronJob" => d.cronjob(v),
        "Event" => d.event(v),
        "Secret" => d.secret(object, reveal),
        _ => d.conditions(v),
    }
    d.lines
}

/// Text at a JSON pointer (strings as-is, numbers and booleans formatted).
fn text(v: &Value, pointer: &str) -> Option<String> {
    match v.pointer(pointer)? {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// An integer at a JSON pointer (missing: 0).
fn int(v: &Value, pointer: &str) -> i64 {
    v.pointer(pointer).and_then(Value::as_i64).unwrap_or(0)
}

/// `k=v, k=v` of a string map.
fn pairs(v: Option<&Value>) -> String {
    v.and_then(Value::as_object).map_or_default(|m| {
        m.iter()
            .map(|(k, v)| format!("{k}={}", v.as_str().unwrap_or_default()))
            .collect::<Vec<_>>()
            .join(", ")
    })
}

fn array<'a>(v: &'a Value, pointer: &str) -> &'a [Value] {
    v.pointer(pointer)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

struct Describer {
    lines: Vec<Line>,
    now: Timestamp,
}

impl Describer {
    /// A Secret's type and data: sizes, or the values when revealed.
    fn secret(&mut self, object: &Object, reveal: bool) {
        self.opt(0, "Type", text(object.value(), "/type"));
        self.section(if reveal { "Data (revealed)" } else { "Data" });
        if reveal {
            let values = crate::browse::secret_values(object);
            if values.is_empty() {
                self.item(1, "(none)", Some(Tone::Muted));
            }
            for (key, value) in values {
                self.field(1, &key, value);
            }
            return;
        }
        let mut any = false;
        for (field, encoded) in [("/data", true), ("/stringData", false)] {
            for (key, raw) in object
                .pointer(field)
                .and_then(Value::as_object)
                .into_iter()
                .flatten()
            {
                let raw = raw.as_str().unwrap_or_default();
                let size = if encoded {
                    b9s_kube::models::base64::decode(raw.trim()).map_or(0, |b| b.len())
                } else {
                    raw.len()
                };
                self.field(1, key, format!("{size} bytes"));
                any = true;
            }
        }
        if !any {
            self.item(1, "(none)", Some(Tone::Muted));
        }
    }

    fn section(&mut self, title: &str) {
        self.lines.push(Line::Section(title.to_owned()));
    }

    fn field(&mut self, indent: usize, key: &str, value: impl Into<String>) {
        self.lines.push(Line::Field {
            indent,
            key: key.to_owned(),
            value: value.into(),
            tone: None,
        });
    }

    fn toned(&mut self, indent: usize, key: &str, value: impl Into<String>, tone: Option<Tone>) {
        self.lines.push(Line::Field {
            indent,
            key: key.to_owned(),
            value: value.into(),
            tone,
        });
    }

    fn opt(&mut self, indent: usize, key: &str, value: Option<String>) {
        if let Some(value) = value {
            self.field(indent, key, value);
        }
    }

    fn item(&mut self, indent: usize, text: impl Into<String>, tone: Option<Tone>) {
        self.lines.push(Line::Item {
            indent,
            text: text.into(),
            tone,
        });
    }

    /// `2026-12-01T10:00:00Z (5m ago)`.
    fn when(&self, raw: &str) -> String {
        Timestamp::parse(raw).map_or_else(
            |_| raw.to_owned(),
            |t| format!("{raw} ({} ago)", t.age_at(self.now)),
        )
    }

    fn metadata(&mut self, object: &Object) {
        let v = object.value();
        self.section("Metadata");
        self.field(0, "Name", object.name());
        self.opt(0, "Namespace", object.namespace().map(str::to_owned));
        if let Some(kind) = object.kind() {
            let api = object.api_version().unwrap_or_default();
            self.field(0, "Kind", format!("{kind} ({api})"));
        }
        let labels = object.labels();
        if labels.is_empty() {
            self.field(0, "Labels", "<none>");
        } else {
            self.field(0, "Labels", "");
            for (k, v) in &labels {
                self.item(1, format!("{k}={v}"), None);
            }
        }
        let annotations: Vec<_> = object
            .annotations()
            .into_iter()
            .filter(|(k, _)| k != LAST_APPLIED)
            .collect();
        if annotations.is_empty() {
            self.field(0, "Annotations", "<none>");
        } else {
            self.field(0, "Annotations", "");
            for (k, v) in &annotations {
                let v = v.replace('\n', " ");
                self.item(1, format!("{k}: {v}"), None);
            }
        }
        let owners = object.owner_references();
        if !owners.is_empty() {
            let text = owners
                .iter()
                .map(|o| format!("{}/{}", o.kind, o.name))
                .collect::<Vec<_>>()
                .join(", ");
            self.field(0, "Controlled By", text);
        }
        if let Some(created) = text(v, "/metadata/creationTimestamp") {
            let when = self.when(&created);
            self.field(0, "Created", when);
        }
        if let Some(deleted) = text(v, "/metadata/deletionTimestamp") {
            let when = self.when(&deleted);
            self.toned(0, "Deleting since", when, Some(Tone::Warning));
        }
    }

    fn conditions(&mut self, v: &Value) {
        let conditions = array(v, "/status/conditions");
        if conditions.is_empty() {
            return;
        }
        self.section("Conditions");
        for c in conditions {
            let kind = text(c, "/type").unwrap_or_default();
            let status = text(c, "/status").unwrap_or_default();
            let tone = Some(condition_tone(&kind, &status));
            let mut value = status;
            if let Some(reason) = text(c, "/reason") {
                value.push_str(" · ");
                value.push_str(&reason);
            }
            if let Some(message) = text(c, "/message") {
                value.push_str(" · ");
                value.push_str(&message.replace('\n', " "));
            }
            self.toned(0, &kind, value, tone);
        }
    }

    fn pod(&mut self, v: &Value) {
        self.section("Status");
        let phase = text(v, "/status/phase").unwrap_or_else(|| "Unknown".to_owned());
        let tone = status_tone(&phase);
        self.toned(0, "Phase", phase, tone);
        self.opt(0, "Reason", text(v, "/status/reason"));
        self.opt(0, "Message", text(v, "/status/message"));
        self.opt(0, "Node", text(v, "/spec/nodeName"));
        self.opt(0, "IP", text(v, "/status/podIP"));
        self.opt(0, "QoS Class", text(v, "/status/qosClass"));
        self.opt(0, "Service Account", text(v, "/spec/serviceAccountName"));
        if let Some(started) = text(v, "/status/startTime") {
            let when = self.when(&started);
            self.field(0, "Started", when);
        }
        for (title, spec, status) in [
            (
                "Init containers",
                "/spec/initContainers",
                "/status/initContainerStatuses",
            ),
            (
                "Containers",
                "/spec/containers",
                "/status/containerStatuses",
            ),
        ] {
            let containers = array(v, spec);
            if containers.is_empty() {
                continue;
            }
            self.section(title);
            let statuses = array(v, status);
            for c in containers {
                let name = text(c, "/name").unwrap_or_default();
                let st = statuses
                    .iter()
                    .find(|s| text(s, "/name") == Some(name.clone()));
                self.container(c, st, &name);
            }
        }
        self.conditions(v);
    }

    fn container(&mut self, c: &Value, status: Option<&Value>, name: &str) {
        self.item(0, name, None);
        self.opt(1, "Image", text(c, "/image"));
        if let Some(st) = status {
            let (state, tone) = container_state(st, self.now);
            self.toned(1, "State", state, tone);
            let ready = st.get("ready").and_then(Value::as_bool).unwrap_or(false);
            self.toned(
                1,
                "Ready",
                ready.to_string(),
                Some(if ready { Tone::Success } else { Tone::Warning }),
            );
            let restarts = int(st, "/restartCount");
            self.toned(
                1,
                "Restarts",
                restarts.to_string(),
                (restarts > 0).then_some(Tone::Warning),
            );
        }
        let ports: Vec<String> = array(c, "/ports")
            .iter()
            .map(|p| {
                let port = int(p, "/containerPort");
                let proto = text(p, "/protocol").unwrap_or_else(|| "TCP".to_owned());
                text(p, "/name").map_or_else(
                    || format!("{port}/{proto}"),
                    |n| format!("{port}/{proto} ({n})"),
                )
            })
            .collect();
        if !ports.is_empty() {
            self.field(1, "Ports", ports.join(", "));
        }
        for (key, pointer) in [
            ("Requests", "/resources/requests"),
            ("Limits", "/resources/limits"),
        ] {
            let text = pairs(c.pointer(pointer));
            if !text.is_empty() {
                self.field(1, key, text);
            }
        }
    }

    fn workload(&mut self, object: &Object) {
        let v = object.value();
        let kind = object.kind().unwrap_or_default();
        self.section("Replicas");
        let counts = if kind == "DaemonSet" {
            [
                ("desired", int(v, "/status/desiredNumberScheduled")),
                ("ready", int(v, "/status/numberReady")),
                ("updated", int(v, "/status/updatedNumberScheduled")),
                ("available", int(v, "/status/numberAvailable")),
            ]
        } else {
            [
                ("desired", int(v, "/spec/replicas")),
                ("ready", int(v, "/status/readyReplicas")),
                ("updated", int(v, "/status/updatedReplicas")),
                ("available", int(v, "/status/availableReplicas")),
            ]
        };
        let desired = counts[0].1;
        let ready = counts[1].1;
        let text_counts = counts
            .iter()
            .map(|(k, n)| format!("{n} {k}"))
            .collect::<Vec<_>>()
            .join(" · ");
        let tone = if ready >= desired {
            Tone::Success
        } else {
            Tone::Warning
        };
        self.toned(0, "Replicas", text_counts, Some(tone));
        let selector = pairs(v.pointer("/spec/selector/matchLabels"));
        if !selector.is_empty() {
            self.field(0, "Selector", selector);
        }
        let strategy = if kind == "Deployment" {
            "/spec/strategy"
        } else {
            "/spec/updateStrategy"
        };
        if let Some(kind) = text(v, &format!("{strategy}/type")) {
            let mut value = kind;
            let surge = text(v, &format!("{strategy}/rollingUpdate/maxSurge"));
            let unavailable = text(v, &format!("{strategy}/rollingUpdate/maxUnavailable"));
            if let Some(surge) = surge {
                let _ = write!(value, " · max surge {surge}");
            }
            if let Some(unavailable) = unavailable {
                let _ = write!(value, " · max unavailable {unavailable}");
            }
            self.field(0, "Strategy", value);
        }
        self.opt(0, "Service", text(v, "/spec/serviceName"));
        let containers = array(v, "/spec/template/spec/containers");
        if !containers.is_empty() {
            self.section("Images");
            for c in containers {
                let name = text(c, "/name").unwrap_or_default();
                let image = text(c, "/image").unwrap_or_default();
                self.field(0, &name, image);
            }
        }
        self.conditions(v);
    }

    fn service(&mut self, v: &Value) {
        self.section("Service");
        self.opt(0, "Type", text(v, "/spec/type"));
        self.opt(0, "Cluster IP", text(v, "/spec/clusterIP"));
        let external: Vec<String> = array(v, "/spec/externalIPs")
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .chain(
                array(v, "/status/loadBalancer/ingress")
                    .iter()
                    .filter_map(|i| text(i, "/ip").or_else(|| text(i, "/hostname"))),
            )
            .collect();
        if !external.is_empty() {
            self.field(0, "External", external.join(", "));
        }
        self.opt(0, "External name", text(v, "/spec/externalName"));
        let ports = array(v, "/spec/ports");
        if !ports.is_empty() {
            self.field(0, "Ports", "");
            for p in ports {
                let port = int(p, "/port");
                let proto = text(p, "/protocol").unwrap_or_else(|| "TCP".to_owned());
                let target = text(p, "/targetPort").unwrap_or_else(|| port.to_string());
                let mut line = format!("{port}/{proto} → {target}");
                if let Some(node) = text(p, "/nodePort") {
                    let _ = write!(line, " (node port {node})");
                }
                if let Some(name) = text(p, "/name") {
                    line = format!("{name}: {line}");
                }
                self.item(1, line, None);
            }
        }
        let selector = pairs(v.pointer("/spec/selector"));
        self.field(
            0,
            "Selector",
            if selector.is_empty() {
                "<none>".to_owned()
            } else {
                selector
            },
        );
        self.opt(0, "Session affinity", text(v, "/spec/sessionAffinity"));
    }

    fn node(&mut self, object: &Object) {
        let v = object.value();
        self.section("Node");
        let mut roles: Vec<String> = object
            .labels()
            .keys()
            .filter_map(|k| k.strip_prefix("node-role.kubernetes.io/"))
            .map(str::to_owned)
            .collect();
        if roles.is_empty() {
            roles.push("<none>".to_owned());
        }
        self.field(0, "Roles", roles.join(", "));
        if v.pointer("/spec/unschedulable").and_then(Value::as_bool) == Some(true) {
            self.toned(0, "Scheduling", "disabled (cordoned)", Some(Tone::Warning));
        }
        self.opt(0, "Kubelet", text(v, "/status/nodeInfo/kubeletVersion"));
        self.opt(0, "OS image", text(v, "/status/nodeInfo/osImage"));
        self.opt(
            0,
            "Runtime",
            text(v, "/status/nodeInfo/containerRuntimeVersion"),
        );
        let addresses = array(v, "/status/addresses");
        if !addresses.is_empty() {
            self.section("Addresses");
            for a in addresses {
                let kind = text(a, "/type").unwrap_or_default();
                let address = text(a, "/address").unwrap_or_default();
                self.field(0, &kind, address);
            }
        }
        for (title, pointer) in [
            ("Capacity", "/status/capacity"),
            ("Allocatable", "/status/allocatable"),
        ] {
            let Some(map) = v.pointer(pointer).and_then(Value::as_object) else {
                continue;
            };
            self.section(title);
            for key in ["cpu", "memory", "ephemeral-storage", "pods"] {
                if let Some(value) = map.get(key).and_then(Value::as_str) {
                    self.field(0, key, value);
                }
            }
        }
        self.conditions(v);
    }

    fn job(&mut self, v: &Value) {
        self.section("Job");
        let completions = text(v, "/spec/completions").unwrap_or_else(|| "1".to_owned());
        let succeeded = int(v, "/status/succeeded");
        self.field(0, "Completions", format!("{succeeded}/{completions}"));
        self.opt(0, "Parallelism", text(v, "/spec/parallelism"));
        let failed = int(v, "/status/failed");
        self.field(
            0,
            "Pods",
            format!(
                "{} active · {succeeded} succeeded · {failed} failed",
                int(v, "/status/active")
            ),
        );
        self.opt(0, "Backoff limit", text(v, "/spec/backoffLimit"));
        for (key, pointer) in [
            ("Started", "/status/startTime"),
            ("Completed", "/status/completionTime"),
        ] {
            if let Some(raw) = text(v, pointer) {
                let when = self.when(&raw);
                self.field(0, key, when);
            }
        }
        self.conditions(v);
    }

    fn cronjob(&mut self, v: &Value) {
        self.section("CronJob");
        self.opt(0, "Schedule", text(v, "/spec/schedule"));
        self.opt(0, "Time zone", text(v, "/spec/timeZone"));
        let suspended = v.pointer("/spec/suspend").and_then(Value::as_bool) == Some(true);
        self.toned(
            0,
            "Suspended",
            suspended.to_string(),
            suspended.then_some(Tone::Warning),
        );
        self.opt(0, "Concurrency", text(v, "/spec/concurrencyPolicy"));
        if let Some(raw) = text(v, "/status/lastScheduleTime") {
            let when = self.when(&raw);
            self.field(0, "Last scheduled", when);
        }
        if let Some(raw) = text(v, "/status/lastSuccessfulTime") {
            let when = self.when(&raw);
            self.field(0, "Last succeeded", when);
        }
        self.field(
            0,
            "Active jobs",
            array(v, "/status/active").len().to_string(),
        );
    }

    fn event(&mut self, v: &Value) {
        self.section("Event");
        let kind = text(v, "/type").unwrap_or_default();
        let tone = event_tone(&kind);
        self.toned(0, "Type", kind, tone);
        self.opt(0, "Reason", text(v, "/reason"));
        let object = format!(
            "{}/{}",
            text(v, "/involvedObject/kind").unwrap_or_default(),
            text(v, "/involvedObject/name").unwrap_or_default()
        );
        self.field(0, "Object", object);
        self.opt(
            0,
            "Message",
            text(v, "/message").map(|m| m.replace('\n', " ")),
        );
        self.opt(0, "Count", text(v, "/count"));
        for (key, pointer) in [
            ("First seen", "/firstTimestamp"),
            ("Last seen", "/lastTimestamp"),
            ("Event time", "/eventTime"),
        ] {
            if let Some(raw) = text(v, pointer) {
                let when = self.when(&raw);
                self.field(0, key, when);
            }
        }
        let source = text(v, "/source/component")
            .or_else(|| text(v, "/reportingComponent"))
            .unwrap_or_default();
        if !source.is_empty() {
            let host = text(v, "/source/host").map_or_default(|h| format!(" on {h}"));
            self.field(0, "Source", format!("{source}{host}"));
        }
    }
}

/// A container's state and its tone.
fn container_state(status: &Value, now: Timestamp) -> (String, Option<Tone>) {
    let since = |raw: Option<String>| {
        raw.and_then(|r| Timestamp::parse(&r).ok())
            .map_or_default(|t| format!(" for {}", t.age_at(now)))
    };
    if let Some(running) = status.pointer("/state/running") {
        return (
            format!("Running{}", since(text(running, "/startedAt"))),
            Some(Tone::Success),
        );
    }
    if let Some(waiting) = status.pointer("/state/waiting") {
        let reason = text(waiting, "/reason").unwrap_or_else(|| "Waiting".to_owned());
        let tone = status_tone(&reason).or(Some(Tone::Warning));
        return (format!("Waiting: {reason}"), tone);
    }
    if let Some(done) = status.pointer("/state/terminated") {
        let reason = text(done, "/reason").unwrap_or_else(|| "Terminated".to_owned());
        let code = int(done, "/exitCode");
        let tone = if code == 0 {
            Some(Tone::Muted)
        } else {
            Some(Tone::Error)
        };
        return (format!("Terminated: {reason} (exit {code})"), tone);
    }
    ("Unknown".to_owned(), Some(Tone::Warning))
}

/// Good conditions are `True` for most types; the pressures and failures
/// are good when `False`.
fn condition_tone(kind: &str, status: &str) -> Tone {
    let bad_when_true = kind.ends_with("Pressure")
        || kind.contains("Fail")
        || kind == "NetworkUnavailable"
        || kind == "Suspended";
    match (status, bad_when_true) {
        ("True", false) | ("False", true) => Tone::Success,
        ("True", true) => Tone::Error,
        ("False", false) => Tone::Warning,
        _ => Tone::Muted,
    }
}

/// `Warning` events stand out.
#[must_use]
pub fn event_tone(kind: &str) -> Option<Tone> {
    match kind {
        "Warning" => Some(Tone::Warning),
        "Normal" => Some(Tone::Muted),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn now() -> Timestamp {
        Timestamp::parse("2026-12-01T12:00:00Z").unwrap()
    }

    #[test]
    fn a_pod_describes_its_containers_and_conditions() {
        let pod = Object(json!({
            "apiVersion": "v1",
            "kind": "Pod",
            "metadata": {
                "name": "web-7d9f-abcde",
                "namespace": "shop",
                "creationTimestamp": "2026-12-01T11:00:00Z",
                "labels": {"app": "web"},
                "annotations": {
                    "kubectl.kubernetes.io/last-applied-configuration": "{}",
                    "team": "storefront"
                },
                "ownerReferences": [{"kind": "ReplicaSet", "name": "web-7d9f", "uid": "1", "apiVersion": "apps/v1"}]
            },
            "spec": {
                "nodeName": "node-1",
                "containers": [{
                    "name": "web",
                    "image": "example.com/web:1.2",
                    "ports": [{"containerPort": 8080, "protocol": "TCP", "name": "http"}],
                    "resources": {"requests": {"cpu": "100m", "memory": "128Mi"}, "limits": {"memory": "256Mi"}}
                }]
            },
            "status": {
                "phase": "Running",
                "podIP": "10.0.0.7",
                "qosClass": "Burstable",
                "containerStatuses": [{
                    "name": "web", "ready": true, "restartCount": 2,
                    "state": {"running": {"startedAt": "2026-12-01T11:55:00Z"}}
                }],
                "conditions": [{"type": "Ready", "status": "True"}]
            }
        }));
        let text = to_text(&describe(&pod, now()));
        assert_eq!(
            text,
            "Metadata
Name: web-7d9f-abcde
Namespace: shop
Kind: Pod (v1)
Labels:
  app=web
Annotations:
  team: storefront
Controlled By: ReplicaSet/web-7d9f
Created: 2026-12-01T11:00:00Z (60m ago)

Status
Phase: Running
Node: node-1
IP: 10.0.0.7
QoS Class: Burstable

Containers
web
  Image: example.com/web:1.2
  State: Running for 5m
  Ready: true
  Restarts: 2
  Ports: 8080/TCP (http)
  Requests: cpu=100m, memory=128Mi
  Limits: memory=256Mi

Conditions
Ready: True
"
        );
    }

    #[test]
    fn a_deployment_describes_replicas_strategy_and_images() {
        let deploy = Object(json!({
            "apiVersion": "apps/v1",
            "kind": "Deployment",
            "metadata": {"name": "web", "namespace": "shop"},
            "spec": {
                "replicas": 3,
                "selector": {"matchLabels": {"app": "web"}},
                "strategy": {"type": "RollingUpdate", "rollingUpdate": {"maxSurge": "25%", "maxUnavailable": 1}},
                "template": {"spec": {"containers": [{"name": "web", "image": "example.com/web:1.2"}]}}
            },
            "status": {
                "readyReplicas": 2, "updatedReplicas": 3, "availableReplicas": 2,
                "conditions": [{"type": "Available", "status": "False", "reason": "MinimumReplicasUnavailable"}]
            }
        }));
        let lines = describe(&deploy, now());
        let text = to_text(&lines);
        assert!(
            text.contains("Replicas: 3 desired · 2 ready · 3 updated · 2 available"),
            "{text}"
        );
        assert!(text.contains("Selector: app=web"), "{text}");
        assert!(
            text.contains("Strategy: RollingUpdate · max surge 25% · max unavailable 1"),
            "{text}"
        );
        assert!(text.contains("Images\nweb: example.com/web:1.2"), "{text}");
        assert!(
            text.contains("Available: False · MinimumReplicasUnavailable"),
            "{text}"
        );
        assert!(lines.iter().any(|l| matches!(
            l,
            Line::Field { key, tone: Some(Tone::Warning), .. } if key == "Replicas"
        )));
    }

    #[test]
    fn a_service_describes_ports_and_selector() {
        let svc = Object(json!({
            "apiVersion": "v1",
            "kind": "Service",
            "metadata": {"name": "web", "namespace": "shop"},
            "spec": {
                "type": "ClusterIP",
                "clusterIP": "10.96.0.12",
                "ports": [{"name": "http", "port": 80, "protocol": "TCP", "targetPort": 8080}],
                "selector": {"app": "web"}
            }
        }));
        let text = to_text(&describe(&svc, now()));
        assert!(
            text.contains("Type: ClusterIP\nCluster IP: 10.96.0.12"),
            "{text}"
        );
        assert!(text.contains("  http: 80/TCP → 8080"), "{text}");
        assert!(text.contains("Selector: app=web"), "{text}");
    }

    #[test]
    fn status_words_have_tones() {
        assert_eq!(status_tone("Running"), Some(Tone::Success));
        assert_eq!(status_tone("Completed"), Some(Tone::Success));
        assert_eq!(status_tone("Pending"), Some(Tone::Warning));
        assert_eq!(status_tone("ContainerCreating"), Some(Tone::Warning));
        assert_eq!(status_tone("CrashLoopBackOff"), Some(Tone::Error));
        assert_eq!(status_tone("Init:Error"), Some(Tone::Error));
        assert_eq!(status_tone("Failed"), Some(Tone::Error));
        assert_eq!(status_tone("web"), None);
    }
}
