//! `metrics.k8s.io/v1beta1` resource usage (what `kubectl top` shows), parsed from the
//! `PodMetrics` and `NodeMetrics` objects `metrics-server` serves.

use serde_json::Value;

use crate::{Quantity, Timestamp};

/// One container's usage.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ContainerMetrics {
    /// The container name.
    pub name: String,
    /// CPU in cores (nano-cores exact).
    pub cpu: Quantity,
    /// Memory in bytes.
    pub memory: Quantity,
}

/// One pod's usage.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PodMetrics {
    /// The pod name.
    pub name: String,
    /// The pod namespace.
    pub namespace: String,
    /// Each container's usage.
    pub containers: Vec<ContainerMetrics>,
    /// The sampling window as the server wrote it (`10.5s`).
    pub window: String,
    /// When the sample was taken.
    pub timestamp: Option<Timestamp>,
}

impl PodMetrics {
    /// Parse a `PodMetrics` object; `None` without a name.
    #[must_use]
    pub fn from_value(value: &Value) -> Option<Self> {
        let name = value.pointer("/metadata/name")?.as_str()?.to_owned();
        Some(Self {
            name,
            namespace: str_at(value, "/metadata/namespace"),
            containers: value
                .get("containers")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|c| ContainerMetrics {
                    name: str_at(c, "/name"),
                    cpu: quantity_at(c, "/usage/cpu"),
                    memory: quantity_at(c, "/usage/memory"),
                })
                .collect(),
            window: str_at(value, "/window"),
            timestamp: value
                .get("timestamp")
                .and_then(Value::as_str)
                .and_then(|t| Timestamp::parse(t).ok()),
        })
    }

    /// The pod's total CPU.
    #[must_use]
    pub fn cpu(&self) -> Quantity {
        Quantity::from_nanos(self.containers.iter().map(|c| c.cpu.nanos()).sum())
    }

    /// The pod's total memory.
    #[must_use]
    pub fn memory(&self) -> Quantity {
        Quantity::from_nanos(self.containers.iter().map(|c| c.memory.nanos()).sum())
    }
}

/// One node's usage.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NodeMetrics {
    /// The node name.
    pub name: String,
    /// CPU in cores.
    pub cpu: Quantity,
    /// Memory in bytes.
    pub memory: Quantity,
    /// The sampling window as the server wrote it (`20.05s`).
    pub window: String,
    /// When the sample was taken.
    pub timestamp: Option<Timestamp>,
}

impl NodeMetrics {
    /// Parse a `NodeMetrics` object; `None` without a name.
    #[must_use]
    pub fn from_value(value: &Value) -> Option<Self> {
        let name = value.pointer("/metadata/name")?.as_str()?.to_owned();
        Some(Self {
            name,
            cpu: quantity_at(value, "/usage/cpu"),
            memory: quantity_at(value, "/usage/memory"),
            window: str_at(value, "/window"),
            timestamp: value
                .get("timestamp")
                .and_then(Value::as_str)
                .and_then(|t| Timestamp::parse(t).ok()),
        })
    }
}

fn str_at(value: &Value, pointer: &str) -> String {
    value
        .pointer(pointer)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn quantity_at(value: &Value, pointer: &str) -> Quantity {
    value
        .pointer(pointer)
        .and_then(Value::as_str)
        .and_then(|q| Quantity::parse(q).ok())
        .unwrap_or_default()
}

/// Parse a `PodMetricsList` (or `NodeMetricsList`) body's items with `parse`.
#[must_use]
pub fn parse_list<T>(list: &Value, parse: impl Fn(&Value) -> Option<T>) -> Vec<T> {
    list.get("items")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(parse)
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn parses_pod_and_node_metrics() {
        let pods = json!({"kind": "PodMetricsList", "items": [
            {"metadata": {"name": "web-0", "namespace": "shop"},
             "timestamp": "2024-01-02T03:04:05Z", "window": "10.5s",
             "containers": [
                {"name": "app", "usage": {"cpu": "250m", "memory": "64Mi"}},
                {"name": "sidecar", "usage": {"cpu": "1500000n", "memory": "1024Ki"}}
             ]},
            {"metadata": {}}
        ]});
        let pods = parse_list(&pods, PodMetrics::from_value);
        assert_eq!(pods.len(), 1);
        let pod = &pods[0];
        assert_eq!(pod.namespace, "shop");
        assert_eq!(pod.window, "10.5s");
        assert_eq!(pod.timestamp.unwrap().unix_seconds(), 1_704_164_645);
        assert_eq!(pod.containers[0].cpu, Quantity::from_millis(250));
        assert_eq!(pod.containers[1].memory, Quantity::from_units(1024 * 1024));
        assert_eq!(pod.cpu(), Quantity::from_nanos(251_500_000));
        assert_eq!(pod.memory(), Quantity::from_units(65 * 1024 * 1024));

        let node = NodeMetrics::from_value(&json!({
            "metadata": {"name": "node-a"}, "usage": {"cpu": "2", "memory": "8Gi"},
            "window": "20s"
        }))
        .unwrap();
        assert_eq!(node.cpu, Quantity::from_units(2));
        assert_eq!(node.memory, Quantity::from_units(8 << 30));
        assert!(node.timestamp.is_none());
    }
}
