//! Fixture clusters for headless tests: discovery, tables and objects with
//! neutral names (namespace `shop`, deployment `web`), fed to the app as the
//! runtime would deliver them.

use b9s_kube::models::{ApiResource, Object, Table, TableColumn, TableRow, Timestamp};
use b9s_kube::{Client, Kubeconfig};
use serde_json::{Value, json};

use crate::msg::Msg;
use crate::source::{Feed, FeedStatus, FeedUpdate, Snapshot};
use crate::state::App;

/// A client for `context` that is never used to talk to anything.
#[must_use]
pub fn client(context: &str) -> Client {
    let config = Kubeconfig::from_yaml(
        &format!(
            "apiVersion: v1
kind: Config
clusters:
- name: example
  cluster:
    server: https://example.com
contexts:
- name: {context}
  context:
    cluster: example
    user: example
    namespace: shop
users:
- name: example
  user:
    token: not-a-real-token
"
        ),
        None,
    )
    .expect("kubeconfig");
    Client::from_kubeconfig(&config, context).expect("client")
}

fn resource(
    group: &str,
    kind: &str,
    plural: &str,
    short: &[&str],
    namespaced: bool,
) -> ApiResource {
    ApiResource {
        group: group.to_owned(),
        version: "v1".to_owned(),
        kind: kind.to_owned(),
        plural: plural.to_owned(),
        singular: kind.to_ascii_lowercase(),
        short_names: short.iter().map(|s| (*s).to_owned()).collect(),
        namespaced,
        verbs: vec!["get".to_owned(), "list".to_owned(), "watch".to_owned()],
        categories: Vec::new(),
    }
}

/// What discovery finds.
#[must_use]
pub fn discovery() -> Vec<ApiResource> {
    vec![
        resource("", "Pod", "pods", &["po"], true),
        resource("", "Service", "services", &["svc"], true),
        resource("", "Namespace", "namespaces", &["ns"], false),
        resource("", "Node", "nodes", &["no"], false),
        resource("", "Event", "events", &["ev"], true),
        resource("apps", "Deployment", "deployments", &["deploy"], true),
        resource("events.k8s.io", "Event", "events", &["ev"], true),
    ]
}

/// The fixtures' now.
#[must_use]
pub fn now() -> Timestamp {
    Timestamp::parse("2026-12-01T12:00:00Z").expect("timestamp")
}

/// Connect `app` to the fixture cluster (its clock stopped at [`now`]).
pub fn connect(app: &mut App) {
    app.clock = Some(now());
    let context = app.context_label().to_owned();
    let _ = app.connect();
    let generation = app.cluster.generation;
    let _ = app.on_message(Msg::Connected {
        generation,
        contexts: vec!["staging".to_owned(), "prod".to_owned()],
        result: Ok(Box::new(crate::cluster::Connected {
            client: client(&context),
            version: "v1.31.2".to_owned(),
            resources: discovery(),
        })),
    });
}

fn column(name: &str, priority: i32) -> TableColumn {
    TableColumn {
        name: name.to_owned(),
        type_: "string".to_owned(),
        format: String::new(),
        description: String::new(),
        priority,
    }
}

/// A pod's metadata as the table includes it.
fn meta(name: &str, namespace: &str, labels: &Value, created: &str) -> Object {
    Object(json!({
        "kind": "PartialObjectMetadata",
        "apiVersion": "meta.k8s.io/v1",
        "metadata": {
            "name": name,
            "namespace": namespace,
            "uid": format!("uid-{name}"),
            "labels": labels,
            "creationTimestamp": created,
        }
    }))
}

/// The pods table.
#[must_use]
pub fn pods() -> Table {
    let row =
        |name: &str, ns: &str, ready: &str, status: &str, restarts: &str, age: &str, node: &str| {
            let app = name.split('-').next().unwrap_or_default();
            TableRow {
                cells: vec![
                    json!(name),
                    json!(ready),
                    json!(status),
                    json!(restarts),
                    json!(age),
                    json!("10.0.0.7"),
                    json!(node),
                ],
                object: Some(meta(name, ns, &json!({"app": app}), "2026-12-01T11:00:00Z")),
            }
        };
    Table {
        column_definitions: vec![
            column("Name", 0),
            column("Ready", 0),
            column("Status", 0),
            column("Restarts", 0),
            column("Age", 0),
            column("IP", 1),
            column("Node", 1),
        ],
        rows: vec![
            row(
                "api-5c4b-xyz12",
                "shop",
                "0/1",
                "Pending",
                "0",
                "2m",
                "node-2",
            ),
            row(
                "web-7d9f-abcde",
                "shop",
                "1/1",
                "Running",
                "0",
                "3d",
                "node-1",
            ),
            row(
                "web-7d9f-fghij",
                "shop",
                "0/1",
                "CrashLoopBackOff",
                "7 (2m ago)",
                "3d",
                "node-1",
            ),
            row(
                "worker-6b8c-klmno",
                "shop",
                "0/1",
                "Completed",
                "0",
                "1d",
                "node-2",
            ),
        ],
        metadata: json!({"resourceVersion": "100"}),
    }
}

