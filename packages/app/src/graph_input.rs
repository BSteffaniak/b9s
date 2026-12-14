//! The resource graph: what it shows, keys, mouse, and animation frames.
//!
//! Ported from bdag's `graph_input.rs`. Gestures go through the plane's
//! [`PlaneController`]; this module is b9s's policy on what they mean
//! ([`PlaneOutcome`]): a click selects an object alone, ctrl+click toggles
//! it in the marks, alt+click marks everything on the paths from the anchor,
//! a click on the selected object opens its detail (or unfolds a folded
//! cluster), ctrl+drag toggles every object in the box, and a click on
//! empty canvas clears the selection. Keys reach the plane only through
//! actions of [`crate::keymap`].
//!
//! What the graph shows: the graph feed lists every kind the graph relates
//! ([`GRAPH_KINDS`], plus the table's kind) in the namespace shown, and the
//! filter box is read as a [`Selection`] (the table's `name:`, `ns:`,
//! `label:`, `status:` and `node:` terms mean the same there). With the
//! filter empty, the graph shows the table's kind and everything connected
//! to it, upstream and downstream (`+kind:<kind>+`).
//!
//! [`PlaneController`]: bmux_tui_components::plane::PlaneController

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Instant;

use b9s_graph::{Cluster, EdgeKind, Health, NodeKey, Selection};
use b9s_theme::Tone;
use bmux_tui::event::{MouseButton, MouseEvent, MouseEventKind};
use bmux_tui::geometry::Point;
use bmux_tui_components::plane::{Heading, PlaneOutcome};
use bmux_tui_runtime::{TimerId, Update};

use crate::graph_view::{ResourceView, input_context, item, node};
use crate::keymap::Action;
use crate::msg::Msg;
use crate::source::GraphKind;
use crate::state::{App, Focus, Modal, PaletteItem, PaletteTarget, Screen};

/// The animation frame timer.
pub const FRAME_TIMER: &str = "graph-frame";
/// Ticks of quiet in the filter before a large graph lays out again.
const SYNC_DELAY: u64 = 2;
/// Largest graph laid out on the UI thread (bigger ones go to a task).
const INLINE_LAYOUT: usize = 400;

/// The kinds the graph relates, by `(group, plural)`, in the order they
/// are listed. Nodes only with the nodes layer on; kinds the server does
/// not have are left out (the Gateway API's only where its CRDs are
/// installed). Helm releases need no kind of their own: the graph finds
/// them among the Secrets and `ConfigMaps` it lists as metadata.
pub const GRAPH_KINDS: &[(&str, &str)] = &[
    ("", "pods"),
    ("apps", "replicasets"),
    ("apps", "deployments"),
    ("apps", "statefulsets"),
    ("apps", "daemonsets"),
    ("batch", "jobs"),
    ("batch", "cronjobs"),
    ("", "services"),
    ("discovery.k8s.io", "endpointslices"),
    ("networking.k8s.io", "ingresses"),
    ("", "configmaps"),
    ("", "secrets"),
    ("", "persistentvolumeclaims"),
    ("", "serviceaccounts"),
    ("autoscaling", "horizontalpodautoscalers"),
    ("policy", "poddisruptionbudgets"),
    ("networking.k8s.io", "networkpolicies"),
    ("", "persistentvolumes"),
    ("storage.k8s.io", "storageclasses"),
    ("", "nodes"),
    ("gateway.networking.k8s.io", "gatewayclasses"),
    ("gateway.networking.k8s.io", "gateways"),
    ("gateway.networking.k8s.io", "httproutes"),
    ("gateway.networking.k8s.io", "grpcroutes"),
    ("gateway.networking.k8s.io", "tcproutes"),
    ("gateway.networking.k8s.io", "tlsroutes"),
    ("gateway.networking.k8s.io", "udproutes"),
];

/// `kubectl get -o name` for an object (`deployment.apps/web`).
#[must_use]
pub fn object_name(key: &NodeKey) -> String {
    let kind = key.group_kind.kind.to_ascii_lowercase();
    if key.group_kind.group.is_empty() {
        format!("{kind}/{}", key.name)
    } else {
        format!("{kind}.{}/{}", key.group_kind.group, key.name)
    }
}

impl App {
    /// Whether the graph canvas is showing.
    #[must_use]
    pub fn graph_active(&self) -> bool {
        self.tab == Screen::Resources && self.resources.view == ResourceView::Graph
    }

