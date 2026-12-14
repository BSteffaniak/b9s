#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

//! The resource table's performance baseline: 5000 pods arriving as the
//! reflector's snapshot, then a frame at 200x60, typing a filter, and
//! sorting, compared with `perf/table_baseline.toml`.
//!
//! Work (allocations, and what is shown) is checked strictly, time
//! loosely; see `support/perf.rs`. Set `B9S_PERF_NO_TIMING=1` to skip the
//! timing check; `B9S_UPDATE_PERF=1` rewrites the baseline for the current
//! profile after an intended change.

#[path = "support/cluster.rs"]
mod cluster;
#[path = "support/perf.rs"]
mod perf;

use std::collections::BTreeMap;
use std::time::Instant;

use b9s_app::msg::Msg;
use b9s_app::source::{Feed, FeedStatus, FeedUpdate, Snapshot};
use b9s_app::{App, render_to_text};
use b9s_kube::models::{Object, Table, TableColumn, TableRow};
use bmux_keyboard::{KeyCode, KeyStroke, Modifiers};
use bmux_tui::event::Event;
use cluster::{connect, launch};
use perf::{Measures, ms, profile, work};
use serde_json::json;

/// Pods in the table.
const PODS: usize = 5000;
/// The terminal size drawn.
const SIZE: (u16, u16) = (200, 60);
/// Frames timed (the fastest counts).
const FRAMES: usize = 3;
/// What is typed into the filter, a key at a time.
const TYPED: &str = "web-1 status:running";

/// A deterministic pod table: `kubectl get pods -A` with whole objects.
fn table() -> Table {
    let column = |name: &str, priority: i32| TableColumn {
        name: name.to_owned(),
        type_: "string".to_owned(),
        priority,
        ..TableColumn::default()
    };
    let columns = vec![
        column("Name", 0),
        column("Ready", 0),
        column("Status", 0),
        column("Restarts", 0),
        column("Age", 0),
        column("IP", 1),
        column("Node", 1),
        column("Nominated Node", 1),
        column("Readiness Gates", 1),
    ];
    let apps = ["web", "api", "cart", "search", "billing", "auth", "mail"];
    let statuses = [
        "Running",
        "Running",
        "Running",
        "Pending",
        "CrashLoopBackOff",
    ];
    let rows = (0..PODS)
        .map(|i| {
            let app = apps[i % apps.len()];
            let namespace = format!("team-{:02}", i % 12);
            let name = format!("{app}-{i}-7d9f8c6b5-{:05x}", i * 7919 % 0xfffff);
            let status = statuses[i % statuses.len()];
            let restarts = if status == "CrashLoopBackOff" { i % 40 } else { 0 };
            let node = format!("node-{}", i % 40);
            let object = Object::new(json!({
                "apiVersion": "v1",
                "kind": "Pod",
                "metadata": {
                    "name": name,
                    "namespace": namespace,
                    "uid": format!("uid-{i}"),
                    "creationTimestamp": format!("2026-11-{:02}T{:02}:00:00Z", 1 + i % 28, i % 24),
                    "labels": {"app": app, "pod-template-hash": "7d9f8c6b5", "tier": if i % 2 == 0 { "front" } else { "back" }},
                },
                "spec": {
                    "nodeName": node,
                    "containers": [{"name": app, "image": format!("example.com/{app}:1.{}", i % 9),
                        "resources": {"requests": {"cpu": "100m", "memory": "128Mi"},
                                      "limits": {"cpu": "500m", "memory": "256Mi"}}}],
                },
                "status": {"phase": if status == "Pending" { "Pending" } else { "Running" }},
            }));
            TableRow {
                cells: vec![
                    json!(name),
                    json!(if status == "Running" { "1/1" } else { "0/1" }),
                    json!(status),
                    json!(restarts),
                    json!(format!("{}d", 1 + i % 28)),
                    json!(format!("10.0.{}.{}", i / 250, i % 250)),
                    json!(node),
                    json!("<none>"),
                    json!("<none>"),
                ],
                object: Some(object),
            }
        })
        .collect();
    Table {
        column_definitions: columns,
        rows,
        metadata: json!({"resourceVersion": "1"}),
    }
}

const fn key(c: char) -> Event {
    Event::Key(KeyStroke {
        key: if c == ' ' {
            KeyCode::Space
        } else {
            KeyCode::Char(c)
        },
        modifiers: Modifiers::NONE,
    })
}

/// Painted (non-blank) cells of a frame.
fn painted(rows: &[String]) -> u64 {
    rows.iter()
        .flat_map(|r| r.chars())
        .filter(|c| *c != ' ')
        .count() as u64
}

