//! Logs, shells and port-forwards driven with messages (no cluster): the
//! runtime's side is played by sending what its subscriptions would send,
//! with fake [`ShellIo`] and [`ForwardHandle`]s.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use b9s_kube::models::{Object, Table, TableRow, Timestamp};
use b9s_kube::{LogLine, PortForwardStats};
use bmux_keyboard::{KeyCode, KeyStroke, Modifiers};
use bmux_tui::event::Event;
use serde_json::json;

use crate::fixtures::{feed, live};
use crate::forwards::ForwardState;
use crate::logs::{LogStatus, RESTARTED};
use crate::msg::Msg;
use crate::shell::SessionState;
use crate::source::{Feed, Snapshot};
use crate::state::{App, DetailTab, Focus, Launch, Modal, Screen};
use crate::streams::{ForwardHandle, LogEvent, PodInfo, SessionKind, ShellEvent, ShellIo, Started};
use crate::tests::{app, ch, ctrl, key, launch, screen};

// Wide enough that the detail (its default share) fits a stream's status line.
pub const W: u16 = 160;
pub const H: u16 = 36;

fn press(app: &mut App, event: &Event) {
    let _ = app.on_event(event);
}

fn typed(app: &mut App, text: &str) {
    for c in text.chars() {
        press(app, &ch(c));
    }
}

/// A shell's input that records what it was asked to do.
#[derive(Debug, Default)]
pub struct FakeIo {
    pub log: Mutex<Vec<String>>,
}

impl FakeIo {
    pub fn take(&self) -> Vec<String> {
        std::mem::take(&mut *self.log.lock().unwrap())
    }
}

impl ShellIo for FakeIo {
    fn write(&self, bytes: &[u8]) -> Result<(), String> {
        self.log.lock().unwrap().push(format!(
            "write {}",
            String::from_utf8_lossy(bytes).escape_debug()
        ));
        Ok(())
    }

    fn resize(&self, cols: u16, rows: u16) {
        self.log
            .lock()
            .unwrap()
            .push(format!("resize {cols}x{rows}"));
    }

    fn close(&self) {
        self.log.lock().unwrap().push("close".to_owned());
    }
}

/// A forward that listens nowhere, with traffic as given.
#[derive(Debug)]
pub struct FakeForward {
    pub addr: SocketAddr,
    pub stopped: AtomicBool,
    pub stats: PortForwardStats,
}

impl ForwardHandle for FakeForward {
    fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    fn stats(&self) -> PortForwardStats {
        self.stats.clone()
    }

    fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
    }

    fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }
}

/// Live pods with `web-7d9f-abcde` selected and fetched whole.
pub fn on_web_pod(app: &mut App) {
    live(app);
    let _ = screen(app, W, H);
    press(app, &ch('j'));
    let _ = app.on_message(Msg::Object {
        key: "uid-web-7d9f-abcde".to_owned(),
        result: Ok(Box::new(crate::fixtures::web_pod())),
    });
}

fn pod(name: &str, containers: &[&str]) -> PodInfo {
    PodInfo {
        namespace: "shop".to_owned(),
        name: name.to_owned(),
        containers: containers.iter().map(|c| (*c).to_owned()).collect(),
        ..PodInfo::default()
    }
}

fn lines(texts: &[&str]) -> Vec<(usize, LogLine)> {
    texts
        .iter()
        .enumerate()
        .map(|(i, t)| {
            (
                i % 2,
                LogLine {
                    text: (*t).to_owned(),
                    timestamp: Some(Timestamp::from_unix(
                        1_796_126_400 + i64::try_from(i).unwrap(),
                    )),
                    truncated: false,
                },
            )
        })
        .collect()
}

fn stream(app: &App) -> u64 {
    app.logs.as_ref().expect("logs open").stream
}

/// Open logs on the selected pod and resolve it to `pods`.
pub fn open_logs(app: &mut App, pods: Vec<PodInfo>) {
    press(app, &ch('l'));
    let id = stream(app);
    let _ = app.on_message(Msg::LogsResolved {
        stream: id,
        result: Ok(pods),
    });
}

fn send_lines(app: &mut App, batch: Vec<(usize, LogLine)>) {
    let id = stream(app);
    let _ = app.on_message(Msg::Logs {
        stream: id,
        event: LogEvent::Lines(batch),
    });
}

// -- Logs -----------------------------------------------------------------

#[test]
fn logs_open_on_a_pod_and_stream() {
    let mut app = app("staging");
    on_web_pod(&mut app);
    press(&mut app, &ch('l'));
    let view = app.logs.as_ref().expect("the Logs tab opens at once");
    assert_eq!(view.status, LogStatus::Resolving);
    assert_eq!(view.title, "pod/web-7d9f-abcde");
    // In the detail pane, its Logs tab: the Logs keys.
    assert_eq!(app.focus, Focus::Detail);
    assert_eq!(app.resources.detail.tab, DetailTab::Logs);
    assert_eq!(app.keys_focus(), Focus::Logs);
    assert_eq!(app.scopes()[1], crate::keymap::Scope::Logs);
    let id = stream(&app);
    let _ = app.on_message(Msg::LogsResolved {
        stream: id,
        result: Ok(vec![pod("web-7d9f-abcde", &["web"])]),
    });
    let view = app.logs.as_ref().unwrap();
    assert_eq!(view.status, LogStatus::Connecting);
    assert!(view.sources.is_empty(), "one source: no prefix");
    send_lines(&mut app, lines(&["GET / 200", "GET /health 200"]));
    let text = screen(&mut app, W, H);
    assert!(text.contains("GET /health 200"), "{text}");
    assert!(text.contains("≡ web-7d9f-abcde · following"), "{text}");
    // Beside the detail's other tabs; no pane of its own.
    assert!(text.contains("Describe"), "{text}");
    assert!(!text.contains("▤ Logs ·"), "{text}");
    // Old stream ids are dropped.
    let _ = app.on_message(Msg::Logs {
        stream: id + 100,
        event: LogEvent::Lines(lines(&["stale"])),
    });
    assert!(!screen(&mut app, W, H).contains("stale"));
}

