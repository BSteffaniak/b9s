//! CPU and memory from `metrics-server` (`metrics.k8s.io`).
//!
//! They are polled every `[ui] metrics_secs` through one keyed
//! subscription, only while something on screen shows them (the overview,
//! a pods or nodes table), and kept across screens so the overview's
//! sparklines go on.
//!
//! The tables get b9s's own columns from them, after the server's
//! (before `Age`), as k9s shows them: pods `CPU MEM %CPU/R %CPU/L %MEM/R
//! %MEM/L` (use against the containers' summed requests and limits), nodes
//! `CPU MEM %CPU %MEM` (against allocatable). Percentages at or above
//! `[ui] cpu_warn` / `mem_warn` are tinted as warnings, at or above 100 as
//! errors. A cluster without metrics (no `metrics-server`, or it is down)
//! shows none of them, and the overview says "metrics unavailable".

use std::collections::{BTreeMap, VecDeque};
use std::time::Duration;

use b9s_kube::Client;
use b9s_kube::models::{NodeMetrics, Object, PodMetrics, Quantity, TableRow, Timestamp};
use b9s_theme::Tone;
use bmux_tui_runtime::{Subscription, SubscriptionKey};
use serde_json::Value;

use crate::msg::Msg;

/// The metrics subscription's key.
pub const METRICS: &str = "metrics";

/// Usage: millicores and bytes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    /// CPU in millicores.
    pub cpu: i64,
    /// Memory in bytes.
    pub mem: i64,
}

impl Usage {
    /// Usage from quantities.
    #[must_use]
    pub fn of(cpu: Quantity, mem: Quantity) -> Self {
        Self {
            cpu: i64::try_from(cpu.millis()).unwrap_or(i64::MAX),
            mem: i64::try_from(mem.units()).unwrap_or(i64::MAX),
        }
    }
}

/// Whether metrics can be had.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Availability {
    /// Not asked yet.
    #[default]
    Unknown,
    /// The cluster serves them.
    Available,
    /// No metrics API (or `metrics-server` is down).
    Unavailable,
    /// Asking failed (forbidden, unreachable).
    Failed(String),
}

/// What the metrics subscription asks for.
#[derive(Debug, Clone)]
pub struct MetricsSpec {
    /// The connection generation.
    pub generation: u64,
    /// The client.
    pub client: Client,
    /// Pods, in this namespace (`Some(None)`: every namespace).
    pub pods: Option<Option<String>>,
    /// Nodes.
    pub nodes: bool,
    /// Time between polls.
    pub every: Duration,
}

impl MetricsSpec {
    /// What makes two specs the same subscription.
    #[must_use]
    pub fn identity(&self) -> String {
        format!(
            "{}|{}|{}|{}",
            self.generation,
            match &self.pods {
                None => "-".to_owned(),
                Some(None) => "*".to_owned(),
                Some(Some(ns)) => ns.clone(),
            },
            self.nodes,
            self.every.as_millis()
        )
    }
}

/// One poll's results.
#[derive(Debug, Clone)]
pub struct MetricsUpdate {
    /// The spec's identity (stale updates are dropped).
    pub identity: String,
    /// Pod usage (`Ok(None)`: no metrics API; not asked: `Ok(None)` too).
    pub pods: Result<Option<Vec<PodMetrics>>, String>,
    /// Node usage.
    pub nodes: Result<Option<Vec<NodeMetrics>>, String>,
    /// Pods were asked for.
    pub asked_pods: bool,
    /// Nodes were asked for.
    pub asked_nodes: bool,
}

