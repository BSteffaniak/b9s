//! `:workloads` (`:wk`): every workload kind in one table.
//!
//! Deployments, `StatefulSets`, `DaemonSets`, `ReplicaSets` no one owns,
//! Jobs and `CronJobs`, with how many are ready of how many wanted and one
//! status: healthy,
//! progressing, degraded, failed or suspended (from `b9s_graph`'s health,
//! as the graph and the overview read it).
//!
//! A synthetic kind ([`crate::synthetic`]) fed by a reflector per kind it
//! lists, folded off the UI thread. `enter` jumps to the row's own kind,
//! at the object; `V` shows the graph of every workload kind (and what
//! connects to them); the detail is the object's own.

use b9s_kube::models::{ApiResource, Object, Table, TableColumn, TableRow, Timestamp};
use bmux_tui_runtime::Update;
use serde_json::{Value, json};

use crate::msg::Msg;
use crate::source::GraphKind;
use crate::state::App;

/// The synthetic kind's group (no cluster serves it).
pub const GROUP: &str = "b9s.dev";
/// The synthetic kind.
pub const KIND: &str = "Workload";

/// The kinds it lists: `(group, plural)`.
pub const KINDS: [(&str, &str); 6] = [
    ("apps", "deployments"),
    ("apps", "statefulsets"),
    ("apps", "daemonsets"),
    ("apps", "replicasets"),
    ("batch", "jobs"),
    ("batch", "cronjobs"),
];

/// The workloads kind.
#[must_use]
pub fn resource() -> ApiResource {
    ApiResource {
        group: GROUP.to_owned(),
        version: "v1".to_owned(),
        kind: KIND.to_owned(),
        plural: "workloads".to_owned(),
        singular: "workload".to_owned(),
        short_names: vec!["wk".to_owned()],
        namespaced: true,
        verbs: vec!["list".to_owned()],
        categories: Vec::new(),
    }
}

/// Whether `resource` is the workloads kind.
#[must_use]
pub fn is_workloads(resource: &ApiResource) -> bool {
    resource.group == GROUP && resource.kind == KIND
}

/// The kinds the feed lists (those discovery has, listable and
/// watchable).
#[must_use]
pub fn feed_kinds(resources: &[ApiResource]) -> Vec<GraphKind> {
    KINDS
        .iter()
        .filter_map(|(group, plural)| {
            resources.iter().find(|r| {
                r.group == *group
                    && r.plural == *plural
                    && r.supports("list")
                    && r.supports("watch")
            })
        })
        .map(|r| GraphKind::new(r.clone()))
        .collect()
}

/// A workload's status word: `healthy`, `progressing`, `degraded`,
/// `failed`, `suspended` (or `unknown`).
#[must_use]
pub fn status(object: &Object) -> &'static str {
    let summary = b9s_graph::health::summarize(object);
    if summary.text == "Suspended" {
        return "suspended";
    }
    match summary.health {
        b9s_graph::Health::Ok => "healthy",
        b9s_graph::Health::Progressing => "progressing",
        b9s_graph::Health::Warning => "degraded",
        b9s_graph::Health::Failed => "failed",
        b9s_graph::Health::Unknown => "unknown",
    }
}

/// Ready of wanted (`2/3`), or `-` where that means nothing (a
/// `CronJob`: its Jobs have their own).
#[must_use]
pub fn ready(object: &Object) -> String {
    if object.kind() == Some("CronJob") {
        let active = object
            .pointer("/status/active")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        return format!("{active} active");
    }
    b9s_graph::health::summarize(object)
        .ready
        .map_or_else(|| "-".to_owned(), |(r, w)| format!("{r}/{w}"))
}

/// Whether a `ReplicaSet` (or anything) has an owner (a Deployment's
/// `ReplicaSets` are listed as the Deployment).
fn owned(object: &Object) -> bool {
    !object.owner_references().is_empty()
}

/// The workloads table.
#[must_use]
pub fn table(kinds: &[(ApiResource, Vec<Object>)], now: Timestamp) -> Table {
    let column = |name: &str| TableColumn {
        name: name.to_owned(),
        type_: "string".to_owned(),
        format: if name == "Name" { "name" } else { "" }.to_owned(),
        description: String::new(),
        priority: 0,
    };
    let mut rows = Vec::new();
    for (resource, objects) in kinds {
        for object in objects {
            if resource.kind == "ReplicaSet" && owned(object) {
                continue;
            }
            let age = object
                .creation_timestamp()
                .map_or_else(|| "-".to_owned(), |t| t.age_at(now));
            let mut object = object.clone();
            // Rows know their kind even when the list left it out.
            object.fill_type(&resource.api_version(), &resource.kind);
            rows.push(TableRow {
                cells: vec![
                    json!(resource.kind),
                    json!(object.name()),
                    json!(ready(&object)),
                    json!(status(&object)),
                    json!(age),
                ],
                object: Some(object),
            });
        }
    }
    Table {
        column_definitions: ["Kind", "Name", "Ready", "Status", "Age"]
            .iter()
            .map(|n| column(n))
            .collect(),
        rows,
        metadata: Value::Null,
    }
}

