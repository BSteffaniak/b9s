//! The indexed resource graph: nodes, keys, zones, health and edges.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;

use b9s_kube_models::Object;

use crate::health::{Health, summarize};
use crate::kinds::short_kind;
use crate::relations;

/// A position in [`ResourceGraph::nodes`].
pub type NodeIndex = usize;

/// The namespace zone of cluster-scoped objects (no namespace can be
/// called this: namespaces are DNS labels).
pub const CLUSTER_ZONE: &str = "(cluster)";

/// An API group and kind (`apps`, `Deployment`; the core group is empty).
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GroupKind {
    /// The API group (`apps`; empty for the core group).
    pub group: String,
    /// The kind (`Deployment`).
    pub kind: String,
}

impl GroupKind {
    /// A group and kind.
    #[must_use]
    pub fn new(group: &str, kind: &str) -> Self {
        Self {
            group: group.to_owned(),
            kind: kind.to_owned(),
        }
    }
}

impl fmt::Display for GroupKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.group.is_empty() {
            f.write_str(&self.kind)
        } else {
            write!(f, "{}.{}", self.kind, self.group)
        }
    }
}

/// What identifies an object.
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NodeKey {
    /// Its group and kind.
    pub group_kind: GroupKind,
    /// Its namespace (`None` for cluster-scoped objects).
    pub namespace: Option<String>,
    /// Its name.
    pub name: String,
}

impl NodeKey {
    /// A key.
    #[must_use]
    pub fn new(group: &str, kind: &str, namespace: Option<&str>, name: &str) -> Self {
        Self {
            group_kind: GroupKind::new(group, kind),
            namespace: namespace.map(str::to_owned),
            name: name.to_owned(),
        }
    }

    /// The key of an object (the group comes from `apiVersion`).
    #[must_use]
    pub fn of(object: &Object) -> Self {
        let group = object
            .api_version()
            .and_then(|v| v.rsplit_once('/'))
            .map_or("", |(group, _)| group);
        Self::new(
            group,
            object.kind().unwrap_or_default(),
            object.namespace(),
            object.name(),
        )
    }
}

impl fmt::Display for NodeKey {
    /// `Deployment.apps shop/web`, `Node node-1`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.namespace {
            Some(ns) => write!(f, "{} {ns}/{}", self.group_kind, self.name),
            None => write!(f, "{} {}", self.group_kind, self.name),
        }
    }
}

/// Where a node is drawn: its namespace, and its app within it.
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Zone {
    /// The namespace, or [`CLUSTER_ZONE`] for cluster-scoped objects.
    pub namespace: String,
    /// The app: label `app.kubernetes.io/name`, else label `app`, else the
    /// app of its owner, else (for an object nothing owns) the one app all
    /// its neighbours in the namespace share, else its own name.
    pub app: String,
}

/// One object in the graph.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    /// What identifies it.
    pub key: NodeKey,
    /// `metadata.uid`.
    pub uid: Option<String>,
    /// `metadata.labels`.
    pub labels: BTreeMap<String, String>,
    /// Its namespace and app.
    pub zone: Zone,
    /// How it is doing.
    pub health: Health,
    /// A short status for cards (`Running`, `CrashLoopBackOff`).
    pub status_text: String,
    /// Ready out of wanted (containers of a Pod, replicas of a workload).
    pub ready: Option<(u32, u32)>,
    /// Container restarts (Pods).
    pub restarts: Option<u32>,
    /// The Node a Pod runs on (`spec.nodeName`).
    pub node_name: Option<String>,
    /// The object itself.
    pub object: Object,
}

impl Node {
    /// Its kind (`Deployment`).
    #[must_use]
    pub fn kind(&self) -> &str {
        &self.key.group_kind.kind
    }

    /// Its namespace.
    #[must_use]
    pub fn namespace(&self) -> Option<&str> {
        self.key.namespace.as_deref()
    }

