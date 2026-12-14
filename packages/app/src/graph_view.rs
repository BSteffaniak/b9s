//! The resource graph canvas: its state.
//!
//! The graph, what it shows, the layout, the plane index over its nodes,
//! and the plane's camera and input state. Pure state; rendering is in
//! `view::graph`, gestures and keys in `graph_input`.
//!
//! Ported from bdag's `graph_view.rs`. The canvas is a BMUX plane:
//! [`PlaneState`] is the camera (world ↔ screen, eased motion, continuous
//! zoom, framing and spatial navigation) and [`PlaneController`] the pointer
//! gestures (drag capture, hover, box select). Each laid-out node is a plane
//! item whose [`ItemId`] is its position in [`Layout::nodes`]. World
//! coordinates are terminal cells at zoom 1 (a node is
//! [`LayoutOptions::node_width`] × [`LayoutOptions::node_height`] cells).
//!
//! b9s's policy differs from bdag's in what is selected: the graph shows
//! many kinds at once, so its selection is a [`NodeKey`] (and its marks a
//! set of them), not the table's cursor. Going between the table and the
//! graph carries the cursor and the marks across where the kind matches.

use std::collections::BTreeSet;
use std::sync::Arc;

use b9s_graph::{
    Cluster, EdgeKind, InputKey, Layout, LayoutOptions, NodeIndex, NodeKey, RegionLevel,
    ResourceGraph,
};
use bmux_tui::geometry::Rect;
use bmux_tui_components::plane::{
    ConnectorRoute, ExpandedItem, ItemBounds, ItemId, OverviewLayout, PlaneController, PlaneIndex,
    PlaneInputContext, PlaneScratch, PlaneState, WorldBounds, WorldRect, Zone,
};

use crate::source::FeedStatus;

/// The plane item of a layout position.
#[must_use]
pub fn item(node: usize) -> ItemId {
    ItemId(u64::try_from(node).unwrap_or(u64::MAX))
}

/// The layout position of a plane item.
#[must_use]
pub fn node(item: ItemId) -> usize {
    usize::try_from(item.0).unwrap_or(usize::MAX)
}

/// A kind's icon on cards and pills.
#[must_use]
pub fn kind_icon(kind: &str) -> &'static str {
    match kind {
        "Pod" => "◉",
        "Deployment" => "◆",
        "ReplicaSet" | "ReplicationController" => "◈",
        "StatefulSet" => "▤",
        "DaemonSet" => "▦",
        "Job" => "▶",
        "CronJob" => "◷",
        "Service" => "⇄",
        "Ingress" | "Gateway" | "GatewayClass" => "⇥",
        "HTTPRoute" | "GRPCRoute" | "TCPRoute" | "TLSRoute" | "UDPRoute" => "↦",
        "Release" => "⎈",
        "EndpointSlice" | "Endpoints" => "⋯",
        "ConfigMap" => "≡",
        "Secret" => "◘",
        "PersistentVolumeClaim" => "◫",
        "PersistentVolume" => "▥",
        "StorageClass" => "▧",
        "ServiceAccount" => "◎",
        "HorizontalPodAutoscaler" => "↕",
        "PodDisruptionBudget" => "◬",
        "NetworkPolicy" => "⊘",
        "Node" => "▭",
        "Namespace" => "▢",
        _ => "○",
    }
}

/// A folded cluster's name and size (`▣ web (13)`).
#[must_use]
pub fn fold_name(fold: &b9s_graph::Fold) -> String {
    format!("▣ {} ({})", fold.cluster.name(), fold.members.len())
}

/// What the pointer reads besides the camera: the nodes, the overview and
/// the expanded node as last drawn, and the selection (a layout position).
#[must_use]
pub fn input_context<'a>(
    index: &'a PlaneIndex,
    overview: Option<&'a OverviewLayout>,
    expanded: &'a [ExpandedItem],
    selected: Option<usize>,
) -> PlaneInputContext<'a> {
    PlaneInputContext::new(index)
        .overview(overview)
        .selected(selected.map(item))
        .expanded(expanded)
}

/// Whether the resources screen shows the table or the graph.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ResourceView {
    /// The kind's table.
    #[default]
    Table,
    /// The graph of what the scope and filter select.
    Graph,
}

/// A kind the graph could not list, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HiddenKind {
    /// Its plural (`secrets`).
    pub plural: String,
    /// Why (`no access`, `not served`).
    pub reason: String,
}

