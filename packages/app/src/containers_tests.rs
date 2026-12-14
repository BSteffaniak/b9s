//! A pod's containers: `enter` on a pod, history, and the keys that act on
//! one container with no picker.

use b9s_kube::models::Object;
use bmux_keyboard::KeyCode;
use bmux_tui::event::Event;
use serde_json::json;

use crate::fixtures::{feed, live};
use crate::msg::Msg;
use crate::source::{Feed, Snapshot};
use crate::state::{App, DetailTab, Focus, Modal, Screen, Target};
use crate::tests::{app, ch, key, screen};

const W: u16 = 120;
const H: u16 = 36;

fn press(app: &mut App, event: &Event) {
    let _ = app.on_event(event);
}

/// `web-7d9f-abcde` with an init container, a sidecar, two containers and
/// an ephemeral one.
pub fn pod() -> Object {
    Object(json!({
        "apiVersion": "v1",
        "kind": "Pod",
        "metadata": {
            "name": "web-7d9f-abcde", "namespace": "shop", "uid": "uid-web-7d9f-abcde",
            "creationTimestamp": "2026-12-01T11:00:00Z", "labels": {"app": "web"}
        },
        "spec": {
            "nodeName": "node-1",
            "initContainers": [
                {"name": "migrate", "image": "example.com/migrate:1.2"},
                {"name": "mesh", "image": "example.com/mesh:3", "restartPolicy": "Always",
                 "ports": [{"name": "admin", "containerPort": 15000}]}
            ],
            "containers": [
                {"name": "web", "image": "example.com/web:1.2",
                 "ports": [{"name": "http", "containerPort": 8080}],
                 "livenessProbe": {"httpGet": {"path": "/healthz", "port": 8080}},
                 "readinessProbe": {"httpGet": {"path": "/ready", "port": "http"}},
                 "resources": {"requests": {"cpu": "100m", "memory": "128Mi"},
                               "limits": {"cpu": "500m", "memory": "256Mi"}}},
                {"name": "cache", "image": "example.com/cache:7",
                 "ports": [{"containerPort": 6379}],
                 "startupProbe": {"tcpSocket": {"port": 6379}},
                 "resources": {"requests": {"memory": "64Mi"}}}
            ],
            "ephemeralContainers": [{"name": "debugger", "image": "busybox:1.36"}]
        },
        "status": {
            "phase": "Running",
            "initContainerStatuses": [
                {"name": "migrate", "ready": false, "restartCount": 0,
                 "state": {"terminated": {"reason": "Completed", "exitCode": 0}}},
                {"name": "mesh", "ready": true, "restartCount": 0, "state": {"running": {}}}
            ],
            "containerStatuses": [
                {"name": "web", "ready": true, "restartCount": 0, "state": {"running": {}}},
                {"name": "cache", "ready": false, "restartCount": 3,
                 "state": {"waiting": {"reason": "CrashLoopBackOff"}},
                 "lastState": {"terminated": {"reason": "OOMKilled", "exitCode": 137}}}
            ],
            "ephemeralContainerStatuses": [
                {"name": "debugger", "ready": false, "restartCount": 0,
                 "state": {"terminated": {"reason": "Completed", "exitCode": 0}}}
            ]
        }
    }))
}

/// Pods listed, `web-7d9f-abcde` selected, `enter`, its containers listed.
pub fn on_containers(app: &mut App) {
    live(app);
    let _ = screen(app, W, H);
    press(app, &ch('j'));
    press(app, &key(KeyCode::Enter));
    assert!(app.in_containers(), "enter on a pod opens its containers");
    feed(
        app,
        Feed::Table,
        Snapshot::Table(crate::containers::table(&[(
            b9s_kube::builtin::pods(),
            vec![pod()],
        )])),
    );
}

/// Move the cursor to the container named `name`.
fn select(app: &mut App, name: &str) {
    press(app, &ch('g'));
    while app.selected_row_name().as_deref() != Some(name) {
        let before = app.resources.list.rows.selected;
        press(app, &ch('j'));
        assert_ne!(before, app.resources.list.rows.selected, "no row {name}");
    }
}