/// Poll `spec` until the subscription is cancelled or replaced.
#[must_use]
pub fn subscribe(spec: MetricsSpec) -> Subscription<Msg> {
    Subscription::new(SubscriptionKey::new(METRICS), move |sender| async move {
        let identity = spec.identity();
        loop {
            let pods = match &spec.pods {
                Some(namespace) => spec
                    .client
                    .pod_metrics(namespace.as_deref())
                    .await
                    .map_err(|e| e.to_string()),
                None => Ok(None),
            };
            let nodes = if spec.nodes {
                spec.client.node_metrics().await.map_err(|e| e.to_string())
            } else {
                Ok(None)
            };
            let update = MetricsUpdate {
                identity: identity.clone(),
                pods,
                nodes,
                asked_pods: spec.pods.is_some(),
                asked_nodes: spec.nodes,
            };
            if sender.send(Msg::Metrics(Box::new(update))).await.is_err() {
                return;
            }
            switchy_async::time::sleep(spec.every).await;
        }
    })
}

/// The cluster's usage as last sampled, and its history.
#[derive(Debug, Clone, Default)]
pub struct MetricsState {
    /// Whether metrics can be had.
    pub availability: Availability,
    /// Pod usage by `(namespace, name)` (`None`: not sampled).
    pub pods: Option<BTreeMap<(String, String), Usage>>,
    /// Container usage by `(namespace, pod, container)` (sampled with the
    /// pods).
    pub containers: BTreeMap<(String, String, String), Usage>,
    /// Node usage by name (`None`: not sampled).
    pub nodes: Option<BTreeMap<String, Usage>>,
    /// Each node's last samples, oldest first.
    pub history: BTreeMap<String, VecDeque<Usage>>,
    /// The whole cluster's last samples, oldest first.
    pub total: VecDeque<Usage>,
    /// When it was last sampled.
    pub at: Option<Timestamp>,
    /// Counts updates (cached cells are rebuilt when it changes).
    pub sequence: u64,
}

impl MetricsState {
    /// Take a poll's results, keeping `history` samples per node.
    pub fn apply(&mut self, update: MetricsUpdate, history: usize, at: Timestamp) {
        let mut unavailable = false;
        let mut failure = None;
        if update.asked_pods {
            match update.pods {
                Ok(Some(pods)) => {
                    self.containers = pods
                        .iter()
                        .flat_map(|p| {
                            p.containers.iter().map(|c| {
                                (
                                    (p.namespace.clone(), p.name.clone(), c.name.clone()),
                                    Usage::of(c.cpu, c.memory),
                                )
                            })
                        })
                        .collect();
                    self.pods = Some(
                        pods.iter()
                            .map(|p| {
                                (
                                    (p.namespace.clone(), p.name.clone()),
                                    Usage::of(p.cpu(), p.memory()),
                                )
                            })
                            .collect(),
                    );
                }
                Ok(None) => {
                    self.pods = None;
                    unavailable = true;
                }
                Err(e) => {
                    self.pods = None;
                    failure = Some(e);
                }
            }
        }
        if update.asked_nodes {
            match update.nodes {
                Ok(Some(nodes)) => {
                    let nodes: BTreeMap<String, Usage> = nodes
                        .iter()
                        .map(|n| (n.name.clone(), Usage::of(n.cpu, n.memory)))
                        .collect();
                    let mut total = Usage::default();
                    for (name, usage) in &nodes {
                        total.cpu += usage.cpu;
                        total.mem += usage.mem;
                        push(
                            self.history.entry(name.clone()).or_default(),
                            *usage,
                            history,
                        );
                    }
                    self.history.retain(|name, _| nodes.contains_key(name));
                    push(&mut self.total, total, history);
                    self.nodes = Some(nodes);
                }
                Ok(None) => {
                    self.nodes = None;
                    unavailable = true;
                }
                Err(e) => {
                    self.nodes = None;
                    failure = Some(e);
                }
            }
        }
        self.availability = match (failure, unavailable) {
            (Some(e), _) => Availability::Failed(e),
            (None, true) => Availability::Unavailable,
            (None, false) => Availability::Available,
        };
        self.at = Some(at);
        self.sequence += 1;
    }
}