#[test]
fn the_buffer_keeps_the_configured_lines() {
    let mut config = crate::tests::test_config();
    config.ui.log_lines = 150;
    let mut app = App::new(Launch {
        config,
        context: Some("staging".to_owned()),
        ..Launch::default()
    });
    on_web_pod(&mut app);
    open_logs(&mut app, vec![pod("web-7d9f-abcde", &["web"])]);
    let many: Vec<String> = (0..400).map(|i| format!("line {i}")).collect();
    let refs: Vec<&str> = many.iter().map(String::as_str).collect();
    send_lines(&mut app, lines(&refs));
    let view = app.logs.as_ref().unwrap();
    assert_eq!(view.lines.len(), 150);
    assert_eq!(view.dropped, 250);
    let text = screen(&mut app, W, H);
    assert!(
        text.contains("line 399"),
        "following shows the newest\n{text}"
    );
    assert!(text.contains("250 dropped"), "{text}");
}

#[test]
fn scrolling_up_pauses_follow_and_the_end_resumes_it() {
    let mut app = app("staging");
    on_web_pod(&mut app);
    open_logs(&mut app, vec![pod("web-7d9f-abcde", &["web"])]);
    let many: Vec<String> = (0..100).map(|i| format!("line {i}")).collect();
    let refs: Vec<&str> = many.iter().map(String::as_str).collect();
    send_lines(&mut app, lines(&refs));
    let _ = screen(&mut app, W, H);
    press(&mut app, &ch('k'));
    press(&mut app, &ch('k'));
    assert!(!app.logs.as_ref().unwrap().follow, "scrolling up pauses");
    let text = screen(&mut app, W, H);
    assert!(!text.contains("line 99"), "{text}");
    assert!(text.contains("paused"), "{text}");
    // New lines don't move a paused view.
    send_lines(&mut app, lines(&["fresh"]));
    assert!(!screen(&mut app, W, H).contains("fresh"));
    press(&mut app, &ch('G'));
    assert!(app.logs.as_ref().unwrap().follow, "the end follows again");
    assert!(screen(&mut app, W, H).contains("fresh"));
    // f toggles it too.
    press(&mut app, &ch('f'));
    assert!(!app.logs.as_ref().unwrap().follow);
}

#[test]
fn search_highlights_steps_and_filters() {
    let mut app = app("staging");
    on_web_pod(&mut app);
    open_logs(&mut app, vec![pod("web-7d9f-abcde", &["web"])]);
    let mut texts: Vec<String> = (0..60).map(|i| format!("ok {i}")).collect();
    texts[10] = "ERROR db timeout".to_owned();
    texts[40] = "error cache miss".to_owned();
    let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
    send_lines(&mut app, lines(&refs));
    let _ = screen(&mut app, W, H);
    press(&mut app, &ch('/'));
    assert!(app.log_searching());
    typed(&mut app, "error");
    press(&mut app, &key(KeyCode::Enter));
    assert!(!app.log_searching());
    let text = screen(&mut app, W, H);
    assert!(text.contains("2 matches"), "{text}");
    press(&mut app, &ch('n'));
    let view = app.logs.as_ref().unwrap();
    let first = view.current.expect("a match");
    assert!(!view.follow);
    assert!(
        view.lines
            .iter()
            .any(|e| e.seq == first && e.text.starts_with("ERROR"))
    );
    press(&mut app, &ch('n'));
    let second = app.logs.as_ref().unwrap().current.unwrap();
    assert!(second > first);
    press(&mut app, &ch('N'));
    assert_eq!(app.logs.as_ref().unwrap().current, Some(first));
    press(&mut app, &ch('m'));
    assert_eq!(app.logs.as_ref().unwrap().visible().len(), 2);
    let text = screen(&mut app, W, H);
    assert!(!text.contains("ok 12"), "{text}");
    assert!(text.contains("only matching"), "{text}");
}

#[test]
fn a_stream_that_ends_reconnects_below_a_divider() {
    let mut app = app("staging");
    on_web_pod(&mut app);
    open_logs(&mut app, vec![pod("web-7d9f-abcde", &["web"])]);
    send_lines(&mut app, lines(&["before the restart"]));
    let id = stream(&app);
    let _ = app.on_message(Msg::Logs {
        stream: id,
        event: LogEvent::Ended,
    });
    assert!(matches!(
        app.logs.as_ref().unwrap().status,
        LogStatus::Reconnecting(_)
    ));
    assert!(screen(&mut app, W, H).contains("reconnecting"));
    let _ = app.on_message(Msg::LogsReconnect { stream: id });
    let _ = app.on_message(Msg::LogsResolved {
        stream: id,
        result: Ok(vec![pod("web-7d9f-abcde", &["web"])]),
    });
    let view = app.logs.as_ref().unwrap();
    assert_ne!(view.stream, id, "a new stream");
    assert_eq!(view.status, LogStatus::Connecting);
    assert!(view.lines.iter().any(|e| e.text == RESTARTED));
    assert_eq!(view.lines.front().unwrap().text, "before the restart");
    assert!(view.plan.as_ref().unwrap().options.since_seconds.is_some());
    send_lines(&mut app, lines(&["after the restart"]));
    let text = screen(&mut app, W, H);
    assert!(text.contains(RESTARTED), "{text}");
    // The previous container's log just ends.
    press(&mut app, &ch('p'));
    let id = stream(&app);
    let _ = app.on_message(Msg::Logs {
        stream: id,
        event: LogEvent::Ended,
    });
    assert_eq!(app.logs.as_ref().unwrap().status, LogStatus::Ended);
}

