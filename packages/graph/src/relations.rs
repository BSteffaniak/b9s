//! Deriving edges from objects: ownership, selectors, routing, what a Pod
//! (or a workload's Pod template) uses, and where Pods run.

use std::collections::BTreeMap;

use b9s_kube_models::{argo, rollouts};
use serde_json::Value;

use crate::selector::LabelSelector;
use crate::{Edge, EdgeKind, NodeIndex, ResourceGraph};

/// Route kinds from the Gateway API, which share `parentRefs` and
/// `rules[].backendRefs`.
const ROUTE_KINDS: &[&str] = &["HTTPRoute", "GRPCRoute", "TCPRoute", "TLSRoute", "UDPRoute"];

fn items(value: Option<&Value>) -> &[Value] {
    value.and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

fn text<'a>(value: &'a Value, pointer: &str) -> Option<&'a str> {
    value
        .pointer(pointer)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

/// What a Pod spec refers to by name, as `(kind, name)`: `ConfigMaps` and
/// Secrets (volumes, projected volumes, `envFrom`, `env[].valueFrom`, image
/// pull secrets), PVCs and the `ServiceAccount`.
#[must_use]
pub fn pod_spec_refs(spec: &Value) -> Vec<(&'static str, String)> {
    let mut out: Vec<(&'static str, String)> = Vec::new();
    let mut push = |kind: &'static str, name: Option<&str>| {
        if let Some(name) = name {
            out.push((kind, name.to_owned()));
        }
    };
    for volume in items(spec.get("volumes")) {
        push("ConfigMap", text(volume, "/configMap/name"));
        push("Secret", text(volume, "/secret/secretName"));
        push(
            "PersistentVolumeClaim",
            text(volume, "/persistentVolumeClaim/claimName"),
        );
        for source in items(volume.pointer("/projected/sources")) {
            push("ConfigMap", text(source, "/configMap/name"));
            push("Secret", text(source, "/secret/name"));
        }
    }
    for list in ["initContainers", "containers", "ephemeralContainers"] {
        for container in items(spec.get(list)) {
            for from in items(container.get("envFrom")) {
                push("ConfigMap", text(from, "/configMapRef/name"));
                push("Secret", text(from, "/secretRef/name"));
            }
            for env in items(container.get("env")) {
                push("ConfigMap", text(env, "/valueFrom/configMapKeyRef/name"));
                push("Secret", text(env, "/valueFrom/secretKeyRef/name"));
            }
        }
    }
    for secret in items(spec.get("imagePullSecrets")) {
        push("Secret", text(secret, "/name"));
    }
    push(
        "ServiceAccount",
        text(spec, "/serviceAccountName").or_else(|| text(spec, "/serviceAccount")),
    );
    out.sort();
    out.dedup();
    out
}

/// Where a workload keeps its Pod template's spec.
fn template_spec_pointer(kind: &str) -> Option<&'static str> {
    match kind {
        "Deployment"
        | "StatefulSet"
        | "DaemonSet"
        | "ReplicaSet"
        | "ReplicationController"
        | "Job" => Some("/spec/template/spec"),
        "CronJob" => Some("/spec/jobTemplate/spec/template/spec"),
        _ => None,
    }
}

/// Every edge between objects in `graph`, sorted and without repeats.
#[must_use]
pub fn derive(graph: &ResourceGraph) -> Vec<Edge> {
    let mut pods: BTreeMap<&str, Vec<NodeIndex>> = BTreeMap::new();
    for (i, node) in graph.nodes().iter().enumerate() {
        if node.kind() == "Pod"
            && let Some(ns) = node.namespace()
        {
            pods.entry(ns).or_default().push(i);
        }
    }
    let mut out = Found {
        graph,
        pods,
        edges: Vec::new(),
    };
    for i in 0..graph.len() {
        out.object(i);
    }
    let mut edges = out.edges;
    edges.sort();
    edges.dedup();
    edges
}

/// Edges found so far, and what finding more needs.
struct Found<'g> {
    graph: &'g ResourceGraph,
    /// Pods by namespace.
    pods: BTreeMap<&'g str, Vec<NodeIndex>>,
    edges: Vec<Edge>,
}