fn push(samples: &mut VecDeque<Usage>, usage: Usage, keep: usize) {
    samples.push_back(usage);
    while samples.len() > keep.max(1) {
        samples.pop_front();
    }
}

/// A column b9s adds to a table from metrics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Metric {
    /// CPU used.
    Cpu,
    /// Memory used.
    Mem,
    /// CPU used, % of the requests.
    CpuOfRequest,
    /// CPU used, % of the limits.
    CpuOfLimit,
    /// Memory used, % of the requests.
    MemOfRequest,
    /// Memory used, % of the limits.
    MemOfLimit,
    /// A node's CPU used, % of allocatable.
    CpuOfNode,
    /// A node's memory used, % of allocatable.
    MemOfNode,
}

impl Metric {
    /// Pods' columns.
    pub const PODS: [Self; 6] = [
        Self::Cpu,
        Self::Mem,
        Self::CpuOfRequest,
        Self::CpuOfLimit,
        Self::MemOfRequest,
        Self::MemOfLimit,
    ];
    /// Nodes' columns.
    pub const NODES: [Self; 4] = [Self::Cpu, Self::Mem, Self::CpuOfNode, Self::MemOfNode];

    /// The header.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Cpu => "CPU",
            Self::Mem => "MEM",
            Self::CpuOfRequest => "%CPU/R",
            Self::CpuOfLimit => "%CPU/L",
            Self::MemOfRequest => "%MEM/R",
            Self::MemOfLimit => "%MEM/L",
            Self::CpuOfNode => "%CPU",
            Self::MemOfNode => "%MEM",
        }
    }

    /// Whether it is a percentage (dropped first when room is short).
    #[must_use]
    pub const fn percent(self) -> bool {
        !matches!(self, Self::Cpu | Self::Mem)
    }

    /// Whether it measures CPU.
    const fn cpu(self) -> bool {
        matches!(
            self,
            Self::Cpu | Self::CpuOfRequest | Self::CpuOfLimit | Self::CpuOfNode
        )
    }
}

/// A row's usage and what it is measured against.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RowUsage {
    /// Used (`None`: no sample for this row).
    pub used: Option<Usage>,
    /// The summed requests (pods) or allocatable (nodes); 0: none set.
    pub requests: Usage,
    /// The summed limits (pods); 0: none set (or any container without).
    pub limits: Usage,
}

impl RowUsage {
    /// The value in `metric` (millicores, bytes, or a percentage).
    #[must_use]
    pub fn value(&self, metric: Metric) -> Option<i64> {
        let used = self.used?;
        let pick = |u: Usage| if metric.cpu() { u.cpu } else { u.mem };
        let percent = |of: Usage| {
            let of = pick(of);
            (of > 0).then(|| pick(used).saturating_mul(100) / of)
        };
        match metric {
            Metric::Cpu => Some(used.cpu),
            Metric::Mem => Some(used.mem),
            Metric::CpuOfRequest | Metric::MemOfRequest | Metric::CpuOfNode | Metric::MemOfNode => {
                percent(self.requests)
            }
            Metric::CpuOfLimit | Metric::MemOfLimit => percent(self.limits),
        }
    }

    /// The cell's text.
    #[must_use]
    pub fn text(&self, metric: Metric) -> String {
        match (metric, self.value(metric)) {
            (_, None) if self.used.is_none() => String::new(),
            (_, None) => "n/a".to_owned(),
            (Metric::Cpu, Some(v)) => format!("{v}m"),
            (Metric::Mem, Some(v)) => format_bytes(v),
            (_, Some(v)) => format!("{v}%"),
        }
    }

    /// The cell's tone: a percentage at or above `warn`, or 100.
    #[must_use]
    pub fn tone(&self, metric: Metric, cpu_warn: u8, mem_warn: u8) -> Option<Tone> {
        if !metric.percent() {
            return None;
        }
        let value = self.value(metric)?;
        let warn = i64::from(if metric.cpu() { cpu_warn } else { mem_warn });
        if value >= 100 && matches!(metric, Metric::CpuOfLimit | Metric::MemOfLimit) {
            Some(Tone::Error)
        } else if value >= warn {
            Some(Tone::Warning)
        } else {
            None
        }
    }
}

