//! The resource graph canvas, drawn as a BMUX plane.
//!
//! Ported from bdag's `view/graph.rs`. The plane ([`Plane`]) draws the
//! canvas: namespaces and apps as tinted zones, edges as smooth curves on a
//! braille raster (so they move by sub-cell amounts while the camera
//! glides), each node at the level of detail its on-screen size allows,
//! labels where they do not collide, the overview and the zoom slider. This
//! module is b9s's side of it: what each node says and how it relates to
//! the selection, the edges' colors, the colors (from `b9s_theme`), and the
//! chips drawn over the canvas.
//!
//! Every node's level of detail follows its on-screen size, so zooming is
//! continuous rather than stepped:
//!
//! * **Cards** (≥ 3 rows tall): a rounded box whose content grows with it:
//!   kind icon and name, status in its health's tone, ready and restarts,
//!   age, namespace and app, then how many objects are up- and downstream
//!   ([`card_lines`]).
//! * **Pills** (≥ 1 row): one row with the kind icon and as much of the
//!   name as fits, in its health's tone.
//! * **Dots** (smaller): filled braille sub-cell rectangles colored by
//!   health, down to a single dot, so the whole graph becomes a density
//!   map; the most important labels are placed where they do not collide.
//!
//! Objects on their way (rolling out, pending) pulse; edges out of failed
//! or unhealthy objects are tinted, and edges into objects on their way
//! glow. A frame asks only for what is near the viewport.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use b9s_graph::{EdgeKind, Health, Layout, Node};

use crate::source::FeedStatus;
use b9s_theme::{Rgb, Theme, Tone, color};
use bmux_tui::chrome::BorderSet;
use bmux_tui::geometry::Rect;
use bmux_tui::paint::{LocalRect, PaintCx};
use bmux_tui::style::{Color, Modifier, Style};
use bmux_tui::text::{Line, Span};
use bmux_tui_components::plane::{
    CardInterior, ConnectorInk, ConnectorRoute, ConnectorSource, ItemBounds, ItemEmphasis, ItemId,
    ItemRole, OverviewEmphasis, OverviewStyles, Plane, PlaneCues, PlaneItem, PlaneItems,
    PlaneOptions, PlanePalette, PlaneStyles, WorldBounds, WorldRect, ZoneConfig, ZoomControlStyles,
    blend,
};

use super::panel_bg;
use crate::graph_view::{Lineage, fold_name, item, kind_icon, node};
use crate::keymap::Action;
use crate::state::App;
use crate::ui;

/// Blend `a` toward `b` by `t` (0 = a, 1 = b).
fn mix(a: Rgb, b: Rgb, t: f64) -> Rgb {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // clamped to 0..=255
    let ch = |x: u8, y: u8| -> u8 {
        (f64::from(y) - f64::from(x))
            .mul_add(t, f64::from(x))
            .round()
            .clamp(0.0, 255.0) as u8
    };
    Rgb::new(ch(a.r, b.r), ch(a.g, b.g), ch(a.b, b.b))
}

/// A health's mark and tone.
#[must_use]
pub const fn health_mark(health: Health) -> (&'static str, Tone) {
    match health {
        Health::Ok => ("●", Tone::Success),
        Health::Progressing => ("◐", Tone::Info),
        Health::Warning => ("▲", Tone::Warning),
        Health::Failed => ("✗", Tone::Error),
        Health::Unknown => ("○", Tone::Muted),
    }
}

/// How urgent a health is for a folded cluster's color (lower first).
const fn urgency(health: Health) -> u8 {
    match health {
        Health::Failed => 0,
        Health::Warning => 1,
        Health::Progressing => 2,
        Health::Ok => 3,
        Health::Unknown => 4,
    }
}

/// Everything a frame needs, computed once.
struct Scene<'a> {
    app: &'a App,
    theme: Theme,
    layout: &'a Layout,
    nodes: &'a [Node],
    selected: Option<usize>,
    /// The node under the pointer.
    hover: Option<usize>,
    trace: bool,
    /// What is upstream and downstream of the selection.
    lineage: &'a Lineage,
    canvas_bg: Rgb,
    card_bg: Rgb,
    /// Health by layout position (a fold's most urgent member's).
    health: Vec<Health>,
    /// The marks, by layout position.
    marked: BTreeSet<usize>,
    /// Where objects on their way are in their pulse, 0 (dim) to 1 (bright).
    pulse: f64,
    /// The edges' colors.
    edge_colors: EdgeColors,
    /// Pill labels by layout position.
    labels: &'a [String],
}

