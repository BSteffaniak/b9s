//! The overview (`4`) and metrics: what it summarizes, metrics and their
//! absence, jumping to a problem's object, and the metrics columns in the
//! pods table.

use std::sync::Arc;

use b9s_kube::models::{NodeMetrics, Object, PodMetrics, Quantity};
use bmux_keyboard::KeyCode;
use serde_json::json;

use crate::fixtures::{connect, feed, namespaces, pods};
use crate::metrics::MetricsUpdate;
use crate::msg::Msg;
use crate::source::{Feed, Snapshot};
use crate::state::{App, Column, Screen};
use crate::tests::{app, ch, key, screen};

fn node(name: &str, ready: bool, cordoned: bool) -> Object {
    Object::new(json!({
        "apiVersion": "v1", "kind": "Node",
        "metadata": {"name": name, "labels": {"node-role.kubernetes.io/worker": ""}},
        "spec": {"unschedulable": cordoned},
        "status": {
            "allocatable": {"cpu": "4", "memory": "16Gi"},
            "conditions": [{"type": "Ready", "status": if ready { "True" } else { "False" }}],
        },
    }))
}

fn pod(name: &str, node: &str, phase: &str, waiting: Option<&str>, restarts: u64) -> Object {
    let state = waiting.map_or_else(
        || json!({"running": {}}),
        |r| json!({"waiting": {"reason": r}}),
    );
    Object::new(json!({
        "apiVersion": "v1", "kind": "Pod",
        "metadata": {"name": name, "namespace": "shop", "uid": format!("uid-{name}"),
                     "labels": {"app": name.split('-').next().unwrap_or_default()}},
        "spec": {"nodeName": node, "containers": [{"name": "app", "resources": {
            "requests": {"cpu": "500m", "memory": "1Gi"},
            "limits": {"cpu": "1", "memory": "2Gi"}}}]},
        "status": {"phase": phase, "containerStatuses": [{"name": "app", "restartCount": restarts, "state": state}]},
    }))
}

/// A summary of a small `shop`.
fn summary() -> crate::overview::Summary {
    let resources = crate::fixtures::discovery();
    let find = |kind: &str| {
        resources
            .iter()
            .find(|r| r.kind == kind && (r.group.is_empty() || r.group == "apps"))
            .cloned()
            .unwrap()
    };
    crate::overview::summarize(
        &[
            (
                find("Node"),
                vec![node("node-1", true, false), node("node-2", false, true)],
            ),
            (
                find("Pod"),
                vec![
                    pod("web-7d9f-abcde", "node-1", "Running", None, 0),
                    pod(
                        "web-7d9f-fghij",
                        "node-1",
                        "Running",
                        Some("CrashLoopBackOff"),
                        7,
                    ),
                    pod(
                        "api-5c4b-xyz12",
                        "node-2",
                        "Pending",
                        Some("ImagePullBackOff"),
                        0,
                    ),
                    pod("worker-6b8c-klmno", "node-2", "Succeeded", None, 0),
                ],
            ),
            (
                find("Deployment"),
                vec![Object::new(json!({
                    "metadata": {"name": "web", "namespace": "shop"},
                    "spec": {"replicas": 2}, "status": {"availableReplicas": 1}}))],
            ),
            (
                find("Event"),
                vec![Object::new(json!({
                    "metadata": {"name": "e1", "namespace": "shop"}, "type": "Warning",
                    "reason": "BackOff", "message": "Back-off restarting failed container app",
                    "count": 12, "lastTimestamp": "2026-12-01T11:58:00Z",
                    "involvedObject": {"kind": "Pod", "name": "web-7d9f-fghij"}}))],
            ),
        ],
        Vec::new(),
    )
}

/// Node metrics, as `n` polls (cpu grows each time).
fn node_metrics(app: &mut App, polls: i128) {
    for i in 1..=polls {
        let identity = app.metrics_feed.clone().expect("polling metrics");
        let node = |name: &str, cpu: i128| NodeMetrics {
            name: name.to_owned(),
            cpu: Quantity::from_millis(cpu),
            memory: Quantity::from_units(6 << 30),
            ..NodeMetrics::default()
        };
        let _ = app.on_message(Msg::Metrics(Box::new(MetricsUpdate {
            identity,
            pods: Ok(None),
            nodes: Ok(Some(vec![
                node("node-1", 300 * i),
                node("node-2", 100 + 50 * i),
            ])),
            asked_pods: false,
            asked_nodes: true,
        })));
    }
}

