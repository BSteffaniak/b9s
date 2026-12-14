// Copied from bdag (packages/app/src/snapshots.rs); keep in sync until the shared shell is extracted.
//! Golden frames: each screen rendered headless at a fixed size and
//! compared with `snapshots/<name>.txt`.
//!
//! Times that depend on when or where the tests run (`3d ago`, clock
//! times, dates) are normalized first. After an intended change, run with
//! `B9S_UPDATE_SNAPSHOTS=1` to rewrite the files, and review the diff.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::PathBuf;

use bmux_keyboard::KeyCode;

use crate::state::{App, Launch};
use crate::tests::{app, ch, ctrl, key, screen, test_config};

const W: u16 = 120;
const H: u16 = 36;

fn path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("snapshots")
        .join(format!("{name}.txt"))
}

/// Replace what changes with the clock: `12d ago`, `20:46:40`, `2026-12-01`.
pub fn normalize(frame: &str) -> String {
    frame
        .lines()
        .map(|line| {
            let chars: Vec<char> = line.chars().collect();
            let mut out = String::with_capacity(line.len());
            let mut i = 0;
            while i < chars.len() {
                let rest = &chars[i..];
                let digits =
                    |n: usize| rest.len() >= n && rest[..n].iter().all(char::is_ascii_digit);
                let at = |k: usize, c: char| rest.get(k) == Some(&c);
                // hh:mm:ss
                if digits(2)
                    && at(2, ':')
                    && rest[3..].len() >= 5
                    && rest[3..5].iter().all(char::is_ascii_digit)
                    && at(5, ':')
                    && rest[6..].len() >= 2
                    && rest[6..8].iter().all(char::is_ascii_digit)
                {
                    out.push_str("hh:mm:ss");
                    i += 8;
                    continue;
                }
                // yyyy-mm-dd
                if digits(4)
                    && at(4, '-')
                    && rest.len() >= 10
                    && rest[5..7].iter().all(char::is_ascii_digit)
                    && at(7, '-')
                    && rest[8..10].iter().all(char::is_ascii_digit)
                {
                    out.push_str("yyyy-mm-dd");
                    i += 10;
                    continue;
                }
                // <n><unit> ago
                if rest.first().is_some_and(char::is_ascii_digit) {
                    let n = rest.iter().take_while(|c| c.is_ascii_digit()).count();
                    let unit = rest[n..]
                        .iter()
                        .take_while(|c| c.is_ascii_alphabetic())
                        .count();
                    let tail: String = rest[n + unit..].iter().take(4).collect();
                    if unit > 0 && tail == " ago" {
                        // Same width, so the columns after it stay put.
                        let width = n + unit + 4;
                        let _ = write!(out, "{:<width$}", "N ago");
                        i += width;
                        continue;
                    }
                }
                out.push(chars[i]);
                i += 1;
            }
            out.trim_end().to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n"
}

pub fn check(name: &str, app: &mut App) {
    let frame = normalize(&screen(app, W, H));
    let file = path(name);
    if std::env::var_os("B9S_UPDATE_SNAPSHOTS").is_some() {
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, &frame).unwrap();
        return;
    }
    let expected = std::fs::read_to_string(&file).unwrap_or_else(|_| {
        panic!(
            "no snapshot {}: run with B9S_UPDATE_SNAPSHOTS=1 to create it\n{frame}",
            file.display()
        )
    });
    if expected != frame {
        let diff: Vec<String> = expected
            .lines()
            .zip(frame.lines())
            .enumerate()
            .filter(|(_, (a, b))| a != b)
            .take(6)
            .map(|(i, (a, b))| format!("line {}:\n  - {a}\n  + {b}", i + 1))
            .collect();
        panic!(
            "{name} changed (B9S_UPDATE_SNAPSHOTS=1 rewrites it):\n{}\n\nnow:\n{frame}",
            diff.join("\n")
        );
    }
}

#[test]
fn normalizing_hides_the_clock() {
    assert_eq!(
        normalize("at 20:46:40 on 2026-12-01, 12d ago · 3m ago  \nnext"),
        "at hh:mm:ss on yyyy-mm-dd, N ago   · N ago\nnext\n"
    );
    assert_eq!(normalize("30s · ×2"), "30s · ×2\n");
}

#[test]
fn snapshot_resources() {
    let mut app = app("staging");
    check("resources", &mut app);
}

#[test]
fn snapshot_events_and_port_forwards() {
    let mut app = app("staging");
    let _ = app.on_event(&ch('2'));
    check("events", &mut app);
    let _ = app.on_event(&ch('3'));
    check("port_forwards", &mut app);
}

#[test]
fn snapshot_help() {
    let mut app = app("staging");
    let _ = app.on_event(&ch('?'));
    check("help", &mut app);
}

#[test]
fn snapshot_palette() {
    let mut app = app("staging");
    let _ = app.on_event(&ch(':'));
    check("palette", &mut app);
}

#[test]
fn snapshot_appearance_picker() {
    let dir = b9s_test_support::TempDir::new();
    let palettes = dir.path().join("palettes");
    std::fs::create_dir_all(&palettes).unwrap();
    for (id, text) in b9s_theme::bcode::builtin_palettes() {
        std::fs::write(palettes.join(format!("{id}.toml")), text).unwrap();
    }
    let mut sources = bcode_tui_theme::appearance::AppearanceSources {
        user_config_dir: dir.path().join("config"),
        project_root: dir.path().join("project"),
        ..Default::default()
    };
    sources.configured.paths = vec![palettes];
    let appearance =
        crate::appearance::Appearance::with_sources(sources, dir.path().join("tui.toml"));
    let mut app = App::new(Launch {
        appearance: Some(appearance),
        ..crate::tests::launch("staging")
    });
    let _ = app.on_event(&ch('T'));
    assert!(matches!(
        app.modal,
        Some(crate::state::Modal::Appearance(_))
    ));
    check("appearance", &mut app);
    let _ = app.on_event(&key(KeyCode::Escape));
    assert!(app.modal.is_none());
}

#[test]
fn snapshot_pane_maximized() {
    let mut app = app("staging");
    let _ = screen(&mut app, W, H);
    let _ = app.on_event(&ctrl('w'));
    let _ = app.on_event(&ch('o'));
    check("pane_maximized", &mut app);
}

#[test]
fn snapshot_rebound_keys() {
    let mut config = test_config();
    config.keys = toml::from_str::<BTreeMap<String, BTreeMap<String, String>>>(
        "[resources]\nx = \"describe\"\n[global]\n\"ctrl+f\" = \"filter\"\n",
    )
    .unwrap();
    let mut app = App::new(Launch {
        config,
        context: Some("staging".to_owned()),
        ..Launch::default()
    });
    check("rebound_keys", &mut app);
}

#[test]
fn snapshot_protected_context() {
    let mut app = app("prod");
    check("protected_context", &mut app);
}

#[test]
fn snapshot_layout_menu() {
    let mut app = app("staging");
    let _ = app.on_event(&ctrl('w'));
    let _ = app.on_event(&ch('r'));
    check("layout_menu", &mut app);
}

#[test]
fn snapshot_live_pods() {
    let mut app = app("staging");
    crate::fixtures::live(&mut app);
    let _ = screen(&mut app, W, H);
    let _ = app.on_event(&ch('j'));
    let _ = app.on_message(crate::msg::Msg::Object {
        key: "uid-web-7d9f-abcde".to_owned(),
        result: Ok(Box::new(crate::fixtures::web_pod())),
    });
    check("live_pods", &mut app);
}

#[test]
fn snapshot_live_yaml() {
    let mut app = app("staging");
    crate::fixtures::live(&mut app);
    let _ = screen(&mut app, W, H);
    let _ = app.on_event(&ch('j'));
    let _ = app.on_message(crate::msg::Msg::Object {
        key: "uid-web-7d9f-abcde".to_owned(),
        result: Ok(Box::new(crate::fixtures::web_pod())),
    });
    let _ = app.on_event(&ch('Y'));
    check("live_yaml", &mut app);
}

#[test]
fn snapshot_live_filter_help() {
    let mut app = app("staging");
    crate::fixtures::live(&mut app);
    let _ = app.on_event(&ch('/'));
    for c in "!status:".chars() {
        let _ = app.on_event(&ch(c));
    }
    check("live_filter_help", &mut app);
}

#[test]
fn snapshot_live_events() {
    let mut app = app("staging");
    crate::fixtures::live(&mut app);
    let _ = app.on_event(&ch('2'));
    crate::fixtures::feed(
        &mut app,
        crate::source::Feed::Events,
        crate::source::Snapshot::Objects(crate::fixtures::events()),
    );
    check("live_events", &mut app);
}

#[test]
fn snapshot_connect_error() {
    let mut app = app("staging");
    let _ = app.connect();
    let generation = app.cluster.generation;
    let _ = app.on_message(crate::msg::Msg::Connected {
        generation,
        contexts: Vec::new(),
        result: Err(crate::cluster::ConnectError {
            message: "exec plugin `example-login` failed (exit status: 1): the session has expired"
                .to_owned(),
            hint: "Signing in failed: sign in again with your provider's tools (an expired SSO \
                   session is the usual cause), then retry"
                .to_owned(),
            sign_in: None,
        }),
    });
    check("connect_error", &mut app);
}

#[test]
fn snapshot_kind_palette() {
    let mut app = app("staging");
    crate::fixtures::live(&mut app);
    let _ = app.on_event(&ch(':'));
    for c in "dep".chars() {
        let _ = app.on_event(&ch(c));
    }
    check("kind_palette", &mut app);
}

#[test]
fn snapshot_save_filter_editor() {
    let mut app = app("staging");
    crate::fixtures::live(&mut app);
    let _ = app.on_event(&ch('/'));
    crate::tests::type_in(&mut app, "name:web-* !status:crashloop");
    let _ = app.on_event(&key(KeyCode::Enter));
    let _ = app.on_event(&ctrl('s'));
    crate::tests::type_in(&mut app, "healthy web");
    // Through the filter (its helper opens there) to the description.
    let _ = app.on_event(&key(KeyCode::Tab));
    let _ = app.on_event(&key(KeyCode::Escape));
    let back = bmux_tui::event::Event::Key(bmux_keyboard::KeyStroke {
        key: KeyCode::Tab,
        modifiers: bmux_keyboard::Modifiers {
            shift: true,
            ..bmux_keyboard::Modifiers::NONE
        },
    });
    let _ = app.on_event(&back);
    let _ = app.on_event(&back);
    crate::tests::type_in(&mut app, "web pods that are not crash-looping");
    check("save_filter_editor", &mut app);
}

#[test]
fn snapshot_saved_filters_panel() {
    let mut config = test_config();
    config.filters.resources.insert(
        "crashing".to_owned(),
        b9s_config::SavedFilter {
            filter: "status:crashloop".to_owned(),
            description: Some("pods that keep restarting".to_owned()),
            ..b9s_config::SavedFilter::default()
        },
    );
    let mut app = App::new(Launch {
        config,
        ..crate::tests::launch("staging")
    });
    crate::fixtures::live(&mut app);
    crate::tests::save_filter(&mut app, "name:web-*", "web");
    crate::tests::save_filter(&mut app, "@web restarts:>0", "restarting web");
    let _ = app.on_event(&crate::tests::alt('f'));
    let _ = app.on_event(&ch('j'));
    let _ = app.on_event(&ch('d'));
    check("saved_filters_panel", &mut app);
}

#[test]
fn snapshot_marked_table() {
    let mut app = app("staging");
    crate::fixtures::live(&mut app);
    let _ = app.on_event(&key(KeyCode::Char(' ')));
    let _ = app.on_event(&ch('j'));
    let _ = app.on_event(&ch('j'));
    let _ = app.on_event(&key(KeyCode::Char(' ')));
    let _ = app.on_event(&ch('j'));
    check("marked_table", &mut app);
}

/// The shop's graph with its pane maximized, `key` selected, the camera at
/// `zoom` over it (over the middle when `None`).
fn graph_frame(name: &str, key: Option<&b9s_graph::NodeKey>, zoom: f64, setup: impl Fn(&mut App)) {
    let mut app = app("staging");
    crate::fixtures::shop_graph(&mut app);
    let _ = screen(&mut app, W, H);
    let _ = app.on_event(&ctrl('w'));
    let _ = app.on_event(&ch('o'));
    if let Some(key) = key {
        let _ = app.go_to_node(key.clone());
    }
    setup(&mut app);
    let _ = crate::graph_tests::shop_frame(&mut app, key, zoom, W, H);
    check(name, &mut app);
}

fn shop_key(group: &str, kind: &str, name: &str) -> b9s_graph::NodeKey {
    b9s_graph::NodeKey::new(group, kind, Some("shop"), name)
}

#[test]
fn snapshot_graph_zooms() {
    let web = shop_key("apps", "Deployment", "web");
    graph_frame("graph_dots", None, 0.12, |_| {});
    graph_frame("graph_pills", Some(&web), 0.55, |_| {});
    graph_frame("graph_cards", Some(&web), 1.3, |_| {});
}

#[test]
fn snapshot_graph_folded_traced_and_without_uses_edges() {
    let web = shop_key("apps", "Deployment", "web");
    graph_frame("graph_folded", Some(&web), 0.45, |app| {
        let _ = app.on_event(&ch('z'));
    });
    let pod = shop_key("", "Pod", "web-7d9f8-aaaaa");
    graph_frame("graph_trace", Some(&pod), 0.4, |app| {
        let _ = app.on_event(&ch('t'));
    });
    graph_frame("graph_no_uses", None, 0.4, |app| {
        let _ = app.on_event(&ctrl('g'));
        let _ = app.on_event(&ch('u'));
    });
}

#[test]
fn snapshot_logs_merged_with_search() {
    let mut app = app("staging");
    crate::stream_tests::merged_logs(&mut app);
    check("logs_merged", &mut app);
}

#[test]
fn snapshot_shell() {
    let mut app = app("staging");
    crate::stream_tests::on_web_pod(&mut app);
    let _ = crate::stream_tests::open_shell(&mut app);
    let _ = screen(&mut app, W, H);
    let _ = app.on_tick();
    let session = crate::stream_tests::session_id(&app);
    let output = "root@web-7d9f-abcde:/app# ls -l\r\n\
total 8\r\n\
drwxr-xr-x 2 root root 4096 Dec  1 11:00 \u{1b}[1;34mstatic\u{1b}[0m\r\n\
-rwxr-xr-x 1 root root 1024 Dec  1 11:00 \u{1b}[1;32mserver\u{1b}[0m\r\n\
root@web-7d9f-abcde:/app# ";
    let _ = app.on_message(crate::msg::Msg::Shell {
        session,
        event: crate::streams::ShellEvent::Output(output.as_bytes().to_vec()),
    });
    check("shell", &mut app);
    let _ = app.on_message(crate::msg::Msg::Shell {
        session,
        event: crate::streams::ShellEvent::Exited {
            code: Some(0),
            message: String::new(),
        },
    });
    check("shell_exited", &mut app);
}

#[test]
fn snapshot_logs_tab_and_popped_out() {
    let mut app = app("staging");
    crate::stream_tests::on_web_pod(&mut app);
    crate::stream_tests::open_logs(
        &mut app,
        vec![crate::streams::PodInfo {
            namespace: "shop".to_owned(),
            name: "web-7d9f-abcde".to_owned(),
            containers: vec!["web".to_owned()],
            ..crate::streams::PodInfo::default()
        }],
    );
    let stream = app.logs.as_ref().unwrap().stream;
    let lines = [
        "listening on :8080",
        "GET /api/cart 200 12ms",
        "GET /health 200",
    ]
    .iter()
    .enumerate()
    .map(|(i, t)| {
        (
            0,
            b9s_kube::LogLine {
                text: (*t).to_owned(),
                timestamp: Some(b9s_kube::models::Timestamp::from_unix(
                    1_796_126_400 + i64::try_from(i).unwrap(),
                )),
                truncated: false,
            },
        )
    })
    .collect();
    let _ = app.on_message(crate::msg::Msg::Logs {
        stream,
        event: crate::streams::LogEvent::Lines(lines),
    });
    check("logs_tab", &mut app);
    let _ = app.run_action(crate::keymap::Action::LogsPopOut);
    check("logs_popped", &mut app);
}

#[test]
fn snapshot_shell_tab_without_a_session() {
    let mut app = app("staging");
    crate::stream_tests::on_web_pod(&mut app);
    app.resources.detail.tab = crate::state::DetailTab::Shell;
    app.focus = crate::state::Focus::Detail;
    check("shell_tab_prompt", &mut app);
}

#[test]
fn snapshot_port_forward_dialog_and_list() {
    use crate::forwards::{ForwardDialog, ForwardState};
    let mut app = app("staging");
    crate::stream_tests::on_web_pod(&mut app);
    // A service with two ports.
    let svc = b9s_kube::models::Object(serde_json::json!({
        "kind": "Service",
        "metadata": {"name": "web", "namespace": "shop"},
        "spec": {"ports": [
            {"name": "http", "port": 80, "targetPort": 8080, "protocol": "TCP"},
            {"name": "metrics", "port": 9090, "protocol": "TCP"}
        ]}
    }));
    let target = crate::streams::StreamTarget {
        resource: b9s_kube::builtin::services(),
        namespace: "shop".to_owned(),
        name: "web".to_owned(),
        object: Some(svc.clone()),
    };
    app.modal = Some(crate::state::Modal::Forward(Box::new(ForwardDialog::new(
        target,
        b9s_kube::TargetKind::Service,
        &svc,
    ))));
    check("port_forward_dialog", &mut app);
    let _ = app.on_event(&key(KeyCode::Enter));
    crate::stream_tests::started(&mut app, crate::stream_tests::fake_forward(8080));
    // And one that failed.
    let _ = app.on_event(&ch('f'));
    let _ = app.on_event(&key(KeyCode::Enter));
    let id = app.forwards.items.last().unwrap().id;
    let _ = app.on_message(crate::msg::Msg::ForwardStarted {
        id,
        result: Err("no ready pod for web (app=web)".to_owned()),
    });
    assert!(matches!(
        app.forwards.items[1].state,
        ForwardState::Failed(_)
    ));
    app.toasts.clear();
    let _ = app.on_event(&ch('3'));
    check("port_forwards_list", &mut app);
}

/// Mixed formats: klog, JSON (info, error with a nested object, bunyan
/// fatal, `OpenTelemetry` debug), logfmt, plain and ANSI-colored lines, in
/// the web pod's Logs tab, maximized.
fn mixed_logs(app: &mut App) {
    crate::stream_tests::on_web_pod(app);
    crate::stream_tests::open_logs(
        app,
        vec![crate::streams::PodInfo {
            namespace: "shop".to_owned(),
            name: "web-7d9f-abcde".to_owned(),
            containers: vec!["web".to_owned()],
            ..crate::streams::PodInfo::default()
        }],
    );
    let stream = app.logs.as_ref().unwrap().stream;
    let lines = [
        "I1213 10:00:00.123456       1 server.go:42] Starting server on :8080",
        r#"{"time":"2026-12-13T10:00:01Z","level":"info","msg":"request served","route":"/api/cart","status":200,"ms":12}"#,
        r#"level=warn ts=2026-12-13T10:00:02Z msg="slow query" table=orders ms=812"#,
        r#"{"time":"2026-12-13T10:00:03Z","level":"error","msg":"payment failed","route":"/api/pay","status":504,"error":"upstream timeout after 30s while calling the payments service at https://payments.shop.svc.cluster.local:8443/v1/charge","ctx":{"user":"u-42","cart":["sku-1","sku-2"]}}"#,
        "plain line written by a script, with no format at all",
        "\u{1b}[32mOK\u{1b}[0m cache warmed in 120ms",
        r#"E1213 10:00:05.000001       1 reflector.go:150] watch of *v1.Pod ended with: an error on the server ("unable to decode an event from the watch stream: context canceled") has prevented the request from succeeding"#,
        r#"{"severityText":"DEBUG","body":"cache hit","key":"cart:u-42"}"#,
        r#"{"level":60,"msg":"out of memory","pid":7}"#,
    ]
    .iter()
    .enumerate()
    .map(|(i, t)| {
        (
            0,
            b9s_kube::LogLine {
                text: (*t).to_owned(),
                timestamp: Some(b9s_kube::models::Timestamp::from_unix(
                    1_796_126_400 + i64::try_from(i).unwrap(),
                )),
                truncated: false,
            },
        )
    })
    .collect();
    let _ = app.on_message(crate::msg::Msg::Logs {
        stream,
        event: crate::streams::LogEvent::Lines(lines),
    });
    let _ = screen(app, W, H);
    let _ = app.on_event(&ctrl('w'));
    let _ = app.on_event(&ch('o'));
}

/// The frame, then each row's highlighted runs (query matches; `n`'s
/// current match), which a text frame cannot show.
fn check_highlights(name: &str, app: &mut App) {
    use bmux_tui::buffer::Buffer;
    use bmux_tui::frame::Frame;
    use bmux_tui::geometry::{Point, Rect};
    use bmux_tui::paint::PaintCx;
    let frame = normalize(&screen(app, W, H));
    let mut buffer = Buffer::empty(Rect::new(0, 0, W, H));
    {
        let mut frame = Frame::new(&mut buffer);
        let mut cx = PaintCx::new(&mut frame);
        crate::view::render(app, &mut cx);
    }
    let hit = Some(b9s_theme::color(app.theme.warning));
    let current = Some(b9s_theme::color(app.theme.accent));
    let mut marks = String::new();
    for y in 0..H {
        let mut runs: Vec<(String, &str)> = Vec::new();
        for x in 0..W {
            let Some(cell) = buffer.get(Point::new(x, y)) else {
                continue;
            };
            let kind = if cell.style.bg == hit {
                "hit"
            } else if cell.style.bg == current {
                "current"
            } else {
                runs.push((String::new(), ""));
                continue;
            };
            match runs.last_mut() {
                Some((text, k)) if *k == kind => text.push_str(cell.symbol.as_ref()),
                _ => runs.push((cell.symbol.to_string(), kind)),
            }
        }
        let runs: Vec<String> = runs
            .into_iter()
            .filter(|(t, k)| !k.is_empty() && !t.is_empty())
            .map(|(t, k)| format!("{k} {t:?}"))
            .collect();
        if !runs.is_empty() {
            let _ = writeln!(marks, "row {y:>2}: {}", runs.join(", "));
        }
    }
    let file = path(name);
    let text = format!("{frame}--- highlighted ---\n{marks}");
    if std::env::var_os("B9S_UPDATE_SNAPSHOTS").is_some() {
        std::fs::write(&file, &text).unwrap();
        return;
    }
    let expected = std::fs::read_to_string(&file).unwrap_or_default();
    assert_eq!(
        expected, text,
        "{name} changed (B9S_UPDATE_SNAPSHOTS=1 rewrites it)"
    );
}

#[test]
fn snapshot_logs_levels_and_wrapping() {
    let mut app = app("staging");
    mixed_logs(&mut app);
    check("logs_levels", &mut app);
    let _ = app.on_event(&ch('w'));
    check("logs_wrap_hard", &mut app);
    let _ = app.on_event(&ch('w'));
    check("logs_wrap_off", &mut app);
    let _ = app.on_event(&ch('v'));
    check("logs_raw", &mut app);
}

#[test]
fn snapshot_logs_expanded_json_line() {
    let mut app = app("staging");
    mixed_logs(&mut app);
    // The first warning, then the error after it; enter expands it.
    let _ = app.on_event(&ch('}'));
    let _ = app.on_event(&ch('}'));
    let _ = app.on_event(&key(KeyCode::Enter));
    check("logs_expanded", &mut app);
}

#[test]
fn snapshot_logs_query_and_only_matching() {
    let mut app = app("staging");
    mixed_logs(&mut app);
    let _ = app.on_event(&ch('/'));
    for c in "f.status:>=500 | timeout".chars() {
        let _ = app.on_event(&ch(c));
    }
    let _ = app.on_event(&key(KeyCode::Enter));
    let _ = app.on_event(&ch('n'));
    check_highlights("logs_query", &mut app);
    let _ = app.on_event(&ch('m'));
    check_highlights("logs_only_matching", &mut app);
}

#[test]
fn snapshot_logs_query_helper() {
    let mut app = app("staging");
    mixed_logs(&mut app);
    let _ = app.on_event(&ch('/'));
    for c in "level:".chars() {
        let _ = app.on_event(&ch(c));
    }
    check("logs_query_helper", &mut app);
    for c in "warn /(/".chars() {
        let _ = app.on_event(&ch(c));
    }
    check("logs_query_error", &mut app);
}