/// Bytes as kubectl top prints them (`128Mi`, `512Ki`).
#[must_use]
pub fn format_bytes(bytes: i64) -> String {
    b9s_kube::models::quantity::format_mebibytes(Quantity::from_units(i128::from(bytes)))
}

/// A quantity at `pointer` in `value` (zero when absent or malformed).
fn quantity_at(value: &Value, pointer: &str) -> Option<Quantity> {
    value
        .pointer(pointer)
        .and_then(Value::as_str)
        .and_then(|q| Quantity::parse(q).ok())
}

/// A pod's summed container requests and limits (a limit counts only when
/// every container sets it: otherwise the pod has none).
#[must_use]
pub fn pod_resources(pod: &Object) -> (Usage, Usage) {
    let mut requests = Usage::default();
    let mut limits = Usage::default();
    let mut limited = (true, true);
    let containers = pod.pointer("/spec/containers").and_then(Value::as_array);
    for c in containers.into_iter().flatten() {
        let get = |p: &str| quantity_at(c, p);
        if let Some(q) = get("/resources/requests/cpu") {
            requests.cpu += Usage::of(q, Quantity::ZERO).cpu;
        }
        if let Some(q) = get("/resources/requests/memory") {
            requests.mem += Usage::of(Quantity::ZERO, q).mem;
        }
        match get("/resources/limits/cpu") {
            Some(q) => limits.cpu += Usage::of(q, Quantity::ZERO).cpu,
            None => limited.0 = false,
        }
        match get("/resources/limits/memory") {
            Some(q) => limits.mem += Usage::of(Quantity::ZERO, q).mem,
            None => limited.1 = false,
        }
    }
    if !limited.0 {
        limits.cpu = 0;
    }
    if !limited.1 {
        limits.mem = 0;
    }
    (requests, limits)
}

/// One container's requests and limits (its `spec`).
#[must_use]
pub fn container_resources(container: &Value) -> (Usage, Usage) {
    pod_resources(&Object(
        serde_json::json!({"spec": {"containers": [container]}}),
    ))
}

/// A node's allocatable CPU and memory.
#[must_use]
pub fn node_allocatable(node: &Object) -> Usage {
    let value = node.value();
    Usage::of(
        quantity_at(value, "/status/allocatable/cpu").unwrap_or_default(),
        quantity_at(value, "/status/allocatable/memory").unwrap_or_default(),
    )
}

/// The metrics columns a table of `kind` (`Pod`, `Node`, core) shows.
#[must_use]
pub fn columns_for(group: &str, kind: &str) -> &'static [Metric] {
    match (group, kind) {
        ("", "Pod") | (crate::containers::GROUP, crate::containers::KIND) => &Metric::PODS,
        ("", "Node") => &Metric::NODES,
        _ => &[],
    }
}

