//! A pod's containers (`enter` on a pod).
//!
//! A table of its init, regular and ephemeral containers, marked as such,
//! with their image, readiness,
//! state, restarts, last termination, probes, ports, requests and limits
//! (and CPU and memory from metrics, when shown).
//!
//! It is a synthetic kind ([`crate::synthetic`]) that discovery never
//! lists: the table is a drill-down into one pod, fed by a reflector on
//! that pod alone (a `metadata.name` field selector), folded into one row
//! per container off the UI thread. Entering it is a place in history
//! ([`crate::state::Target::Containers`]): `[`, `esc` and `1` go back to
//! the table it came from, at the pod.
//!
//! Each row's object is the container, named for it, with its pod's name,
//! uid and labels beside it. The detail shows the pod. Logs, a shell,
//! attaching and port-forwards act on the row's container with no picker:
//! [`stream_target`] hands them the pod with only that container.

use b9s_kube::models::{ApiResource, Object, Table, TableColumn, TableRow};
use bmux_tui_runtime::Update;
use serde_json::{Value, json};

use crate::msg::Msg;
use crate::source::GraphKind;
use crate::state::{App, Focus, Target};

/// The synthetic kind's group (no cluster serves it).
pub const GROUP: &str = "b9s.dev";
/// The synthetic kind.
pub const KIND: &str = "Container";

/// The containers kind.
#[must_use]
pub fn resource() -> ApiResource {
    ApiResource {
        group: GROUP.to_owned(),
        version: "v1".to_owned(),
        kind: KIND.to_owned(),
        plural: "containers".to_owned(),
        singular: "container".to_owned(),
        short_names: Vec::new(),
        namespaced: true,
        verbs: vec!["list".to_owned()],
        categories: Vec::new(),
    }
}

/// Whether `resource` is the containers kind.
#[must_use]
pub fn is_containers(resource: &ApiResource) -> bool {
    resource.group == GROUP && resource.kind == KIND
}

/// The pod whose containers are shown, and where the table was before.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainersOf {
    /// The pod's namespace.
    pub namespace: String,
    /// The pod.
    pub pod: String,
    /// The kind shown before (`pods`).
    pub kind: String,
    /// Its resource.
    pub resource: Option<ApiResource>,
    /// Its filter.
    pub filter: String,
    /// Its sort.
    pub sort: Option<crate::state::Sort>,
}

/// The one kind the feed lists: the pod, by name.
#[must_use]
pub fn feed_kinds(resources: &[ApiResource], pod: &str) -> Vec<GraphKind> {
    resources
        .iter()
        .find(|r| crate::streams::is_pod(r) && (r.verbs.is_empty() || r.supports("list")))
        .map_or_default(|r| {
            let mut kind = GraphKind::new(r.clone());
            kind.field_selector = Some(format!("metadata.name={pod}"));
            vec![kind]
        })
}

/// What sort of container a row is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContainerType {
    /// `initContainers` (run to completion first).
    Init,
    /// An init container with `restartPolicy: Always`: runs beside the
    /// others.
    Sidecar,
    /// `containers`.
    Regular,
    /// `ephemeralContainers` (`kubectl debug`).
    Ephemeral,
}

impl ContainerType {
    /// As the Type column shows it.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Init => "init",
            Self::Sidecar => "sidecar",
            Self::Regular => "regular",
            Self::Ephemeral => "ephemeral",
        }
    }
}

fn items<'a>(value: &'a Value, pointer: &str) -> &'a [Value] {
    value
        .pointer(pointer)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

fn text<'a>(value: &'a Value, pointer: &str) -> Option<&'a str> {
    value
        .pointer(pointer)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

/// Every container of `pod`, in the order the kubelet starts them (init,
/// then regular, then ephemeral), with its status.
#[must_use]
pub fn of_pod(pod: &Object) -> Vec<(ContainerType, Value, Option<Value>)> {
    let value = pod.value();
    let lists = [
        (
            "/spec/initContainers",
            "/status/initContainerStatuses",
            true,
        ),
        ("/spec/containers", "/status/containerStatuses", false),
        (
            "/spec/ephemeralContainers",
            "/status/ephemeralContainerStatuses",
            false,
        ),
    ];
    let mut out = Vec::new();
    for (i, (spec, status, init)) in lists.iter().enumerate() {
        let statuses = items(value, status);
        for container in items(value, spec) {
            let name = text(container, "/name").unwrap_or_default();
            let kind = match (i, init) {
                (_, true) if text(container, "/restartPolicy") == Some("Always") => {
                    ContainerType::Sidecar
                }
                (_, true) => ContainerType::Init,
                (2, _) => ContainerType::Ephemeral,
                _ => ContainerType::Regular,
            };
            let status = statuses
                .iter()
                .find(|s| text(s, "/name") == Some(name))
                .cloned();
            out.push((kind, container.clone(), status));
        }
    }
    out
}