/// The colors edges take ([`edge_ink`]), worked out once per frame.
struct EdgeColors {
    upstream: Rgb,
    downstream: Rgb,
    hovered: Rgb,
    /// Ordinary by edge kind, into an object on its way, out of a failed
    /// one and out of an unhealthy one: as drawn, then faded.
    base: [[Rgb; 2]; 5],
    running: [Rgb; 2],
    failed: [Rgb; 2],
    unhealthy: [Rgb; 2],
}

impl EdgeColors {
    fn new(t: &Theme, pulse: f64, fade: impl Fn(Rgb) -> Rgb) -> Self {
        let base = mix(t.border, t.muted, 0.35);
        let both = |rgb: Rgb| [rgb, fade(rgb)];
        Self {
            upstream: mix(t.accent, t.text, 0.1),
            downstream: t.accent2,
            hovered: t.text,
            // Owns, selects, routes, uses, runs on.
            base: [
                both(base),
                both(mix(base, t.accent2, 0.25)),
                both(mix(base, t.accent, 0.3)),
                both(mix(base, t.surface, 0.3)),
                both(mix(base, t.surface, 0.45)),
            ],
            running: both(mix(base, t.info, pulse.mul_add(0.4, 0.35))),
            failed: both(mix(base, t.error, 0.55)),
            unhealthy: both(mix(base, t.warning, 0.45)),
        }
    }

    const fn base(&self, kind: EdgeKind) -> &[Rgb; 2] {
        &self.base[match kind {
            EdgeKind::Owns => 0,
            EdgeKind::Selects => 1,
            EdgeKind::Routes => 2,
            EdgeKind::Uses => 3,
            EdgeKind::RunsOn => 4,
        }]
    }
}

impl Scene<'_> {
    fn role(&self, i: usize) -> ItemRole {
        if Some(i) == self.selected {
            ItemRole::Selected
        } else if Some(i) == self.hover {
            ItemRole::Hovered
        } else if self.marked.contains(&i) {
            ItemRole::Marked
        } else if self.lineage.is_upstream(i) {
            ItemRole::Upstream
        } else if self.lineage.is_downstream(i) {
            ItemRole::Downstream
        } else {
            ItemRole::Other
        }
    }

    /// Faded when tracing and outside the lineage.
    fn faded(&self, i: usize) -> bool {
        self.trace && self.selected.is_some() && self.role(i) == ItemRole::Other
    }

    /// A node's health color; objects on their way breathe.
    fn health_ink(&self, i: usize) -> Rgb {
        let rgb = health_rgb(&self.theme, self.health[i]);
        if self.health[i] == Health::Progressing {
            mix(self.card_bg, rgb, self.pulse.mul_add(0.6, 0.4))
        } else {
            rgb
        }
    }

    /// Whether a node shows its whole name, growing past its box if it
    /// must: the one under the pointer (selected or not).
    fn expands(&self, i: usize) -> bool {
        self.hover == Some(i)
    }

    /// The object at a position (a fold's first member).
    fn object(&self, i: usize) -> &Node {
        &self.nodes[self.layout.nodes[i].index]
    }

    /// A node's pill label: its kind's icon and short name (kept with the
    /// layout).
    fn label(&self, i: usize) -> &str {
        self.labels.get(i).map_or("", String::as_str)
    }

    /// A node's whole name: `namespace/kind/name`.
    fn full_name(&self, i: usize) -> String {
        let node = self.object(i);
        let label = node.label();
        let name = node
            .namespace()
            .map_or_else(|| label.clone(), |ns| format!("{ns}/{label}"));
        format!("{} {name}", kind_icon(node.kind()))
    }

    /// A node's name on its card: the whole name when it expands.
    fn name(&self, i: usize) -> String {
        if let Some(fold) = self.layout.folds.get(&i) {
            return fold_name(fold);
        }
        if self.expands(i) {
            self.full_name(i)
        } else {
            self.layout.labels[i].clone()
        }
    }

    fn fade(&self, rgb: Rgb, faded: bool) -> Rgb {
        if faded {
            mix(rgb, self.canvas_bg, 0.7)
        } else {
            rgb
        }
    }

    /// A node's box in world coordinates.
    fn bounds(&self, i: usize) -> ItemBounds {
        let n = &self.layout.nodes[i];
        ItemBounds::new(n.x, n.y, n.w, n.h)
    }
}