    /// Its name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.key.name
    }

    /// `deploy/web`, `pod/web-7d9f-abcde`.
    #[must_use]
    pub fn label(&self) -> String {
        format!("{}/{}", short_kind(self.kind()), self.name())
    }

    /// `ready/wanted` (`2/3`), when it has replicas or containers.
    #[must_use]
    pub fn ready_text(&self) -> Option<String> {
        self.ready.map(|(r, w)| format!("{r}/{w}"))
    }
}

/// How one object relates to another. Edges run upstream → downstream:
/// from what owns, selects, routes to or uses to what is owned, selected,
/// routed to or used, and from a Pod to its Node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum EdgeKind {
    /// `ownerReferences`: Deployment → `ReplicaSet` → Pod, `CronJob` → Job →
    /// Pod, any owner of any kind; a Helm release → what it manages.
    Owns,
    /// A selector: Service, `PodDisruptionBudget`, `NetworkPolicy` → Pod;
    /// `HorizontalPodAutoscaler` → its scale target.
    Selects,
    /// Traffic: Ingress → Service, `GatewayClass` → Gateway → route →
    /// Service.
    Routes,
    /// Pod (or a workload's Pod template) → `ConfigMap`, Secret, PVC,
    /// `ServiceAccount`; Ingress → its TLS Secrets; `StatefulSet` → its claims;
    /// PVC → PV → `StorageClass`; a Helm release → its storage Secrets.
    Uses,
    /// Pod → Node.
    RunsOn,
}

impl EdgeKind {
    /// Every kind.
    pub const ALL: [Self; 5] = [
        Self::Owns,
        Self::Selects,
        Self::Routes,
        Self::Uses,
        Self::RunsOn,
    ];

    /// A lowercase name (`owns`, `runs on`).
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Owns => "owns",
            Self::Selects => "selects",
            Self::Routes => "routes",
            Self::Uses => "uses",
            Self::RunsOn => "runs on",
        }
    }
}

/// An edge between two nodes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Edge {
    /// Upstream.
    pub from: NodeIndex,
    /// Downstream.
    pub to: NodeIndex,
    /// How they relate.
    pub kind: EdgeKind,
}

/// Lineage direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Direction {
    /// Toward owners, selectors, routes and users.
    Upstream,
    /// Toward what is owned, selected, routed to and used.
    Downstream,
}

/// The indexed objects and their relations.
#[derive(Debug, Clone, Default)]
pub struct ResourceGraph {
    nodes: Vec<Node>,
    by_key: BTreeMap<NodeKey, NodeIndex>,
    by_uid: BTreeMap<String, NodeIndex>,
    /// `(namespace, kind, name)` → nodes, ignoring the group.
    by_name: BTreeMap<(Option<String>, String, String), Vec<NodeIndex>>,
    edges: Vec<Edge>,
    outgoing: Vec<Vec<(NodeIndex, EdgeKind)>>,
    incoming: Vec<Vec<(NodeIndex, EdgeKind)>>,
}