/// The kind a workload row's object is, as discovery has it.
#[must_use]
pub fn row_resource(resources: &[ApiResource], object: &Object) -> Option<ApiResource> {
    let kind = object.kind()?;
    let group = object
        .api_version()
        .and_then(|v| v.split_once('/'))
        .map_or("", |(g, _)| g);
    resources
        .iter()
        .find(|r| r.group == group && r.kind == kind)
        .cloned()
}

/// The graph's selection with nothing typed: every workload kind and what
/// connects to them.
#[must_use]
pub fn graph_selection() -> String {
    "+(kind:Deployment or kind:StatefulSet or kind:DaemonSet or kind:ReplicaSet or kind:Job or kind:CronJob)+"
        .to_owned()
}

impl App {
    /// `enter` on a workload: its own kind's table, at it.
    pub fn open_workload(&mut self) -> Update<Msg> {
        let Some(object) = self.selected_row().and_then(|r| r.object.clone()) else {
            return Update::none();
        };
        let Some(resource) = row_resource(&self.cluster.resources, &object) else {
            return Update::none();
        };
        let kind = self.kind_name(&resource);
        let update = self.show_kind(&kind);
        self.resources.restore = Some(object.name().to_owned());
        update
    }

    /// Whether the table is `:workloads`.
    #[must_use]
    pub fn in_workloads(&self) -> bool {
        self.resources.resource.as_ref().is_some_and(is_workloads)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds() -> Vec<(ApiResource, Vec<Object>)> {
        let deploy = |name: &str, replicas: u64, ready: u64| {
            Object(json!({
                "apiVersion": "apps/v1", "kind": "Deployment",
                "metadata": {"name": name, "namespace": "shop", "creationTimestamp": "2026-12-01T11:00:00Z"},
                "spec": {"replicas": replicas},
                "status": {"replicas": replicas, "readyReplicas": ready, "updatedReplicas": replicas}
            }))
        };
        let rs = |name: &str, owner: bool| {
            let mut meta = json!({"name": name, "namespace": "shop"});
            if owner {
                meta["ownerReferences"] = json!([{"apiVersion": "apps/v1", "kind": "Deployment", "name": "web", "uid": "d"}]);
            }
            Object(
                json!({"apiVersion": "apps/v1", "kind": "ReplicaSet", "metadata": meta,
                "spec": {"replicas": 1}, "status": {"replicas": 1, "readyReplicas": 1}}),
            )
        };
        vec![
            (
                b9s_kube::builtin::deployments(),
                vec![
                    deploy("web", 3, 3),
                    deploy("api", 2, 1),
                    deploy("cart", 2, 0),
                ],
            ),
            (
                b9s_kube::builtin::replica_sets(),
                vec![rs("web-7d9f", true), rs("legacy", false)],
            ),
            (
                b9s_kube::builtin::cron_jobs(),
                vec![Object(
                    json!({"metadata": {"name": "nightly", "namespace": "shop"},
                    "spec": {"suspend": true}}),
                )],
            ),
            (
                b9s_kube::builtin::jobs(),
                vec![Object(
                    json!({"metadata": {"name": "migrate", "namespace": "shop"},
                    "spec": {"completions": 1},
                    "status": {"failed": 3, "conditions": [{"type": "Failed", "status": "True", "reason": "BackoffLimitExceeded"}]}}),
                )],
            ),
        ]
    }

    #[test]
    fn every_workload_kind_in_one_table_without_owned_replicasets() {
        let now = Timestamp::parse("2026-12-01T12:00:00Z").unwrap();
        let table = table(&kinds(), now);
        let rows: Vec<Vec<String>> = table
            .rows
            .iter()
            .map(|r| (0..r.cells.len()).map(|i| r.cell_text(i)).collect())
            .collect();
        let names: Vec<(&str, &str)> = rows
            .iter()
            .map(|r| (r[0].as_str(), r[1].as_str()))
            .collect();
        assert_eq!(
            names,
            [
                ("Deployment", "web"),
                ("Deployment", "api"),
                ("Deployment", "cart"),
                ("ReplicaSet", "legacy"),
                ("CronJob", "nightly"),
                ("Job", "migrate"),
            ]
        );
        assert_eq!(rows[0][2], "3/3");
        assert_eq!(rows[0][3], "healthy");
        assert_eq!(rows[1][3], "degraded");
        assert_eq!(rows[2][3], "failed");
        assert_eq!(rows[4][2], "0 active");
        assert_eq!(rows[4][3], "suspended");
        assert_eq!(rows[5][3], "failed");
        assert_eq!(rows[0][4], "60m");
        // Rows carry their kind.
        let object = table.rows[4].object.as_ref().unwrap();
        assert_eq!(object.kind(), Some("CronJob"));
        let resources = vec![b9s_kube::builtin::cron_jobs()];
        assert_eq!(
            row_resource(&resources, object).map(|r| r.plural),
            Some("cronjobs".to_owned())
        );
    }
}

#[cfg(test)]
mod app_tests {
    use bmux_keyboard::KeyCode;
    use serde_json::json;

