#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

//! The graph view's performance baseline: laying out and drawing a
//! deterministic cluster of about 3000 objects, compared with
//! `perf/graph_baseline.toml`. Ported from bdag's `tests/graph_perf.rs`.
//!
//! Two kinds of measure:
//!
//! * **Work** (deterministic, checked strictly): heap allocations and bytes
//!   allocated on this thread while laying out and while drawing a frame at
//!   each of several zooms, counted by a counting global allocator (this
//!   test binary only) and recorded per build profile, plus the size of
//!   what is laid out and drawn (nodes, edges, route points, painted
//!   cells). Allocations fail the check when they grow more than
//!   [`WORK_SLACK`]; the sizes must match exactly.
//! * **Time** (machine-dependent, checked loosely): wall time of the layout
//!   and the fastest of a few frames at each zoom, recorded per build
//!   profile on the machine that wrote the baseline. A measurement fails
//!   only when it is more than [`TIME_FACTOR`] times its baseline *and* at
//!   least [`TIME_FLOOR_MS`] slower, so a loaded machine or a slower CI
//!   runner does not fail it, while an order-of-magnitude regression does.
//!   Set `B9S_PERF_NO_TIMING=1` to skip the timing check.
//!
//! After an intended change (or on a new reference machine), run with
//! `B9S_UPDATE_PERF=1` to rewrite the baseline for the current profile,
//! and review the diff.

#[path = "../../graph/tests/fixture/mod.rs"]
mod fixture;

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use b9s_app::msg::Msg;
use b9s_app::source::{Feed, FeedStatus, FeedUpdate, GraphSnapshot, Snapshot};
use b9s_app::{App, Launch, render_to_text};
use b9s_kube::models::{ApiResource, Timestamp};
use bmux_keyboard::{KeyCode, KeyStroke, Modifiers};
use bmux_tui::event::Event;

/// Allocations may grow this much (as a fraction) before the check fails.
const WORK_SLACK: f64 = 0.10;
/// A time fails only beyond this multiple of its baseline...
const TIME_FACTOR: f64 = 10.0;
/// ...and this many milliseconds over it.
const TIME_FLOOR_MS: f64 = 500.0;
/// Objects in the cluster.
const OBJECTS: usize = 3000;
/// The terminal size drawn.
const SIZE: (u16, u16) = (200, 60);
/// Zooms drawn: density map, dots with lanes, pills, cards.
const ZOOMS: [(&str, f64); 4] = [("0.01", 0.01), ("0.1", 0.1), ("0.3", 0.3), ("1.0", 1.0)];
/// Frames timed per zoom (the fastest counts).
const FRAMES: usize = 3;

thread_local! {
    static ALLOCATIONS: Cell<u64> = const { Cell::new(0) };
    static BYTES: Cell<u64> = const { Cell::new(0) };
}

/// Counts allocations made on the current thread, then defers to the
/// system allocator.
struct Counting;

fn count(size: usize) {
    let _ = ALLOCATIONS.try_with(|c| c.set(c.get() + 1));
    let _ = BYTES.try_with(|c| c.set(c.get() + size as u64));
}

// SAFETY: every call forwards to `System` with the same arguments; the
// counters are const-initialized thread-locals without destructors, so
// touching them never allocates or re-enters the allocator.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count(layout.size());
        // SAFETY: the caller upholds `GlobalAlloc::alloc`'s contract.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        count(layout.size());
        // SAFETY: the caller upholds `GlobalAlloc::alloc_zeroed`'s contract.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: `ptr` came from this allocator, which is `System`.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        count(new_size);
        // SAFETY: the caller upholds `GlobalAlloc::realloc`'s contract.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

/// Allocations and bytes on this thread while `f` runs, with its result.
fn work<T>(f: impl FnOnce() -> T) -> (u64, u64, T) {
    let (a0, b0) = (ALLOCATIONS.with(Cell::get), BYTES.with(Cell::get));
    let out = f();
    let (a1, b1) = (ALLOCATIONS.with(Cell::get), BYTES.with(Cell::get));
    (a1 - a0, b1 - b0, out)
}

/// What one run measured.
#[derive(Debug, Default, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
struct Measures {
    /// Deterministic sizes of what was laid out and drawn.
    output: BTreeMap<String, u64>,
    /// Deterministic allocation counts and bytes, by build profile.
    work: BTreeMap<String, BTreeMap<String, u64>>,
    /// Milliseconds, by build profile.
    timing: BTreeMap<String, BTreeMap<String, f64>>,
}

fn baseline_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("perf")
        .join("graph_baseline.toml")
}

const fn profile() -> &'static str {
    if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    }
}

fn launch() -> Launch {
    let mut config = b9s_config::Config::default();
    config.context.insert(
        "staging".to_owned(),
        b9s_config::ContextSettings {
            namespace: Some("shop".to_owned()),
            ..b9s_config::ContextSettings::default()
        },
    );
    Launch {
        config,
        context: Some("staging".to_owned()),
        // Every namespace: the synthetic cluster spreads over twelve.
        namespace: None,
        ..Launch::default()
    }
}