impl ResourceGraph {
    /// Index `objects` (sorted by key; a repeated key keeps the first),
    /// derive their edges, zones and health.
    #[must_use]
    ///
    /// Helm releases stored among the Secrets and `ConfigMaps` (their
    /// metadata is enough) are added as synthetic `helm.sh` Release nodes
    /// ([`b9s_kube_models::helm`]) that own what they manage.
    pub fn new(objects: impl IntoIterator<Item = Object>) -> Self {
        let mut objects: Vec<Object> = objects.into_iter().collect();
        let releases = b9s_kube_models::helm::release_objects(&objects);
        objects.extend(releases);
        let mut keyed: Vec<(NodeKey, Object)> =
            objects.into_iter().map(|o| (NodeKey::of(&o), o)).collect();
        keyed.sort_by(|a, b| a.0.cmp(&b.0));
        keyed.dedup_by(|a, b| a.0 == b.0);
        let nodes: Vec<Node> = keyed
            .into_iter()
            .map(|(key, object)| {
                let summary = summarize(&object);
                Node {
                    uid: object.uid().filter(|u| !u.is_empty()).map(str::to_owned),
                    labels: object.labels(),
                    zone: Zone::default(),
                    health: summary.health,
                    status_text: summary.text,
                    ready: summary.ready,
                    restarts: summary.restarts,
                    node_name: (key.group_kind.kind == "Pod")
                        .then(|| object.str_at("/spec/nodeName").map(str::to_owned))
                        .flatten(),
                    key,
                    object,
                }
            })
            .collect();
        let mut graph = Self {
            outgoing: vec![Vec::new(); nodes.len()],
            incoming: vec![Vec::new(); nodes.len()],
            ..Self::default()
        };
        for (i, node) in nodes.iter().enumerate() {
            graph.by_key.insert(node.key.clone(), i);
            if let Some(uid) = &node.uid {
                graph.by_uid.entry(uid.clone()).or_insert(i);
            }
            graph
                .by_name
                .entry((
                    node.key.namespace.clone(),
                    node.kind().to_owned(),
                    node.name().to_owned(),
                ))
                .or_default()
                .push(i);
        }
        graph.nodes = nodes;
        graph.edges = relations::derive(&graph);
        for e in &graph.edges {
            graph.outgoing[e.from].push((e.to, e.kind));
            graph.incoming[e.to].push((e.from, e.kind));
        }
        graph.assign_zones();
        graph.service_endpoints();
        graph
    }

    /// Every node, sorted by key.
    #[must_use]
    pub fn nodes(&self) -> &[Node] {
        &self.nodes
    }

    /// The node at `index`.
    ///
    /// # Panics
    ///
    /// If `index` is out of range.
    #[must_use]
    pub fn node(&self, index: NodeIndex) -> &Node {
        &self.nodes[index]
    }

