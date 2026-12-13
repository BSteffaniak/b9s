//! Layered layout of part of the resource graph, through [`bmux_arrange`].
//!
//! Edges run upstream → downstream along the flow (left to right by
//! default): an Ingress sits before its Service, a Deployment before its
//! `ReplicaSets` and Pods, a Pod before the `ConfigMaps` it reads. Each
//! namespace, and each app within it, stays contiguous in every layer (the
//! zone path `[namespace, app]`), and either can be folded into one node
//! ([`Cluster`]). See [`bmux_arrange`] for the pipeline.
//!
//! This module keeps b9s's side of it: which nodes and edges are laid out
//! (edge kinds, whether Nodes show), how nodes sort (namespace, app, kind in
//! reading order, name), folding, and short labels. A `uses` edge that a
//! laid-out descendant already shows is left out: a Deployment's template
//! reads `web-config`, but when its Pods are shown, their edges say so.
//! Coordinates are abstract world units.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use bmux_arrange::{
    Arrangement, Input, InputKey, Item, Options, Size, arrange, unique_suffix_labels,
};

use crate::kinds::kind_rank;
use crate::{EdgeKind, Node, NodeIndex, ResourceGraph};

/// Which way edges flow.
pub use bmux_arrange::Direction as Flow;
/// An axis-aligned rectangle.
pub use bmux_arrange::Rect as Bounds;

/// What to lay out and how big things are, in world units.
#[derive(Debug, Clone, PartialEq)]
pub struct LayoutOptions {
    /// Edge kinds to draw (and lay out by). [`EdgeKind::RunsOn`] follows
    /// [`Self::show_nodes`] instead.
    pub edge_kinds: BTreeSet<EdgeKind>,
    /// Show Nodes, and Pods' `runs on` edges to them, as the last layer.
    pub show_nodes: bool,
    /// Which way edges flow.
    pub direction: Flow,
    /// Default node width.
    pub node_width: f64,
    /// Default node height.
    pub node_height: f64,
    /// Gap between layers.
    pub layer_gap: f64,
    /// Gap between nodes in a layer.
    pub node_gap: f64,
    /// Gap between edges routed through the same layer.
    pub edge_gap: f64,
    /// Gap between packed components.
    pub component_gap: f64,
    /// Keep each namespace, and each app within it, contiguous in every
    /// layer so they read as regions.
    pub cluster: bool,
}

impl Default for LayoutOptions {
    fn default() -> Self {
        Self {
            edge_kinds: [
                EdgeKind::Owns,
                EdgeKind::Selects,
                EdgeKind::Routes,
                EdgeKind::Uses,
            ]
            .into_iter()
            .collect(),
            show_nodes: false,
            direction: Flow::LeftToRight,
            node_width: 30.0,
            node_height: 4.0,
            layer_gap: 14.0,
            node_gap: 2.0,
            edge_gap: 1.0,
            component_gap: 6.0,
            cluster: true,
        }
    }
}

impl LayoutOptions {
    /// The edge kinds laid out: [`Self::edge_kinds`], with
    /// [`EdgeKind::RunsOn`] exactly when [`Self::show_nodes`].
    #[must_use]
    pub fn enabled_kinds(&self) -> BTreeSet<EdgeKind> {
        let mut kinds = self.edge_kinds.clone();
        if self.show_nodes {
            kinds.insert(EdgeKind::RunsOn);
        } else {
            kinds.remove(&EdgeKind::RunsOn);
        }
        kinds
    }
}

/// A namespace, or an app within one, as something that can be folded into
/// a single node.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Cluster {
    /// Every node in a namespace zone.
    Namespace(String),
    /// Every node of an app in a namespace: `(namespace, app)`.
    App(String, String),
}

impl Cluster {
    /// The app a node belongs to.
    #[must_use]
    pub fn app_of(node: &Node) -> Self {
        Self::App(node.zone.namespace.clone(), node.zone.app.clone())
    }