impl Found<'_> {
    fn push(&mut self, from: NodeIndex, to: NodeIndex, kind: EdgeKind) {
        if from != to {
            self.edges.push(Edge { from, to, kind });
        }
    }

    /// `kind`/`name` in `ns` (or cluster-scoped), if present.
    fn find(&self, kind: &str, ns: Option<&str>, name: Option<&str>) -> Option<NodeIndex> {
        name.and_then(|name| self.graph.find(kind, ns, name))
    }

    fn object(&mut self, i: NodeIndex) {
        let graph = self.graph;
        let node = graph.node(i);
        let value = node.object.value();
        let ns = node.namespace();
        for owner in node.object.owner_references() {
            let found = graph
                .by_uid(&owner.uid)
                .or_else(|| graph.find(&owner.kind, ns, &owner.name))
                .or_else(|| graph.find(&owner.kind, None, &owner.name));
            if let Some(from) = found {
                self.push(from, i, EdgeKind::Owns);
            }
        }
        // An Argo CD app owns what its tracking id names (the object itself;
        // apps outside Argo CD's namespace are `<namespace>_<name>`).
        if let Some(id) = node
            .object
            .annotations()
            .get(argo::TRACKING_ID)
            .and_then(|v| argo::TrackingId::parse(v))
            .filter(|id| id.names(&node.object))
            && let Some(from) = self.application_named(&id.app)
        {
            self.push(from, i, EdgeKind::Owns);
        }
        // A Helm release owns what it manages (label and annotations only).
        if let Some((release_ns, release)) = b9s_kube_models::helm::managed_by(&node.object)
            && let Some(from) = graph.find(b9s_kube_models::helm::KIND, Some(&release_ns), &release)
        {
            self.push(from, i, EdgeKind::Owns);
        }
        let kind = node.kind();
        if let Some(pointer) =
            template_spec_pointer(kind).or_else(|| (kind == "Pod").then_some("/spec"))
            && let Some(spec) = value.pointer(pointer)
        {
            for (target_kind, name) in pod_spec_refs(spec) {
                if let Some(to) = graph.find(target_kind, ns, &name) {
                    self.push(i, to, EdgeKind::Uses);
                }
            }
        }
        match kind {
            "Pod" => {
                if let Some(to) = self.find("Node", None, text(value, "/spec/nodeName")) {
                    self.push(i, to, EdgeKind::RunsOn);
                }
            }
            "StatefulSet" => self.claims(i),
            "Service" => {
                // A Service without a selector selects nothing.
                if let Some(selector) = value.pointer("/spec/selector") {
                    let selector = LabelSelector::from_map(selector);
                    if !selector.is_empty() {
                        self.select_pods(i, &selector);
                    }
                }
            }
            // An empty selector selects every Pod in the namespace.
            "PodDisruptionBudget" | "NetworkPolicy" => {
                let field = if kind == "NetworkPolicy" {
                    "/spec/podSelector"
                } else {
                    "/spec/selector"
                };
                if let Some(selector) = value.pointer(field) {
                    self.select_pods(i, &LabelSelector::from_value(selector));
                }
            }
            "HorizontalPodAutoscaler" => {
                if let Some(target_kind) = text(value, "/spec/scaleTargetRef/kind")
                    && let Some(to) =
                        self.find(target_kind, ns, text(value, "/spec/scaleTargetRef/name"))
                {
                    self.push(i, to, EdgeKind::Selects);
                }
            }
            "Ingress" => self.ingress(i),
            "PersistentVolumeClaim" | "PersistentVolume" => {
                if let Some(to) =
                    self.find("PersistentVolume", None, text(value, "/spec/volumeName"))
                {
                    self.push(i, to, EdgeKind::Uses);
                }
                if let Some(to) =
                    self.find("StorageClass", None, text(value, "/spec/storageClassName"))
                {
                    self.push(i, to, EdgeKind::Uses);
                }
            }
            "Gateway" => {
                if let Some(from) =
                    self.find("GatewayClass", None, text(value, "/spec/gatewayClassName"))
                {
                    self.push(from, i, EdgeKind::Routes);
                }
            }
            "Release" if node.key.group_kind.group == b9s_kube_models::helm::GROUP => {
                self.release_storage(i);
            }
            "Application" if node.key.group_kind.group == argo::GROUP => self.application(i),
            "Rollout" if node.key.group_kind.group == argo::GROUP => self.rollout(i),
            _ if ROUTE_KINDS.contains(&kind) => self.route(i),
            _ => {}
        }
    }

    fn select_pods(&mut self, i: NodeIndex, selector: &LabelSelector) {
        let graph = self.graph;
        let Some(pods) = graph.node(i).namespace().and_then(|ns| self.pods.get(ns)) else {
            return;
        };
        let matched: Vec<NodeIndex> = pods
            .iter()
            .copied()
            .filter(|pod| selector.matches(&graph.node(*pod).labels))
            .collect();
        for pod in matched {
            self.push(i, pod, EdgeKind::Selects);
        }
    }

    /// A `StatefulSet` uses the claims made from its `volumeClaimTemplates`:
    /// `<template>-<set>-<ordinal>`.
    fn claims(&mut self, i: NodeIndex) {
        let graph = self.graph;
        let node = graph.node(i);
        for template in items(node.object.pointer("/spec/volumeClaimTemplates")) {
            let Some(claim) = text(template, "/metadata/name") else {
                continue;
            };
            let prefix = format!("{claim}-{}-", node.name());
            for (j, other) in graph.nodes().iter().enumerate() {
                if other.kind() == "PersistentVolumeClaim"
                    && other.namespace() == node.namespace()
                    && other.name().strip_prefix(&prefix).is_some_and(|ordinal| {
                        !ordinal.is_empty() && ordinal.chars().all(|c| c.is_ascii_digit())
                    })
                {
                    self.push(i, j, EdgeKind::Uses);
                }
            }
        }
    }

    /// Ingress → backend Services (default backend, rules' paths) and TLS
    /// Secrets.
    fn ingress(&mut self, i: NodeIndex) {
        let node = self.graph.node(i);
        let (value, ns) = (node.object.value(), node.namespace());
        let mut backends: Vec<&Value> = Vec::new();
        backends.extend(value.pointer("/spec/defaultBackend"));
        backends.extend(value.pointer("/spec/backend"));
        for rule in items(value.pointer("/spec/rules")) {
            for path in items(rule.pointer("/http/paths")) {
                backends.extend(path.get("backend"));
            }
        }
        for backend in backends {
            let service = text(backend, "/service/name").or_else(|| text(backend, "/serviceName"));
            if let Some(to) = self.find("Service", ns, service) {
                self.push(i, to, EdgeKind::Routes);
            }
        }
        for tls in items(value.pointer("/spec/tls")) {
            if let Some(to) = self.find("Secret", ns, text(tls, "/secretName")) {
                self.push(i, to, EdgeKind::Uses);
            }
        }
    }

    /// A Helm release uses the Secrets (or `ConfigMaps`) that store its
    /// revisions.
    fn release_storage(&mut self, i: NodeIndex) {
        let node = self.graph.node(i);
        let ns = node.namespace();
        let storage: Vec<NodeIndex> = items(node.object.pointer("/status/revisions"))
            .iter()
            .filter_map(|r| text(r, "/storage"))
            .filter_map(|name| {
                self.find("Secret", ns, Some(name))
                    .or_else(|| self.find("ConfigMap", ns, Some(name)))
            })
            .collect();
        for to in storage {
            self.push(i, to, EdgeKind::Uses);
        }
    }

    /// The `Application` an instance name means: `<namespace>_<name>`, else
    /// the one so named (in Argo CD's namespace, else the only one).
    fn application_named(&self, instance: &str) -> Option<NodeIndex> {
        let graph = self.graph;
        if let Some((ns, name)) = instance.split_once('_')
            && let Some(found) = graph.find(argo::APPLICATION, Some(ns), name)
        {
            return Some(found);
        }
        if let Some(found) = graph.find(argo::APPLICATION, Some(argo::DEFAULT_NAMESPACE), instance)
        {
            return Some(found);
        }
        let mut named = graph
            .nodes()
            .iter()
            .enumerate()
            .filter(|(_, n)| n.kind() == argo::APPLICATION && n.name() == instance)
            .map(|(j, _)| j);
        match (named.next(), named.next()) {
            (Some(one), None) => Some(one),
            _ => None,
        }
    }

    /// An Argo CD `Application` owns what its `status.resources` lists, and
    /// uses its `AppProject`.
    fn application(&mut self, i: NodeIndex) {
        let graph = self.graph;
        let node = graph.node(i);
        let entries = argo::resources(node.object.value());
        for entry in entries {
            let ns = (!entry.namespace.is_empty()).then_some(entry.namespace.as_str());
            let found = graph
                .find(&entry.kind, ns, &entry.name)
                .filter(|j| graph.node(*j).key.group_kind.group == entry.group);
            if let Some(to) = found {
                self.push(i, to, EdgeKind::Owns);
            }
        }
        let project = text(node.object.value(), "/spec/project").unwrap_or("default");
        let found = self
            .find(argo::APP_PROJECT, node.namespace(), Some(project))
            .or_else(|| {
                self.find(
                    argo::APP_PROJECT,
                    Some(argo::DEFAULT_NAMESPACE),
                    Some(project),
                )
            });
        if let Some(to) = found {
            self.push(i, to, EdgeKind::Uses);
        }
    }

    /// An Argo `Rollout` routes through its Services (stable, canary,
    /// active, preview, root), and uses its traffic routing objects and
    /// analysis templates (its `ReplicaSets` and `AnalysisRuns` it owns).
    fn rollout(&mut self, i: NodeIndex) {
        let graph = self.graph;
        let node = graph.node(i);
        let (value, ns) = (node.object.value(), node.namespace());
        let mut edges = Vec::new();
        for (_, name) in rollouts::services(value) {
            if let Some(to) = self.find("Service", ns, Some(&name)) {
                edges.push((to, EdgeKind::Routes));
            }
        }
        for (_, kind, name) in rollouts::traffic_refs(value) {
            if let Some(to) = self.find(kind, ns, Some(&name)) {
                edges.push((to, EdgeKind::Uses));
            }
        }
        for (name, cluster) in rollouts::analysis_templates(value) {
            let found = if cluster {
                self.find(rollouts::CLUSTER_ANALYSIS_TEMPLATE, None, Some(&name))
            } else {
                self.find(rollouts::ANALYSIS_TEMPLATE, ns, Some(&name))
            };
            if let Some(to) = found {
                edges.push((to, EdgeKind::Uses));
            }
        }
        for (to, kind) in edges {
            self.push(i, to, kind);
        }
    }

    /// A Gateway API route: parent Gateways → route → backend Services.
    fn route(&mut self, i: NodeIndex) {
        let node = self.graph.node(i);
        let (value, ns) = (node.object.value(), node.namespace());
        let reference = |r: &Value, default_kind: &'static str| {
            let kind = text(r, "/kind").unwrap_or(default_kind);
            self.find(kind, text(r, "/namespace").or(ns), text(r, "/name"))
        };
        let parents: Vec<NodeIndex> = items(value.pointer("/spec/parentRefs"))
            .iter()
            .filter_map(|p| reference(p, "Gateway"))
            .collect();
        let backends: Vec<NodeIndex> = items(value.pointer("/spec/rules"))
            .iter()
            .flat_map(|rule| items(rule.get("backendRefs")))
            .filter_map(|b| reference(b, "Service"))
            .collect();
        for from in parents {
            self.push(from, i, EdgeKind::Routes);
        }
        for to in backends {
            self.push(i, to, EdgeKind::Routes);
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn pod_spec_references() {
        let spec = json!({
            "serviceAccountName": "web",
            "imagePullSecrets": [{"name": "registry"}],
            "volumes": [
                {"name": "a", "configMap": {"name": "web-config"}},
                {"name": "b", "secret": {"secretName": "web-tls"}},
                {"name": "c", "persistentVolumeClaim": {"claimName": "data"}},
                {"name": "d", "projected": {"sources": [
                    {"configMap": {"name": "extra"}},
                    {"secret": {"name": "token"}},
                    {"serviceAccountToken": {"path": "t"}}
                ]}},
                {"name": "e", "emptyDir": {}}
            ],
            "initContainers": [{"envFrom": [{"secretRef": {"name": "init-env"}}]}],
            "containers": [{
                "envFrom": [{"configMapRef": {"name": "env"}}],
                "env": [
                    {"name": "X", "valueFrom": {"secretKeyRef": {"name": "db-password", "key": "p"}}},
                    {"name": "Y", "valueFrom": {"configMapKeyRef": {"name": "flags", "key": "f"}}},
                    {"name": "Z", "value": "plain"}
                ]
            }]
        });
        let refs: Vec<String> = pod_spec_refs(&spec)
            .into_iter()
            .map(|(k, n)| format!("{k}/{n}"))
            .collect();
        assert_eq!(
            refs,
            [
                "ConfigMap/env",
                "ConfigMap/extra",
                "ConfigMap/flags",
                "ConfigMap/web-config",
                "PersistentVolumeClaim/data",
                "Secret/db-password",
                "Secret/init-env",
                "Secret/registry",
                "Secret/token",
                "Secret/web-tls",
                "ServiceAccount/web",
            ]
        );
    }
}