/// The graph canvas.
#[derive(Debug, Default)]
#[allow(clippy::struct_excessive_bools)] // independent toggles of one canvas
pub struct GraphView {
    /// The latest graph of every object listed.
    pub graph: Option<Arc<ResourceGraph>>,
    /// The graph the layout was built from (the same structure as
    /// [`Self::graph`] whenever the layout is current).
    pub shown: Option<Arc<ResourceGraph>>,
    /// Kinds that could not be listed.
    pub hidden: Vec<HiddenKind>,
    /// The graph feed's state.
    pub status: Option<FeedStatus>,
    /// The filter's problems as a selection.
    pub problems: Vec<String>,
    /// What the scope and filter select (indices into [`Self::graph`]).
    pub members: BTreeSet<NodeIndex>,
    /// What lays out and how.
    pub options: LayoutOptions,
    /// The current layout.
    pub layout: Option<Arc<Layout>>,
    /// The plane index over the layout's nodes (item ids are positions).
    pub index: PlaneIndex,
    /// Namespaces and apps drawn as one node each.
    pub folded: BTreeSet<Cluster>,
    /// The camera.
    pub plane: PlaneState,
    /// Pointer gestures, the hovered node and the frame timer.
    pub input: PlaneController,
    /// The overview, when drawn (layout write-back).
    pub overview: Option<OverviewLayout>,
    /// The node drawn wider than its box (the hovered one, showing its
    /// whole name), then any node drawn over that widening, in paint order
    /// (layout write-back).
    pub expanded: Vec<ExpandedItem>,
    /// The selected object.
    pub selected: Option<NodeKey>,
    /// The marked objects.
    pub marked: BTreeSet<NodeKey>,
    /// Where a range of marks starts.
    pub anchor: Option<NodeKey>,
    /// Show only the marked objects.
    pub only_marked: bool,
    /// Dim everything outside the selection's lineage.
    pub trace: bool,
    /// Frame the graph on the next draw (after a new layout or on entry).
    pub needs_framing: bool,
    /// Lay out again at this tick (the filter is being typed).
    pub sync_at: Option<u64>,
    /// Where to keep the selection when a background layout arrives.
    pub anchor_after: Option<(NodeKey, (f64, f64))>,
    /// The layout being computed in the background.
    pub pending: Option<InputKey>,
    /// When the table replaced the graph: the selection then, so coming
    /// back keeps the camera where it was (moving only to a new selection).
    pub left_with: Option<Option<NodeKey>>,
    /// What drawing the canvas keeps between frames.
    pub paint: GraphPaint,
}

/// What drawing the canvas keeps between frames: the layout's edge bounds
/// and regions as the plane draws them, built once per layout, and the
/// plane's paint buffers, reused frame after frame.
#[derive(Debug, Default)]
pub struct GraphPaint {
    /// World bounds of each edge (its route and both nodes), by edge.
    pub edge_bounds: Vec<WorldBounds>,
    /// Namespaces, and apps within them, as plane zones.
    pub zones: Vec<Zone<'static>>,
    /// The selection's lineage, kept while the selection and layout are.
    pub lineage: Lineage,
    /// Pill labels by layout position: the kind's icon and the short name
    /// (`◆ deploy/web`), a fold's name and size.
    pub labels: Vec<String>,
    /// The plane's paint buffers.
    pub scratch: PlaneScratch,
}

/// What is upstream and downstream of a node (the selection), as sets and
/// as one flag per layout position for quick lookups while drawing.
#[derive(Debug, Default)]
pub struct Lineage {
    /// The node it is the lineage of.
    pub of: Option<usize>,
    /// Positions upstream of it.
    pub upstream: BTreeSet<usize>,
    /// Positions downstream of it.
    pub downstream: BTreeSet<usize>,
    /// [`Lineage::UPSTREAM`] and [`Lineage::DOWNSTREAM`] by position.
    flags: Vec<u8>,
}

impl Lineage {
    /// Flag of a position upstream of the node.
    pub const UPSTREAM: u8 = 1;
    /// Flag of a position downstream of the node.
    pub const DOWNSTREAM: u8 = 2;