/// Connected, on the overview with its summary.
fn overview() -> App {
    let mut app = app("staging");
    connect(&mut app);
    feed(&mut app, Feed::Namespaces, Snapshot::Table(namespaces()));
    let _ = app.on_event(&ch('4'));
    assert_eq!(app.tab, Screen::Overview);
    feed(
        &mut app,
        Feed::Overview,
        Snapshot::Overview(Arc::new(summary())),
    );
    app
}

#[test]
fn the_overview_is_tab_four_and_polls_node_metrics_only_while_shown() {
    let mut app = app("staging");
    connect(&mut app);
    assert!(
        app.metrics_feed
            .as_deref()
            .is_some_and(|m| m.contains("|shop|false|")),
        "the pods table polls the namespace's pods"
    );
    let _ = app.on_event(&ch('4'));
    assert!(app.feeds.contains_key(&Feed::Overview));
    let kinds: Vec<String> = app
        .overview_kinds()
        .iter()
        .map(|k| k.resource.plural.clone())
        .collect();
    assert_eq!(kinds, ["nodes", "pods", "deployments", "events"]);
    let events = app
        .overview_kinds()
        .into_iter()
        .find(|k| k.resource.plural == "events")
        .unwrap();
    assert_eq!(events.field_selector.as_deref(), Some("type=Warning"));
    assert!(
        app.metrics_feed
            .as_deref()
            .is_some_and(|m| m.contains("|-|true|"))
    );
    let _ = app.on_event(&ch('2'));
    assert!(
        !app.feeds.contains_key(&Feed::Overview),
        "stopped off screen"
    );
    assert!(
        app.metrics_feed.is_none(),
        "no metrics on the events screen"
    );
}

#[test]
fn snapshot_overview() {
    let mut app = overview();
    node_metrics(&mut app, 12);
    crate::snapshots::check("overview", &mut app);
}

#[test]
fn snapshot_overview_without_metrics() {
    let mut app = overview();
    let identity = app.metrics_feed.clone().unwrap();
    let _ = app.on_message(Msg::Metrics(Box::new(MetricsUpdate {
        identity,
        pods: Ok(None),
        nodes: Ok(None),
        asked_pods: false,
        asked_nodes: true,
    })));
    let text = screen(&mut app, 120, 36);
    assert!(
        text.contains("metrics unavailable (no metrics-server)"),
        "{text}"
    );
    assert!(text.contains("✗ pod/web-7d9f-fghij"), "{text}");
}

#[test]
fn enter_shows_a_problem_in_its_table_and_v_in_the_graph() {
    let mut app = overview();
    let _ = screen(&mut app, 120, 36);
    // Problems: the crash loop, the image pull, node-2, then the deployment.
    let labels: Vec<String> = app
        .overview
        .visible
        .iter()
        .map(|i| app.overview.summary.as_ref().unwrap().problems[*i].label())
        .collect();
    assert_eq!(
        labels,
        [
            "pod/web-7d9f-fghij",
            "pod/api-5c4b-xyz12",
            "node/node-2",
            "deployment/web"
        ]
    );
    // The filter narrows them.
    let _ = app.on_event(&ch('/'));
    for c in "image".chars() {
        let _ = app.on_event(&ch(c));
    }
    assert_eq!(app.overview.visible.len(), 1);
    let _ = app.on_event(&key(KeyCode::Escape));
    assert_eq!(app.overview.visible.len(), 4);
    let _ = app.on_event(&key(KeyCode::Enter));

    assert_eq!(app.tab, Screen::Resources);
    assert_eq!(app.resources.kind, "pods");
    feed(&mut app, Feed::Table, Snapshot::Table(pods()));
    assert_eq!(app.selected_row_name().as_deref(), Some("web-7d9f-fghij"));
    // Back, and V on the deployment opens the graph at it.
    let _ = app.on_event(&ch('4'));
    feed(
        &mut app,
        Feed::Overview,
        Snapshot::Overview(Arc::new(summary())),
    );
    for _ in 0..3 {
        let _ = app.on_event(&ch('j'));
    }
    let _ = app.on_event(&ch('V'));
    assert_eq!(app.tab, Screen::Resources);
    assert!(app.graph_active());
    assert_eq!(
        app.resources
            .graph
            .selected
            .as_ref()
            .map(|k| k.name.as_str()),
        Some("web")
    );
}