    /// The kinds the graph's feed lists: [`GRAPH_KINDS`] the server has
    /// (and can list and watch), and the table's kind.
    #[must_use]
    pub fn graph_kinds(&self) -> Vec<GraphKind> {
        let watchable =
            |r: &&b9s_kube::models::ApiResource| r.supports("list") && r.supports("watch");
        let mut out: Vec<GraphKind> = GRAPH_KINDS
            .iter()
            .filter(|(_, plural)| *plural != "nodes" || self.resources.graph.options.show_nodes)
            .filter_map(|(group, plural)| {
                self.cluster
                    .resources
                    .iter()
                    .filter(watchable)
                    .find(|r| r.group == *group && r.plural == *plural)
            })
            .cloned()
            .map(GraphKind::new)
            .collect();
        if let Some(resource) = self.resources.resource.as_ref().filter(watchable)
            && !out.iter().any(|k| k.resource == *resource)
        {
            out.push(GraphKind::new(resource.clone()));
        }
        out
    }

    /// The object a table row is, in the graph's terms.
    fn row_node_key(&self, position: usize) -> Option<NodeKey> {
        let resource = self.resources.resource.as_ref()?;
        let table = self.resources.table.as_ref()?;
        let row = table.rows.get(*self.resources.visible.get(position)?)?;
        // A workload row is its object's own kind.
        let own;
        let resource = if crate::workloads::is_workloads(resource) {
            own = crate::workloads::row_resource(&self.cluster.resources, row.object.as_ref()?)?;
            &own
        } else {
            resource
        };
        let name = crate::browse::row_name(row, table.column_index("Name"));
        let namespace = row
            .namespace()
            .filter(|ns| !ns.is_empty() && resource.namespaced);
        Some(NodeKey::new(
            &resource.group,
            &resource.kind,
            namespace,
            &name,
        ))
    }

    /// Whether `key` is of the table's kind.
    fn of_table_kind(&self, key: &NodeKey) -> bool {
        self.resources
            .resource
            .as_ref()
            .is_some_and(|r| r.group == key.group_kind.group && r.kind == key.group_kind.kind)
    }

    /// Switch the resources screen between the table and the graph. The
    /// cursor and the marks come along where the kind matches.
    pub fn toggle_graph(&mut self) -> Update<Msg> {
        if self.tab != Screen::Resources {
            return Update::none();
        }
        if self.in_containers() {
            self.toast(
                b9s_theme::Tone::Info,
                "Containers are not in the graph: esc goes back to the pod, V graphs it",
            );
            return Update::redraw();
        }
        self.focus = Focus::List;
        if self.resources.view == ResourceView::Graph {
            self.resources.view = ResourceView::Table;
            self.graph_to_table();
            return self
                .sync_feeds()
                .merge(self.sync_detail())
                .merge(Update::redraw());
        }
        self.resources.view = ResourceView::Graph;
        self.table_to_graph();
        let left_with = self.resources.graph.left_with.take();
        let before = self.resources.graph.layout.as_ref().map(|l| l.key);
        let update = self.sync_graph();
        let view = &mut self.resources.graph;
        let same_layout = before.is_some() && before == view.layout.as_ref().map(|l| l.key);
        match left_with {
            // Back to the same graph: the camera stays where it was, and
            // moves only to show an object picked in the table meanwhile.
            Some(before) if same_layout => {
                if view.selected != before
                    && let Some(node) = view.selected_position()
                {
                    view.reveal(node);
                }
                view.needs_framing = false;
            }
            _ => view.needs_framing = true,
        }
        self.sync_feeds()
            .merge(update)
            .merge(self.sync_detail())
            .merge(Update::redraw())
    }

    /// Entering the graph: select the table's cursor, carry its marks.
    fn table_to_graph(&mut self) {
        if let Some(key) = self.row_node_key(self.resources.list.rows.selected) {
            self.resources.graph.selected = Some(key);
        }
        let Some(resource) = self.resources.resource.clone() else {
            return;
        };
        let marks: Vec<NodeKey> = self
            .resources
            .marks
            .iter()
            .map(|(ns, name)| {
                let ns = (!ns.is_empty() && resource.namespaced).then_some(ns.as_str());
                NodeKey::new(&resource.group, &resource.kind, ns, name)
            })
            .collect();
        let graph = &mut self.resources.graph;
        graph
            .marked
            .retain(|k| k.group_kind.group != resource.group || k.group_kind.kind != resource.kind);
        graph.marked.extend(marks);
    }

    /// Leaving the graph: the table's cursor goes to the selection (when
    /// it is of the table's kind) and its marks follow the graph's.
    fn graph_to_table(&mut self) {
        let view = &mut self.resources.graph;
        view.left_with = Some(view.selected.clone());
        let selected = view.selected.clone();
        let marks: BTreeSet<crate::state::MarkKey> = self
            .resources
            .graph
            .marked
            .iter()
            .filter(|k| self.of_table_kind(k))
            .map(|k| (k.namespace.clone().unwrap_or_default(), k.name.clone()))
            .collect();
        self.resources.marks = marks;
        self.prune_marks();
        if let Some(key) = selected.filter(|k| self.of_table_kind(k)) {
            let position = (0..self.resources.visible.len())
                .find(|p| self.row_node_key(*p).as_ref() == Some(&key));
            if let Some(at) = position {
                let len = self.resources.visible.len();
                let rows = self.viewport_rows;
                self.resources.list.rows.select(at, len, rows);
            }
        }
    }