/// `Running`, `Waiting: CrashLoopBackOff`, `Terminated: Error (exit 1)`.
#[must_use]
pub fn state_text(state: Option<&Value>) -> String {
    let Some(state) = state.and_then(Value::as_object) else {
        return "Waiting".to_owned();
    };
    if state.contains_key("running") {
        return "Running".to_owned();
    }
    if let Some(waiting) = state.get("waiting") {
        return text(waiting, "/reason").map_or_else(
            || "Waiting".to_owned(),
            |reason| format!("Waiting: {reason}"),
        );
    }
    if let Some(terminated) = state.get("terminated") {
        return terminated_text(terminated);
    }
    "Waiting".to_owned()
}

/// `Terminated: Error (exit 1)`.
fn terminated_text(terminated: &Value) -> String {
    let reason = text(terminated, "/reason").unwrap_or("Terminated");
    let code = terminated.get("exitCode").and_then(Value::as_i64);
    code.map_or_else(
        || format!("Terminated: {reason}"),
        |code| format!("Terminated: {reason} (exit {code})"),
    )
}

/// The last termination: `OOMKilled (exit 137)`, `-` when none.
#[must_use]
pub fn last_termination(status: Option<&Value>) -> String {
    let Some(terminated) = status.and_then(|s| s.pointer("/lastState/terminated")) else {
        return "-".to_owned();
    };
    let reason = text(terminated, "/reason").unwrap_or("Terminated");
    terminated
        .get("exitCode")
        .and_then(Value::as_i64)
        .map_or_else(|| reason.to_owned(), |c| format!("{reason} (exit {c})"))
}

/// One probe in short form: `http:8080/healthz`, `tcp:5432`, `exec`,
/// `grpc:9000`.
fn probe(probe: &Value) -> String {
    let port = |p: &Value| {
        p.get("port")
            .map_or_default(|v| v.as_str().map_or_else(|| v.to_string(), str::to_owned))
    };
    if let Some(http) = probe.get("httpGet") {
        return format!("http:{}{}", port(http), text(http, "/path").unwrap_or(""));
    }
    if let Some(tcp) = probe.get("tcpSocket") {
        return format!("tcp:{}", port(tcp));
    }
    if let Some(grpc) = probe.get("grpc") {
        return format!("grpc:{}", port(grpc));
    }
    if probe.get("exec").is_some() {
        return "exec".to_owned();
    }
    "?".to_owned()
}

/// The probes in short form: `L:http:8080/healthz R:tcp:8080 S:exec`, `-`
/// when none.
#[must_use]
pub fn probes(container: &Value) -> String {
    let parts: Vec<String> = [
        ("L", "livenessProbe"),
        ("R", "readinessProbe"),
        ("S", "startupProbe"),
    ]
    .iter()
    .filter_map(|(letter, key)| {
        container
            .get(*key)
            .map(|p| format!("{letter}:{}", probe(p)))
    })
    .collect();
    if parts.is_empty() {
        "-".to_owned()
    } else {
        parts.join(" ")
    }
}

/// The ports: `http:8080/TCP,9090/TCP`, `-` when none.
#[must_use]
pub fn ports(container: &Value) -> String {
    let parts: Vec<String> = items(container, "/ports")
        .iter()
        .filter_map(|p| {
            let number = p.get("containerPort")?.as_u64()?;
            let protocol = text(p, "/protocol").unwrap_or("TCP");
            Some(text(p, "/name").map_or_else(
                || format!("{number}/{protocol}"),
                |name| format!("{name}:{number}/{protocol}"),
            ))
        })
        .collect();
    if parts.is_empty() {
        "-".to_owned()
    } else {
        parts.join(",")
    }
}

