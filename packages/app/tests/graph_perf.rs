#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

//! The graph view's performance baseline: laying out and drawing a
//! deterministic cluster of about 3000 objects, compared with
//! `perf/graph_baseline.toml`. Ported from bdag's `tests/graph_perf.rs`.
//!
//! Work (allocations while laying out and drawing a frame at each of
//! several zooms, and the size of what is laid out and drawn) is checked
//! strictly, time loosely; see `support/perf.rs`. Set
//! `B9S_PERF_NO_TIMING=1` to skip the timing check.
//!
//! After an intended change (or on a new reference machine), run with
//! `B9S_UPDATE_PERF=1` to rewrite the baseline for the current profile,
//! and review the diff.

#[path = "support/cluster.rs"]
mod cluster;
#[path = "../../graph/tests/fixture/mod.rs"]
mod fixture;
#[path = "support/perf.rs"]
mod perf;

use std::collections::BTreeMap;
use std::time::Instant;

use b9s_app::msg::Msg;
use b9s_app::source::{Feed, FeedStatus, FeedUpdate, GraphSnapshot, Snapshot};
use b9s_app::{App, render_to_text};
use bmux_keyboard::{KeyCode, KeyStroke, Modifiers};
use bmux_tui::event::Event;
use cluster::{connect, launch};
use perf::{Measures, ms, profile, work};

/// Objects in the cluster.
const OBJECTS: usize = 3000;
/// The terminal size drawn.
const SIZE: (u16, u16) = (200, 60);
/// Zooms drawn: density map, dots with lanes, pills, cards.
const ZOOMS: [(&str, f64); 4] = [("0.01", 0.01), ("0.1", 0.1), ("0.3", 0.3), ("1.0", 1.0)];
/// Frames timed per zoom (the fastest counts).
const FRAMES: usize = 3;

/// Lay out and draw the graph, measuring everything.
fn measure() -> Measures {
    let mut m = Measures::default();
    let mut counts = BTreeMap::new();
    let mut app = App::new(launch());
    // The same frames with or without the assistant built in.
    app.assistant.status = b9s_app::assistant::Status::Off("perf".to_owned());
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
        sign_in: None,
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
    perf::check("graph_baseline.toml", HEADER, "the graph view", measure());
}