    /// The lineage of `of` in `layout` (none for `None`).
    #[must_use]
    pub fn new(layout: &Layout, of: Option<usize>) -> Self {
        let (upstream, downstream) = of
            .filter(|s| *s < layout.nodes.len())
            .map_or_else(Default::default, |s| {
                (layout.reachable(s, true), layout.reachable(s, false))
            });
        let mut flags = Vec::new();
        if of.is_some() {
            flags.resize(layout.nodes.len(), 0);
            for &i in &upstream {
                flags[i] |= Self::UPSTREAM;
            }
            for &i in &downstream {
                flags[i] |= Self::DOWNSTREAM;
            }
        }
        Self {
            of,
            upstream,
            downstream,
            flags,
        }
    }

    /// Whether position `i` is upstream of the node.
    #[must_use]
    pub fn is_upstream(&self, i: usize) -> bool {
        self.flags.get(i).is_some_and(|f| f & Self::UPSTREAM != 0)
    }

    /// Whether position `i` is downstream of the node.
    #[must_use]
    pub fn is_downstream(&self, i: usize) -> bool {
        self.flags.get(i).is_some_and(|f| f & Self::DOWNSTREAM != 0)
    }
}

/// A node's box in world coordinates.
fn node_bounds(layout: &Layout, i: usize) -> ItemBounds {
    let n = &layout.nodes[i];
    ItemBounds::new(n.x, n.y, n.w, n.h)
}

impl GraphPaint {
    /// Draw `layout` from now on (the paint buffers are kept).
    pub fn rebuild(&mut self, layout: &Layout) {
        let edge_bounds = layout
            .edges
            .iter()
            .map(|e| {
                ConnectorRoute {
                    points: &e.points,
                    source: node_bounds(layout, e.from),
                    target: node_bounds(layout, e.to),
                }
                .bounds()
            })
            .collect();
        let zones = layout
            .regions
            .iter()
            .map(|r| {
                let depth = match r.level {
                    RegionLevel::Namespace => 0,
                    RegionLevel::App => 1,
                };
                let spans = r
                    .spans
                    .iter()
                    .map(|s| WorldBounds::new(s.min_x, s.min_y, s.max_x, s.max_y))
                    .collect();
                Zone::new(depth, r.namespace, r.name().to_owned(), spans, r.count)
            })
            .collect();
        self.edge_bounds = edge_bounds;
        self.zones = zones;
        self.lineage = Lineage::default();
    }

    /// Keep the lineage of `selected` in `layout` (the layout drawn since
    /// the last [`Self::rebuild`]).
    pub fn trace(&mut self, layout: &Layout, selected: Option<usize>) {
        if self.lineage.of != selected {
            self.lineage = Lineage::new(layout, selected);
        }
    }
}

impl GraphView {
    /// The edge kinds drawn, in order.
    #[must_use]
    pub fn edge_kinds(&self) -> Vec<EdgeKind> {
        EdgeKind::ALL
            .into_iter()
            .filter(|k| *k != EdgeKind::RunsOn && self.options.edge_kinds.contains(k))
            .collect()
    }

    /// The key of the layout the members need with the current folds and
    /// options (`None` before the first graph).
    #[must_use]
    pub fn wanted_key(&self) -> Option<InputKey> {
        let graph = self.graph.as_ref()?;
        Some(b9s_graph::layout_key(
            graph,
            &self.members,
            &self.folded,
            &self.options,
        ))
    }

    /// Whether the layout is missing or was built for something else than
    /// `key`.
    #[must_use]
    pub fn stale(&self, key: InputKey) -> bool {
        self.layout.as_ref().is_none_or(|l| l.key != key)
    }

    /// Lay out now (small graphs; large ones go to a background task).
    pub fn build(&mut self) {
        let Some(graph) = self.graph.clone() else {
            return;
        };
        let layout = b9s_graph::layout(&graph, &self.members, &self.folded, &self.options);
        self.install(graph, Arc::new(layout));
    }

    /// Forget the layout (a new namespace, context or kind set: its
    /// positions mean nothing any more).
    pub fn forget_layout(&mut self) {
        self.layout = None;
        self.shown = None;
        self.index = PlaneIndex::default();
        self.paint.edge_bounds.clear();
        self.paint.zones.clear();
        self.paint.labels.clear();
        self.paint.lineage = Lineage::default();
        self.pending = None;
        self.anchor_after = None;
        self.input.reset();
        self.expanded.clear();
        self.needs_framing = true;
    }

    /// Forget the graph too (another namespace or context).
    pub fn forget_graph(&mut self) {
        self.forget_layout();
        self.graph = None;
        self.members.clear();
        self.hidden.clear();
        self.status = None;
        self.problems.clear();
        self.marked.clear();
        self.anchor = None;
        self.only_marked = false;
    }