/// Requests or limits: `100m/128Mi`, `-` for what is not set.
#[must_use]
pub fn resources(container: &Value, which: &str) -> String {
    let cpu = text(container, &format!("/resources/{which}/cpu"));
    let mem = text(container, &format!("/resources/{which}/memory"));
    if cpu.is_none() && mem.is_none() {
        return "-".to_owned();
    }
    format!("{}/{}", cpu.unwrap_or("-"), mem.unwrap_or("-"))
}

/// The containers table of the pods listed (one, by name).
#[must_use]
pub fn table(kinds: &[(ApiResource, Vec<Object>)]) -> Table {
    let column = |name: &str| TableColumn {
        name: name.to_owned(),
        type_: "string".to_owned(),
        format: if name == "Name" { "name" } else { "" }.to_owned(),
        description: String::new(),
        priority: 0,
    };
    let mut rows = Vec::new();
    for pod in kinds.iter().flat_map(|(_, objects)| objects) {
        for (kind, container, status) in of_pod(pod) {
            rows.push(row(pod, kind, &container, status.as_ref()));
        }
    }
    Table {
        column_definitions: [
            "Name",
            "Type",
            "Image",
            "Ready",
            "State",
            "Restarts",
            "Last Termination",
            "Probes",
            "Ports",
            "Requests",
            "Limits",
        ]
        .iter()
        .map(|n| column(n))
        .collect(),
        rows,
        metadata: Value::Null,
    }
}

