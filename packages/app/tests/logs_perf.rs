#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

//! The logs' performance baseline: 50 000 mixed lines (JSON, klog, logfmt,
//! plain, some long) arriving in batches, a frame at 200x60 with soft
//! wrapping, typing a query, and scrolling back through the wrapped lines,
//! compared with `perf/logs_baseline.toml`.
//!
//! Each line is read once as it arrives; frames and scrolling only lay
//! out the lines they show (the allocation counts would grow with the
//! buffer otherwise). Work is checked strictly, time loosely; see
//! `support/perf.rs`. `B9S_PERF_NO_TIMING=1` skips the timing check;
//! `B9S_UPDATE_PERF=1` rewrites the baseline after an intended change.

#[path = "support/cluster.rs"]
mod cluster;
#[path = "support/perf.rs"]
mod perf;

use std::collections::BTreeMap;
use std::time::Instant;

use b9s_app::msg::Msg;
use b9s_app::source::{Feed, FeedStatus, FeedUpdate, Snapshot};
use b9s_app::streams::{LogEvent, PodInfo};
use b9s_app::{App, render_to_text};
use b9s_kube::LogLine;
use b9s_kube::models::{Object, Table, TableColumn, TableRow, Timestamp};
use bmux_keyboard::{KeyCode, KeyStroke, Modifiers};
use bmux_tui::event::Event;
use cluster::{connect, launch};
use perf::{Measures, ms, profile, work};
use serde_json::json;

/// Lines that arrive.
const LINES: usize = 50_000;
/// Lines per batch.
const BATCH: usize = 500;
/// The terminal size drawn.
const SIZE: (u16, u16) = (200, 60);
/// Frames timed (the fastest counts).
const FRAMES: usize = 3;
/// What is typed into the query, a key at a time.
const TYPED: &str = "level:warn timeout";
/// Pages scrolled back.
const PAGES: usize = 20;

/// One pod, selected, whose logs are opened.
fn table() -> Table {
    let object = Object::new(json!({
        "apiVersion": "v1",
        "kind": "Pod",
        "metadata": {"name": "web-7d9f-abcde", "namespace": "shop", "uid": "uid-1",
                     "labels": {"app": "web"}},
        "spec": {"containers": [{"name": "web", "image": "example.com/web:1"}]},
        "status": {"phase": "Running"},
    }));
    Table {
        column_definitions: vec![TableColumn {
            name: "Name".to_owned(),
            type_: "string".to_owned(),
            ..TableColumn::default()
        }],
        rows: vec![TableRow {
            cells: vec![json!("web-7d9f-abcde")],
            object: Some(object),
        }],
        metadata: json!({"resourceVersion": "1"}),
    }
}

/// The `i`th line: a deterministic mix of formats and lengths.
fn line(i: usize) -> String {
    let long = "x".repeat(40 + i % 200);
    match i % 10 {
        0..=3 => format!(
            r#"{{"time":"2026-12-01T12:00:00Z","level":"info","msg":"request served","route":"/api/item/{}","status":200,"ms":{}}}"#,
            i % 97,
            i % 300
        ),
        4 => format!(
            r#"{{"time":"2026-12-01T12:00:00Z","level":"warn","msg":"slow upstream, timeout soon","route":"/api/pay","ms":{},"ctx":{{"user":"u-{}"}}}}"#,
            900 + i % 100,
            i % 50
        ),
        5 => format!(
            "I1201 12:00:00.000001       1 server.go:{}] synced {} objects",
            i % 400,
            i % 1000
        ),
        6 => format!(
            "E1201 12:00:00.000001       1 reflector.go:150] watch ended: timeout after {}s",
            i % 60
        ),
        7 => format!(
            r#"level=debug ts=2026-12-01T12:00:00Z msg="cache lookup" key=cart:{} hit=true"#,
            i % 500
        ),
        8 => format!("plain line {i} without a format"),
        _ => format!("a long plain line {i} {long} with words to wrap at the end"),
    }
}