    /// The text the graph reads as a selection: the filter with saved
    /// filters (`@label`) expanded, else the table's kind and everything
    /// connected to it.
    #[must_use]
    pub fn graph_selection_text(&self) -> String {
        let text = self.resources.list.filter.value().trim();
        if text.is_empty() && self.in_workloads() {
            return crate::workloads::graph_selection();
        }
        if text.is_empty() {
            let kind = self
                .resources
                .resource
                .as_ref()
                .map_or("Pod", |r| r.kind.as_str());
            return format!("+kind:{kind}+");
        }
        let favorites = self.favorites(b9s_config::FilterScreen::Resources);
        text.split(' ')
            .map(|word| {
                word.strip_prefix('@')
                    .and_then(|label| favorites.iter().find(|f| f.label == label))
                    .map_or_else(|| word.to_owned(), |f| format!("({})", f.filter))
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Work out what the graph shows from the filter (or the marks).
    fn refresh_members(&mut self) {
        let Some(graph) = self.resources.graph.graph.clone() else {
            self.resources.graph.members.clear();
            return;
        };
        if self.resources.graph.only_marked {
            let view = &mut self.resources.graph;
            view.members = view.marked.iter().filter_map(|k| graph.index(k)).collect();
            view.problems.clear();
            return;
        }
        let text = self.graph_selection_text();
        let resolve = |alias: &str| {
            self.cluster
                .find(alias, &self.config.aliases)
                .map(|r| r.kind.clone())
        };
        let (members, problems) = match Selection::parse_with(&text, &resolve) {
            Ok(selection) => (selection.select(&graph), selection.problems().to_vec()),
            Err(error) => (BTreeSet::new(), error.messages),
        };
        let view = &mut self.resources.graph;
        view.members = members;
        view.problems = problems;
    }

    /// A new graph arrived (or the filter, folds or options changed): work
    /// out what it shows, and lay it out again when its shape changed:
    /// inline for small graphs, in the background for large ones (the old
    /// layout stays on screen meanwhile).
    pub fn sync_graph(&mut self) -> Update<Msg> {
        if !self.graph_active() {
            return Update::none();
        }
        // While the filter is being typed, a large graph waits for a pause
        // (the title says it is laying out); a small one lays out at once.
        if self.resources.list.filter_editing
            && self.resources.graph.layout.is_some()
            && self.resources.graph.members.len() > INLINE_LAYOUT
        {
            self.resources.graph.sync_at = Some(self.tick + SYNC_DELAY);
            return Update::redraw();
        }
        self.resources.graph.sync_at = None;
        self.refresh_members();
        let Some(key) = self.resources.graph.wanted_key() else {
            return Update::redraw();
        };
        let view = &mut self.resources.graph;
        if !view.stale(key) {
            // The same shape: draw the newest statuses on it.
            view.shown.clone_from(&view.graph);
            return Update::redraw();
        }
        if view.pending == Some(key) {
            return Update::none();
        }
        let anchor = self.graph_anchor();
        let view = &mut self.resources.graph;
        if view.members.len() <= INLINE_LAYOUT || self.hub.get().is_none() {
            view.build();
            self.restore_anchor(anchor.as_ref());
            return Update::redraw();
        }
        let Some(graph) = view.graph.clone() else {
            return Update::none();
        };
        view.pending = Some(key);
        view.anchor_after = anchor;
        Update::redraw().with_command(crate::tasks::graph_layout(
            graph,
            view.members.clone(),
            view.folded.clone(),
            view.options.clone(),
        ))
    }

    /// A background layout finished.
    pub fn graph_layout_done(
        &mut self,
        graph: Arc<b9s_graph::ResourceGraph>,
        layout: Arc<b9s_graph::Layout>,
    ) -> Update<Msg> {
        let view = &mut self.resources.graph;
        // Ignore layouts for a graph, filter or folds since changed.
        if view.wanted_key() != Some(layout.key) {
            if view.pending == Some(layout.key) {
                view.pending = None;
            }
            return Update::none();
        }
        // The newest graph has the same shape; draw its statuses.
        let graph = view.graph.clone().unwrap_or(graph);
        view.install(graph, layout);
        let anchor = view.anchor_after.take();
        self.restore_anchor(anchor.as_ref());
        Update::redraw()
    }

    /// The selected object and where it is on screen, to keep it in place
    /// across a new layout.
    fn graph_anchor(&self) -> Option<(NodeKey, (f64, f64))> {
        let view = &self.resources.graph;
        let layout = view.layout.as_ref()?;
        if let Some(key) = view.selected.clone()
            && let Some(position) = view.position(&key)
        {
            let (x, y) = layout.center(position);
            return Some((key, view.plane.to_screen(x, y)));
        }
        // Nothing selected: hold the object nearest the middle of the view,
        // so a relayout from live changes keeps the camera where it is.
        let v = view.plane.viewport();
        let middle = (
            f64::from(v.x) + f64::from(v.width) / 2.0,
            f64::from(v.y) + f64::from(v.height) / 2.0,
        );
        view.visible_nodes()
            .into_iter()
            .map(|node| {
                let (x, y) = layout.center(node);
                (node, view.plane.to_screen(x, y))
            })
            .min_by(|(_, a), (_, b)| {
                let d = |p: &(f64, f64)| (p.0 - middle.0).hypot(p.1 - middle.1);
                d(a).total_cmp(&d(b))
            })
            .and_then(|(node, screen)| Some((view.key_at(node)?, screen)))
    }

    /// Put the anchored object back where it was on screen (when it is
    /// still laid out), instead of framing the new layout.
    fn restore_anchor(&mut self, anchor: Option<&(NodeKey, (f64, f64))>) {
        let view = &mut self.resources.graph;
        // Nothing to hold on to (nothing was in view), or it is gone from
        // the new layout: frame the new layout instead.
        let Some(world) = anchor.and_then(|(key, _)| {
            view.position(key)
                .and_then(|p| view.layout.as_ref().map(|l| l.center(p)))
        }) else {
            view.needs_framing = true;
            return;
        };
        let Some(&(_, screen)) = anchor else {
            return;
        };
        view.plane.place(world, screen);
        view.needs_framing = false;
    }

    /// The selected object's position in the layout.
    pub(crate) fn graph_selected(&self) -> Option<usize> {
        self.resources.graph.selected_position()
    }

    /// The selected object's node in the newest graph.
    #[must_use]
    pub fn selected_node(&self) -> Option<&b9s_graph::Node> {
        let view = &self.resources.graph;
        let graph = view.graph.as_ref()?;
        Some(graph.node(graph.index(view.selected.as_ref()?)?))
    }

    /// Select the object at a layout position.
    fn graph_select(&mut self, node: usize) -> Update<Msg> {
        let Some(key) = self.resources.graph.key_at(node) else {
            return Update::none();
        };
        self.resources.graph.selected = Some(key);
        self.resources.graph.reveal(node);
        self.sync_detail().merge(self.kick())
    }

    /// After the selection moved elsewhere (find, history): bring it into
    /// view.
    pub fn graph_follow_selection(&mut self) -> Update<Msg> {
        if !self.graph_active() {
            return Update::none();
        }
        let Some(node) = self.graph_selected() else {
            return Update::none();
        };
        self.resources.graph.reveal(node);
        self.kick()
    }

    /// Start (or keep) the frame timer while the camera moves.
    fn kick(&mut self) -> Update<Msg> {
        let view = &mut self.resources.graph;
        let next = view.input.kick(&view.plane, Instant::now());
        self.schedule_frame(next)
    }

    /// Schedule the frame a camera motion asked for. Headless (tests),
    /// there is no runtime, so the camera arrives at once.
    fn schedule_frame(&mut self, next: Option<Instant>) -> Update<Msg> {
        let view = &mut self.resources.graph;
        if let Some(hub) = self.hub.get() {
            if next.is_some() {
                hub.schedule_timer_after(
                    TimerId::new(FRAME_TIMER),
                    view.input.config.frame_interval,
                );
            }
        } else {
            if view.plane.is_animating() {
                view.plane.settle();
            }
            // Nothing will fire: forget any frame the motion asked for.
            let _ = view.input.frame(&mut view.plane, Instant::now());
        }
        Update::redraw()
    }

    /// Advance the camera one frame.
    pub fn on_graph_frame(&mut self) -> Update<Msg> {
        let view = &mut self.resources.graph;
        let next = view.input.frame(&mut view.plane, Instant::now());
        if next.is_some() {
            return self.schedule_frame(next);
        }
        Update::redraw()
    }

    /// Housekeeping on the regular tick: start pending animations (such as
    /// the opening glide) and lay out once the filter pauses.
    pub fn graph_tick(&mut self) -> Update<Msg> {
        if !self.graph_active() {
            return Update::none();
        }
        let view = &self.resources.graph;
        let mut update = if view.plane.is_animating() && !view.input.frame_scheduled() {
            self.kick()
        } else {
            Update::none()
        };
        if self
            .resources
            .graph
            .sync_at
            .is_some_and(|at| self.tick >= at)
        {
            let editing = std::mem::replace(&mut self.resources.list.filter_editing, false);
            update = update.merge(self.sync_graph());
            self.resources.list.filter_editing = editing;
        }
        update
    }

    /// Camera and graph actions (pan, zoom, fit, focus, trace, details).
    pub(crate) fn graph_action(&mut self, action: Action) -> Update<Msg> {
        if !self.graph_active() {
            return Update::none();
        }
        let selected = self.graph_selected().map(item);
        let marked: Vec<_> = self
            .resources
            .graph
            .marked
            .iter()
            .filter_map(|k| self.resources.graph.position(k))
            .map(item)
            .collect();
        let now = Instant::now();
        let view = &mut self.resources.graph;
        // Before the first layout there is nothing to fit or focus.
        if view.layout.is_none() {
            match action {
                Action::GraphFit => return Update::redraw(),
                Action::GraphFocus | Action::GraphLineage => return Update::none(),
                _ => {}
            }
        }
        let (plane, input, index) = (&mut view.plane, &mut view.input, &view.index);
        let response = match action {
            Action::PanLeft => input.pan(plane, Heading::Left, now),
            Action::PanRight => input.pan(plane, Heading::Right, now),
            Action::PanUp => input.pan(plane, Heading::Up, now),
            Action::PanDown => input.pan(plane, Heading::Down, now),
            Action::ZoomIn => input.zoom_in(plane, index, selected, now),
            Action::ZoomOut => input.zoom_out(plane, index, selected, now),
            Action::GraphFit => input.fit(plane, index, now),
            Action::GraphFocus => input.focus(plane, index, selected, marked, now),
            Action::GraphLineage => {
                let (Some(s), Some(layout)) = (selected, view.layout.as_ref()) else {
                    return Update::none();
                };
                let s = node(s);
                let mut members = layout.reachable(s, true);
                members.extend(layout.reachable(s, false));
                members.insert(s);
                input.frame_items(plane, index, members.into_iter().map(item), now)
            }
            Action::GraphTrace => {
                view.trace = !view.trace;
                return Update::redraw();
            }
            Action::GraphDetails => {
                if view.selected.is_none() {
                    return Update::none();
                }
                if self.cursor_folded().is_some() {
                    return self.toggle_fold(false);
                }
                let tab = self.resources.detail.tab;
                return self.show_detail(tab);
            }
            _ => return Update::none(),
        };
        self.schedule_frame(response.next_frame)
    }

    /// Show or hide one kind of edge.
    pub(crate) fn toggle_edge_kind(&mut self, kind: EdgeKind) -> Update<Msg> {
        let kinds = &mut self.resources.graph.options.edge_kinds;
        let shown = if kinds.remove(&kind) {
            false
        } else {
            kinds.insert(kind);
            true
        };
        self.toast(
            Tone::Info,
            format!(
                "{} edges {}",
                kind.name(),
                if shown { "shown" } else { "hidden" }
            ),
        );
        self.sync_graph().merge(Update::redraw())
    }

    /// Show or hide the Nodes layer (which the feed then lists or stops).
    pub(crate) fn toggle_nodes_layer(&mut self) -> Update<Msg> {
        let options = &mut self.resources.graph.options;
        options.show_nodes = !options.show_nodes;
        let shown = options.show_nodes;
        self.toast(
            Tone::Info,
            if shown { "Nodes shown" } else { "Nodes hidden" },
        );
        self.sync_feeds()
            .merge(self.sync_graph())
            .merge(Update::redraw())
    }

    /// Whether an object on the canvas is on its way (it pulses, so the
    /// canvas redraws a few times a second while the terminal has focus).
    #[must_use]
    pub fn graph_pulsing(&self) -> bool {
        if !self.graph_active() || !self.terminal_focused || self.modal.is_some() {
            return false;
        }
        let view = &self.resources.graph;
        let Some(graph) = view.shown.as_ref() else {
            return false;
        };
        view.visible_nodes().into_iter().any(|i| {
            view.members_at(i)
                .iter()
                .any(|m| graph.nodes().get(*m).map(|n| n.health) == Some(Health::Progressing))
        })
    }

    /// The folded cluster the selection is drawn in, if any.
    #[must_use]
    pub fn cursor_folded(&self) -> Option<Cluster> {
        Cluster::folded(self.selected_node()?, &self.resources.graph.folded)
    }

    /// Unfold the cluster the selection is in, or fold the selection's app
    /// (or its namespace).
    pub(crate) fn toggle_fold(&mut self, namespace: bool) -> Update<Msg> {
        let Some(node) = self.selected_node().cloned() else {
            return Update::none();
        };
        let folded = &mut self.resources.graph.folded;
        if let Some(cluster) = Cluster::folded(&node, folded) {
            folded.remove(&cluster);
        } else if namespace {
            // Folding a namespace replaces folds of its apps.
            folded.retain(|c| !matches!(c, Cluster::App(ns, _) if *ns == node.zone.namespace));
            folded.insert(Cluster::Namespace(node.zone.namespace));
        } else {
            folded.insert(Cluster::app_of(&node));
        }
        self.sync_graph()
    }

    /// Fold every app shown, or unfold everything when anything is folded.
    pub(crate) fn toggle_fold_all(&mut self) -> Update<Msg> {
        let view = &mut self.resources.graph;
        if view.folded.is_empty() {
            let Some(graph) = view.graph.clone() else {
                return Update::none();
            };
            view.folded = view
                .members
                .iter()
                .map(|i| Cluster::app_of(graph.node(*i)))
                .collect();
        } else {
            view.folded.clear();
        }
        let update = self.sync_graph();
        // Show the new shape whole rather than wherever the cursor was.
        self.resources.graph.needs_framing = true;
        update
    }

    /// Move the selection toward `heading`, preferring direct neighbors
    /// along the flow; with nothing selected, start nearest the middle of
    /// the screen.
    pub(crate) fn graph_move(&mut self, heading: Heading) -> Update<Msg> {
        let selected = self.graph_selected();
        let view = &self.resources.graph;
        let linked: BTreeSet<_> = match (selected, view.layout.as_ref(), heading) {
            (Some(s), Some(layout), Heading::Left) => layout.parents(s),
            (Some(s), Some(layout), Heading::Right) => layout.children(s),
            _ => Vec::new(),
        }
        .into_iter()
        .map(item)
        .collect();
        let next = view.input.move_selection(
            &view.plane,
            &view.index,
            selected.map(item),
            heading,
            &linked,
        );
        next.map_or_else(Update::none, |n| self.graph_select(node(n)))
    }

    // -- Marks --------------------------------------------------------------

    /// Mark or unmark the objects a layout position stands for; it becomes
    /// the anchor.
    fn toggle_graph_node_mark(&mut self, node: usize) -> Update<Msg> {
        let keys = self.keys_at(node);
        let view = &mut self.resources.graph;
        for key in &keys {
            if !view.marked.remove(key) {
                view.marked.insert(key.clone());
            }
        }
        view.anchor = keys.into_iter().next();
        self.after_graph_marks()
    }

    /// Mark or unmark the selection.
    pub(crate) fn toggle_graph_mark(&mut self) -> Update<Msg> {
        self.graph_selected()
            .map_or_else(Update::none, |n| self.toggle_graph_node_mark(n))
    }

    /// Mark everything on the paths between the anchor and a layout
    /// position (without an anchor on screen, just that position).
    fn mark_graph_range_to(&mut self, target: usize) -> Update<Msg> {
        let view = &self.resources.graph;
        let from = view.anchor.as_ref().and_then(|a| view.position(a));
        let mut positions = BTreeSet::from([target]);
        if let (Some(from), Some(layout)) = (from, view.layout.as_ref()) {
            positions.insert(from);
            let down = layout.reachable(from, false);
            let up = layout.reachable(from, true);
            positions.extend(down.intersection(&layout.reachable(target, true)));
            positions.extend(up.intersection(&layout.reachable(target, false)));
        }
        let keys: Vec<NodeKey> = positions
            .into_iter()
            .flat_map(|p| self.keys_at(p))
            .collect();
        let view = &mut self.resources.graph;
        if from.is_none() {
            view.anchor = keys.first().cloned();
        }
        view.marked.extend(keys);
        self.after_graph_marks()
    }

    /// Mark the paths between the anchor and the selection.
    pub(crate) fn mark_graph_range(&mut self) -> Update<Msg> {
        self.graph_selected()
            .map_or_else(Update::none, |n| self.mark_graph_range_to(n))
    }

    /// The objects a layout position stands for (a fold's members).
    fn keys_at(&self, node: usize) -> Vec<NodeKey> {
        let view = &self.resources.graph;
        let Some(graph) = view.shown.as_ref() else {
            return Vec::new();
        };
        view.members_at(node)
            .into_iter()
            .filter_map(|i| graph.nodes().get(i).map(|n| n.key.clone()))
            .collect()
    }

    /// Forget the graph's marks.
    pub(crate) fn clear_graph_marks(&mut self) -> Update<Msg> {
        let view = &mut self.resources.graph;
        view.marked.clear();
        view.anchor = None;
        if view.only_marked {
            view.only_marked = false;
            return self.sync_graph();
        }
        Update::redraw()
    }

    /// Show only the marked objects, or what the filter selects again.
    pub(crate) fn toggle_graph_only_marked(&mut self) -> Update<Msg> {
        let view = &mut self.resources.graph;
        if !view.only_marked && view.marked.is_empty() {
            let key = self
                .keymap
                .key(Action::MarkToggle)
                .map_or_default(|k| format!(" ({k})"));
            self.toast(Tone::Info, format!("Mark some objects first{key}"));
            return Update::redraw();
        }
        view.only_marked = !view.only_marked;
        view.needs_framing = true;
        self.sync_graph()
    }

    /// Marks changed: an only-marked graph follows them.
    fn after_graph_marks(&mut self) -> Update<Msg> {
        let view = &mut self.resources.graph;
        if view.only_marked {
            if view.marked.is_empty() {
                view.only_marked = false;
            }
            return self.sync_graph();
        }
        Update::redraw()
    }

    /// Toggle the marks of the objects a box covered.
    fn toggle_graph_marks(&mut self, nodes: Vec<usize>) -> Update<Msg> {
        let keys: Vec<NodeKey> = nodes.into_iter().flat_map(|n| self.keys_at(n)).collect();
        let view = &mut self.resources.graph;
        for key in keys {
            if !view.marked.remove(&key) {
                view.marked.insert(key);
            }
        }
        self.after_graph_marks()
    }

    /// The marked objects as `kind/name` lines (`namespace/kind/name`
    /// across namespaces).
    #[must_use]
    pub fn graph_marked_names(&self) -> Vec<String> {
        let qualify = self.namespace.is_none();
        self.resources
            .graph
            .marked
            .iter()
            .map(|k| match &k.namespace {
                Some(ns) if qualify => format!("{ns}/{}", object_name(k)),
                _ => object_name(k),
            })
            .collect()
    }

    // -- Mouse --------------------------------------------------------------

    /// Mouse on the graph canvas. `None` when the pointer is elsewhere.
    pub fn on_graph_mouse(&mut self, mouse: &MouseEvent) -> Option<Update<Msg>> {
        if !self.graph_active() || self.modal.is_some() || self.resources.graph.layout.is_none() {
            return None;
        }
        // The chips' key caps over the canvas are buttons, not canvas.
        let (x, y) = (mouse.position.x, mouse.position.y);
        if matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left))
            && !self.resources.graph.input.is_pressed()
            && self
                .regions
                .borrow()
                .keys
                .iter()
                .any(|(_, r)| x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height)
        {
            return None;
        }
        let selected = self.graph_selected();
        let view = &mut self.resources.graph;
        let context = input_context(
            &view.index,
            view.overview.as_ref(),
            &view.expanded,
            selected,
        );
        let response = view
            .input
            .handle_mouse(mouse, &mut view.plane, &context, Instant::now());
        Some(match response.outcome {
            PlaneOutcome::Ignored => return None,
            PlaneOutcome::Redraw
            | PlaneOutcome::Hover(_)
            | PlaneOutcome::BoxSelecting { .. }
            | PlaneOutcome::DragEnded => Update::redraw(),
            PlaneOutcome::Handled | PlaneOutcome::ContextAt { .. } => Update::none(),
            PlaneOutcome::Pressed { .. } | PlaneOutcome::OverviewJump => {
                self.stop_editing();
                self.focus = Focus::List;
                Update::redraw()
            }
            PlaneOutcome::CameraMoved => self.schedule_frame(response.next_frame),
            PlaneOutcome::Click { item, modifiers } => {
                let node = node(item);
                if modifiers.ctrl {
                    self.toggle_graph_node_mark(node)
                } else if modifiers.alt {
                    self.mark_graph_range_to(node)
                } else {
                    // A plain click selects just this object.
                    let anchor = self.keys_at(node).into_iter().next();
                    let view = &mut self.resources.graph;
                    view.marked.clear();
                    view.anchor = anchor;
                    let update = if view.only_marked {
                        view.only_marked = false;
                        self.sync_graph()
                    } else {
                        Update::none()
                    };
                    update.merge(self.graph_select(node))
                }
            }
            PlaneOutcome::Activate(_) if self.cursor_folded().is_some() => {
                // Clicking a selected folded cluster opens it.
                self.toggle_fold(false)
            }
            PlaneOutcome::Activate(_) => {
                self.resources.graph.marked.clear();
                let tab = self.resources.detail.tab;
                self.show_detail(tab)
            }
            // A click on empty canvas clears the selection.
            PlaneOutcome::EmptyClick => self.graph_deselect(),
            PlaneOutcome::BoxSelect { items, .. } => {
                self.toggle_graph_marks(items.into_iter().map(node).collect())
            }
        })
    }

    /// Select nothing: no object, no marks.
    pub(crate) fn graph_deselect(&mut self) -> Update<Msg> {
        let view = &mut self.resources.graph;
        view.marked.clear();
        view.anchor = None;
        view.selected = None;
        view.trace = false;
        self.focus = Focus::List;
        self.sync_detail().merge(Update::redraw())
    }

    /// For a right click on the canvas: select the node under the pointer
    /// (keeping the marks if it is marked). `None` off the canvas.
    pub(crate) fn graph_select_at(&mut self, x: u16, y: u16) -> Option<(bool, Update<Msg>)> {
        if !self.graph_active() || self.resources.graph.layout.is_none() {
            return None;
        }
        let selected = self.graph_selected();
        let view = &mut self.resources.graph;
        let press = MouseEvent::new(MouseEventKind::Down(MouseButton::Right), Point::new(x, y));
        let context = input_context(
            &view.index,
            view.overview.as_ref(),
            &view.expanded,
            selected,
        );
        let outcome = view
            .input
            .handle_mouse(&press, &mut view.plane, &context, Instant::now())
            .outcome;
        let PlaneOutcome::ContextAt { item, .. } = outcome else {
            return None;
        };
        self.focus = Focus::List;
        let Some(node) = item.map(node) else {
            return Some((false, Update::redraw()));
        };
        let keys = self.keys_at(node);
        let view = &mut self.resources.graph;
        if keys.first().is_some_and(|k| !view.marked.contains(k)) {
            view.marked.clear();
            view.anchor = keys.first().cloned();
        }
        let update = if selected == Some(node) {
            Update::redraw()
        } else {
            self.graph_select(node)
        };
        Some((true, update))
    }

    /// The screen cell at the middle of the selected node, if on screen.
    pub(crate) fn graph_selection_point(&self) -> Option<(u16, u16)> {
        let node = self.graph_selected()?;
        let view = &self.resources.graph;
        let (cx, cy) = view.rect(node)?.center();
        let (sx, sy) = view.plane.to_screen(cx, cy);
        let v = view.plane.viewport();
        let (x, y) = (sx.floor(), sy.floor());
        (x >= f64::from(v.x)
            && x < f64::from(v.right())
            && y >= f64::from(v.y)
            && y < f64::from(v.bottom()))
        .then(|| {
            // In range, checked above.
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let point = (x as u16, y as u16);
            point
        })
    }

    // -- Find ---------------------------------------------------------------

    /// Find an object on the canvas and fly to it.
    pub(crate) fn open_find(&mut self) -> Update<Msg> {
        self.modal = Some(Modal::Palette {
            query: crate::field::TextField::new("find an object in the graph"),
            items: Vec::new(),
            rows: bmux_tui_components::uniform_list::UniformListState::default(),
            mode: crate::state::PaletteMode::Find,
        });
        self.refresh_palette();
        Update::redraw()
    }

    /// The objects shown matching `query`, best first.
    #[must_use]
    pub fn find_items(&self, query: &str) -> Vec<PaletteItem> {
        let view = &self.resources.graph;
        let Some(graph) = view.graph.as_ref() else {
            return Vec::new();
        };
        let q = query.trim();
        let mut scored: Vec<(i64, PaletteItem)> = view
            .members
            .iter()
            .filter_map(|i| {
                let node = graph.nodes().get(*i)?;
                let label = node.label();
                let full = node
                    .namespace()
                    .map_or_else(|| label.clone(), |ns| format!("{ns}/{label}"));
                // The name decides; the kind and namespace only narrow.
                let score = [
                    b9s_graph::fuzzy_score(q, node.name()).map(|s| s + 30),
                    b9s_graph::fuzzy_score(q, &full),
                ]
                .into_iter()
                .flatten()
                .max()?;
                Some((
                    score,
                    PaletteItem {
                        target: PaletteTarget::Node(node.key.clone()),
                        label: full,
                        hint: if node.status_text.is_empty() {
                            node.health.name().to_owned()
                        } else {
                            node.status_text.clone()
                        },
                        key: None,
                    },
                ))
            })
            .collect();
        scored.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
        scored.truncate(400);
        scored.into_iter().map(|(_, item)| item).collect()
    }

    /// Select an object and bring it into view, unfolding the cluster it
    /// is folded into.
    pub(crate) fn go_to_node(&mut self, key: NodeKey) -> Update<Msg> {
        let cluster = self
            .resources
            .graph
            .graph
            .as_ref()
            .and_then(|g| g.index(&key).map(|i| g.node(i)))
            .and_then(|n| Cluster::folded(n, &self.resources.graph.folded));
        if let Some(cluster) = cluster {
            self.resources.graph.folded.remove(&cluster);
        }
        self.focus = Focus::List;
        self.resources.graph.selected = Some(key);
        self.sync_graph()
            .merge(self.sync_detail())
            .merge(self.graph_follow_selection())
    }
}