    /// The namespace a node belongs to.
    #[must_use]
    pub fn namespace_of(node: &Node) -> Self {
        Self::Namespace(node.zone.namespace.clone())
    }

    /// The display name (an app's name without its namespace).
    #[must_use]
    pub fn name(&self) -> &str {
        match self {
            Self::Namespace(name) | Self::App(_, name) => name,
        }
    }

    /// Which folded cluster a node is drawn in, if any: its namespace when
    /// that is folded, else its app when that is.
    #[must_use]
    pub fn folded(node: &Node, folded: &BTreeSet<Self>) -> Option<Self> {
        if folded.is_empty() {
            return None;
        }
        let namespace = Self::namespace_of(node);
        if folded.contains(&namespace) {
            return Some(namespace);
        }
        let app = Self::app_of(node);
        folded.contains(&app).then_some(app)
    }

    fn zone(&self) -> Vec<&str> {
        match self {
            Self::Namespace(ns) => vec![ns.as_str()],
            Self::App(ns, app) => vec![ns.as_str(), app.as_str()],
        }
    }

    fn from_zone(zone: &[&str]) -> Option<Self> {
        match zone {
            [ns] => Some(Self::Namespace((*ns).to_owned())),
            [ns, app, ..] => Some(Self::App((*ns).to_owned(), (*app).to_owned())),
            [] => None,
        }
    }
}

/// A placed node.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LaidNode {
    /// Graph index (for a fold, its first member).
    pub index: NodeIndex,
    /// Left edge.
    pub x: f64,
    /// Top edge.
    pub y: f64,
    /// Width.
    pub w: f64,
    /// Height.
    pub h: f64,
    /// Layer within its component.
    pub layer: usize,
}

/// A routed edge between two placed nodes (positions in [`Layout::nodes`]).
#[derive(Debug, Clone, PartialEq)]
pub struct LaidEdge {
    /// Upstream node.
    pub from: usize,
    /// Downstream node.
    pub to: usize,
    /// How they relate; when several kinds join the two (folds), the first
    /// in [`EdgeKind`] order.
    pub kind: EdgeKind,
    /// Polyline from the upstream node's far side to the downstream node's
    /// near side; consecutive pairs alternate between gaps (draw a curve)
    /// and layers (draw straight).
    pub points: Vec<(f64, f64)>,
}

/// A node standing for a folded cluster.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fold {
    /// What it stands for.
    pub cluster: Cluster,
    /// The nodes inside (graph indices, ascending).
    pub members: Vec<NodeIndex>,
}

/// Which kind of region.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RegionLevel {
    /// A namespace.
    Namespace,
    /// An app within a namespace.
    App,
}

/// A namespace or app, as the spans its nodes cover in each layer.
#[derive(Debug, Clone, PartialEq)]
pub struct Region {
    /// Namespace or app.
    pub level: RegionLevel,
    /// Which one.
    pub cluster: Cluster,
    /// Index of its namespace among the placed namespaces (for colors).
    pub namespace: usize,
    /// One rectangle per layer the region has nodes in, in flow order.
    pub spans: Vec<Bounds>,
    /// Nodes in the region.
    pub count: usize,
}

impl Region {
    /// Its name (an app's without the namespace).
    #[must_use]
    pub fn name(&self) -> &str {
        self.cluster.name()
    }

    /// The span longest across the flow (where a label reads best).
    #[must_use]
    pub fn main_span(&self, direction: Flow) -> Bounds {
        let across = |r: &Bounds| match direction {
            Flow::LeftToRight => r.height(),
            Flow::TopToBottom => r.width(),
        };
        self.spans
            .iter()
            .copied()
            .max_by(|a, b| across(a).total_cmp(&across(b)))
            .unwrap_or_default()
    }
}