/// The nodes as plane items: item ids are layout positions.
impl PlaneItems for Scene<'_> {
    fn item(&self, id: ItemId) -> Option<PlaneItem<'_>> {
        let i = node(id);
        let n = self.layout.nodes.get(i)?;
        let fold = self.layout.folds.get(&i);
        let hovered = self.expands(i);
        let rect = WorldRect::new(n.x, n.y, n.w, n.h);
        let mut item = PlaneItem::new(id, rect, Cow::Borrowed(self.label(i)));
        // Beside a dot, the short name (a folded cluster's name).
        item.point_label = Some(Cow::Borrowed(self.layout.labels[i].as_str()));
        if fold.is_none() && hovered {
            item.expanded_label = Some(Cow::Owned(self.full_name(i)));
        }
        item.tone = color(self.health_ink(i));
        item.degree = self.layout.incoming[i].len() + self.layout.outgoing[i].len();
        item.emphasis = ItemEmphasis {
            role: self.role(i),
            hovered,
            faded: self.faded(i),
            folded: fold.is_some(),
            tone_border: self.health[i] == Health::Progressing,
        };
        Some(item)
    }

    fn card_lines(&self, id: ItemId, interior: &CardInterior) -> Vec<Line> {
        let bg = match interior.background {
            Color::Rgb(r, g, b) => Rgb::new(r, g, b),
            _ => self.card_bg,
        };
        card_lines(self, node(id), usize::from(interior.width), bg)
    }

    fn overview_emphasis(&self, id: ItemId) -> OverviewEmphasis {
        self.role(node(id)).overview_emphasis()
    }
}

/// The layout's edges as plane connectors: routes and bounds kept with the
/// layout, colors asked for only for the edges near the viewport.
struct Edges<'s, 'a> {
    scene: &'s Scene<'a>,
    /// World bounds by edge
    /// ([`GraphPaint::edge_bounds`](crate::graph_view::GraphPaint::edge_bounds)).
    bounds: &'s [WorldBounds],
}

impl ConnectorSource for Edges<'_, '_> {
    fn connector_count(&self) -> usize {
        self.scene.layout.edges.len()
    }

    fn bounds(&self, index: usize) -> WorldBounds {
        self.bounds[index]
    }

    fn route(&self, index: usize) -> ConnectorRoute<'_> {
        let edge = &self.scene.layout.edges[index];
        ConnectorRoute {
            points: &edge.points,
            source: self.scene.bounds(edge.from),
            target: self.scene.bounds(edge.to),
        }
    }

    fn target(&self, index: usize) -> ItemBounds {
        self.scene.bounds(self.scene.layout.edges[index].to)
    }

    fn ink(&self, index: usize) -> ConnectorInk {
        let edge = &self.scene.layout.edges[index];
        let (priority, rgb) = edge_ink(self.scene, edge.from, edge.to, edge.kind);
        ConnectorInk::new(priority, rgb)
    }
}

/// The plane's colors, from the theme.
fn plane_styles(t: &Theme) -> PlaneStyles {
    let canvas = color(t.surface);
    let bg = color(t.bg);
    let fg = |rgb: Rgb| Style::new().fg(color(rgb));
    let on_canvas = |c: Color| Style::new().fg(c).bg(canvas);
    PlaneStyles {
        palette: PlanePalette {
            canvas,
            surface: color(t.raised),
            text: color(t.text),
            muted: color(t.muted),
            border: color(t.border),
            on_selected: bg,
            selected: color(t.accent),
            marked: color(t.special),
            upstream: color(t.accent),
            downstream: color(t.accent2),
            // The hue of each namespace.
            zone_hues: [
                color(t.accent),
                color(t.accent2),
                color(t.info),
                color(t.special),
                color(t.success),
                color(t.warning),
            ],
            fade: 0.7,
            cues: PlaneCues::DEFAULT,
        },
        overview: OverviewStyles {
            background: Style::new().bg(bg),
            border: Style::new().fg(color(t.border)).bg(bg),
            border_set: BorderSet::ROUNDED,
            item: Style::new().fg(blend(color(t.muted), bg, 0.2)),
            related: Style::new().fg(blend(color(t.text), color(t.accent), 0.4)),
            marked: fg(t.special),
            selected: fg(t.accent),
            viewport: fg(t.accent2),
        },
        zoom_control: ZoomControlStyles {
            buttons: on_canvas(color(t.muted)),
            filled: on_canvas(blend(color(t.accent), color(t.border), 0.35)),
            knob: on_canvas(color(t.accent)),
            marker: on_canvas(color(t.border)),
            track: on_canvas(color(t.border)),
            label: on_canvas(color(t.text)),
        },
    }
}

