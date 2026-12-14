#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

//! Layout snapshots: every node position and size, edge route and kind,
//! region, fold and the bounds, serialized canonically and compared with
//! `snapshots/layout/<name>.txt`, for the `shop` namespace (whole, folded,
//! selected, with Nodes, top to bottom) and a large deterministic synthetic
//! cluster. Numbers are written exactly (shortest round-trip form), so any
//! change to the layout shows. The large graph's edge routes are written as
//! their end points, point count and a 64-bit FNV-1a digest of every
//! point's exact bits, so a changed route still names its edge.
//!
//! After an intended change, run with `B9S_UPDATE_SNAPSHOTS=1` to rewrite
//! the files, and review the diff.

mod fixture;

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::time::Instant;

use b9s_graph::{
    Bounds, Cluster, Flow, Layout, LayoutOptions, NodeIndex, ResourceGraph, Selection, layout,
};

/// Exactly, in the shortest form that reads back to the same number.
fn num(v: f64) -> String {
    format!("{v:?}")
}

fn point((x, y): (f64, f64)) -> String {
    format!("({},{})", num(x), num(y))
}

fn bounds(b: &Bounds) -> String {
    format!(
        "[{} {} {} {}]",
        num(b.min_x),
        num(b.min_y),
        num(b.max_x),
        num(b.max_y)
    )
}

fn cluster(c: &Cluster) -> String {
    match c {
        Cluster::Namespace(ns) => format!("namespace {ns}"),
        Cluster::App(ns, app) => format!("app {ns}/{app}"),
    }
}

/// FNV-1a over the exact bits of a route's points.
fn digest(points: &[(f64, f64)]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for (x, y) in points {
        for byte in x
            .to_bits()
            .to_le_bytes()
            .into_iter()
            .chain(y.to_bits().to_le_bytes())
        {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
    }
    hash
}

/// How edge routes are written.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Routes {
    /// Every point.
    Full,
    /// End points, count and digest.
    Digest,
}

/// The canonical text form of a layout.
fn serialize(graph: &ResourceGraph, layout: &Layout, routes: Routes) -> String {
    let key = |index: NodeIndex| {
        let node = graph.node(index);
        format!("{}/{}", node.zone.namespace, node.label())
    };
    let mut out = String::new();
    let _ = writeln!(out, "direction {:?}", layout.direction);
    let _ = writeln!(out, "bounds {}", bounds(&layout.bounds));
    let _ = writeln!(out, "nodes {}", layout.nodes.len());
    for (i, n) in layout.nodes.iter().enumerate() {
        if routes == Routes::Digest {
            // Large graphs: every node has the default size and its key
            // for a label.
            let _ = writeln!(
                out,
                "  {i} {} {} {} {}",
                key(n.index),
                num(n.x),
                num(n.y),
                n.layer
            );
            continue;
        }
        let _ = writeln!(
            out,
            "  {i} {} label={} x={} y={} w={} h={} layer={}",
            key(n.index),
            layout.labels[i],
            num(n.x),
            num(n.y),
            num(n.w),
            num(n.h),
            n.layer
        );
    }
    let _ = writeln!(out, "edges {}", layout.edges.len());
    for (i, e) in layout.edges.iter().enumerate() {
        let kind = e.kind.name().replace(' ', "_");
        if routes == Routes::Full || e.points.len() <= 2 {
            let points: Vec<String> = e.points.iter().copied().map(point).collect();
            let _ = writeln!(
                out,
                "  {i} {}->{} {kind} {}",
                e.from,
                e.to,
                points.join(" ")
            );
        } else {
            let _ = writeln!(
                out,
                "  {i} {}->{} {kind} {} … {} n={} fnv={:016x}",
                e.from,
                e.to,
                point(e.points[0]),
                point(e.points[e.points.len() - 1]),
                e.points.len(),
                digest(&e.points)
            );
        }
    }
    // The adjacency follows from the edges; written for small graphs.
    let adjacency = if routes == Routes::Full {
        layout.nodes.len()
    } else {
        0
    };
    if adjacency > 0 {
        let _ = writeln!(out, "adjacency");
    }
    for i in 0..adjacency {
        let _ = writeln!(
            out,
            "  {i} in {:?} out {:?}",
            layout.incoming[i], layout.outgoing[i]
        );
    }
    let _ = writeln!(out, "regions {}", layout.regions.len());
    for r in &layout.regions {
        let spans: Vec<String> = r.spans.iter().map(bounds).collect();
        let _ = writeln!(
            out,
            "  {} namespace={} count={} spans {}",
            cluster(&r.cluster),
            r.namespace,
            r.count,
            spans.join(" ")
        );
    }
    let _ = writeln!(out, "folds {}", layout.folds.len());
    for (pos, fold) in &layout.folds {
        let members: Vec<String> = fold.members.iter().map(|m| key(*m)).collect();
        let _ = writeln!(
            out,
            "  {pos} {} members {}",
            cluster(&fold.cluster),
            members.join(" ")
        );
    }
    out
}