/// Each row's usage, for a table of pods or nodes.
#[must_use]
pub fn row_usage(rows: &[TableRow], kind: &str, metrics: &MetricsState) -> Vec<RowUsage> {
    rows.iter()
        .map(|row| {
            let Some(object) = row.object.as_ref() else {
                return RowUsage::default();
            };
            if kind == crate::containers::KIND {
                let spec = object.pointer("/spec").cloned().unwrap_or_default();
                let (requests, limits) = container_resources(&spec);
                let key = (
                    object.namespace().unwrap_or_default().to_owned(),
                    object.str_at("/pod/name").unwrap_or_default().to_owned(),
                    object.name().to_owned(),
                );
                return RowUsage {
                    used: metrics.containers.get(&key).copied(),
                    requests,
                    limits,
                };
            }
            if kind == "Node" {
                RowUsage {
                    used: metrics
                        .nodes
                        .as_ref()
                        .and_then(|n| n.get(object.name()).copied()),
                    requests: node_allocatable(object),
                    limits: Usage::default(),
                }
            } else {
                let (requests, limits) = pod_resources(object);
                let key = (
                    object.namespace().unwrap_or_default().to_owned(),
                    object.name().to_owned(),
                );
                RowUsage {
                    used: metrics.pods.as_ref().and_then(|p| p.get(&key).copied()),
                    requests,
                    limits,
                }
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn pods_sum_requests_and_limits_only_when_every_container_has_one() {
        let pod = Object::new(json!({"spec": {"containers": [
            {"resources": {"requests": {"cpu": "100m", "memory": "64Mi"},
                           "limits": {"cpu": "1", "memory": "128Mi"}}},
            {"resources": {"requests": {"cpu": "50m"}, "limits": {"memory": "64Mi"}}}
        ]}}));
        let (requests, limits) = pod_resources(&pod);
        assert_eq!(
            requests,
            Usage {
                cpu: 150,
                mem: 64 << 20
            }
        );
        assert_eq!(
            limits,
            Usage {
                cpu: 0,
                mem: 192 << 20
            },
            "cpu: one has none"
        );
        let usage = RowUsage {
            used: Some(Usage {
                cpu: 120,
                mem: 96 << 20,
            }),
            requests,
            limits,
        };
        assert_eq!(usage.text(Metric::Cpu), "120m");
        assert_eq!(usage.text(Metric::Mem), "96Mi");
        assert_eq!(usage.text(Metric::CpuOfRequest), "80%");
        assert_eq!(usage.text(Metric::CpuOfLimit), "n/a");
        assert_eq!(usage.text(Metric::MemOfRequest), "150%");
        assert_eq!(usage.text(Metric::MemOfLimit), "50%");
        assert_eq!(
            usage.tone(Metric::CpuOfRequest, 70, 90),
            Some(Tone::Warning)
        );
        assert_eq!(usage.tone(Metric::MemOfLimit, 70, 90), None);
        assert_eq!(usage.tone(Metric::Cpu, 70, 90), None);
        let over = RowUsage {
            used: Some(Usage {
                cpu: 0,
                mem: 200 << 20,
            }),
            requests,
            limits,
        };
        assert_eq!(over.tone(Metric::MemOfLimit, 70, 90), Some(Tone::Error));
        assert_eq!(RowUsage::default().text(Metric::Cpu), "", "no sample");
    }

    #[test]
    fn history_keeps_the_last_samples_per_node() {
        let mut state = MetricsState::default();
        for cpu in 1..=5 {
            let node = |name: &str| NodeMetrics {
                name: name.to_owned(),
                cpu: Quantity::from_millis(cpu),
                memory: Quantity::from_units(1 << 20),
                ..NodeMetrics::default()
            };
            state.apply(
                MetricsUpdate {
                    identity: String::new(),
                    pods: Ok(None),
                    nodes: Ok(Some(vec![node("node-a"), node("node-b")])),
                    asked_pods: false,
                    asked_nodes: true,
                },
                3,
                Timestamp::now(),
            );
        }
        let a: Vec<i64> = state.history["node-a"].iter().map(|u| u.cpu).collect();
        assert_eq!(a, [3, 4, 5]);
        assert_eq!(state.total.back().unwrap().cpu, 10);
        assert_eq!(state.availability, Availability::Available);
        state.apply(
            MetricsUpdate {
                identity: String::new(),
                pods: Ok(None),
                nodes: Ok(None),
                asked_pods: false,
                asked_nodes: true,
            },
            3,
            Timestamp::now(),
        );
        assert_eq!(state.availability, Availability::Unavailable);
        assert!(state.nodes.is_none());
        assert_eq!(
            state.history["node-a"].len(),
            3,
            "history stays for the sparklines"
        );
    }
}