/// One container's row.
fn row(pod: &Object, kind: ContainerType, container: &Value, status: Option<&Value>) -> TableRow {
    let name = text(container, "/name").unwrap_or_default();
    let pod_uid = pod.uid().unwrap_or_default();
    let finished = status
        .and_then(|s| s.pointer("/state/terminated/exitCode"))
        .and_then(Value::as_i64)
        == Some(0);
    let ready = match (kind, status) {
        // A container that finished its work (an init container, a Job's)
        // is not "not ready".
        (ContainerType::Init | ContainerType::Ephemeral, _) => "-".to_owned(),
        _ if finished => "-".to_owned(),
        (_, Some(s)) => s
            .get("ready")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            .to_string(),
        (_, None) => "false".to_owned(),
    };
    let restarts = status
        .and_then(|s| s.get("restartCount"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let mut metadata = json!({
        "name": name,
        "uid": format!("{pod_uid}/{name}"),
    });
    if let Some(ns) = pod.namespace() {
        metadata["namespace"] = json!(ns);
    }
    if let Some(created) = pod.pointer("/metadata/creationTimestamp") {
        metadata["creationTimestamp"] = created.clone();
    }
    TableRow {
        cells: vec![
            json!(name),
            json!(kind.label()),
            json!(text(container, "/image").unwrap_or_default()),
            json!(ready),
            json!(state_text(status.and_then(|s| s.get("state")))),
            json!(restarts.to_string()),
            json!(last_termination(status)),
            json!(probes(container)),
            json!(ports(container)),
            json!(resources(container, "requests")),
            json!(resources(container, "limits")),
        ],
        object: Some(Object(json!({
            "apiVersion": format!("{GROUP}/v1"),
            "kind": KIND,
            "metadata": metadata,
            "type": kind.label(),
            "pod": {
                "name": pod.name(),
                "uid": pod_uid,
                "labels": pod.pointer("/metadata/labels").cloned().unwrap_or(Value::Null),
                "nodeName": pod.pointer("/spec/nodeName").cloned().unwrap_or(Value::Null),
            },
            "spec": container,
            "status": status.cloned().unwrap_or(Value::Null),
        }))),
    }
}

/// A container row's pod: its name and uid.
#[must_use]
pub fn pod_of(row: &Object) -> Option<(&str, Option<&str>)> {
    Some((row.str_at("/pod/name")?, row.str_at("/pod/uid")))
}

/// A pod as the streams see a container row.
///
/// The pod, with only that container (so logs, a shell, attaching and
/// port-forwards need no picker). `b9sContainer` names it, so two rows of
/// one pod are two targets.
#[must_use]
pub fn stream_object(row: &Object) -> Option<Object> {
    let (pod, _) = pod_of(row)?;
    let container = row.pointer("/spec")?.clone();
    let mut metadata = json!({ "name": pod });
    if let Some(ns) = row.namespace() {
        metadata["namespace"] = json!(ns);
    }
    if let Some(labels) = row.pointer("/pod/labels").filter(|l| l.is_object()) {
        metadata["labels"] = labels.clone();
    }
    Some(Object(json!({
        "apiVersion": "v1",
        "kind": "Pod",
        "metadata": metadata,
        "spec": {"containers": [container]},
        "b9sContainer": row.name(),
    })))
}

/// The container a stream target was narrowed to (a container row's).
#[must_use]
pub fn narrowed(object: Option<&Object>) -> Option<&str> {
    object?.str_at("/b9sContainer")
}

impl App {
    /// Whether the table shows a pod's containers.
    #[must_use]
    pub const fn in_containers(&self) -> bool {
        self.resources.containers.is_some()
    }

    /// The selected pod row: its namespace and name (`None`: the table is
    /// not of pods, or shows the graph).
    #[must_use]
    pub fn selected_pod(&self) -> Option<(String, String)> {
        if self.graph_active() || !self.resources.resource.as_ref().is_some_and(is_pod_kind) {
            return None;
        }
        let row = self.selected_row()?;
        let name = self.selected_row_name()?;
        let namespace = row
            .namespace()
            .map(str::to_owned)
            .or_else(|| self.namespace.clone())
            .or_else(|| {
                self.cluster
                    .client
                    .as_ref()
                    .map(|c| c.default_namespace().to_owned())
            })?;
        Some((namespace, name))
    }

    /// `enter` on a pod: its containers (a place in history).
    pub fn open_containers(&mut self) -> Update<Msg> {
        let Some((namespace, pod)) = self.selected_pod() else {
            return Update::none();
        };
        self.open_target(Target::Containers { namespace, pod })
    }

    /// Show `pod`'s containers, remembering the table it came from.
    pub(crate) fn enter_containers(&mut self, namespace: String, pod: String) -> Update<Msg> {
        if self
            .resources
            .containers
            .as_ref()
            .is_some_and(|of| of.namespace == namespace && of.pod == pod)
        {
            return Update::none();
        }
        let back = self
            .resources
            .containers
            .take()
            .unwrap_or_else(|| ContainersOf {
                namespace: String::new(),
                pod: String::new(),
                kind: self.resources.kind.clone(),
                resource: self.resources.resource.clone(),
                filter: self.resources.list.filter.value().to_owned(),
                sort: self.resources.sort.clone(),
            });
        self.resources.containers = Some(ContainersOf {
            namespace,
            pod,
            ..back
        });
        "containers".clone_into(&mut self.resources.kind);
        self.resources.resource = Some(resource());
        self.resources.view = crate::graph_view::ResourceView::Table;
        self.resources.list.filter.clear();
        self.resources.list.filter_editing = false;
        self.clear_table();
        self.focus = Focus::List;
        self.sync_feeds().merge(self.sync_detail())
    }

    /// Back to the table the containers were opened from, at the pod.
    pub(crate) fn leave_containers(&mut self) -> Update<Msg> {
        let Some(of) = self.resources.containers.take() else {
            return Update::none();
        };
        self.resources.kind = of.kind;
        self.resources.resource = of.resource;
        self.resources.list.filter.set(&of.filter);
        self.resources.list.filter_editing = false;
        self.clear_table();
        self.resources.sort = of.sort;
        self.resources.restore = Some(of.pod);
        self.focus = Focus::List;
        self.sync_feeds().merge(self.sync_detail())
    }

    /// The containers table's feed: a reflector on the pod alone.
    pub(crate) fn containers_feed(&self, spec: &mut crate::source::FeedSpec) {
        if let Some(of) = &self.resources.containers {
            spec.namespace = Some(of.namespace.clone());
            spec.graph = feed_kinds(&self.cluster.resources, &of.pod);
        }
    }
}

/// Whether `resource` is the core Pod kind.
fn is_pod_kind(resource: &ApiResource) -> bool {
    crate::streams::is_pod(resource)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pod() -> Object {
        Object(json!({
            "apiVersion": "v1",
            "kind": "Pod",
            "metadata": {"name": "web-1", "namespace": "shop", "uid": "u1",
                         "labels": {"app": "web"}},
            "spec": {
                "initContainers": [
                    {"name": "migrate", "image": "example.com/migrate:1"},
                    {"name": "proxy", "image": "example.com/proxy:2", "restartPolicy": "Always"}
                ],
                "containers": [{
                    "name": "web", "image": "example.com/web:1.2",
                    "ports": [{"name": "http", "containerPort": 8080}, {"containerPort": 9090, "protocol": "UDP"}],
                    "livenessProbe": {"httpGet": {"path": "/healthz", "port": 8080}},
                    "readinessProbe": {"tcpSocket": {"port": "http"}},
                    "resources": {"requests": {"cpu": "100m", "memory": "128Mi"}, "limits": {"memory": "256Mi"}}
                }],
                "ephemeralContainers": [{"name": "debugger", "image": "busybox:1.36"}]
            },
            "status": {
                "initContainerStatuses": [
                    {"name": "migrate", "ready": false, "restartCount": 0,
                     "state": {"terminated": {"reason": "Completed", "exitCode": 0}}},
                    {"name": "proxy", "ready": true, "restartCount": 0, "state": {"running": {}}}
                ],
                "containerStatuses": [{
                    "name": "web", "ready": false, "restartCount": 4,
                    "state": {"waiting": {"reason": "CrashLoopBackOff"}},
                    "lastState": {"terminated": {"reason": "OOMKilled", "exitCode": 137}}
                }]
            }
        }))
    }

    #[test]
    fn every_container_is_a_row_marked_by_type() {
        let table = table(&[(b9s_kube::builtin::pods(), vec![pod()])]);
        let rows: Vec<Vec<String>> = table
            .rows
            .iter()
            .map(|r| (0..r.cells.len()).map(|i| r.cell_text(i)).collect())
            .collect();
        assert_eq!(
            rows.iter()
                .map(|r| (r[0].as_str(), r[1].as_str()))
                .collect::<Vec<_>>(),
            [
                ("migrate", "init"),
                ("proxy", "sidecar"),
                ("web", "regular"),
                ("debugger", "ephemeral")
            ]
        );
        assert_eq!(rows[0][4], "Terminated: Completed (exit 0)");
        assert_eq!(rows[0][3], "-", "a finished init container is not unready");
        assert_eq!(rows[1][3], "true");
        let web = &rows[2];
        assert_eq!(web[2], "example.com/web:1.2");
        assert_eq!(web[3], "false");
        assert_eq!(web[4], "Waiting: CrashLoopBackOff");
        assert_eq!(web[5], "4");
        assert_eq!(web[6], "OOMKilled (exit 137)");
        assert_eq!(web[7], "L:http:8080/healthz R:tcp:http");
        assert_eq!(web[8], "http:8080/TCP,9090/UDP");
        assert_eq!(web[9], "100m/128Mi");
        assert_eq!(web[10], "-/256Mi");
        assert_eq!(rows[3][4], "Waiting", "no status yet");
        let object = table.rows[2].object.as_ref().unwrap();
        assert_eq!(object.name(), "web");
        assert_eq!(object.uid(), Some("u1/web"));
        assert_eq!(pod_of(object), Some(("web-1", Some("u1"))));
    }

    #[test]
    fn a_rows_stream_object_is_its_pod_with_only_that_container() {
        let table = table(&[(b9s_kube::builtin::pods(), vec![pod()])]);
        let row = table.rows[2].object.as_ref().unwrap();
        let object = stream_object(row).unwrap();
        assert_eq!(object.name(), "web-1");
        assert_eq!(object.namespace(), Some("shop"));
        assert_eq!(crate::streams::containers(&object), ["web"]);
        assert_eq!(narrowed(Some(&object)), Some("web"));
        assert_eq!(
            crate::streams::ports(&object)
                .iter()
                .map(|p| p.port)
                .collect::<Vec<_>>(),
            [8080, 9090]
        );
        assert_eq!(object.labels().get("app").map(String::as_str), Some("web"));
    }

    #[test]
    fn the_feed_lists_one_pod_by_name() {
        let kinds = feed_kinds(&[b9s_kube::builtin::pods()], "web-1");
        assert_eq!(kinds.len(), 1);
        assert_eq!(
            kinds[0].field_selector.as_deref(),
            Some("metadata.name=web-1")
        );
    }
}