#[test]
fn several_containers_ask_which_and_every_one_is_merged() {
    let mut app = app("staging");
    on_web_pod(&mut app);
    open_logs(&mut app, vec![pod("web-7d9f-abcde", &["web", "proxy"])]);
    let Some(Modal::Choice(choice)) = &app.modal else {
        panic!("a container picker");
    };
    assert_eq!(choice.items[0].0, "every container");
    press(&mut app, &key(KeyCode::Enter));
    let view = app.logs.as_ref().unwrap();
    assert_eq!(view.sources, vec!["web", "proxy"]);
    assert_eq!(view.plan.as_ref().unwrap().sources.len(), 2);
    // c picks again: one container.
    press(&mut app, &ch('c'));
    press(&mut app, &ch('j'));
    press(&mut app, &key(KeyCode::Enter));
    let view = app.logs.as_ref().unwrap();
    assert_eq!(view.container.as_deref(), Some("web"));
    assert_eq!(view.sources, Vec::<String>::new());
    // s: how far back.
    press(&mut app, &ch('s'));
    press(&mut app, &ch('j'));
    press(&mut app, &key(KeyCode::Enter));
    let view = app.logs.as_ref().unwrap();
    assert_eq!(view.since, crate::logs::Since::All);
    assert_eq!(view.plan.as_ref().unwrap().options.tail_lines, None);
}

/// Deployments listed, `web` selected.
fn on_web_deployment(app: &mut App) {
    live(app);
    let _ = app.show_kind("deploy");
    let row = TableRow {
        cells: vec![
            json!("web"),
            json!("2/2"),
            json!("2"),
            json!("2"),
            json!("3d"),
        ],
        object: Some(Object(json!({
            "kind": "PartialObjectMetadata",
            "metadata": {"name": "web", "namespace": "shop", "uid": "uid-deploy-web"}
        }))),
    };
    let column = |name: &str| b9s_kube::models::TableColumn {
        name: name.to_owned(),
        type_: "string".to_owned(),
        format: String::new(),
        description: String::new(),
        priority: 0,
    };
    feed(
        app,
        Feed::Table,
        Snapshot::Table(Table {
            column_definitions: ["Name", "Ready", "Up-to-date", "Available", "Age"]
                .iter()
                .map(|n| column(n))
                .collect(),
            rows: vec![row],
            metadata: json!({}),
        }),
    );
    let _ = screen(app, W, H);
}

/// A deployment's two pods merged, a search highlighted.
pub fn merged_logs(app: &mut App) {
    on_web_deployment(app);
    open_logs(
        app,
        vec![
            pod("web-7d9f-abcde", &["web"]),
            pod("web-7d9f-fghij", &["web"]),
        ],
    );
    send_lines(
        app,
        lines(&[
            "listening on :8080",
            "listening on :8080",
            "GET /api/cart 200 12ms",
            "GET /api/cart 500 timeout",
            "\u{1b}[33mWARN\u{1b}[0m slow query 812ms",
            "GET /health 200",
        ]),
    );
    press(app, &ch('/'));
    typed(app, "cart");
    press(app, &key(KeyCode::Enter));
}

#[test]
fn one_restarted_pod_is_noted_while_the_others_stream_on() {
    let mut app = app("staging");
    merged_logs(&mut app);
    let id = stream(&app);
    let _ = app.on_message(Msg::Logs {
        stream: id,
        event: LogEvent::SourceRestarted { source: 1 },
    });
    let view = app.logs.as_ref().unwrap();
    assert_eq!(view.status, LogStatus::Streaming, "the stream goes on");
    assert!(
        view.lines
            .iter()
            .any(|l| l.source.is_none() && l.text == "— web-7d9f-fghij restarted —"),
        "{:?}",
        view.lines.iter().map(|l| &l.text).collect::<Vec<_>>()
    );
}

#[test]
fn a_workloads_pods_are_merged_with_a_prefix_each() {
    let mut app = app("staging");
    merged_logs(&mut app);
    let view = app.logs.as_ref().unwrap();
    assert_eq!(view.title, "deployment/web");
    assert_eq!(view.sources, vec!["web-7d9f-abcde", "web-7d9f-fghij"]);
    let text = screen(&mut app, W, H);
    assert!(
        text.contains("web-7d9f-fghij GET /api/cart 500 timeout"),
        "{text}"
    );
    assert!(
        text.contains("WARN slow query"),
        "escapes are not shown\n{text}"
    );
    assert!(text.contains("2 pods"), "{text}");
}

#[test]
fn logs_save_to_a_file_and_copy_what_is_shown() {
    let dir = b9s_test_support::TempDir::new();
    let mut app = app("staging");
    on_web_pod(&mut app);
    open_logs(&mut app, vec![pod("web-7d9f-abcde", &["web"])]);
    send_lines(&mut app, lines(&["one", "two"]));
    let _ = screen(&mut app, W, H);
    press(
        &mut app,
        &Event::Key(KeyStroke {
            key: KeyCode::Char('s'),
            modifiers: Modifiers {
                alt: true,
                ..Modifiers::NONE
            },
        }),
    );
    let path = dir.path().join("saved.log");
    let Some(Modal::Prompt { field, .. }) = app.modal.as_mut() else {
        panic!("a path prompt");
    };
    assert!(
        std::path::Path::new(field.value())
            .extension()
            .is_some_and(|e| e == "log"),
        "a default path"
    );
    field.set(&path.display().to_string());
    press(&mut app, &key(KeyCode::Enter));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "one\ntwo\n");
    assert!(app.toasts.iter().any(|t| t.text.contains("Saved 2 lines")));
    let _ = crate::outside::recorded();
    press(&mut app, &ch('y'));
    assert_eq!(crate::outside::recorded(), vec!["copy one\ntwo"]);
}

#[test]
fn leaving_the_logs_tab_stops_its_stream() {
    let mut app = app("staging");
    on_web_pod(&mut app);
    open_logs(&mut app, vec![pod("web-7d9f-abcde", &["web"])]);
    let id = stream(&app);
    let _ = screen(&mut app, W, H);
    // Another tab.
    press(&mut app, &ch('d'));
    assert!(app.logs.is_none());
    assert_eq!(app.resources.detail.tab, DetailTab::Describe);
    let _ = app.on_message(Msg::Logs {
        stream: id,
        event: LogEvent::Lines(lines(&["a line too late"])),
    });
    assert!(!screen(&mut app, W, H).contains("a line too late"));
    // Another screen, then back: the tab streams again once settled.
    open_logs(&mut app, vec![pod("web-7d9f-abcde", &["web"])]);
    press(&mut app, &ch('2'));
    assert!(app.logs.is_none());
    press(&mut app, &ch('1'));
    assert!(app.logs.is_none(), "not before the selection settles");
    let _ = app.on_message(Msg::LogsFollow);
    assert!(app.logs.is_some());
    // Closing the detail pane.
    let _ = screen(&mut app, W, H);
    app.focus = Focus::Detail;
    press(&mut app, &ctrl('w'));
    press(&mut app, &ch('c'));
    assert!(app.logs.is_none());
    assert!(
        app.panes
            .closed
            .contains(&crate::panes::PaneId::ResourceDetail)
    );
    let _ = app.on_message(Msg::LogsFollow);
    assert!(app.logs.is_none(), "a closed detail does not stream");
}