/// The graph pane's title: what is shown, what is hidden, and whether it
/// is laying out.
#[must_use]
pub fn title(app: &App) -> String {
    let view = &app.resources.graph;
    let mut parts = vec!["◇ Graph".to_owned(), app.namespace_label().to_owned()];
    if let Some(layout) = &view.layout {
        parts.push(format!(
            "{} objects · {} links",
            view.members.len(),
            layout.edges.len()
        ));
        if !layout.folds.is_empty() {
            parts.push(format!("{} folded", layout.folds.len()));
        }
    }
    let off: Vec<&str> = EdgeKind::ALL
        .into_iter()
        .filter(|k| *k != EdgeKind::RunsOn && !view.options.edge_kinds.contains(k))
        .map(EdgeKind::name)
        .collect();
    if !off.is_empty() {
        parts.push(format!("no {} edges", off.join("/")));
    }
    if view.options.show_nodes {
        parts.push("with Nodes".to_owned());
    }
    if !view.marked.is_empty() {
        parts.push(format!("✓ {} marked", view.marked.len()));
    }
    if view.only_marked {
        parts.push("only marked".to_owned());
    }
    if !view.hidden.is_empty() {
        let mut reasons: BTreeMap<&str, usize> = BTreeMap::new();
        for hidden in &view.hidden {
            *reasons.entry(hidden.reason.as_str()).or_default() += 1;
        }
        let why: Vec<&str> = reasons.keys().copied().collect();
        let n = view.hidden.len();
        parts.push(format!(
            "{n} {} hidden: {}",
            if n == 1 { "kind" } else { "kinds" },
            why.join(", ")
        ));
    }
    match &view.status {
        Some(crate::source::FeedStatus::Reconnecting(_)) => parts.push("⟳ reconnecting".to_owned()),
        Some(crate::source::FeedStatus::Failed(_)) => parts.push("✗ failing".to_owned()),
        Some(crate::source::FeedStatus::Listing) if view.graph.is_some() => {
            parts.push(format!("{} listing", ui::spinner(app.tick)));
        }
        _ => {}
    }
    // Laying out in the background, or waiting for typing to pause.
    if view.pending.is_some() || view.sync_at.is_some() {
        parts.push(format!("{} laying out…", ui::spinner(app.tick)));
    }
    parts.join(" · ")
}

/// A one-line message centered in `area`.
fn message(cx: &mut PaintCx<'_, '_>, area: Rect, theme: &Theme, text: &str, style: Style) {
    let w = ui::width_of(text).min(area.width);
    let r = ui::center(area, w, 1);
    ui::put_str(cx, r.x, r.y, w, text, style.bg(panel_bg(theme)));
}