    use super::*;
    use crate::fixtures::{connect_with, feed, graph_discovery, namespaces};
    use crate::source::{Feed, Snapshot};
    use crate::tests::{app, ch, key, screen};

    fn objects() -> Vec<(ApiResource, Vec<Object>)> {
        let meta = |name: &str, ns: &str| {
            json!({"name": name, "namespace": ns, "uid": format!("uid-{name}"),
                   "creationTimestamp": "2026-11-28T12:00:00Z"})
        };
        vec![
            (
                b9s_kube::builtin::deployments(),
                vec![
                    Object(
                        json!({"apiVersion": "apps/v1", "kind": "Deployment", "metadata": meta("web", "shop"),
                        "spec": {"replicas": 3}, "status": {"replicas": 3, "readyReplicas": 3, "updatedReplicas": 3}}),
                    ),
                    Object(
                        json!({"apiVersion": "apps/v1", "kind": "Deployment", "metadata": meta("api", "shop"),
                        "spec": {"replicas": 2}, "status": {"replicas": 3, "readyReplicas": 1, "updatedReplicas": 1}}),
                    ),
                ],
            ),
            (
                b9s_kube::builtin::stateful_sets(),
                vec![Object(
                    json!({"apiVersion": "apps/v1", "kind": "StatefulSet", "metadata": meta("db", "payments"),
                    "spec": {"replicas": 3}, "status": {"replicas": 3, "readyReplicas": 2, "updatedReplicas": 3}}),
                )],
            ),
            (
                b9s_kube::builtin::daemon_sets(),
                vec![Object(
                    json!({"apiVersion": "apps/v1", "kind": "DaemonSet", "metadata": meta("fluentd", "kube-system"),
                    "status": {"desiredNumberScheduled": 2, "numberReady": 2, "updatedNumberScheduled": 2}}),
                )],
            ),
            (
                b9s_kube::builtin::cron_jobs(),
                vec![Object(
                    json!({"apiVersion": "batch/v1", "kind": "CronJob", "metadata": meta("nightly", "shop"),
                    "spec": {"suspend": true}}),
                )],
            ),
            (
                b9s_kube::builtin::jobs(),
                vec![Object(
                    json!({"apiVersion": "batch/v1", "kind": "Job", "metadata": meta("migrate", "payments"),
                    "spec": {"completions": 1},
                    "status": {"conditions": [{"type": "Failed", "status": "True", "reason": "BackoffLimitExceeded"}]}}),
                )],
            ),
        ]
    }

    fn on_workloads(app: &mut App) {
        connect_with(app, graph_discovery());
        feed(app, Feed::Namespaces, Snapshot::Table(namespaces()));
        let _ = app.set_namespace(None);
        let _ = app.show_kind("wk");
        assert!(app.in_workloads(), "`:wk` is the workloads");
        feed(
            app,
            Feed::Table,
            Snapshot::Table(table(&objects(), crate::fixtures::now())),
        );
    }

    #[test]
    fn workloads_list_every_kind_feed_from_reflectors_and_jump_to_their_own() {
        let mut app = app("staging");
        on_workloads(&mut app);
        let spec = app
            .wanted_feeds()
            .into_iter()
            .find(|s| s.feed == Feed::Table)
            .unwrap();
        assert_eq!(
            spec.graph
                .iter()
                .map(|k| k.resource.plural.as_str())
                .collect::<Vec<_>>(),
            [
                "deployments",
                "statefulsets",
                "daemonsets",
                "replicasets",
                "jobs",
                "cronjobs"
            ]
        );
        let text = screen(&mut app, 120, 36);
        for want in ["fluentd", "suspended", "degraded", "failed", "healthy"] {
            assert!(text.contains(want), "{want}\n{text}");
        }
        // Filterable.
        press_all(&mut app, "/status:failed");
        press(&mut app, &key(KeyCode::Enter));
        assert_eq!(app.resources.visible.len(), 1);
        assert_eq!(app.selected_row_name().as_deref(), Some("migrate"));
        // The detail is the Job's own.
        assert_eq!(app.detail_target().unwrap().resource.kind, "Job");
        // enter: the Jobs table, at it.
        press(&mut app, &key(KeyCode::Enter));
        assert_eq!(app.resources.kind, "jobs");
        assert_eq!(app.resources.restore.as_deref(), Some("migrate"));
    }

    #[test]
    fn the_graph_shows_every_workload_kind() {
        let mut app = app("staging");
        on_workloads(&mut app);
        assert!(
            app.graph_selection_text()
                .starts_with("+(kind:Deployment or")
        );
        press(&mut app, &ch('V'));
        assert!(app.graph_active());
    }

    #[test]
    fn snapshot_workloads() {
        let mut app = app("staging");
        on_workloads(&mut app);
        crate::snapshots::check("workloads", &mut app);
    }

    fn press(app: &mut App, event: &bmux_tui::event::Event) {
        let _ = app.on_event(event);
    }

    fn press_all(app: &mut App, text: &str) {
        for c in text.chars() {
            press(app, &ch(c));
        }
    }
}