/// The namespaces table.
#[must_use]
pub fn namespaces() -> Table {
    Table {
        column_definitions: vec![column("Name", 0), column("Status", 0), column("Age", 0)],
        rows: ["default", "kube-system", "payments", "shop"]
            .iter()
            .map(|ns| TableRow {
                cells: vec![json!(ns), json!("Active"), json!("30d")],
                object: Some(Object(
                    json!({"metadata": {"name": ns, "uid": format!("ns-{ns}")}}),
                )),
            })
            .collect(),
        metadata: Value::Null,
    }
}

/// The pod `web-7d9f-abcde`, whole.
#[must_use]
pub fn web_pod() -> Object {
    Object(json!({
        "apiVersion": "v1",
        "kind": "Pod",
        "metadata": {
            "name": "web-7d9f-abcde",
            "namespace": "shop",
            "uid": "uid-web-7d9f-abcde",
            "creationTimestamp": "2026-12-01T11:00:00Z",
            "labels": {"app": "web", "pod-template-hash": "7d9f"},
            "ownerReferences": [{"apiVersion": "apps/v1", "kind": "ReplicaSet", "name": "web-7d9f", "uid": "rs", "controller": true}],
            "managedFields": [{"manager": "kubectl"}]
        },
        "spec": {
            "nodeName": "node-1",
            "containers": [{
                "name": "web",
                "image": "example.com/web:1.2",
                "ports": [{"containerPort": 8080, "protocol": "TCP"}],
                "resources": {"requests": {"cpu": "100m", "memory": "128Mi"}}
            }]
        },
        "status": {
            "phase": "Running",
            "podIP": "10.0.0.7",
            "qosClass": "Burstable",
            "containerStatuses": [{
                "name": "web", "ready": true, "restartCount": 0,
                "state": {"running": {"startedAt": "2026-12-01T11:01:00Z"}}
            }],
            "conditions": [
                {"type": "Ready", "status": "True"},
                {"type": "PodScheduled", "status": "True"}
            ]
        }
    }))
}

/// Events in `shop`.
#[must_use]
pub fn events() -> Vec<Object> {
    let event = |name: &str, kind: &str, reason: &str, obj: &str, message: &str, at: &str| {
        Object(json!({
            "apiVersion": "v1",
            "kind": "Event",
            "metadata": {"name": name, "namespace": "shop", "uid": format!("ev-{name}")},
            "type": kind,
            "reason": reason,
            "involvedObject": {"kind": "Pod", "name": obj, "namespace": "shop", "uid": format!("uid-{obj}")},
            "message": message,
            "count": 3,
            "firstTimestamp": at,
            "lastTimestamp": at,
            "source": {"component": "kubelet", "host": "node-1"}
        }))
    };
    vec![
        event(
            "e1",
            "Normal",
            "Pulled",
            "web-7d9f-abcde",
            "Container image \"example.com/web:1.2\" already present on machine",
            "2026-12-01T11:01:00Z",
        ),
        event(
            "e2",
            "Warning",
            "BackOff",
            "web-7d9f-fghij",
            "Back-off restarting failed container web in pod web-7d9f-fghij",
            "2026-12-01T11:50:00Z",
        ),
        event(
            "e3",
            "Normal",
            "Scheduled",
            "api-5c4b-xyz12",
            "Successfully assigned shop/api-5c4b-xyz12 to node-2",
            "2026-12-01T11:30:00Z",
        ),
    ]
}

/// Deliver a snapshot to `feed` as its subscription would.
pub fn feed(app: &mut App, feed: Feed, snapshot: Snapshot) {
    let identity = app.feeds.get(&feed).cloned().expect("feed subscribed");
    let _ = app.on_message(Msg::Feed(Box::new(FeedUpdate {
        feed,
        identity,
        status: FeedStatus::Live,
        snapshot: Some(snapshot),
        at: app.now(),
    })));
}

/// Connect and list pods and namespaces.
pub fn live(app: &mut App) {
    connect(app);
    feed(app, Feed::Namespaces, Snapshot::Table(namespaces()));
    feed(app, Feed::Table, Snapshot::Table(pods()));
}