/// The result of [`layout`].
#[derive(Debug, Clone, PartialEq)]
pub struct Layout {
    /// Placed nodes, in graph index order (a fold at its first member).
    pub nodes: Vec<LaidNode>,
    /// Routed edges.
    pub edges: Vec<LaidEdge>,
    /// Edges into each node (indices into `edges`).
    pub incoming: Vec<Vec<usize>>,
    /// Edges out of each node (indices into `edges`).
    pub outgoing: Vec<Vec<usize>>,
    /// Everything placed.
    pub bounds: Bounds,
    /// The direction used.
    pub direction: Flow,
    /// A short name per node: `deploy/web`, or `shop/deploy/web` when
    /// another namespace's `deploy/web` is shown too; a fold's cluster name.
    pub labels: Vec<String>,
    /// Namespaces and apps, namespaces first.
    pub regions: Vec<Region>,
    /// Nodes that stand for a folded cluster, by position in [`Self::nodes`].
    pub folds: BTreeMap<usize, Fold>,
    /// The key of the input it was laid out from (see [`layout_key`]).
    pub key: InputKey,
    by_index: BTreeMap<NodeIndex, usize>,
}

impl Default for Layout {
    fn default() -> Self {
        Self {
            nodes: Vec::new(),
            edges: Vec::new(),
            incoming: Vec::new(),
            outgoing: Vec::new(),
            bounds: Bounds::default(),
            direction: Flow::default(),
            labels: Vec::new(),
            regions: Vec::new(),
            folds: BTreeMap::new(),
            key: InputKey(0),
            by_index: BTreeMap::new(),
        }
    }
}

impl Layout {
    /// The position in [`Self::nodes`] of a graph index (for a node in a
    /// folded cluster, the cluster's node).
    #[must_use]
    pub fn position(&self, index: NodeIndex) -> Option<usize> {
        self.by_index.get(&index).copied()
    }

    /// The center of a node.
    ///
    /// # Panics
    ///
    /// If `node` is out of range.
    #[must_use]
    pub fn center(&self, node: usize) -> (f64, f64) {
        let n = &self.nodes[node];
        (n.x + n.w / 2.0, n.y + n.h / 2.0)
    }

    /// Direct upstream neighbours of a node (positions).
    ///
    /// # Panics
    ///
    /// If `node` is out of range.
    #[must_use]
    pub fn parents(&self, node: usize) -> Vec<usize> {
        self.incoming[node]
            .iter()
            .map(|e| self.edges[*e].from)
            .collect()
    }

    /// Direct downstream neighbours of a node (positions).
    ///
    /// # Panics
    ///
    /// If `node` is out of range.
    #[must_use]
    pub fn children(&self, node: usize) -> Vec<usize> {
        self.outgoing[node]
            .iter()
            .map(|e| self.edges[*e].to)
            .collect()
    }

    /// Every node reachable from `node` following edges one way (upstream
    /// when `upstream`), excluding `node` itself.
    ///
    /// # Panics
    ///
    /// If `node` is out of range.
    #[must_use]
    pub fn reachable(&self, node: usize, upstream: bool) -> BTreeSet<usize> {
        let mut seen = BTreeSet::new();
        let mut stack = vec![node];
        while let Some(n) = stack.pop() {
            let next = if upstream {
                self.parents(n)
            } else {
                self.children(n)
            };
            for m in next {
                if m != node && seen.insert(m) {
                    stack.push(m);
                }
            }
        }
        seen
    }
}

/// How nodes sort where nothing else decides (within their zone): kind in
/// reading order, kind, name.
type SortKey<'g> = (usize, &'g str, &'g str);

/// What [`build`] produces: the input and the edge kinds of each link.
struct Built<'a> {
    input: Input<NodeIndex, &'a str, SortKey<'a>>,
    kinds: BTreeMap<(NodeIndex, NodeIndex), BTreeSet<EdgeKind>>,
}