    /// Number of nodes.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.nodes.len()
    }

    /// Whether the graph is empty.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Every edge, sorted by (from, to, kind).
    #[must_use]
    pub fn edges(&self) -> &[Edge] {
        &self.edges
    }

    /// The index of `key`.
    #[must_use]
    pub fn index(&self, key: &NodeKey) -> Option<NodeIndex> {
        self.by_key.get(key).copied()
    }

    /// The node with `metadata.uid` `uid`.
    #[must_use]
    pub fn by_uid(&self, uid: &str) -> Option<NodeIndex> {
        self.by_uid.get(uid).copied()
    }

    /// A node by kind (exact, any group), namespace and name; the first by
    /// key when several groups have that kind.
    #[must_use]
    pub fn find(&self, kind: &str, namespace: Option<&str>, name: &str) -> Option<NodeIndex> {
        self.by_name
            .get(&(
                namespace.map(str::to_owned),
                kind.to_owned(),
                name.to_owned(),
            ))
            .and_then(|v| v.first().copied())
    }

    /// Namespace zones with nodes in them (including [`CLUSTER_ZONE`]).
    #[must_use]
    pub fn namespaces(&self) -> BTreeSet<&str> {
        self.nodes
            .iter()
            .map(|n| n.zone.namespace.as_str())
            .collect()
    }

    /// `(namespace, app)` zones with nodes in them.
    #[must_use]
    pub fn apps(&self) -> BTreeSet<(&str, &str)> {
        self.nodes
            .iter()
            .map(|n| (n.zone.namespace.as_str(), n.zone.app.as_str()))
            .collect()
    }

    /// Direct neighbours of `index` one way, with how they relate, sorted.
    #[must_use]
    pub fn neighbors(&self, index: NodeIndex, direction: Direction) -> &[(NodeIndex, EdgeKind)] {
        let lists = match direction {
            Direction::Upstream => &self.incoming,
            Direction::Downstream => &self.outgoing,
        };
        lists.get(index).map_or(&[], Vec::as_slice)
    }

    /// Everything reachable from `starts` one way along edges of `kinds`
    /// (`None`: every kind) within `depth` hops (`None`: no limit), with its
    /// distance. Excludes the starts. Breadth-first, so each node gets its
    /// shortest distance; ordered by distance, then index.
    #[must_use]
    pub fn walk(
        &self,
        starts: impl IntoIterator<Item = NodeIndex>,
        direction: Direction,
        kinds: Option<&BTreeSet<EdgeKind>>,
        depth: Option<usize>,
    ) -> Vec<(usize, NodeIndex)> {
        let mut seen: BTreeSet<NodeIndex> = BTreeSet::new();
        let mut queue: VecDeque<(usize, NodeIndex)> = VecDeque::new();
        for s in starts {
            if s < self.nodes.len() && seen.insert(s) {
                queue.push_back((0, s));
            }
        }
        let mut out = Vec::new();
        while let Some((d, i)) = queue.pop_front() {
            if depth.is_some_and(|max| d >= max) {
                continue;
            }
            let mut next: Vec<NodeIndex> = self
                .neighbors(i, direction)
                .iter()
                .filter(|(_, k)| kinds.is_none_or(|ks| ks.contains(k)))
                .map(|(j, _)| *j)
                .collect();
            next.dedup();
            for j in next {
                if seen.insert(j) {
                    out.push((d + 1, j));
                    queue.push_back((d + 1, j));
                }
            }
        }
        out.sort_unstable();
        out
    }

    /// The owner an object's app comes from: its controller when present,
    /// else its first owner in the graph.
    fn owner_of(&self, index: NodeIndex) -> Option<NodeIndex> {
        let node = &self.nodes[index];
        let refs = node.object.owner_references();
        let present = |r: &b9s_kube_models::OwnerReference| {
            self.by_uid(&r.uid)
                .or_else(|| self.find(&r.kind, node.namespace(), &r.name))
                .filter(|o| *o != index)
        };
        refs.iter()
            .filter(|r| r.controller == Some(true))
            .chain(refs.iter())
            .find_map(present)
    }

    /// Each node's Argo CD app: the `Application` that owns it (an edge
    /// from one), else its owner's (following `ownerReferences`).
    fn argo_apps(&self) -> Vec<Option<String>> {
        let n = self.nodes.len();
        let direct: Vec<Option<String>> = (0..n)
            .map(|i| {
                self.incoming[i]
                    .iter()
                    .find(|(from, kind)| {
                        *kind == EdgeKind::Owns
                            && b9s_kube_models::argo::is_application(
                                &self.nodes[*from].key.group_kind.group,
                                self.nodes[*from].kind(),
                            )
                    })
                    .map(|(from, _)| self.nodes[*from].name().to_owned())
            })
            .collect();
        (0..n)
            .map(|start| {
                let mut seen = vec![start];
                let mut at = start;
                loop {
                    if let Some(name) = &direct[at] {
                        return Some(name.clone());
                    }
                    match self.owner_of(at) {
                        Some(owner) if !seen.contains(&owner) => {
                            seen.push(owner);
                            at = owner;
                        }
                        _ => return None,
                    }
                }
            })
            .collect()
    }

    fn assign_zones(&mut self) {
        let n = self.nodes.len();
        // Label, else the owner's app (walking up); `None` for an unlabelled
        // object nothing owns, which passes its name down to what it owns.
        let mut app: Vec<Option<String>> = vec![None; n];
        let mut inherit: Vec<String> = vec![String::new(); n];
        let mut settled = vec![false; n];
        // An Argo CD app's objects (and what they own) are its app, over
        // their labels, so folding the app folds what it deploys.
        let argo = self.argo_apps();
        for i in 0..n {
            if let Some(name) = &argo[i] {
                app[i] = Some(name.clone());
                inherit[i].clone_from(name);
                settled[i] = true;
            }
        }
        for start in 0..n {
            if settled[start] {
                continue;
            }
            let mut chain = vec![start];
            let passed = loop {
                let i = chain[chain.len() - 1];
                let labels = &self.nodes[i].labels;
                if let Some(label) = labels
                    .get("app.kubernetes.io/name")
                    .or_else(|| labels.get("app"))
                    .filter(|a| !a.is_empty())
                {
                    app[i] = Some(label.clone());
                    label.clone_into(&mut inherit[i]);
                    settled[i] = true;
                    chain.pop();
                    break inherit[i].clone();
                }
                match self.owner_of(i) {
                    Some(owner) if settled[owner] => break inherit[owner].clone(),
                    Some(owner) if !chain.contains(&owner) => chain.push(owner),
                    _ => {
                        self.nodes[i].name().clone_into(&mut inherit[i]);
                        settled[i] = true;
                        chain.pop();
                        break inherit[i].clone();
                    }
                }
            };
            for i in chain {
                app[i] = Some(passed.clone());
                inherit[i].clone_from(&passed);
                settled[i] = true;
            }
        }
        // Unlabelled, unowned objects adopt the one app their neighbours in
        // the same namespace share (a ConfigMap only `web` uses is `web`'s).
        let zone_ns = |node: &Node| {
            node.namespace()
                .map_or_else(|| CLUSTER_ZONE.to_owned(), str::to_owned)
        };
        for _ in 0..8 {
            let mut changed = false;
            for i in 0..n {
                if app[i].is_some() {
                    continue;
                }
                let ns = zone_ns(&self.nodes[i]);
                let candidates: BTreeSet<String> = self.incoming[i]
                    .iter()
                    .chain(&self.outgoing[i])
                    .filter(|(j, _)| zone_ns(&self.nodes[*j]) == ns)
                    .filter_map(|(j, _)| app[*j].clone())
                    .collect();
                if candidates.len() == 1 {
                    app[i] = candidates.into_iter().next();
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        for (i, node) in self.nodes.iter_mut().enumerate() {
            node.zone = Zone {
                namespace: zone_ns(node),
                app: app[i].take().unwrap_or_else(|| node.key.name.clone()),
            };
        }
    }

    /// A Service is healthy when its `EndpointSlices` have ready endpoints;
    /// when the graph holds `EndpointSlices` but none for a Service with a
    /// selector, it has no endpoints.
    fn service_endpoints(&mut self) {
        let mut ready: BTreeMap<(String, String), usize> = BTreeMap::new();
        let mut any_slices = false;
        for node in &self.nodes {
            if node.kind() != "EndpointSlice" {
                continue;
            }
            any_slices = true;
            let Some(service) = node.labels.get("kubernetes.io/service-name") else {
                continue;
            };
            let count = node
                .object
                .pointer("/endpoints")
                .and_then(serde_json::Value::as_array)
                .map_or(0, |eps| {
                    eps.iter()
                        .filter(|e| {
                            e.pointer("/conditions/ready")
                                .and_then(serde_json::Value::as_bool)
                                != Some(false)
                        })
                        .map(|e| {
                            e.get("addresses")
                                .and_then(serde_json::Value::as_array)
                                .map_or(1, Vec::len)
                        })
                        .sum()
                });
            *ready
                .entry((
                    node.namespace().unwrap_or_default().to_owned(),
                    service.clone(),
                ))
                .or_default() += count;
        }
        if !any_slices {
            return;
        }
        for node in &mut self.nodes {
            if node.kind() != "Service" {
                continue;
            }
            let has_selector = node
                .object
                .pointer("/spec/selector")
                .and_then(serde_json::Value::as_object)
                .is_some_and(|m| !m.is_empty());
            let key = (
                node.namespace().unwrap_or_default().to_owned(),
                node.name().to_owned(),
            );
            match ready.get(&key) {
                Some(0) => {
                    node.health = Health::Warning;
                    "No endpoints".clone_into(&mut node.status_text);
                }
                Some(n) => {
                    node.health = Health::Ok;
                    node.status_text = if *n == 1 {
                        "1 endpoint".to_owned()
                    } else {
                        format!("{n} endpoints")
                    };
                }
                None if has_selector => {
                    node.health = Health::Warning;
                    "No endpoints".clone_into(&mut node.status_text);
                }
                None => {}
            }
        }
    }
}