#[test]
fn help_opens_at_the_section_for_the_screen() {
    let mut app = overview();
    let _ = app.on_event(&ch('?'));
    let Some(crate::state::Modal::Help { scroll }) = app.modal else {
        panic!("help");
    };
    let lines = crate::view::modals::help_lines(&app.keymap);
    assert!(matches!(
        lines[scroll],
        crate::view::modals::HelpLine::Section("Overview")
    ));
    app.modal = None;
    let _ = app.on_event(&ch('1'));
    let _ = app.on_event(&ch('?'));
    let Some(crate::state::Modal::Help { scroll }) = app.modal else {
        panic!("help");
    };
    assert!(matches!(
        lines[scroll],
        crate::view::modals::HelpLine::Section("Resources")
    ));
}

#[test]
fn pod_tables_get_metrics_columns_sortable_and_tinted() {
    let mut app = app("staging");
    crate::fixtures::live(&mut app);
    // The fixture's rows carry metadata only: give two of them containers.
    let mut table = pods();
    table.rows[1].object = Some(pod("web-7d9f-abcde", "node-1", "Running", None, 0));
    table.rows[2].object = Some(pod("web-7d9f-fghij", "node-1", "Running", None, 7));
    feed(&mut app, Feed::Table, Snapshot::Table(table));
    let identity = app.metrics_feed.clone().expect("pods are polled");
    assert!(identity.contains("|shop|false|"), "{identity}");
    let usage = |name: &str, cpu: i128, mem: i128| PodMetrics {
        name: name.to_owned(),
        namespace: "shop".to_owned(),
        containers: vec![b9s_kube::models::ContainerMetrics {
            name: "app".to_owned(),
            cpu: Quantity::from_millis(cpu),
            memory: Quantity::from_units(mem << 20),
        }],
        ..PodMetrics::default()
    };
    let _ = app.on_message(Msg::Metrics(Box::new(MetricsUpdate {
        identity,
        pods: Ok(Some(vec![
            usage("web-7d9f-abcde", 400, 512),
            usage("web-7d9f-fghij", 950, 1900),
        ])),
        nodes: Ok(None),
        asked_pods: true,
        asked_nodes: false,
    })));
    let names: Vec<String> = app.columns().iter().map(|c| app.column_name(*c)).collect();
    assert_eq!(
        names,
        [
            "Name", "Ready", "Status", "Restarts", "CPU", "MEM", "%CPU/R", "%CPU/L", "%MEM/R",
            "%MEM/L", "Age"
        ]
    );
    let _ = app.sort_by("%CPU/R", Some(true));
    let first = app.resources.visible[0];
    assert_eq!(first, 2, "web-7d9f-fghij uses the most of its requests");
    assert_eq!(
        app.cell(
            first,
            &app.resources.table.as_ref().unwrap().rows[first],
            Column::Metric(crate::metrics::Metric::CpuOfRequest)
        ),
        "190%"
    );
    // The table maximized, so every column shows.
    let _ = screen(&mut app, 120, 36);
    let _ = app.on_event(&crate::tests::ctrl('w'));
    let _ = app.on_event(&ch('o'));
    crate::snapshots::check("pod_metrics", &mut app);
}

#[test]
fn the_filter_cache_follows_new_snapshots_and_saved_filters() {
    let mut app = app("staging");
    crate::fixtures::live(&mut app);
    let _ = app.on_event(&ch('/'));
    for c in "name:web".chars() {
        let _ = app.on_event(&ch(c));
    }
    assert_eq!(app.resources.visible.len(), 2);
    // A new snapshot with one web pod gone: filtered again from its rows.
    let mut table = pods();
    table.rows.remove(2);
    feed(&mut app, Feed::Table, Snapshot::Table(table));
    assert_eq!(app.resources.visible.len(), 1);
    // The same text meaning something else (a saved filter redefined).
    let _ = app.on_event(&key(KeyCode::Escape));
    app.config.filters.resources.insert(
        "mine".to_owned(),
        b9s_config::SavedFilter {
            filter: "name:api".to_owned(),
            ..b9s_config::SavedFilter::default()
        },
    );
    app.resources.list.filter.set("@mine");
    app.refilter_resources(false);
    assert_eq!(app.selected_row_name().as_deref(), Some("api-5c4b-xyz12"));
    app.config.filters.resources.get_mut("mine").unwrap().filter = "worker".to_owned();
    app.refilter_resources(false);
    assert_eq!(
        app.selected_row_name().as_deref(),
        Some("worker-6b8c-klmno")
    );
}