/// Lay out `members` of `graph`, each cluster in `folded` as one node, every
/// node at the default size.
#[must_use]
pub fn layout(
    graph: &ResourceGraph,
    members: &BTreeSet<NodeIndex>,
    folded: &BTreeSet<Cluster>,
    options: &LayoutOptions,
) -> Layout {
    let size = Size::new(options.node_width, options.node_height);
    layout_sized(graph, members, folded, options, &|_| size)
}

/// [`layout`] with a size per node (a fold takes its first member's size).
#[must_use]
pub fn layout_sized(
    graph: &ResourceGraph,
    members: &BTreeSet<NodeIndex>,
    folded: &BTreeSet<Cluster>,
    options: &LayoutOptions,
    size: &dyn Fn(&Node) -> Size,
) -> Layout {
    let built = build(graph, members, folded, options, size);
    let key = built.input.key();
    from_arrangement(graph, arrange(&built.input), &built.kinds, key)
}

/// The key of what [`layout`] would lay out, without laying it out: equal
/// keys give equal layouts, so a background layout whose key is not the
/// latest can be dropped.
#[must_use]
pub fn layout_key(
    graph: &ResourceGraph,
    members: &BTreeSet<NodeIndex>,
    folded: &BTreeSet<Cluster>,
    options: &LayoutOptions,
) -> InputKey {
    let size = Size::new(options.node_width, options.node_height);
    layout_key_sized(graph, members, folded, options, &|_| size)
}

/// [`layout_key`] with a size per node.
#[must_use]
pub fn layout_key_sized(
    graph: &ResourceGraph,
    members: &BTreeSet<NodeIndex>,
    folded: &BTreeSet<Cluster>,
    options: &LayoutOptions,
    size: &dyn Fn(&Node) -> Size,
) -> InputKey {
    build(graph, members, folded, options, size).input.key()
}

/// Members at `start`'s end of `kinds` edges that a node reached from
/// `start` (through owns and uses edges among members) also uses.
fn used_further_down(
    graph: &ResourceGraph,
    start: NodeIndex,
    members: &BTreeSet<NodeIndex>,
    kinds: &BTreeSet<EdgeKind>,
) -> BTreeSet<NodeIndex> {
    let follow = |k: &EdgeKind| matches!(k, EdgeKind::Owns | EdgeKind::Uses) && kinds.contains(k);
    let mut seen = BTreeSet::from([start]);
    let mut queue = VecDeque::from([start]);
    let mut used = BTreeSet::new();
    while let Some(i) = queue.pop_front() {
        for (j, k) in graph.neighbors(i, crate::Direction::Downstream) {
            if !members.contains(j) || !follow(k) {
                continue;
            }
            if i != start && *k == EdgeKind::Uses {
                used.insert(*j);
            }
            if seen.insert(*j) {
                queue.push_back(*j);
            }
        }
    }
    used
}

fn build<'a>(
    graph: &'a ResourceGraph,
    members: &BTreeSet<NodeIndex>,
    folded: &'a BTreeSet<Cluster>,
    options: &LayoutOptions,
    size: &dyn Fn(&Node) -> Size,
) -> Built<'a> {
    let nodes = graph.nodes();
    let members: BTreeSet<NodeIndex> = members
        .iter()
        .copied()
        .filter(|i| *i < nodes.len() && (options.show_nodes || nodes[*i].kind() != "Node"))
        .collect();
    let kinds = options.enabled_kinds();
    let mut input: Input<NodeIndex, &str, SortKey<'_>> = Input {
        direction: options.direction,
        options: Options {
            layer_gap: options.layer_gap,
            item_gap: options.node_gap,
            connector_gap: options.edge_gap,
            component_gap: options.component_gap,
            contiguous_zones: options.cluster,
            ..Options::default()
        },
        ..Input::default()
    };
    input.items.reserve(members.len());
    let mut link_kinds: BTreeMap<(NodeIndex, NodeIndex), BTreeSet<EdgeKind>> = BTreeMap::new();
    for &i in &members {
        let node = &nodes[i];
        let Size { width, height } = size(node);
        input.items.push(
            Item::new(i, width, height)
                .in_zones(vec![node.zone.namespace.as_str(), node.zone.app.as_str()])
                .sorted_by((kind_rank(node.kind()), node.kind(), node.name())),
        );
        let out = graph.neighbors(i, crate::Direction::Downstream);
        let mut shown_below: Option<BTreeSet<NodeIndex>> = None;
        for (j, k) in out {
            if !kinds.contains(k) || !members.contains(j) {
                continue;
            }
            if *k == EdgeKind::Uses
                && shown_below
                    .get_or_insert_with(|| used_further_down(graph, i, &members, &kinds))
                    .contains(j)
            {
                continue;
            }
            input.links.push((i, *j));
            link_kinds.entry((i, *j)).or_default().insert(*k);
        }
    }
    input.folded = folded.iter().map(Cluster::zone).collect();
    Built {
        input,
        kinds: link_kinds,
    }
}