/// Receive the table, draw it, filter it, sort it, measuring everything.
fn measure() -> Measures {
    let mut m = Measures::default();
    let mut counts = BTreeMap::new();
    let mut timing = BTreeMap::new();
    let mut app = App::new(launch());
    // The same frames with or without the assistant built in.
    app.assistant.status = b9s_app::assistant::Status::Off("perf".to_owned());
    connect(&mut app);
    let identity = app
        .feeds
        .get(&Feed::Table)
        .cloned()
        .expect("the table's feed");
    let update = Msg::Feed(Box::new(FeedUpdate {
        feed: Feed::Table,
        identity,
        status: FeedStatus::Live,
        snapshot: Some(Snapshot::Table(table())),
        at: app.now(),
        sign_in: None,
    }));
    let start = Instant::now();
    let (allocs, bytes, _) = work(|| app.on_message(update));
    timing.insert("snapshot".to_owned(), ms(start.elapsed()));
    counts.insert("snapshot_allocations".to_owned(), allocs);
    counts.insert("snapshot_bytes".to_owned(), bytes);
    m.output
        .insert("rows".to_owned(), app.resources.visible.len() as u64);

    let mut frame =
        |app: &mut App, name: &str, m: &mut Measures, counts: &mut BTreeMap<String, u64>| {
            let (allocs, bytes, rows) = work(|| render_to_text(app, SIZE.0, SIZE.1));
            counts.insert(format!("frame_{name}_allocations"), allocs);
            counts.insert(format!("frame_{name}_bytes"), bytes);
            m.output
                .insert(format!("frame_{name}_painted_cells"), painted(&rows));
            let fastest = (0..FRAMES)
                .map(|_| {
                    let start = Instant::now();
                    let _ = render_to_text(app, SIZE.0, SIZE.1);
                    start.elapsed()
                })
                .min()
                .unwrap_or_default();
            timing.insert(format!("frame_{name}"), ms(fastest));
        };
    frame(&mut app, "all", &mut m, &mut counts);
    // Again, with nothing changed (what every tick's redraw costs).
    let (allocs, bytes, _) = work(|| render_to_text(&mut app, SIZE.0, SIZE.1));
    counts.insert("frame_steady_allocations".to_owned(), allocs);
    counts.insert("frame_steady_bytes".to_owned(), bytes);

    // Type the filter a key at a time (each key filters again).
    let _ = app.on_event(&key('/'));
    let start = Instant::now();
    let (allocs, bytes, ()) = work(|| {
        for c in TYPED.chars() {
            let _ = app.on_event(&key(c));
        }
    });
    let typing = ms(start.elapsed());
    counts.insert("filter_typing_allocations".to_owned(), allocs);
    counts.insert("filter_typing_bytes".to_owned(), bytes);
    m.output.insert(
        "rows_filtered".to_owned(),
        app.resources.visible.len() as u64,
    );
    let _ = app.on_event(&Event::Key(KeyStroke {
        key: KeyCode::Escape,
        modifiers: Modifiers::NONE,
    }));
    m.output.insert(
        "rows_after_escape".to_owned(),
        app.resources.visible.len() as u64,
    );

    // Sort every row by restarts, then by name.
    let start = Instant::now();
    let (allocs, bytes, _) = work(|| {
        let _ = app.sort_by("Restarts", Some(true));
        app.sort_by("Name", Some(false))
    });
    let sorting = ms(start.elapsed());
    counts.insert("sort_allocations".to_owned(), allocs);
    counts.insert("sort_bytes".to_owned(), bytes);
    frame(&mut app, "sorted", &mut m, &mut counts);
    timing.insert("filter_typing".to_owned(), typing);
    timing.insert("sort".to_owned(), sorting);
    m.work.insert(profile().to_owned(), counts);
    m.timing.insert(profile().to_owned(), timing);
    m
}

const HEADER: &str = "\
# The resource table's performance baseline (packages/app/tests/table_perf.rs):
# 5000 pods (every namespace) arriving as one snapshot, a frame at 200x60
# (and one more with nothing changed), typing a 20-key filter, sorting
# twice, and a frame of the sorted table.
#
# [output] and [work.<profile>] are deterministic: what is shown must match
# exactly, and allocations may grow at most 10%. [timing.<profile>] is wall
# time in milliseconds on the machine that wrote it (an Apple silicon
# laptop); a time fails only beyond 10x its baseline and 500 ms over.
# Rewrite with B9S_UPDATE_PERF=1 after an intended change.

";

#[test]
fn table_snapshot_frames_filtering_and_sorting_stay_within_the_baseline() {
    perf::check(
        "table_baseline.toml",
        HEADER,
        "the resource table",
        measure(),
    );
}