fn resource(group: &str, kind: &str, plural: &str, namespaced: bool) -> ApiResource {
    ApiResource {
        group: group.to_owned(),
        version: "v1".to_owned(),
        kind: kind.to_owned(),
        plural: plural.to_owned(),
        singular: kind.to_ascii_lowercase(),
        short_names: Vec::new(),
        namespaced,
        verbs: vec!["get".to_owned(), "list".to_owned(), "watch".to_owned()],
        categories: Vec::new(),
    }
}

/// Connect `app` to a cluster that is never talked to.
fn connect(app: &mut App) {
    let config = b9s_kube::Kubeconfig::from_yaml(
        "apiVersion: v1
kind: Config
clusters:
- name: example
  cluster:
    server: https://example.com
contexts:
- name: staging
  context:
    cluster: example
    user: example
users:
- name: example
  user:
    token: not-a-real-token
",
        None,
    )
    .expect("kubeconfig");
    let client = b9s_kube::Client::from_kubeconfig(&config, "staging").expect("client");
    app.clock = Some(Timestamp::parse("2026-12-01T12:00:00Z").expect("timestamp"));
    let _ = app.connect();
    let generation = app.cluster.generation;
    let _ = app.on_message(Msg::Connected {
        generation,
        contexts: vec!["staging".to_owned()],
        result: Ok(Box::new(b9s_app::cluster::Connected {
            client,
            version: "v1.31.2".to_owned(),
            resources: vec![
                resource("", "Pod", "pods", true),
                resource("", "Service", "services", true),
                resource("", "ConfigMap", "configmaps", true),
                resource("", "Secret", "secrets", true),
                resource("", "PersistentVolumeClaim", "persistentvolumeclaims", true),
                resource("", "PersistentVolume", "persistentvolumes", false),
                resource("", "Node", "nodes", false),
                resource("apps", "Deployment", "deployments", true),
                resource("apps", "ReplicaSet", "replicasets", true),
                resource("networking.k8s.io", "Ingress", "ingresses", true),
                resource("storage.k8s.io", "StorageClass", "storageclasses", false),
            ],
        })),
    });
}

fn ms(d: Duration) -> f64 {
    (d.as_secs_f64() * 1000.0 * 100.0).round() / 100.0
}

/// Lay out and draw the graph, measuring everything.
fn measure() -> Measures {
    let mut m = Measures::default();
    let mut counts = BTreeMap::new();
    let mut app = App::new(launch());
    connect(&mut app);
    let shift_v = Event::Key(KeyStroke {
        key: KeyCode::Char('v'),
        modifiers: Modifiers {
            shift: true,
            ..Modifiers::NONE
        },
    });
    let _ = app.on_event(&shift_v);
    let identity = app
        .feeds
        .get(&Feed::Graph)
        .cloned()
        .expect("the graph's feed");
    let snapshot = GraphSnapshot::of(fixture::synthetic(OBJECTS));
    let update = Msg::Feed(Box::new(FeedUpdate {
        feed: Feed::Graph,
        identity,
        status: FeedStatus::Live,
        snapshot: Some(Snapshot::Graph(snapshot)),
        at: app.now(),
    }));
    // The graph's arrival lays it out (inline: no runtime here).
    let start = Instant::now();
    let (allocs, bytes, _) = work(|| app.on_message(update));
    let layout_time = start.elapsed();
    let layout = app.resources.graph.layout.clone().expect("laid out");
    counts.insert("layout_allocations".to_owned(), allocs);
    counts.insert("layout_bytes".to_owned(), bytes);
    m.output
        .insert("nodes".to_owned(), layout.nodes.len() as u64);
    m.output
        .insert("edges".to_owned(), layout.edges.len() as u64);
    m.output.insert(
        "route_points".to_owned(),
        layout.edges.iter().map(|e| e.points.len() as u64).sum(),
    );
    m.output
        .insert("regions".to_owned(), layout.regions.len() as u64);
    let mut timing = BTreeMap::new();
    timing.insert("layout".to_owned(), ms(layout_time));
    // The first frame frames the graph.
    let _ = render_to_text(&mut app, SIZE.0, SIZE.1);
    let middle = (
        f64::midpoint(layout.bounds.min_x, layout.bounds.max_x),
        f64::midpoint(layout.bounds.min_y, layout.bounds.max_y),
    );
    for (name, zoom) in ZOOMS {
        let view = &mut app.resources.graph;
        view.plane
            .set_target(bmux_tui_components::plane::PlaneCamera {
                x: middle.0,
                y: middle.1,
                zoom,
            });
        view.plane.settle();
        let (allocs, bytes, rows) = work(|| render_to_text(&mut app, SIZE.0, SIZE.1));
        counts.insert(format!("frame_{name}_allocations"), allocs);
        counts.insert(format!("frame_{name}_bytes"), bytes);
        let painted = rows
            .iter()
            .flat_map(|r| r.chars())
            .filter(|c| *c != ' ')
            .count();
        m.output
            .insert(format!("frame_{name}_painted_cells"), painted as u64);
        let fastest = (0..FRAMES)
            .map(|_| {
                let start = Instant::now();
                let _ = render_to_text(&mut app, SIZE.0, SIZE.1);
                start.elapsed()
            })
            .min()
            .unwrap_or_default();
        timing.insert(format!("frame_{name}"), ms(fastest));
    }
    m.work.insert(profile().to_owned(), counts);
    m.timing.insert(profile().to_owned(), timing);
    m
}