/// Render the graph canvas into `canvas` (the inside of its pane).
#[allow(clippy::too_many_lines)] // write-back, scene, plane, chips
pub fn render(app: &mut App, cx: &mut PaintCx<'_, '_>, canvas: Rect, _focused: bool) {
    let theme = app.theme;
    app.regions.borrow_mut().graph = Some(canvas);
    if canvas.width < 10 || canvas.height < 4 {
        return;
    }
    let (Some(layout), Some(graph)) = (
        app.resources.graph.layout.clone(),
        app.resources.graph.shown.clone(),
    ) else {
        let text = format!("{}  Laying out…", ui::spinner(app.tick));
        return message(cx, canvas, &theme, &text, theme.accent());
    };
    // A layout of an older graph can point past this one's objects: never
    // draw it.
    if layout.nodes.iter().any(|n| n.index >= graph.len())
        || layout
            .folds
            .values()
            .flat_map(|f| f.members.iter())
            .any(|m| *m >= graph.len())
    {
        let text = format!("{}  Laying out…", ui::spinner(app.tick));
        return message(cx, canvas, &theme, &text, theme.accent());
    }
    if layout.nodes.is_empty() {
        // Still listing, or a newer layout is on its way: say so instead of
        // flashing "nothing" before the objects arrive.
        let view = &app.resources.graph;
        let listing = matches!(view.status, None | Some(FeedStatus::Listing));
        if listing || view.pending.is_some() || view.sync_at.is_some() {
            let text = if listing {
                format!(
                    "{}  Listing what the graph relates in {}",
                    ui::spinner(app.tick),
                    app.namespace_label()
                )
            } else {
                format!("{}  Laying out…", ui::spinner(app.tick))
            };
            return message(cx, canvas, &theme, &text, theme.accent());
        }
        let problems = !app.resources.graph.problems.is_empty();
        let text = match app.keymap.key(Action::Escape) {
            Some(k) if !app.resources.list.filter.is_empty() => {
                format!("Nothing matches the selection — {k} clears the filter")
            }
            _ if problems => "The selection has problems (see the status line)".to_owned(),
            _ => "Nothing to show here".to_owned(),
        };
        return message(cx, canvas, &theme, &text, theme.muted());
    }

    let selected = app.resources.graph.selected_position();
    // Layout write-back (the canvas size and the first framing) happens in
    // the plane's paint, on the camera and buffers taken out of the view
    // for the frame.
    let framing = std::mem::take(&mut app.resources.graph.needs_framing);
    let mut plane = std::mem::take(&mut app.resources.graph.plane);
    let mut paint = std::mem::take(&mut app.resources.graph.paint);
    paint.trace(&layout, selected);
    let view = &app.resources.graph;
    let pulse = pulse(app.tick);
    let nodes = graph.nodes();
    let scene = Scene {
        app,
        theme,
        layout: &layout,
        nodes,
        selected,
        hover: view.hover(),
        trace: view.trace,
        lineage: &paint.lineage,
        canvas_bg: theme.surface,
        card_bg: theme.raised,
        health: layout
            .nodes
            .iter()
            .enumerate()
            .map(|(i, n)| {
                layout.folds.get(&i).map_or_else(
                    || nodes[n.index].health,
                    |fold| {
                        fold.members
                            .iter()
                            .map(|m| nodes[*m].health)
                            .min_by_key(|h| urgency(*h))
                            .unwrap_or_default()
                    },
                )
            })
            .collect(),
        marked: view
            .marked
            .iter()
            .filter_map(|k| graph.index(k))
            .filter_map(|i| layout.position(i))
            .collect(),
        pulse,
        edge_colors: EdgeColors::new(&theme, pulse, |rgb| mix(rgb, theme.surface, 0.7)),
        labels: &paint.labels,
    };

    let edges = Edges {
        scene: &scene,
        bounds: &paint.edge_bounds,
    };
    let b = layout.bounds;
    let mut canvas_plane = Plane::new(&scene, &view.index, plane_styles(&theme))
        .connector_source(&edges)
        .zones(&paint.zones)
        .options(PlaneOptions {
            zones: ZoneConfig {
                bridge_gap: view.options.layer_gap,
                ..ZoneConfig::DEFAULT
            },
            ..PlaneOptions::DEFAULT
        })
        .bounds(WorldBounds::new(b.min_x, b.min_y, b.max_x, b.max_y))
        .hit_prefix("b9s.graph")
        // Nodes take a hand pointer, not while the canvas is pressed; the
        // canvas a closed hand while it pans (a ctrl+drag draws a box).
        .dragging(view.input.is_pressed())
        .grabbing(
            view.input
                .gesture()
                .is_some_and(|g| !g.modifiers.ctrl && g.item.is_none()),
        );
    canvas_plane = if framing {
        canvas_plane.frame_initially(selected.map(item))
    } else {
        // A resize keeps the selection in view only if it was in view:
        // after panning away from it, the camera stays where it was put.
        canvas_plane.keep_in_view(selected.map(item))
    };
    let painted = canvas_plane.paint_with_scratch(cx, &mut plane, canvas, &mut paint.scratch);
    let mut keys = Vec::new();
    cx.with_child(0, 0, LocalRect::terminal(canvas), |cx| {
        // The ctrl+drag selection box.
        view.input
            .paint_box(cx, canvas, Style::new().fg(color(theme.special)));
        keys.extend(draw_marked_chip(&scene, cx, canvas, view.marked.len()));
        keys.extend(draw_chip(&scene, cx, canvas));
    });
    drop(scene);
    for (action, rect) in keys {
        super::chrome::press(app, cx, action, rect);
    }
    let view = &mut app.resources.graph;
    view.plane = plane;
    view.paint = paint;
    view.overview = painted.overview;
    view.expanded = painted.expanded;
}