fn alt(c: char) -> Event {
    Event::Key(KeyStroke {
        key: KeyCode::Char(c),
        modifiers: Modifiers {
            alt: true,
            ..Modifiers::NONE
        },
    })
}

#[test]
fn logs_and_shell_tabs_appear_only_where_they_apply() {
    let mut app = app("staging");
    on_web_pod(&mut app);
    assert_eq!(app.detail_tabs(), DetailTab::ALL.to_vec(), "a pod: both");
    let text = screen(&mut app, W, H);
    assert!(text.contains(" Logs "), "{text}");
    assert!(text.contains(" Shell "), "{text}");
    // A deployment has logs (its pods'), but no shell.
    on_web_deployment(&mut app);
    assert_eq!(
        app.detail_tabs(),
        vec![
            DetailTab::Describe,
            DetailTab::Yaml,
            DetailTab::Events,
            DetailTab::Logs
        ]
    );
    let text = screen(&mut app, W, H);
    assert!(text.contains(" Logs "), "{text}");
    assert!(!text.contains("Shell"), "{text}");
    // A Shell tab chosen on a pod shows Describe on a deployment.
    app.resources.detail.tab = DetailTab::Shell;
    assert_eq!(app.detail_tab(), DetailTab::Describe);
    // Nodes have neither.
    let app = app_without_pods();
    assert!(
        app.detail_tabs()
            .iter()
            .all(|t| !matches!(t, DetailTab::Logs | DetailTab::Shell))
    );
}

#[test]
fn the_logs_tab_follows_the_selection_once_it_settles() {
    let mut app = app("staging");
    on_web_pod(&mut app);
    open_logs(&mut app, vec![pod("web-7d9f-abcde", &["web"])]);
    send_lines(&mut app, lines(&["from abcde"]));
    let first = stream(&app);
    // Back to the table, then down a row (twice: a debounce per move).
    press(&mut app, &key(KeyCode::Escape));
    assert_eq!(app.focus, Focus::List);
    press(&mut app, &ch('j'));
    press(&mut app, &ch('j'));
    press(&mut app, &ch('k'));
    let view = app.logs.as_ref().unwrap();
    assert_eq!(view.stream, first, "not before the selection settles");
    assert_eq!(view.title, "pod/web-7d9f-abcde");
    // The timer fires: the tab streams the row now selected.
    let _ = app.on_message(Msg::LogsFollow);
    let view = app.logs.as_ref().unwrap();
    assert_ne!(view.stream, first);
    assert_eq!(view.title, "pod/web-7d9f-fghij");
    assert_eq!(view.status, LogStatus::Resolving);
    assert!(view.lines.is_empty());
    // Following never asks for a container: every one is streamed.
    let id = stream(&app);
    let _ = app.on_message(Msg::LogsResolved {
        stream: id,
        result: Ok(vec![pod("web-7d9f-fghij", &["web", "proxy"])]),
    });
    assert!(app.modal.is_none());
    assert_eq!(app.logs.as_ref().unwrap().sources, vec!["web", "proxy"]);
    // The old stream's lines are dropped.
    let _ = app.on_message(Msg::Logs {
        stream: first,
        event: LogEvent::Lines(lines(&["late from abcde"])),
    });
    assert!(!screen(&mut app, W, H).contains("late from abcde"));
    // The same selection again: nothing restarts.
    let id = stream(&app);
    let _ = app.on_message(Msg::LogsFollow);
    assert_eq!(stream(&app), id);
}

#[test]
fn l_and_s_switch_the_detail_tab() {
    let mut app = app("staging");
    on_web_pod(&mut app);
    // The detail closed: l opens it at its Logs tab.
    let _ = screen(&mut app, W, H);
    app.focus = Focus::Detail;
    press(&mut app, &ctrl('w'));
    press(&mut app, &ch('c'));
    assert!(!app.pane_open(crate::panes::PaneId::ResourceDetail));
    press(&mut app, &ch('l'));
    assert!(app.pane_open(crate::panes::PaneId::ResourceDetail));
    assert_eq!(app.resources.detail.tab, DetailTab::Logs);
    assert!(app.logs.is_some());
    // s: the Shell tab (the logs stop) and a session.
    press(&mut app, &key(KeyCode::Escape));
    press(&mut app, &ch('s'));
    assert_eq!(app.resources.detail.tab, DetailTab::Shell);
    assert!(app.logs.is_none());
    assert_eq!(app.shell.as_ref().unwrap().sessions.len(), 1);
}