/// Align each table's `=` signs, as `taplo fmt` does (`align_entries`).
fn align(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < lines.len() {
        let end = (i..lines.len())
            .find(|j| !lines[*j].contains(" = "))
            .unwrap_or(lines.len());
        if end == i {
            out.push_str(lines[i]);
            out.push('\n');
            i += 1;
            continue;
        }
        let entries: Vec<(&str, &str)> = lines[i..end]
            .iter()
            .filter_map(|l| l.split_once(" = "))
            .collect();
        let width = entries
            .iter()
            .map(|(k, _)| k.chars().count())
            .max()
            .unwrap_or(0);
        for (k, v) in entries {
            let _ = writeln!(out, "{k:<width$} = {v}");
        }
        i = end;
    }
    out
}

const HEADER: &str = "\
# The graph view's performance baseline (packages/app/tests/graph_perf.rs):
# a deterministic cluster of 3000 objects laid out and drawn at 200x60.
#
# [output] and [work.<profile>] are deterministic: what is laid out and
# drawn must match exactly, and allocations may grow at most 10%.
# [timing.<profile>] is wall time in milliseconds on the machine that wrote
# it (an Apple silicon laptop); a time fails only beyond 10x its baseline and
# 500 ms over. A profile without numbers here is not checked.
# Rewrite with B9S_UPDATE_PERF=1 after an intended change.

";

#[test]
fn graph_layout_and_frames_stay_within_the_baseline() {
    let now = measure();
    let path = baseline_path();
    let saved: Option<Measures> = std::fs::read_to_string(&path)
        .ok()
        .map(|text| toml::from_str(&text).expect("a readable baseline"));
    if std::env::var_os("B9S_UPDATE_PERF").is_some() {
        // Keep the other profile's numbers.
        let mut next = now;
        if let Some(saved) = saved {
            for (profile, counts) in saved.work {
                next.work.entry(profile).or_insert(counts);
            }
            for (profile, times) in saved.timing {
                next.timing.entry(profile).or_insert(times);
            }
        }
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let text = align(&toml::to_string(&next).unwrap());
        std::fs::write(&path, format!("{HEADER}{text}")).unwrap();
        return;
    }
    let saved = saved.unwrap_or_else(|| {
        panic!(
            "no baseline {}: run with B9S_UPDATE_PERF=1 to create it\n{now:#?}",
            path.display()
        )
    });
    let mut failures = Vec::new();
    if now.output != saved.output {
        failures.push(format!(
            "what is laid out and drawn changed:\n  was {:?}\n  now {:?}",
            saved.output, now.output
        ));
    }
    let empty = BTreeMap::new();
    let counts = now.work.get(profile()).unwrap_or(&empty);
    for (name, was) in saved.work.get(profile()).unwrap_or(&empty) {
        let is = counts.get(name).copied().unwrap_or_default();
        #[allow(clippy::cast_precision_loss)] // counts far below 2^52
        let limit = (*was as f64) * (1.0 + WORK_SLACK);
        #[allow(clippy::cast_precision_loss)] // counts far below 2^52
        if is as f64 > limit {
            failures.push(format!(
                "{name}: {is}, baseline {was} (+{WORK_SLACK} allowed)"
            ));
        }
    }
    let timing_off = std::env::var_os("B9S_PERF_NO_TIMING").is_some();
    if let (false, Some(was), Some(is)) = (
        timing_off,
        saved.timing.get(profile()),
        now.timing.get(profile()),
    ) {
        for (name, was) in was {
            let is = is.get(name).copied().unwrap_or_default();
            if is > was * TIME_FACTOR && is - was > TIME_FLOOR_MS {
                failures.push(format!(
                    "{name}: {is} ms, baseline {was} ms ({profile} build)",
                    profile = profile()
                ));
            }
        }
    }
    println!("measured: {now:#?}");
    assert!(
        failures.is_empty(),
        "the graph view got slower (B9S_UPDATE_PERF=1 rewrites the baseline after an intended change):\n{}",
        failures.join("\n")
    );
}