/// The color an edge between two nodes takes, with its draw priority.
fn edge_ink(scene: &Scene<'_>, from: usize, to: usize, kind: EdgeKind) -> (u8, Rgb) {
    let c = &scene.edge_colors;
    let lineage = scene.lineage;
    let sel = scene.selected;
    let hov = scene.hover;
    if sel == Some(to) || (lineage.is_upstream(from) && lineage.is_upstream(to)) {
        let direct = sel == Some(to);
        return (if direct { 9 } else { 6 }, c.upstream);
    }
    if sel == Some(from) || (lineage.is_downstream(from) && lineage.is_downstream(to)) {
        let direct = sel == Some(from);
        return (if direct { 9 } else { 6 }, c.downstream);
    }
    if hov == Some(from) || hov == Some(to) {
        return (5, c.hovered);
    }
    let faded = usize::from(scene.trace && sel.is_some());
    // Live state: what feeds an object on its way, and what a failed or
    // unhealthy object leads to.
    if scene.health[to] == Health::Progressing {
        return (4, c.running[faded]);
    }
    if scene.health[from] == Health::Failed {
        return (3, c.failed[faded]);
    }
    if scene.health[from] == Health::Warning {
        return (2, c.unhealthy[faded]);
    }
    (1, c.base(kind)[faded])
}

/// Ticks per pulse of an object on its way.
const PULSE_TICKS: u64 = 16;

/// The pulse at `tick`: 0 (dim) to 1 (bright), smoothly.
fn pulse(tick: u64) -> f64 {
    #[allow(clippy::cast_precision_loss)] // small numbers
    let phase = (tick % PULSE_TICKS) as f64 / PULSE_TICKS as f64;
    0.5f64.mul_add(-(phase * std::f64::consts::TAU).cos(), 0.5)
}

/// A node's color by health.
fn health_rgb(theme: &Theme, health: Health) -> Rgb {
    match health {
        Health::Unknown => mix(theme.text, theme.surface, 0.45),
        other => theme.tone(health_mark(other).1),
    }
}

/// Rows of a folded cluster's card: name and size, health counts, kind.
fn fold_lines(
    scene: &Scene<'_>,
    i: usize,
    fold: &b9s_graph::Fold,
    width: usize,
    bg: Rgb,
) -> Vec<Line> {
    let t = &scene.theme;
    let faded = scene.faded(i);
    let ink = |rgb: Rgb| Style::new().fg(color(scene.fade(rgb, faded))).bg(color(bg));
    let mut counts: BTreeMap<u8, (Health, usize)> = BTreeMap::new();
    for m in &fold.members {
        let health = scene.nodes[*m].health;
        counts.entry(urgency(health)).or_insert((health, 0)).1 += 1;
    }
    let n = fold.members.len();
    let size = if n == 1 {
        "1 object".to_owned()
    } else {
        format!("{n} objects")
    };
    let name = fold.cluster.name();
    let name_w = width.saturating_sub(usize::from(ui::width_of(&size)) + 3);
    let mut lines = vec![Line::from_spans(vec![
        Span::styled("▣ ", ink(t.accent)),
        Span::styled(
            ui::pad(&ui::ellipsize(name, name_w), name_w),
            ink(t.text).add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!(" {size}"), ink(t.muted)),
    ])];
    let mut spans = Vec::new();
    for &(health, n) in counts.values() {
        if !spans.is_empty() {
            spans.push(Span::styled(" · ", ink(t.muted)));
        }
        let (mark, tone) = health_mark(health);
        spans.push(Span::styled(
            format!("{mark} {n} {}", health.name()),
            ink(if health == Health::Unknown {
                t.muted
            } else {
                t.tone(tone)
            }),
        ));
    }
    lines.push(Line::from_spans(spans));
    let kind = match &fold.cluster {
        b9s_graph::Cluster::Namespace(_) => "namespace".to_owned(),
        b9s_graph::Cluster::App(ns, _) => format!("app in {ns}"),
    };
    lines.push(Line::from_spans(vec![Span::styled(
        ui::ellipsize(&kind, width),
        ink(t.muted),
    )]));
    lines
}