#[test]
fn popped_out_logs_stay_on_their_object() {
    let mut app = app("staging");
    on_web_pod(&mut app);
    open_logs(&mut app, vec![pod("web-7d9f-abcde", &["web"])]);
    send_lines(&mut app, lines(&["pinned line"]));
    let id = stream(&app);
    press(&mut app, &alt('o'));
    assert!(app.logs.is_none());
    let popped = app.popped_logs.as_ref().expect("popped out");
    assert_eq!(popped.stream, id, "the same stream goes on");
    assert_eq!(app.focus, Focus::Logs);
    assert_eq!(app.resources.detail.tab, DetailTab::Describe);
    let text = screen(&mut app, W, H);
    assert!(
        app.panes
            .frames
            .iter()
            .any(|f| f.id == crate::panes::PaneId::Logs),
        "{text}"
    );
    assert!(
        app.panes
            .frames
            .iter()
            .any(|f| f.id == crate::panes::PaneId::ResourceDetail),
        "beside the detail\n{text}"
    );
    assert!(text.contains("▤ Logs · pod/web-7d9f-abc"), "{text}");
    assert!(text.contains("pinned line"), "{text}");
    // Its lines still arrive; the keys act on it.
    let _ = app.on_message(Msg::Logs {
        stream: id,
        event: LogEvent::Lines(lines(&["more"])),
    });
    assert_eq!(app.popped_logs.as_ref().unwrap().lines.len(), 2);
    press(&mut app, &ch('w'));
    assert_eq!(
        app.popped_logs.as_ref().unwrap().wrap,
        b9s_config::WrapMode::Hard,
        "soft (the default) → hard"
    );
    // The selection moves: it stays on its object.
    app.focus = Focus::List;
    press(&mut app, &ch('j'));
    let _ = app.on_message(Msg::LogsFollow);
    assert_eq!(
        app.popped_logs.as_ref().unwrap().title,
        "pod/web-7d9f-abcde"
    );
    // Closing its pane ends it.
    app.focus = Focus::Logs;
    press(&mut app, &ctrl('w'));
    press(&mut app, &ch('c'));
    assert!(app.popped_logs.is_none());
    assert_eq!(app.focus, Focus::List);
    let _ = screen(&mut app, W, H);
    assert!(
        !app.panes
            .frames
            .iter()
            .any(|f| f.id == crate::panes::PaneId::Logs)
    );
}

#[test]
fn popped_out_logs_pop_back_in() {
    let mut app = app("staging");
    on_web_pod(&mut app);
    open_logs(&mut app, vec![pod("web-7d9f-abcde", &["web"])]);
    let id = stream(&app);
    press(&mut app, &alt('o'));
    press(&mut app, &alt('o'));
    assert!(app.popped_logs.is_none());
    assert_eq!(stream(&app), id);
    assert_eq!(app.resources.detail.tab, DetailTab::Logs);
    assert_eq!(app.keys_focus(), Focus::Logs);
}

// -- Shells ---------------------------------------------------------------

pub fn open_shell(app: &mut App) -> Arc<FakeIo> {
    press(app, &ch('s'));
    let session = app
        .shell
        .as_ref()
        .and_then(|s| s.newest())
        .expect("a session")
        .id;
    let io = Arc::new(FakeIo::default());
    let _ = app.on_message(Msg::Shell {
        session,
        event: ShellEvent::Opened(io.clone()),
    });
    io
}

pub fn session_id(app: &App) -> u64 {
    let index = app.focused_session().expect("a session shown");
    app.shell.as_ref().unwrap().sessions[index].id
}

#[test]
fn keys_go_to_the_shell_except_the_release_chord() {
    let mut app = app("staging");
    on_web_pod(&mut app);
    let io = open_shell(&mut app);
    // In the detail pane's Shell tab.
    assert_eq!(app.focus, Focus::Detail);
    assert_eq!(app.keys_focus(), Focus::Shell);
    assert!(app.shell_has_keys());
    assert_eq!(
        io.take(),
        vec!["resize 80x24"],
        "the remote terminal is sized"
    );
    let session = session_id(&app);
    let _ = app.on_message(Msg::Shell {
        session,
        event: ShellEvent::Output(b"$ ".to_vec()),
    });
    typed(&mut app, "ls");
    press(&mut app, &key(KeyCode::Enter));
    press(&mut app, &ctrl('c'));
    press(&mut app, &ch('q'));
    press(&mut app, &key(KeyCode::Up));
    assert_eq!(
        io.take(),
        vec![
            "write l",
            "write s",
            "write \\r",
            "write \\u{3}",
            "write q",
            "write \\u{1b}[A"
        ],
        "every key, even ctrl+c and q, goes to the shell"
    );
    // ctrl+] (as a terminal without the kitty protocol sends it).
    press(&mut app, &key(KeyCode::Char('\u{1d}')));
    assert_eq!(app.focus, Focus::List);
    assert_eq!(
        io.take(),
        Vec::<String>::new(),
        "the release key is not sent"
    );
    // Now keys are b9s's again; the session keeps running.
    press(&mut app, &ch('j'));
    press(&mut app, &ch('k'));
    assert_eq!(io.take(), Vec::<String>::new());
    assert_eq!(
        app.shell.as_ref().unwrap().current().unwrap().state,
        SessionState::Running
    );
    // Pasting into a focused session.
    app.focus = Focus::Detail;
    press(&mut app, &Event::Paste("echo hi".to_owned()));
    assert_eq!(io.take(), vec!["write echo hi"]);
}

#[test]
fn the_remote_terminal_follows_the_pane_size() {
    let mut app = app("staging");
    on_web_pod(&mut app);
    let io = open_shell(&mut app);
    let _ = io.take();
    let _ = screen(&mut app, W, H);
    let _ = app.on_tick();
    let resized = io.take();
    assert_eq!(resized.len(), 1, "{resized:?}");
    let (cols, rows) = app
        .shell
        .as_ref()
        .unwrap()
        .current()
        .unwrap()
        .terminal
        .size();
    assert_eq!(resized[0], format!("resize {cols}x{rows}"));
    assert_ne!((cols, rows), (80, 24));
    // Maximized: bigger.
    press(&mut app, &ctrl(']'));
    app.focus = Focus::Detail;
    let _ = app.run_action(crate::keymap::Action::PaneMaximize);
    let _ = screen(&mut app, W, H);
    let _ = app.on_tick();
    let (wider, _) = app
        .shell
        .as_ref()
        .unwrap()
        .current()
        .unwrap()
        .terminal
        .size();
    assert!(wider > cols);
    assert_eq!(io.take().len(), 1);
    // Unchanged: nothing sent.
    let _ = screen(&mut app, W, H);
    let _ = app.on_tick();
    assert_eq!(io.take(), Vec::<String>::new());
}