const fn key(code: KeyCode) -> Event {
    Event::Key(KeyStroke {
        key: code,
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

/// Draw a frame, counting its work and timing the fastest of a few.
fn frame(
    app: &mut App,
    name: &str,
    m: &mut Measures,
    counts: &mut BTreeMap<String, u64>,
    timing: &mut BTreeMap<String, f64>,
) {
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
}

#[allow(clippy::too_many_lines)] // one scenario, measured step by step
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
    let _ = app.on_message(Msg::Feed(Box::new(FeedUpdate {
        feed: Feed::Table,
        identity,
        status: FeedStatus::Live,
        snapshot: Some(Snapshot::Table(table())),
        at: app.now(),
        sign_in: None,
    })));
    let _ = app.on_event(&key(KeyCode::Char('l')));
    let stream = app.logs.as_ref().expect("the Logs tab").stream;
    let _ = app.on_message(Msg::LogsResolved {
        stream,
        result: Ok(vec![PodInfo {
            namespace: "shop".to_owned(),
            name: "web-7d9f-abcde".to_owned(),
            containers: vec!["web".to_owned()],
            ..PodInfo::default()
        }]),
    });
    // Maximize the detail: the logs get the whole width.
    let _ = render_to_text(&mut app, SIZE.0, SIZE.1);
    let _ = app.on_event(&Event::Key(KeyStroke {
        key: KeyCode::Char('w'),
        modifiers: Modifiers {
            ctrl: true,
            ..Modifiers::NONE
        },
    }));
    let _ = app.on_event(&key(KeyCode::Char('o')));
    let stream = app.logs.as_ref().expect("the Logs tab").stream;
    let batches: Vec<Vec<(usize, LogLine)>> = (0..LINES / BATCH)
        .map(|b| {
            (b * BATCH..(b + 1) * BATCH)
                .map(|i| {
                    (
                        0,
                        LogLine {
                            text: line(i),
                            timestamp: Some(Timestamp::from_unix(
                                1_796_126_400 + i64::try_from(i).unwrap_or(0),
                            )),
                            truncated: false,
                        },
                    )
                })
                .collect()
        })
        .collect();
    let start = Instant::now();
    let (allocs, bytes, ()) = work(|| {
        for batch in batches {
            let _ = app.on_message(Msg::Logs {
                stream,
                event: LogEvent::Lines(batch),
            });
        }
    });
    timing.insert("arrival".to_owned(), ms(start.elapsed()));
    counts.insert("arrival_allocations".to_owned(), allocs);
    counts.insert("arrival_bytes".to_owned(), bytes);
    let view = app.logs.as_ref().expect("the logs");
    m.output.insert("lines".to_owned(), view.lines.len() as u64);
    m.output.insert(
        "warnings_and_errors".to_owned(),
        (view.count(b9s_logs::Level::Warn) + view.count(b9s_logs::Level::Error)) as u64,
    );

    frame(&mut app, "following", &mut m, &mut counts, &mut timing);

    // Type the query a key at a time (each key parses it and tests every
    // line once).
    let _ = app.on_event(&key(KeyCode::Char('/')));
    let start = Instant::now();
    let (allocs, bytes, ()) = work(|| {
        for c in TYPED.chars() {
            let code = if c == ' ' {
                KeyCode::Space
            } else {
                KeyCode::Char(c)
            };
            let _ = app.on_event(&key(code));
        }
    });
    timing.insert("query_typing".to_owned(), ms(start.elapsed()));
    counts.insert("query_typing_allocations".to_owned(), allocs);
    counts.insert("query_typing_bytes".to_owned(), bytes);
    let _ = app.on_event(&key(KeyCode::Enter));
    m.output.insert(
        "matches".to_owned(),
        app.logs.as_ref().expect("the logs").matches.hits.len() as u64,
    );
    frame(&mut app, "query", &mut m, &mut counts, &mut timing);

    // Scroll back a page at a time, drawing each (wrapped rows).
    let start = Instant::now();
    let (allocs, bytes, ()) = work(|| {
        for _ in 0..PAGES {
            let _ = app.on_event(&key(KeyCode::PageUp));
            let _ = render_to_text(&mut app, SIZE.0, SIZE.1);
        }
    });
    timing.insert("scrolling".to_owned(), ms(start.elapsed()));
    counts.insert("scrolling_allocations".to_owned(), allocs);
    counts.insert("scrolling_bytes".to_owned(), bytes);
    let view = app.logs.as_ref().expect("the logs");
    m.output.insert(
        "scrolled_to".to_owned(),
        view.drawn.top.map_or(0, |(seq, _)| seq),
    );
    // Only the matching lines.
    let _ = app.on_event(&key(KeyCode::Char('m')));
    frame(&mut app, "only_matching", &mut m, &mut counts, &mut timing);
    m.work.insert(profile().to_owned(), counts);
    m.timing.insert(profile().to_owned(), timing);
    m
}

const HEADER: &str = "\
# The logs' performance baseline (packages/app/tests/logs_perf.rs): 50 000
# mixed lines (JSON, klog, logfmt, plain, long) arriving in 100 batches,
# each read once; a frame at 200x60 wrapped softly; typing an 18-key query
# (each key tests every line); scrolling back 20 pages with a frame each;
# and a frame of only the matching lines.
#
# [output] and [work.<profile>] are deterministic: what is shown must match
# exactly, and allocations may grow at most 10%. [timing.<profile>] is wall
# time in milliseconds on the machine that wrote it (an Apple silicon
# laptop); a time fails only beyond 10x its baseline and 500 ms over.
# Rewrite with B9S_UPDATE_PERF=1 after an intended change.

";

#[test]
fn logs_arrival_frames_queries_and_scrolling_stay_within_the_baseline() {
    perf::check("logs_baseline.toml", HEADER, "the logs", measure());
}