/// b9s's [`Layout`] of an arrangement.
fn from_arrangement(
    graph: &ResourceGraph,
    arrangement: Arrangement<NodeIndex, &str>,
    link_kinds: &BTreeMap<(NodeIndex, NodeIndex), BTreeSet<EdgeKind>>,
    key: InputKey,
) -> Layout {
    let mut out = Layout {
        bounds: arrangement.bounds,
        direction: arrangement.direction,
        key,
        ..Layout::default()
    };
    // Edge kinds by placement pair (folds merge links).
    let mut pair_kinds: BTreeMap<(usize, usize), EdgeKind> = BTreeMap::new();
    for ((a, b), kinds) in link_kinds {
        if let (Some(pa), Some(pb)) = (arrangement.position(a), arrangement.position(b))
            && let Some(first) = kinds.first()
        {
            pair_kinds
                .entry((pa, pb))
                .and_modify(|k| *k = (*k).min(*first))
                .or_insert(*first);
        }
    }
    out.nodes = arrangement
        .items
        .iter()
        .map(|p| LaidNode {
            index: p.id,
            x: p.x,
            y: p.y,
            w: p.size.width,
            h: p.size.height,
            layer: p.layer,
        })
        .collect();
    out.edges = arrangement
        .connectors
        .into_iter()
        .map(|c| LaidEdge {
            from: c.from,
            to: c.to,
            kind: pair_kinds
                .get(&(c.from, c.to))
                .copied()
                .unwrap_or(EdgeKind::Owns),
            points: c.points,
        })
        .collect();
    out.incoming = arrangement.incoming;
    out.outgoing = arrangement.outgoing;
    let names: Vec<[String; 2]> = out
        .nodes
        .iter()
        .map(|n| {
            let node = graph.node(n.index);
            [node.zone.namespace.clone(), node.label()]
        })
        .collect();
    let paths: Vec<&[String]> = names.iter().map(<[String; 2]>::as_slice).collect();
    out.labels = unique_suffix_labels(&paths, "/");
    for (position, n) in out.nodes.iter().enumerate() {
        out.by_index.insert(n.index, position);
    }
    for (position, fold) in arrangement.folds {
        let Some(cluster) = Cluster::from_zone(&fold.zone) else {
            continue;
        };
        cluster.name().clone_into(&mut out.labels[position]);
        for member in &fold.members {
            out.by_index.insert(*member, position);
        }
        out.folds.insert(
            position,
            Fold {
                cluster,
                members: fold.members,
            },
        );
    }
    out.regions = arrangement
        .regions
        .into_iter()
        .filter_map(|r| {
            Some(Region {
                level: if r.depth == 0 {
                    RegionLevel::Namespace
                } else {
                    RegionLevel::App
                },
                cluster: Cluster::from_zone(&r.zone)?,
                namespace: r.outermost,
                spans: r.spans,
                count: r.count,
            })
        })
        .collect();
    out
}