#[test]
fn an_ended_session_says_how_and_reconnects_or_closes() {
    let mut app = app("staging");
    on_web_pod(&mut app);
    let io = open_shell(&mut app);
    let session = session_id(&app);
    let _ = app.on_message(Msg::Shell {
        session,
        event: ShellEvent::Exited {
            code: Some(130),
            message: String::new(),
        },
    });
    let text = screen(&mut app, W, H);
    assert!(
        text.contains("exited (code 130) — enter to reconnect, esc to close"),
        "{text}"
    );
    // Keys are b9s's: enter reconnects (a new session).
    let _ = io.take();
    press(&mut app, &key(KeyCode::Enter));
    assert!(io.take().iter().all(|l| !l.starts_with("write")));
    let pane = app.shell.as_ref().unwrap();
    assert_eq!(pane.sessions.len(), 1);
    assert_ne!(pane.current().unwrap().id, session);
    assert_eq!(pane.current().unwrap().state, SessionState::Connecting);
    // A failure, then esc closes the pane.
    let session = session_id(&app);
    let _ = app.on_message(Msg::Shell {
        session,
        event: ShellEvent::Failed("forbidden".to_owned()),
    });
    assert!(screen(&mut app, W, H).contains("failed: forbidden"));
    press(&mut app, &key(KeyCode::Escape));
    assert!(app.shell.is_none());
    // The tab says how to open another.
    assert_eq!(app.keys_focus(), Focus::Detail);
    let text = screen(&mut app, W, H);
    assert!(text.contains("No shell in web-7d9f-abcde"), "{text}");
}

#[test]
fn several_sessions_are_tabs() {
    let mut app = app("staging");
    on_web_pod(&mut app);
    let _ = open_shell(&mut app);
    press(&mut app, &ctrl(']'));
    press(&mut app, &ch('a'));
    let pane = app.shell.as_ref().unwrap();
    assert_eq!(pane.sessions.len(), 2);
    let shown = |app: &App| {
        app.shell.as_ref().unwrap().sessions[app.tab_session().unwrap()]
            .plan()
            .unwrap()
            .clone()
    };
    assert_eq!(shown(&app).kind, SessionKind::Attach);
    assert_eq!(shown(&app).command, Vec::<String>::new());
    let text = screen(&mut app, W, H);
    assert!(text.contains("shell web-7d9f-abcde/web"), "{text}");
    assert!(text.contains("attach web-7d9f-abcde/web"), "{text}");
    let _ = app.run_action(crate::keymap::Action::ShellNextSession);
    assert_eq!(shown(&app).kind, SessionKind::Exec);
    // s again shows the running shell rather than open another.
    press(&mut app, &ctrl(']'));
    let _ = app.run_action(crate::keymap::Action::ShellNextSession);
    press(&mut app, &ch('s'));
    assert_eq!(app.shell.as_ref().unwrap().sessions.len(), 2);
    assert_eq!(shown(&app).kind, SessionKind::Exec);
}

#[test]
fn protected_contexts_need_the_name_typed_for_a_shell() {
    let mut app = app("prod");
    on_web_pod(&mut app);
    press(&mut app, &ch('s'));
    let Some(Modal::Confirm(confirm)) = &app.modal else {
        panic!("a confirmation");
    };
    assert!(confirm.typed.is_some());
    assert!(confirm.lines.iter().any(|l| l.text.contains("PROTECTED")));
    assert!(app.shell.is_none());
    let text = screen(&mut app, W, H);
    assert!(text.contains("type prod to confirm"), "{text}");
    typed(&mut app, "staging");
    press(&mut app, &key(KeyCode::Enter));
    assert!(
        matches!(app.modal, Some(Modal::Confirm(_))),
        "the wrong name"
    );
    assert!(app.shell.is_none());
    for _ in 0.."staging".len() {
        press(&mut app, &key(KeyCode::Backspace));
    }
    typed(&mut app, "prod");
    press(&mut app, &key(KeyCode::Enter));
    assert!(app.modal.is_none());
    assert_eq!(app.shell.as_ref().unwrap().sessions.len(), 1);
}

#[test]
fn read_only_refuses_shells_and_attach() {
    let mut app = App::new(Launch {
        read_only: true,
        ..launch("staging")
    });
    on_web_pod(&mut app);
    press(&mut app, &ch('s'));
    press(&mut app, &ch('a'));
    assert!(app.shell.is_none());
    assert!(app.modal.is_none());
    assert!(app.toasts.iter().any(|t| t.text.contains("read-only")));
    assert!(!crate::keymap::Action::Shell.available(&app));
    // Logs and forwards only read.
    assert!(crate::keymap::Action::Logs.available(&app));
    assert!(crate::keymap::Action::PortForward.available(&app));
}

#[test]
fn moving_the_selection_keeps_a_shell_session() {
    let mut app = app("staging");
    on_web_pod(&mut app);
    let io = open_shell(&mut app);
    let id = session_id(&app);
    press(&mut app, &ctrl(']'));
    press(&mut app, &ch('j'));
    let _ = app.on_message(Msg::LogsFollow);
    assert!(!io.take().contains(&"close".to_owned()));
    assert_eq!(app.shell.as_ref().unwrap().sessions.len(), 1);
    // Another pod: the Shell tab says how to open one there.
    assert_eq!(app.tab_session(), None);
    let text = screen(&mut app, W, H);
    assert!(text.contains("No shell in web-7d9f-fghij"), "{text}");
    assert!(text.contains("s  shell"), "{text}");
    // The prompt's buttons run the actions.
    let button = app
        .regions
        .borrow()
        .keys
        .iter()
        .any(|(a, _)| *a == crate::keymap::Action::Attach);
    assert!(button, "an attach button");
    // Back on the pod: its session again.
    press(&mut app, &ch('k'));
    assert_eq!(
        app.tab_session()
            .map(|i| app.shell.as_ref().unwrap().sessions[i].id),
        Some(id)
    );
    let text = screen(&mut app, W, H);
    assert!(!text.contains("No shell in"), "{text}");
}