    /// Use a finished layout of `graph`.
    pub fn install(&mut self, graph: Arc<ResourceGraph>, layout: Arc<Layout>) {
        if self.pending == Some(layout.key) {
            self.pending = None;
        }
        self.index = PlaneIndex::from_items(
            layout
                .nodes
                .iter()
                .enumerate()
                .map(|(i, n)| (item(i), WorldRect::new(n.x, n.y, n.w, n.h))),
        );
        self.paint.rebuild(&layout);
        self.paint.labels = layout
            .nodes
            .iter()
            .enumerate()
            .map(|(i, n)| {
                layout.folds.get(&i).map_or_else(
                    || {
                        let kind = graph.nodes().get(n.index).map_or("", b9s_graph::Node::kind);
                        format!("{} {}", kind_icon(kind), layout.labels[i])
                    },
                    fold_name,
                )
            })
            .collect();
        // Only a first layout frames by itself; a new layout of the same
        // view keeps the camera (the caller anchors it, or asks to frame).
        self.needs_framing |= self.layout.is_none();
        self.layout = Some(layout);
        self.shown = Some(graph);
        self.input.reset();
        self.expanded.clear();
    }

    /// The layout position of an object (its folded cluster's when folded).
    #[must_use]
    pub fn position(&self, key: &NodeKey) -> Option<usize> {
        let graph = self.shown.as_ref()?;
        self.layout.as_ref()?.position(graph.index(key)?)
    }

    /// The object at a layout position (a folded cluster's first member).
    #[must_use]
    pub fn key_at(&self, node: usize) -> Option<NodeKey> {
        let index = self.layout.as_ref()?.nodes.get(node)?.index;
        Some(self.shown.as_ref()?.nodes().get(index)?.key.clone())
    }

    /// The selected object's layout position.
    #[must_use]
    pub fn selected_position(&self) -> Option<usize> {
        self.position(self.selected.as_ref()?)
    }

    /// A node's box in world coordinates.
    #[must_use]
    pub fn rect(&self, node: usize) -> Option<WorldRect> {
        self.index.rect(item(node))
    }

    /// The node the pointer hits at a screen cell (topmost first; the
    /// expanded node where it is drawn), none off the canvas or on the
    /// overview.
    #[must_use]
    pub fn node_at(&self, sx: u16, sy: u16) -> Option<usize> {
        self.input
            .item_at(
                &self.plane,
                &input_context(&self.index, self.overview.as_ref(), &self.expanded, None),
                sx,
                sy,
            )
            .map(node)
    }

    /// The node under the pointer.
    #[must_use]
    pub fn hover(&self) -> Option<usize> {
        self.input.hover().map(node)
    }

    /// The overview's rectangle, when drawn.
    #[must_use]
    pub fn minimap(&self) -> Option<Rect> {
        self.overview.as_ref().map(OverviewLayout::rect)
    }

    /// Head for a camera centered on a node at `zoom` (or the target zoom).
    pub fn focus(&mut self, node: usize, zoom: Option<f64>) {
        if let Some(rect) = self.rect(node) {
            self.plane.focus(&rect, zoom);
        }
    }

    /// Pan the target just enough to keep a node inside the viewport
    /// (with a margin).
    pub fn reveal(&mut self, node: usize) {
        if let Some(rect) = self.rect(node) {
            self.plane.reveal(&rect);
        }
    }

    /// Nodes whose boxes touch the viewport (drawn camera), in layout
    /// order.
    #[must_use]
    pub fn visible_nodes(&self) -> Vec<usize> {
        let Some(layout) = &self.layout else {
            return Vec::new();
        };
        let v = self.plane.visible_world();
        (0..layout.nodes.len())
            .filter(|i| {
                let n = &layout.nodes[*i];
                n.x + n.w >= v.min_x && n.x <= v.max_x && n.y + n.h >= v.min_y && n.y <= v.max_y
            })
            .collect()
    }

    /// The graph indices a layout position stands for (a folded cluster's
    /// members).
    #[must_use]
    pub fn members_at(&self, node: usize) -> Vec<NodeIndex> {
        let Some(layout) = &self.layout else {
            return Vec::new();
        };
        layout.folds.get(&node).map_or_else(
            || {
                layout
                    .nodes
                    .get(node)
                    .map(|n| n.index)
                    .into_iter()
                    .collect()
            },
            |f| f.members.clone(),
        )
    }
}