fn check(name: &str, text: &str) {
    let file = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("snapshots")
        .join("layout")
        .join(format!("{name}.txt"));
    if std::env::var_os("B9S_UPDATE_SNAPSHOTS").is_some() {
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, text).unwrap();
        return;
    }
    let expected = std::fs::read_to_string(&file).unwrap_or_else(|_| {
        panic!(
            "no snapshot {}: run with B9S_UPDATE_SNAPSHOTS=1 to create it",
            file.display()
        )
    });
    if expected != text {
        let (old, new): (Vec<&str>, Vec<&str>) =
            (expected.lines().collect(), text.lines().collect());
        let diff: Vec<String> = (0..old.len().max(new.len()))
            .filter(|i| old.get(*i) != new.get(*i))
            .take(8)
            .map(|i| {
                format!(
                    "line {}:\n  - {}\n  + {}",
                    i + 1,
                    old.get(i).unwrap_or(&"<none>"),
                    new.get(i).unwrap_or(&"<none>")
                )
            })
            .collect();
        panic!(
            "layout/{name} changed (B9S_UPDATE_SNAPSHOTS=1 rewrites it):\n{}",
            diff.join("\n")
        );
    }
}

/// Lay out `members` with `folded` and `options`, check it is
/// deterministic, and compare it with its snapshot.
fn snapshot(
    name: &str,
    graph: &ResourceGraph,
    members: &BTreeSet<NodeIndex>,
    folded: &BTreeSet<Cluster>,
    options: &LayoutOptions,
) {
    let laid = layout(graph, members, folded, options);
    let again = layout(graph, members, folded, options);
    assert_eq!(laid, again, "{name}");
    check(name, &serialize(graph, &laid, Routes::Full));
}

fn all(graph: &ResourceGraph) -> BTreeSet<NodeIndex> {
    (0..graph.len()).collect()
}

fn app(ns: &str, app: &str) -> Cluster {
    Cluster::App(ns.to_owned(), app.to_owned())
}

#[test]
fn shop_layouts() {
    let g = ResourceGraph::new(fixture::shop());
    let none = BTreeSet::new();
    let defaults = LayoutOptions::default();
    snapshot("shop", &g, &all(&g), &none, &defaults);
    snapshot(
        "shop_nodes",
        &g,
        &all(&g),
        &none,
        &LayoutOptions {
            show_nodes: true,
            ..LayoutOptions::default()
        },
    );
    snapshot(
        "shop_top_to_bottom",
        &g,
        &all(&g),
        &none,
        &LayoutOptions {
            direction: Flow::TopToBottom,
            ..LayoutOptions::default()
        },
    );
    snapshot(
        "shop_folded_app",
        &g,
        &all(&g),
        &BTreeSet::from([app("shop", "web"), app("shop", "report")]),
        &defaults,
    );
    snapshot(
        "shop_folded_namespace",
        &g,
        &all(&g),
        &BTreeSet::from([Cluster::Namespace("shop".to_owned())]),
        &defaults,
    );
    let selected = Selection::parse("+deploy/web+").unwrap().select(&g);
    snapshot("shop_selected", &g, &selected, &none, &defaults);
}

#[test]
fn gateway_and_helm_layout() {
    let g = ResourceGraph::new(fixture::gateway_and_helm());
    snapshot(
        "gateway_helm",
        &g,
        &all(&g),
        &BTreeSet::new(),
        &LayoutOptions::default(),
    );
}

#[test]
fn argo_layout() {
    let g = ResourceGraph::new(fixture::argo());
    snapshot(
        "argo",
        &g,
        &all(&g),
        &BTreeSet::new(),
        &LayoutOptions::default(),
    );
    // Folding the Argo CD app folds what it deploys.
    snapshot(
        "argo_folded_app",
        &g,
        &all(&g),
        &BTreeSet::from([app("shop", "shop-web")]),
        &LayoutOptions::default(),
    );
}

#[test]
fn large_synthetic_layout() {
    let objects = fixture::synthetic(3000);
    let started = Instant::now();
    let g = ResourceGraph::new(objects);
    let indexed = started.elapsed();
    assert_eq!(g.len(), 3000);
    let members = all(&g);
    let options = LayoutOptions::default();
    let started = Instant::now();
    let laid = layout(&g, &members, &BTreeSet::new(), &options);
    let first = started.elapsed();
    let started = Instant::now();
    let again = layout(&g, &members, &BTreeSet::new(), &options);
    let second = started.elapsed();
    assert_eq!(laid, again, "deterministic");
    let selection = Selection::parse("+status:failed+").unwrap();
    let started = Instant::now();
    let failing = selection.select(&g);
    let selected = started.elapsed();
    assert!(!failing.is_empty());
    eprintln!(
        "synthetic 3000: index {indexed:?}, layout {first:?} then {second:?}, \
         {} nodes {} edges; `+status:failed+` {} nodes in {selected:?}",
        laid.nodes.len(),
        laid.edges.len(),
        failing.len()
    );
    // Nodes are not laid out by default.
    assert_eq!(laid.nodes.len(), 3000 - 8);
    check("synthetic_3000", &serialize(&g, &laid, Routes::Digest));
    let folded: BTreeSet<Cluster> = (0..4)
        .map(|t| Cluster::Namespace(format!("team-{t}")))
        .chain([app("team-5", "app-5"), app("team-7", "app-19")])
        .collect();
    let laid = layout(&g, &members, &folded, &options);
    check(
        "synthetic_3000_folded",
        &serialize(&g, &laid, Routes::Digest),
    );
}