#[test]
fn a_session_pops_out_and_back_in() {
    let mut app = app("staging");
    on_web_pod(&mut app);
    let io = open_shell(&mut app);
    let id = session_id(&app);
    // alt+o reaches b9s even while the shell has the keys.
    press(&mut app, &alt('o'));
    assert_eq!(
        io.take().iter().filter(|l| l.starts_with("write")).count(),
        0
    );
    assert!(app.shell.as_ref().unwrap().sessions[0].popped);
    assert_eq!(app.focus, Focus::Shell);
    assert!(app.shell_has_keys());
    let _ = screen(&mut app, W, H);
    assert!(
        app.panes
            .frames
            .iter()
            .any(|f| f.id == crate::panes::PaneId::Shell)
    );
    // Moving the selection leaves it be.
    press(&mut app, &ctrl(']'));
    press(&mut app, &ch('j'));
    assert_eq!(
        app.popped_session()
            .map(|i| app.shell.as_ref().unwrap().sessions[i].id),
        Some(id)
    );
    // Back in.
    press(&mut app, &ch('k'));
    app.focus = Focus::Shell;
    press(&mut app, &alt('o'));
    assert!(!app.shell.as_ref().unwrap().sessions[0].popped);
    assert_eq!(app.resources.detail.tab, DetailTab::Shell);
    assert_eq!(app.keys_focus(), Focus::Shell);
    // Popped out again, its pane's close ends it.
    press(&mut app, &alt('o'));
    press(&mut app, &ctrl(']'));
    app.focus = Focus::Shell;
    let _ = screen(&mut app, W, H);
    let _ = app.run_action(crate::keymap::Action::PaneClose);
    assert!(app.shell.is_none());
    assert!(io.take().contains(&"close".to_owned()));
}

// -- Port-forwards --------------------------------------------------------

pub fn fake_forward(port: u16) -> Arc<FakeForward> {
    Arc::new(FakeForward {
        addr: SocketAddr::from(([127, 0, 0, 1], port)),
        stopped: AtomicBool::new(false),
        stats: PortForwardStats {
            connections: 3,
            active: 1,
            bytes_in: 2048,
            bytes_out: 5 * 1024 * 1024,
            errors: 1,
            last_error: Some("connection reset".to_owned()),
        },
    })
}

pub fn started(app: &mut App, handle: Arc<FakeForward>) {
    let id = app.forwards.items.last().expect("a forward").id;
    let _ = app.on_message(Msg::ForwardStarted {
        id,
        result: Ok(Started {
            pod: "web-7d9f-abcde".to_owned(),
            pod_port: 8080,
            handle,
        }),
    });
}

#[test]
fn a_forward_starts_from_the_dialog_and_is_listed() {
    let mut app = app("staging");
    on_web_pod(&mut app);
    press(&mut app, &ch('f'));
    let Some(Modal::Forward(dialog)) = &app.modal else {
        panic!("the dialog");
    };
    assert_eq!(dialog.remote.value(), "8080");
    assert_eq!(dialog.local.value(), "8080");
    let text = screen(&mut app, W, H);
    assert!(text.contains("Port-forward pod/web-7d9f-abcde"), "{text}");
    press(&mut app, &key(KeyCode::Enter));
    assert!(app.modal.is_none(), "unprotected: no confirmation");
    let forward = &app.forwards.items[0];
    assert!(matches!(forward.state, ForwardState::Starting));
    assert_eq!(forward.label, "pod/web-7d9f-abcde:8080");
    assert!(forward.plan.local_auto);
    let handle = fake_forward(8080);
    started(&mut app, handle.clone());
    assert!(matches!(
        app.forwards.items[0].state,
        ForwardState::Active(_)
    ));
    // Forwards outlive screens.
    press(&mut app, &ch('3'));
    assert_eq!(app.tab, Screen::PortForwards);
    let text = screen(&mut app, W, H);
    assert!(text.contains("127.0.0.1:8080"), "{text}");
    assert!(text.contains("5.0 MiB"), "{text}");
    assert!(text.contains("connection re"), "{text}");
    let _ = crate::outside::recorded();
    press(&mut app, &ch('y'));
    press(&mut app, &ch('o'));
    assert_eq!(
        crate::outside::recorded(),
        vec!["copy http://127.0.0.1:8080", "open http://127.0.0.1:8080"]
    );
    // Restart: the old listener stops, a new one starts.
    press(&mut app, &ch('R'));
    assert!(handle.is_stopped());
    assert!(matches!(
        app.forwards.items[0].state,
        ForwardState::Starting
    ));
    let second = fake_forward(8080);
    started(&mut app, second.clone());
    // Stop, then remove.
    press(&mut app, &ch('x'));
    assert!(second.is_stopped());
    assert!(matches!(app.forwards.items[0].state, ForwardState::Stopped));
    press(&mut app, &ch('x'));
    assert!(app.forwards.items.is_empty());
}

#[test]
fn the_dialog_checks_its_fields() {
    let mut app = app("staging");
    on_web_pod(&mut app);
    press(&mut app, &ch('f'));
    press(&mut app, &key(KeyCode::Tab));
    for _ in 0..4 {
        press(&mut app, &key(KeyCode::Backspace));
    }
    typed(&mut app, "abc");
    press(&mut app, &key(KeyCode::Enter));
    let Some(Modal::Forward(dialog)) = &app.modal else {
        panic!("still open");
    };
    assert!(dialog.error.as_deref().unwrap().contains("not a port"));
    assert!(screen(&mut app, W, H).contains("not a port number"));
    press(&mut app, &key(KeyCode::Escape));
    assert!(app.modal.is_none());
    assert!(app.forwards.items.is_empty());
}

#[test]
fn protected_contexts_ask_before_forwarding() {
    let mut app = app("prod");
    on_web_pod(&mut app);
    press(&mut app, &ch('f'));
    press(&mut app, &key(KeyCode::Enter));
    let Some(Modal::Confirm(confirm)) = &app.modal else {
        panic!("a confirmation");
    };
    assert!(confirm.typed.is_none(), "a plain yes/no");
    assert!(app.forwards.items.is_empty());
    press(&mut app, &ch('y'));
    assert_eq!(app.forwards.items.len(), 1);
}

#[test]
fn switching_context_stops_forwards_logs_and_shells() {
    let mut app = app("staging");
    on_web_pod(&mut app);
    press(&mut app, &ch('f'));
    press(&mut app, &key(KeyCode::Enter));
    let handle = fake_forward(8080);
    started(&mut app, handle.clone());
    let io = open_shell(&mut app);
    press(&mut app, &ctrl(']'));
    press(&mut app, &ch('l'));
    let _ = app.switch_context("prod");
    assert!(handle.is_stopped());
    assert!(app.forwards.items.is_empty());
    assert!(app.logs.is_none());
    assert!(app.shell.is_none());
    assert!(io.take().contains(&"close".to_owned()));
    assert!(
        app.toasts
            .iter()
            .any(|t| t.text.contains("Stopped 1 port-forward"))
    );
}