/// Rows of content for a card, most important first.
fn card_lines(scene: &Scene<'_>, i: usize, width: usize, bg: Rgb) -> Vec<Line> {
    if let Some(fold) = scene.layout.folds.get(&i) {
        return fold_lines(scene, i, fold, width, bg);
    }
    let t = &scene.theme;
    let node = scene.object(i);
    let faded = scene.faded(i);
    let ink = |rgb: Rgb| Style::new().fg(color(scene.fade(rgb, faded))).bg(color(bg));
    let health = scene.health[i];
    let (mark, tone) = health_mark(health);
    let tone_rgb = if health == Health::Unknown {
        t.muted
    } else {
        t.tone(tone)
    };
    let mut lines = Vec::new();

    // Kind and name.
    let icon = kind_icon(node.kind());
    let name = scene.name(i);
    let check = scene.marked.contains(&i);
    let name_w = width.saturating_sub(4);
    lines.push(Line::from_spans(vec![
        if check {
            Span::styled("✓ ", ink(t.special).add_modifier(Modifier::BOLD))
        } else {
            Span::styled(format!("{mark} "), ink(scene.health_ink(i)))
        },
        Span::styled(format!("{icon} "), ink(t.accent)),
        Span::styled(
            ui::pad(&ui::ellipsize(&name, name_w), name_w),
            ink(t.text).add_modifier(Modifier::BOLD),
        ),
    ]));

    // Status, in its health's tone.
    let status = if node.status_text.is_empty() {
        health.name().to_owned()
    } else {
        node.status_text.clone()
    };
    lines.push(Line::from_spans(vec![Span::styled(
        ui::ellipsize(&status, width),
        ink(tone_rgb),
    )]));

    // Ready, restarts, age.
    let mut spans = Vec::new();
    if let Some((ready, wanted)) = node.ready {
        spans.push(Span::styled(
            format!("ready {ready}/{wanted}"),
            ink(if ready < wanted { t.warning } else { t.muted }),
        ));
    }
    if let Some(restarts) = node.restarts.filter(|r| *r > 0) {
        if !spans.is_empty() {
            spans.push(Span::styled(" · ", ink(t.muted)));
        }
        spans.push(Span::styled(
            format!("↻ {restarts}"),
            ink(t.warning).add_modifier(Modifier::BOLD),
        ));
    }
    if let Some(created) = node.object.creation_timestamp() {
        if !spans.is_empty() {
            spans.push(Span::styled(" · ", ink(t.muted)));
        }
        spans.push(Span::styled(created.age_at(scene.app.now()), ink(t.muted)));
    }
    if !spans.is_empty() {
        lines.push(Line::from_spans(spans));
    }

    // Namespace and app.
    let zone = match node.namespace() {
        Some(ns) if node.zone.app != node.name() => format!("{ns} · app {}", node.zone.app),
        Some(ns) => ns.to_owned(),
        None => "cluster-scoped".to_owned(),
    };
    lines.push(Line::from_spans(vec![Span::styled(
        ui::ellipsize(&zone, width),
        ink(t.muted).add_modifier(Modifier::ITALIC),
    )]));
    let upstream = scene.layout.incoming[i].len();
    let downstream = scene.layout.outgoing[i].len();
    lines.push(Line::from_spans(vec![Span::styled(
        ui::ellipsize(
            &format!("↑ {upstream} upstream   ↓ {downstream} downstream"),
            width,
        ),
        ink(t.muted),
    )]));
    lines
}

/// Spans and the actions of their key caps, laid out from `x`.
struct Chip {
    spans: Vec<Span>,
    keys: Vec<(Action, u16, u16)>,
    width: u16,
}

impl Chip {
    const fn new() -> Self {
        Self {
            spans: Vec::new(),
            keys: Vec::new(),
            width: 0,
        }
    }

    fn push(&mut self, span: Span) {
        self.width += ui::width_of(&span.content);
        self.spans.push(span);
    }