#[test]
fn enter_on_a_pod_lists_its_containers_and_back_returns_to_the_pod() {
    let mut app = app("staging");
    on_containers(&mut app);
    // The feed lists the pod alone, in its namespace.
    let spec = app
        .wanted_feeds()
        .into_iter()
        .find(|s| s.feed == Feed::Table)
        .expect("a table feed");
    assert_eq!(spec.namespace.as_deref(), Some("shop"));
    assert_eq!(
        spec.graph[0].field_selector.as_deref(),
        Some("metadata.name=web-7d9f-abcde")
    );
    assert_eq!(
        app.current_target(),
        Target::Containers {
            namespace: "shop".to_owned(),
            pod: "web-7d9f-abcde".to_owned()
        }
    );
    // The table alone (maximized), every column.
    press(&mut app, &crate::tests::ctrl('w'));
    press(&mut app, &ch('o'));
    let text = screen(&mut app, 240, H);
    press(&mut app, &crate::tests::ctrl('w'));
    press(&mut app, &ch('o'));
    for want in [
        "migrate",
        "sidecar",
        "ephemeral",
        "OOMKilled (exit 137)",
        "L:http:8080/healthz",
    ] {
        assert!(text.contains(want), "{want}\n{text}");
    }
    // esc: back to the pods, at the pod.
    press(&mut app, &key(KeyCode::Escape));
    assert!(!app.in_containers());
    assert_eq!(app.resources.kind, "pods");
    feed(
        &mut app,
        Feed::Table,
        Snapshot::Table(crate::fixtures::pods()),
    );
    assert_eq!(app.selected_row_name().as_deref(), Some("web-7d9f-abcde"));
    // ] goes forward into them again, [ back out.
    press(&mut app, &ch(']'));
    assert!(app.in_containers());
    press(&mut app, &ch('['));
    assert!(!app.in_containers());
    assert_eq!(app.tab, Screen::Resources);
}

#[test]
fn a_container_row_details_its_pod_and_enter_shows_it() {
    let mut app = app("staging");
    on_containers(&mut app);
    select(&mut app, "cache");
    let target = app.detail_target().expect("a detail");
    assert_eq!(target.name, "web-7d9f-abcde");
    assert_eq!(target.resource.kind, "Pod");
    assert_eq!(target.uid.as_deref(), Some("uid-web-7d9f-abcde"));
    press(&mut app, &key(KeyCode::Enter));
    assert!(app.in_containers(), "enter on a container opens the detail");
    assert_eq!(app.focus, crate::state::Focus::Detail);
}

#[test]
fn logs_shell_attach_and_forward_act_on_the_rows_container() {
    let mut app = app("staging");
    on_containers(&mut app);
    select(&mut app, "cache");
    // l: that container's logs, no picker even when the pod has several.
    press(&mut app, &ch('l'));
    let id = app.logs.as_ref().expect("logs").stream;
    assert_eq!(
        app.logs.as_ref().unwrap().container.as_deref(),
        Some("cache")
    );
    let _ = app.on_message(Msg::LogsResolved {
        stream: id,
        result: Ok(vec![crate::streams::PodInfo::of(&pod())]),
    });
    assert!(app.modal.is_none(), "no container picker");
    let view = app.logs.as_ref().unwrap();
    assert_eq!(view.plan.as_ref().unwrap().sources.len(), 1);
    assert_eq!(
        view.plan.as_ref().unwrap().sources[0].container.as_deref(),
        Some("cache")
    );
    // Moving to another container follows it.
    press(&mut app, &key(KeyCode::Escape));
    select(&mut app, "web");
    let _ = app.follow_logs();
    assert_eq!(app.logs.as_ref().unwrap().container.as_deref(), Some("web"));
    // s: a shell in that container (staging asks nothing).
    let _ = app.set_detail_tab(DetailTab::Describe);
    app.focus = Focus::List;
    select(&mut app, "cache");
    press(&mut app, &ch('s'));
    let session = app
        .shell
        .as_ref()
        .expect("a session")
        .sessions
        .last()
        .unwrap();
    assert_eq!(session.plan().unwrap().pod, "web-7d9f-abcde");
    assert_eq!(session.plan().unwrap().container.as_deref(), Some("cache"));
    // a: attach to another (the shell keeps every key but ctrl+]).
    app.focus = Focus::List;
    select(&mut app, "mesh");
    press(&mut app, &ch('a'));
    let session = app.shell.as_ref().unwrap().sessions.last().unwrap();
    assert_eq!(
        session.plan().unwrap().kind,
        crate::streams::SessionKind::Attach
    );
    assert_eq!(session.plan().unwrap().container.as_deref(), Some("mesh"));
    // f: the dialog offers that container's ports only.
    app.focus = Focus::List;
    select(&mut app, "mesh");
    press(&mut app, &ch('f'));
    let Some(Modal::Forward(dialog)) = &app.modal else {
        panic!("the forward dialog");
    };
    assert_eq!(
        dialog.ports.iter().map(|p| p.port).collect::<Vec<_>>(),
        [15000]
    );
    assert_eq!(dialog.target.name, "web-7d9f-abcde");
}

#[test]
fn enter_elsewhere_still_opens_the_detail() {
    let mut app = app("staging");
    live(&mut app);
    let _ = app.show_kind("deploy");
    press(&mut app, &key(KeyCode::Enter));
    assert!(!app.in_containers());
}

#[test]
fn snapshot_containers() {
    let mut app = app("staging");
    on_containers(&mut app);
    select(&mut app, "cache");
    // The table alone (maximized): every column.
    press(&mut app, &crate::tests::ctrl('w'));
    press(&mut app, &ch('o'));
    crate::snapshots::check("containers", &mut app);
}