#[test]
fn quitting_stops_forwards_and_sessions() {
    let mut app = app("staging");
    on_web_pod(&mut app);
    press(&mut app, &ch('f'));
    press(&mut app, &key(KeyCode::Enter));
    let handle = fake_forward(8080);
    started(&mut app, handle.clone());
    let io = open_shell(&mut app);
    press(&mut app, &ctrl(']'));
    assert!(app.on_event(&ch('q')).is_none(), "q quits");
    assert!(handle.is_stopped());
    assert!(io.take().contains(&"close".to_owned()));
}

#[test]
fn the_palette_and_context_menu_offer_streams() {
    let mut app = app("staging");
    on_web_pod(&mut app);
    for action in [
        crate::keymap::Action::Logs,
        crate::keymap::Action::Shell,
        crate::keymap::Action::Attach,
        crate::keymap::Action::PortForward,
    ] {
        assert!(action.available(&app), "{action:?}");
    }
    let items = crate::commands::palette_items(&app, "logs");
    assert!(
        items
            .iter()
            .any(|i| i.target == crate::state::PaletteTarget::Command(crate::keymap::Action::Logs))
    );
    let _ = app.run_action(crate::keymap::Action::ContextMenu);
    let Some(Modal::Context(menu)) = &app.modal else {
        panic!("a context menu");
    };
    let actions: Vec<_> = menu.items.iter().map(|i| i.action).collect();
    assert!(actions.contains(&crate::keymap::Action::Logs));
    assert!(actions.contains(&crate::keymap::Action::PortForward));
    // Nothing to stream from a node list.
    let mut app = self::app_without_pods();
    assert!(!crate::keymap::Action::Logs.available(&app));
    let _ = screen(&mut app, W, H);
}

fn app_without_pods() -> App {
    let mut app = app("staging");
    live(&mut app);
    let _ = app.show_kind("nodes");
    app
}

#[test]
fn the_graph_streams_its_selection() {
    let mut app = app("staging");
    crate::fixtures::shop_graph(&mut app);
    let _ = screen(&mut app, W, H);
    app.resources.graph.selected =
        Some(b9s_graph::NodeKey::new("", "Service", Some("shop"), "web"));
    let targets = app.stream_targets();
    assert_eq!(targets.len(), 1);
    assert!(targets[0].object.is_some(), "the graph has it whole");
    assert!(crate::keymap::Action::Logs.available(&app));
    assert!(!crate::keymap::Action::Shell.available(&app), "not a pod");
    // f in the graph: the dialog at once, with the Service's ports.
    press(&mut app, &ch('f'));
    let Some(Modal::Forward(dialog)) = &app.modal else {
        panic!("the dialog");
    };
    assert_eq!(dialog.kind, b9s_kube::TargetKind::Service);
    press(&mut app, &key(KeyCode::Escape));
    // Logs from the palette.
    let _ = app.run_command(crate::keymap::Action::Logs);
    assert_eq!(app.logs.as_ref().unwrap().title, "service/web");
}

/// `web-7d9f-abcde` selected, its detail carrying `annotation`.
fn on_annotated_pod(app: &mut App, annotation: &str) {
    live(app);
    let _ = screen(app, W, H);
    press(app, &ch('j'));
    let mut pod = crate::fixtures::web_pod();
    pod.0["metadata"]["annotations"] = json!({ "k9scli.io/auto-port-forwards": annotation });
    pod.0["spec"]["containers"][0]["ports"] = json!([
        {"name": "http", "containerPort": 8080},
        {"name": "metrics", "containerPort": 9090}
    ]);
    let _ = app.on_message(Msg::Object {
        key: "uid-web-7d9f-abcde".to_owned(),
        result: Ok(Box::new(pod)),
    });
}

#[test]
fn an_annotation_fills_the_forward_dialog_in() {
    let mut app = app("staging");
    on_annotated_pod(&mut app, "web::19090:9090, web::8080");
    press(&mut app, &ch('f'));
    let Some(Modal::Forward(dialog)) = &app.modal else {
        panic!("the dialog");
    };
    assert_eq!(dialog.remote.value(), "9090");
    assert_eq!(dialog.local.value(), "19090");
    assert_eq!(dialog.rows.selected, 1, "the declared port is highlighted");
    assert!(
        app.toasts
            .iter()
            .any(|t| t.text == "The annotation also declares 8080 (web)"),
        "{:?}",
        app.toasts
    );
}

#[test]
fn auto_port_forwards_start_every_declared_forward() {
    let mut launch = launch("staging");
    launch.config.ui.auto_port_forwards = true;
    let mut app = App::new(launch);
    on_annotated_pod(&mut app, "web::19090:9090, web::8080");
    press(&mut app, &ch('f'));
    assert!(app.modal.is_none(), "no dialog");
    let labels: Vec<&str> = app
        .forwards
        .items
        .iter()
        .map(|f| f.label.as_str())
        .collect();
    assert_eq!(
        labels,
        ["pod/web-7d9f-abcde:9090", "pod/web-7d9f-abcde:8080"]
    );
    assert!(
        !app.forwards.items[0].plan.local_auto,
        "the local port given"
    );
    assert_eq!(app.forwards.items[0].plan.local.port(), 19090);
    assert!(
        app.toasts.iter().any(|t| t
            .text
            .starts_with("Started from the annotation: pod/web-7d9f-abcde:9090")),
        "{:?}",
        app.toasts
    );
    // A protected context asks: the dialog instead.
    let mut launch = launch_prod();
    launch.config.ui.auto_port_forwards = true;
    let mut app = App::new(launch);
    on_annotated_pod(&mut app, "8080");
    press(&mut app, &ch('f'));
    assert!(matches!(app.modal, Some(Modal::Forward(_))));
}

fn launch_prod() -> Launch {
    launch("prod")
}