    /// A key cap that runs `action`, and what it does.
    fn key(&mut self, app: &App, action: Action, label: &str, bg: Color) {
        let Some(key) = app.keymap.key(action) else {
            return;
        };
        let theme = &app.theme;
        self.push(Span::styled("  ", Style::new().bg(bg)));
        let cap = format!(" {key} ");
        let at = self.width;
        let w = ui::width_of(&cap) + 1 + ui::width_of(label);
        self.push(Span::styled(cap, theme.key()));
        self.push(Span::styled(
            format!(" {label}"),
            Style::new().fg(color(theme.muted)).bg(bg),
        ));
        self.keys.push((action, at, w));
    }

    /// Paint at `(x, y)` within `max` cells; the key caps that fit.
    fn put(self, cx: &mut PaintCx<'_, '_>, x: u16, y: u16, max: u16) -> Vec<(Action, Rect)> {
        let w = self.width.min(max);
        ui::put(cx, x, y, w, &Line::from_spans(self.spans));
        self.keys
            .into_iter()
            .filter(|(_, at, kw)| at + kw <= w)
            .map(|(action, at, kw)| (action, Rect::new(x + at, y, kw, 1)))
            .collect()
    }
}

/// The marks' count and their actions, above the selection's chip.
fn draw_marked_chip(
    scene: &Scene<'_>,
    cx: &mut PaintCx<'_, '_>,
    canvas: Rect,
    total: usize,
) -> Vec<(Action, Rect)> {
    if total == 0 || canvas.height <= 3 {
        return Vec::new();
    }
    let app = scene.app;
    let t = &scene.theme;
    let bg = color(t.raised);
    let shown = scene.marked.len();
    let mut chip = Chip::new();
    chip.push(Span::styled("▌", Style::new().fg(color(t.special)).bg(bg)));
    chip.push(Span::styled(
        format!("✓ {total} marked"),
        Style::new()
            .fg(color(t.special))
            .bg(bg)
            .add_modifier(Modifier::BOLD),
    ));
    if shown < total {
        chip.push(Span::styled(
            format!(" ({} not shown)", total - shown),
            Style::new().fg(color(t.muted)).bg(bg),
        ));
    }
    chip.key(app, Action::ShowMarked, "only these", bg);
    chip.key(app, Action::Copy, "copy", bg);
    chip.key(app, Action::Escape, "clear", bg);
    chip.push(Span::styled(" ", Style::new().bg(bg)));
    chip.put(
        cx,
        canvas.x + 1,
        canvas.bottom() - 2,
        canvas.width.saturating_sub(2),
    )
}

/// The selected object, summarized in the bottom-left corner.
fn draw_chip(scene: &Scene<'_>, cx: &mut PaintCx<'_, '_>, canvas: Rect) -> Vec<(Action, Rect)> {
    let Some(s) = scene.selected else {
        return Vec::new();
    };
    let app = scene.app;
    let t = &scene.theme;
    let health = scene.health[s];
    let (mark, tone) = health_mark(health);
    let bg = color(t.raised);
    let up = scene.lineage.upstream.len();
    let down = scene.lineage.downstream.len();
    let fold = scene.layout.folds.get(&s);
    let name = fold.map_or_else(
        || scene.object(s).key.to_string(),
        |f| format!("▣ {} · {} objects", f.cluster.name(), f.members.len()),
    );
    let mut chip = Chip::new();
    chip.push(Span::styled("▌", Style::new().fg(color(t.accent)).bg(bg)));
    chip.push(Span::styled(
        format!("{mark} "),
        Style::new().fg(color(t.tone(tone))).bg(bg),
    ));
    chip.push(Span::styled(
        ui::ellipsize_middle(&name, usize::from(canvas.width / 2)),
        Style::new()
            .fg(color(t.text))
            .bg(bg)
            .add_modifier(Modifier::BOLD),
    ));
    chip.push(Span::styled(
        format!("  ↑{up} ↓{down}"),
        Style::new().fg(color(t.muted)).bg(bg),
    ));
    chip.key(
        app,
        Action::GraphDetails,
        if fold.is_some() { "unfold" } else { "details" },
        bg,
    );
    chip.push(Span::styled(" ", Style::new().bg(bg)));
    chip.put(
        cx,
        canvas.x + 1,
        canvas.bottom() - 1,
        canvas.width.saturating_sub(30),
    )
}
