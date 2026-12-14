//! Graph, relations, zones, health and selection over the `shop` fixture.

use std::collections::BTreeSet;

use b9s_kube_models::Object;
use serde_json::json;

#[path = "../tests/fixture/mod.rs"]
mod fixture;

use fixture::{crash_looping, gateway_and_helm, object, running, shop};

use crate::{
    Cluster, Direction, EdgeKind, Health, LayoutOptions, NodeIndex, NodeKey, ResourceGraph,
    Selection, fuzzy_score, glob, layout, layout_key,
};

fn graph() -> ResourceGraph {
    ResourceGraph::new(shop())
}

fn at(g: &ResourceGraph, kind: &str, name: &str) -> NodeIndex {
    g.find(kind, Some("shop"), name)
        .or_else(|| g.find(kind, None, name))
        .unwrap_or_else(|| panic!("no {kind} {name}"))
}

fn labels(g: &ResourceGraph, set: impl IntoIterator<Item = NodeIndex>) -> Vec<String> {
    let mut out: Vec<String> = set.into_iter().map(|i| g.node(i).label()).collect();
    out.sort();
    out
}

/// `label(from) -kind-> label(to)` for every edge out of `from` (or into
/// it, upstream).
fn edges(g: &ResourceGraph, kind: &str, name: &str, direction: Direction) -> Vec<String> {
    let i = at(g, kind, name);
    let mut out: Vec<String> = g
        .neighbors(i, direction)
        .iter()
        .map(|(j, k)| format!("{} {}", k.name(), g.node(*j).label()))
        .collect();
    out.sort();
    out
}

fn pick(g: &ResourceGraph, query: &str) -> Vec<String> {
    let selection = Selection::parse(query).unwrap_or_else(|e| panic!("{query}: {e}"));
    labels(g, selection.select(g))
}

fn problems(query: &str) -> Vec<String> {
    Selection::parse(query).unwrap().problems().to_vec()
}

// -- Index -------------------------------------------------------------------

#[test]
fn keys_and_lookups() {
    let g = graph();
    let key = NodeKey::new("apps", "Deployment", Some("shop"), "web");
    let i = g.index(&key).unwrap();
    assert_eq!(g.node(i).label(), "deploy/web");
    assert_eq!(key.to_string(), "Deployment.apps shop/web");
    assert_eq!(g.by_uid("uid-deployment-shop-web"), Some(i));
    assert_eq!(g.find("Deployment", Some("shop"), "web"), Some(i));
    assert_eq!(g.find("Deployment", None, "web"), None);
    assert_eq!(
        g.node(at(&g, "StorageClass", "standard")).zone.namespace,
        "(cluster)"
    );
    // A repeated key keeps the first.
    let mut objects = shop();
    objects.push(objects[0].clone());
    assert_eq!(ResourceGraph::new(objects).len(), g.len());
}

// -- Relations ---------------------------------------------------------------

#[test]
fn owner_chains() {
    let g = graph();
    assert_eq!(
        edges(&g, "Deployment", "web", Direction::Downstream)
            .into_iter()
            .filter(|e| e.starts_with("owns"))
            .collect::<Vec<_>>(),
        ["owns rs/web-5c4b3", "owns rs/web-7d9f8"]
    );
    assert_eq!(
        edges(&g, "ReplicaSet", "web-7d9f8", Direction::Downstream)
            .into_iter()
            .filter(|e| e.starts_with("owns"))
            .collect::<Vec<_>>(),
        [
            "owns pod/web-7d9f8-aaaaa",
            "owns pod/web-7d9f8-bbbbb",
            "owns pod/web-7d9f8-ccccc"
        ]
    );
    let owns: BTreeSet<EdgeKind> = BTreeSet::from([EdgeKind::Owns]);
    let below = g.walk(
        [at(&g, "CronJob", "report")],
        Direction::Downstream,
        Some(&owns),
        None,
    );
    assert_eq!(
        labels(&g, below.iter().map(|(_, i)| *i)),
        ["job/report-28000000", "pod/report-28000000-x7k2p"]
    );
    assert_eq!(below[1].0, 2, "the Pod is two hops down");
    // A Service owns its EndpointSlices.
    assert!(
        edges(&g, "Service", "web", Direction::Downstream)
            .contains(&"owns eps/web-abcde".to_owned())
    );
}

#[test]
fn owners_of_any_kind_by_uid() {
    let g = ResourceGraph::new([
        object(
            "example.com/v1",
            "Widget",
            Some("shop"),
            "w",
            &[],
            None,
            json!({}),
        ),
        object(
            "apps/v1",
            "Deployment",
            Some("shop"),
            "w-runner",
            &[],
            Some(("Widget", "w")),
            json!({}),
        ),
    ]);
    assert_eq!(
        edges(&g, "Widget", "w", Direction::Downstream),
        ["owns deploy/w-runner"]
    );
    // Its app is the top owner's.
    assert_eq!(g.node(at(&g, "Deployment", "w-runner")).zone.app, "w");
}

#[test]
fn services_select_their_pods() {
    let g = graph();
    assert_eq!(
        edges(&g, "Service", "web", Direction::Downstream)
            .into_iter()
            .filter(|e| e.starts_with("selects"))
            .collect::<Vec<_>>(),
        [
            "selects pod/web-7d9f8-aaaaa",
            "selects pod/web-7d9f8-bbbbb",
            "selects pod/web-7d9f8-ccccc"
        ]
    );
    assert_eq!(
        edges(&g, "Service", "db", Direction::Downstream),
        ["owns eps/db-fghij", "selects pod/db-0"]
    );
    // PDBs select by label selector; an empty NetworkPolicy selector is
    // every Pod in the namespace; an HPA selects its target.
    assert_eq!(
        edges(&g, "PodDisruptionBudget", "web", Direction::Downstream).len(),
        3
    );
    assert_eq!(
        edges(&g, "NetworkPolicy", "default-deny", Direction::Downstream).len(),
        6
    );
    assert_eq!(
        edges(&g, "HorizontalPodAutoscaler", "web", Direction::Downstream),
        ["selects deploy/web"]
    );
}

#[test]
fn services_without_selectors_or_in_other_namespaces_select_nothing() {
    let pod = |ns: &str| {
        object(
            "v1",
            "Pod",
            Some(ns),
            "p",
            &[("app", "web")],
            None,
            json!({"status": running()}),
        )
    };
    let g = ResourceGraph::new([
        pod("shop"),
        pod("other"),
        object(
            "v1",
            "Service",
            Some("shop"),
            "bare",
            &[],
            None,
            json!({"spec": {}}),
        ),
        object(
            "v1",
            "Service",
            Some("shop"),
            "web",
            &[],
            None,
            json!({"spec": {"selector": {"app": "web"}}}),
        ),
    ]);
    assert_eq!(
        edges(&g, "Service", "bare", Direction::Downstream),
        Vec::<String>::new()
    );
    let selected = g.neighbors(at(&g, "Service", "web"), Direction::Downstream);
    assert_eq!(selected.len(), 1);
    assert_eq!(g.node(selected[0].0).namespace(), Some("shop"));
}

#[test]
fn ingresses_route_to_services() {
    let g = graph();
    assert_eq!(
        edges(&g, "Ingress", "web", Direction::Downstream),
        ["routes svc/web", "uses secret/web-tls"]
    );
    let g = ResourceGraph::new([
        object(
            "networking.k8s.io/v1",
            "Ingress",
            Some("shop"),
            "edge",
            &[],
            None,
            json!({"spec": {
                "defaultBackend": {"service": {"name": "fallback"}},
                "rules": [{"http": {"paths": [
                    {"backend": {"service": {"name": "api"}}},
                    {"backend": {"service": {"name": "missing"}}}
                ]}}]
            }}),
        ),
        object("v1", "Service", Some("shop"), "api", &[], None, json!({})),
        object(
            "v1",
            "Service",
            Some("shop"),
            "fallback",
            &[],
            None,
            json!({}),
        ),
        object(
            "gateway.networking.k8s.io/v1",
            "Gateway",
            Some("shop"),
            "public",
            &[],
            None,
            json!({}),
        ),
        object(
            "gateway.networking.k8s.io/v1",
            "HTTPRoute",
            Some("shop"),
            "api",
            &[],
            None,
            json!({"spec": {
                "parentRefs": [{"name": "public"}],
                "rules": [{"backendRefs": [{"name": "api", "port": 80}]}]
            }}),
        ),
    ]);
    assert_eq!(
        edges(&g, "Ingress", "edge", Direction::Downstream),
        ["routes svc/api", "routes svc/fallback"]
    );
    assert_eq!(
        edges(&g, "HTTPRoute", "api", Direction::Downstream),
        ["routes svc/api"]
    );
    assert_eq!(
        edges(&g, "HTTPRoute", "api", Direction::Upstream),
        ["routes gtw/public"]
    );
}

#[test]
fn gateway_api_routes_from_classes_to_services() {
    let g = ResourceGraph::new(gateway_and_helm());
    assert_eq!(
        edges(&g, "GatewayClass", "public-lb", Direction::Downstream),
        ["routes gtw/public"]
    );
    assert_eq!(
        edges(&g, "Gateway", "public", Direction::Downstream),
        [
            "routes grpcroute/api",
            "routes httproute/web",
            "routes tcproute/db",
            "routes tlsroute/tls"
        ]
    );
    assert_eq!(
        edges(&g, "GRPCRoute", "api", Direction::Downstream),
        ["routes svc/api"]
    );
    assert_eq!(
        edges(&g, "TCPRoute", "db", Direction::Downstream),
        ["routes svc/db"]
    );
    assert_eq!(
        edges(&g, "TLSRoute", "tls", Direction::Downstream),
        ["routes svc/web"]
    );
    // Lineage reaches from the class to the Services.
    assert_eq!(
        pick(&g, "gatewayclass/public-lb+"),
        [
            "gatewayclass/public-lb",
            "grpcroute/api",
            "gtw/public",
            "httproute/web",
            "svc/api",
            "svc/db",
            "svc/web",
            "tcproute/db",
            "tlsroute/tls"
        ]
    );
}

#[test]
fn helm_releases_own_what_they_manage() {
    let g = ResourceGraph::new(gateway_and_helm());
    let release = at(&g, "Release", "web");
    let node = g.node(release);
    assert_eq!(node.key.group_kind.group, "helm.sh");
    assert_eq!(node.label(), "helm/web");
    assert_eq!(node.health, Health::Ok);
    assert_eq!(node.status_text, "deployed (v2)");
    assert_eq!(
        edges(&g, "Release", "web", Direction::Downstream),
        [
            "owns deploy/web",
            "owns svc/web",
            "uses secret/sh.helm.release.v1.web.v1",
            "uses secret/sh.helm.release.v1.web.v2"
        ]
    );
    assert_eq!(pick(&g, "kind:helm"), ["helm/web"]);
    // Only the release's storage makes a release node: none in `shop()`.
    assert!(graph().find("Release", Some("shop"), "web").is_none());
}

#[test]
fn pods_and_templates_use_config_and_storage() {
    let g = graph();
    assert_eq!(
        edges(&g, "Pod", "web-7d9f8-aaaaa", Direction::Downstream)
            .into_iter()
            .filter(|e| e.starts_with("uses"))
            .collect::<Vec<_>>(),
        [
            "uses cm/web-config",
            "uses pvc/data",
            "uses sa/web",
            "uses secret/web-tls"
        ]
    );
    // The template says the same, so a graph without Pods shows it too.
    assert!(
        edges(&g, "Deployment", "web", Direction::Downstream)
            .contains(&"uses cm/web-config".to_owned())
    );
    assert_eq!(
        edges(&g, "CronJob", "report", Direction::Downstream),
        ["owns job/report-28000000", "uses cm/report-config"]
    );
    assert_eq!(
        edges(&g, "PersistentVolumeClaim", "data", Direction::Downstream),
        ["uses pv/pv-data", "uses sc/standard"]
    );
    assert_eq!(
        edges(&g, "PersistentVolume", "pv-data", Direction::Downstream),
        ["uses sc/standard"]
    );
    assert_eq!(
        edges(&g, "StatefulSet", "db", Direction::Downstream),
        [
            "owns pod/db-0",
            "uses pvc/storage-db-0",
            "uses secret/db-password"
        ]
    );
    assert_eq!(
        edges(&g, "Pod", "db-0", Direction::Downstream),
        [
            "runs on node/node-2",
            "uses pvc/storage-db-0",
            "uses secret/db-password"
        ]
    );
}

#[test]
fn walks_respect_kinds_and_depth() {
    let g = graph();
    let pod = at(&g, "Pod", "web-7d9f8-aaaaa");
    let up = g.walk([pod], Direction::Upstream, None, None);
    assert_eq!(
        labels(&g, up.iter().map(|(_, i)| *i)),
        [
            "deploy/web",
            "hpa/web",
            "ing/web",
            "netpol/default-deny",
            "pdb/web",
            "rs/web-7d9f8",
            "svc/web"
        ]
    );
    let one = g.walk([pod], Direction::Upstream, None, Some(1));
    assert_eq!(one.len(), 4, "rs, svc, pdb, netpol");
    let uses = BTreeSet::from([EdgeKind::Uses]);
    let down = g.walk([pod], Direction::Downstream, Some(&uses), None);
    assert_eq!(
        labels(&g, down.iter().map(|(_, i)| *i)),
        [
            "cm/web-config",
            "pv/pv-data",
            "pvc/data",
            "sa/web",
            "sc/standard",
            "secret/web-tls"
        ]
    );
}

// -- Zones -------------------------------------------------------------------

#[test]
fn zones_come_from_labels_owners_and_neighbours() {
    let g = graph();
    let app = |kind: &str, name: &str| g.node(at(&g, kind, name)).zone.app.clone();
    assert_eq!(app("Deployment", "web"), "web");
    assert_eq!(app("Pod", "web-7d9f8-aaaaa"), "web");
    // Unlabelled: the top owner's name.
    assert_eq!(app("Pod", "report-28000000-x7k2p"), "report");
    assert_eq!(app("Job", "report-28000000"), "report");
    // Unlabelled and unowned: the one app its neighbours share.
    assert_eq!(app("ConfigMap", "web-config"), "web");
    assert_eq!(app("Secret", "web-tls"), "web");
    assert_eq!(app("PersistentVolumeClaim", "data"), "web");
    assert_eq!(app("ConfigMap", "report-config"), "report");
    assert_eq!(app("Secret", "db-password"), "db");
    // Several apps around it: its own name.
    assert_eq!(app("NetworkPolicy", "default-deny"), "default-deny");
    // `app` when `app.kubernetes.io/name` is missing.
    assert_eq!(app("Deployment", "worker"), "worker");
    assert_eq!(
        g.apps().into_iter().filter(|(ns, _)| *ns == "shop").count(),
        5,
        "{:?}",
        g.apps()
    );
}

// -- Health ------------------------------------------------------------------

fn health(kind: &str, body: serde_json::Value) -> (Health, String, Option<(u32, u32)>) {
    let api = match kind {
        "Deployment" | "StatefulSet" | "DaemonSet" | "ReplicaSet" => "apps/v1",
        "Job" | "CronJob" => "batch/v1",
        _ => "v1",
    };
    let s = crate::health::summarize(&object(api, kind, Some("shop"), "x", &[], None, body));
    (s.health, s.text, s.ready)
}

#[test]
fn pod_health() {
    let pod = |status: serde_json::Value| health("Pod", json!({"status": status}));
    assert_eq!(pod(running()).0, Health::Ok);
    assert_eq!(pod(running()).2, Some((1, 1)));
    assert_eq!(
        pod(crash_looping()),
        (Health::Failed, "CrashLoopBackOff".to_owned(), Some((0, 1)))
    );
    let waiting = |reason: &str| {
        json!({"phase": "Pending", "containerStatuses": [
            {"name": "a", "ready": false, "restartCount": 0, "state": {"waiting": {"reason": reason}}}
        ]})
    };
    assert_eq!(pod(waiting("ImagePullBackOff")).0, Health::Failed);
    assert_eq!(
        pod(waiting("ContainerCreating")),
        (
            Health::Progressing,
            "ContainerCreating".to_owned(),
            Some((0, 1))
        )
    );
    let terminated = |reason: &str, code: i64| {
        json!({"phase": "Running", "containerStatuses": [
            {"name": "a", "ready": false, "restartCount": 2,
             "state": {"terminated": {"reason": reason, "exitCode": code}}}
        ]})
    };
    assert_eq!(pod(terminated("OOMKilled", 137)).1, "OOMKilled");
    assert_eq!(pod(terminated("Error", 1)).0, Health::Failed);
    assert_eq!(pod(json!({"phase": "Succeeded"})).1, "Completed");
    assert_eq!(
        pod(json!({"phase": "Failed", "reason": "Evicted"})),
        (Health::Failed, "Evicted".to_owned(), Some((0, 0)))
    );
    assert_eq!(
        pod(json!({"phase": "Pending", "conditions": [
            {"type": "PodScheduled", "status": "False", "reason": "Unschedulable"}
        ]}))
        .0,
        Health::Warning
    );
    let s = crate::health::summarize(&object(
        "v1",
        "Pod",
        Some("shop"),
        "x",
        &[],
        None,
        json!({"status": crash_looping()}),
    ));
    assert_eq!(s.restarts, Some(7));
    // Init containers come first.
    assert_eq!(
        pod(json!({"phase": "Pending", "initContainerStatuses": [
            {"name": "i", "state": {"waiting": {"reason": "CrashLoopBackOff"}}}
        ]}))
        .1,
        "Init:CrashLoopBackOff"
    );
}

#[test]
fn workload_health() {
    let replicas = |kind: &str, wanted: u32, ready: u32, updated: u32| {
        health(
            kind,
            json!({"spec": {"replicas": wanted},
                   "status": {"replicas": wanted, "readyReplicas": ready, "updatedReplicas": updated}}),
        )
    };
    assert_eq!(
        replicas("Deployment", 3, 3, 3),
        (Health::Ok, "Available".to_owned(), Some((3, 3)))
    );
    assert_eq!(
        replicas("Deployment", 3, 2, 3),
        (Health::Warning, "2/3 ready".to_owned(), Some((2, 3)))
    );
    assert_eq!(replicas("Deployment", 3, 0, 3).0, Health::Failed);
    assert_eq!(replicas("Deployment", 3, 3, 1).0, Health::Progressing);
    assert_eq!(replicas("StatefulSet", 2, 1, 2).0, Health::Warning);
    assert_eq!(replicas("ReplicaSet", 0, 0, 0).1, "Scaled to 0");
    assert_eq!(
        health(
            "Deployment",
            json!({"spec": {"replicas": 1}, "status": {"conditions": [
                {"type": "Progressing", "status": "False", "reason": "ProgressDeadlineExceeded"}
            ]}})
        )
        .0,
        Health::Failed
    );
    assert_eq!(
        health(
            "DaemonSet",
            json!({"status": {"desiredNumberScheduled": 4, "numberReady": 4, "updatedNumberScheduled": 4}})
        )
        .0,
        Health::Ok
    );
    assert_eq!(
        health(
            "Job",
            json!({"status": {"conditions": [{"type": "Failed", "status": "True", "reason": "BackoffLimitExceeded"}]}})
        ),
        (
            Health::Failed,
            "BackoffLimitExceeded".to_owned(),
            Some((0, 1))
        )
    );
    assert_eq!(
        health("Job", json!({"status": {"active": 1}})).0,
        Health::Progressing
    );
    assert_eq!(
        health("CronJob", json!({"spec": {"suspend": true}})).1,
        "Suspended"
    );
}

#[test]
fn other_kinds_health() {
    let ready =
        |status: &str| json!({"status": {"conditions": [{"type": "Ready", "status": status}]}});
    assert_eq!(health("Node", ready("True")).0, Health::Ok);
    assert_eq!(health("Node", ready("False")).0, Health::Failed);
    assert_eq!(
        health(
            "Node",
            json!({"spec": {"unschedulable": true}, "status": {"conditions": [{"type": "Ready", "status": "True"}]}})
        ),
        (Health::Warning, "Ready,SchedulingDisabled".to_owned(), None)
    );
    let phase = |p: &str| json!({"status": {"phase": p}});
    assert_eq!(
        health("PersistentVolumeClaim", phase("Bound")).0,
        Health::Ok
    );
    assert_eq!(
        health("PersistentVolumeClaim", phase("Pending")).0,
        Health::Progressing
    );
    assert_eq!(
        health("PersistentVolumeClaim", phase("Lost")).0,
        Health::Failed
    );
    assert_eq!(
        health("ConfigMap", json!({"data": {"a": "1", "b": "2"}})),
        (Health::Ok, "2 keys".to_owned(), None)
    );
    // Listed as metadata only: no count is claimed.
    assert_eq!(
        health("Secret", json!({})),
        (Health::Ok, "metadata".to_owned(), None)
    );
    // Any other kind: its Ready condition, else unknown.
    assert_eq!(health("Widget", ready("True")).0, Health::Ok);
    assert_eq!(health("Widget", ready("False")).1, "NotReady");
    assert_eq!(health("Widget", json!({})).0, Health::Unknown);
}

#[test]
fn service_health_comes_from_endpoint_slices() {
    let g = graph();
    let svc = g.node(at(&g, "Service", "web"));
    assert_eq!(
        (svc.health, svc.status_text.as_str()),
        (Health::Ok, "3 endpoints")
    );
    let worker = g.node(at(&g, "Pod", "worker-6b5d-qqqqq"));
    assert_eq!(worker.health, Health::Failed);
    assert_eq!(
        g.node(at(&g, "Deployment", "worker")).health,
        Health::Failed
    );
    // Slices known, none ready for `api`; none at all for `lonely`.
    let g = ResourceGraph::new([
        object(
            "v1",
            "Service",
            Some("shop"),
            "api",
            &[],
            None,
            json!({"spec": {"selector": {"app": "api"}}}),
        ),
        object(
            "v1",
            "Service",
            Some("shop"),
            "lonely",
            &[],
            None,
            json!({"spec": {"selector": {"app": "lonely"}}}),
        ),
        object(
            "discovery.k8s.io/v1",
            "EndpointSlice",
            Some("shop"),
            "api-1",
            &[("kubernetes.io/service-name", "api")],
            None,
            json!({"endpoints": [{"addresses": ["10.0.0.1"], "conditions": {"ready": false}}]}),
        ),
    ]);
    for name in ["api", "lonely"] {
        let s = g.node(at(&g, "Service", name));
        assert_eq!(
            (s.health, s.status_text.as_str()),
            (Health::Warning, "No endpoints")
        );
    }
}

// -- Selection ---------------------------------------------------------------

#[test]
fn globs_and_fuzzy() {
    assert!(glob("web-*", "web-7d9f8-aaaaa"));
    assert!(!glob("web", "web-config"));
    assert!(glob("W?B", "web"));
    assert!(fuzzy_score("wc", "web-config").unwrap() > fuzzy_score("wc", "a-weird-acc").unwrap());
    assert!(fuzzy_score("xyz", "web").is_none());
}

#[test]
fn terms() {
    let g = graph();
    assert_eq!(pick(&g, "kind:deploy"), ["deploy/web", "deploy/worker"]);
    assert_eq!(pick(&g, "kind:Deployments"), pick(&g, "kind:deploy"));
    assert_eq!(pick(&g, "deploy/web"), ["deploy/web"]);
    assert_eq!(pick(&g, "kind:pod name:web-*").len(), 3);
    assert_eq!(pick(&g, "kind:po config"), Vec::<String>::new());
    assert_eq!(pick(&g, "config"), ["cm/report-config", "cm/web-config"]);
    assert_eq!(pick(&g, "ns:shop kind:sc"), Vec::<String>::new());
    assert_eq!(pick(&g, "kind:sc"), ["sc/standard"]);
    assert_eq!(
        pick(&g, "label:app=worker"),
        ["deploy/worker", "pod/worker-6b5d-qqqqq", "rs/worker-6b5d"]
    );
    assert_eq!(pick(&g, "label:app kind:pod"), ["pod/worker-6b5d-qqqqq"]);
    assert_eq!(
        pick(&g, "kind:pod label:app.kubernetes.io/name!=web"),
        [
            "pod/db-0",
            "pod/report-28000000-x7k2p",
            "pod/worker-6b5d-qqqqq"
        ]
    );
    assert_eq!(pick(&g, "status:crashloop"), ["pod/worker-6b5d-qqqqq"]);
    assert_eq!(
        pick(&g, "status:failed"),
        ["deploy/worker", "pod/worker-6b5d-qqqqq", "rs/worker-6b5d"]
    );
    assert_eq!(pick(&g, "status:problem kind:node"), ["node/node-2"]);
    assert_eq!(
        pick(&g, "node:node-2"),
        ["node/node-2", "pod/db-0", "pod/web-7d9f8-bbbbb"]
    );
    assert_eq!(
        pick(&g, "app:report"),
        [
            "cj/report",
            "cm/report-config",
            "job/report-28000000",
            "pod/report-28000000-x7k2p"
        ]
    );
    assert_eq!(pick(&g, "restarts:>3"), ["pod/worker-6b5d-qqqqq"]);
    assert_eq!(pick(&g, "*").len(), g.len());
    assert_eq!(Selection::parse("").unwrap().select(&g).len(), g.len());
}

#[test]
fn kinds_resolve_through_the_caller() {
    let g = ResourceGraph::new([object(
        "example.com/v1",
        "Widget",
        Some("shop"),
        "w",
        &[],
        None,
        json!({}),
    )]);
    let resolve = |alias: &str| (alias == "wg").then(|| "Widget".to_owned());
    let s = Selection::parse_with("kind:wg", &resolve).unwrap();
    assert_eq!(s.select(&g).len(), 1);
    assert_eq!(Selection::parse("kind:wg").unwrap().select(&g).len(), 0);
    assert_eq!(Selection::parse("kind:widget").unwrap().select(&g).len(), 1);
    assert_eq!(Selection::parse("wg/w").unwrap().select(&g).len(), 0);
    assert_eq!(
        Selection::parse_with("wg/w", &resolve)
            .unwrap()
            .select(&g)
            .len(),
        1
    );
}

#[test]
fn precedence_follows_bdag() {
    let g = graph();
    assert_eq!(
        pick(&g, "(kind:svc or kind:ing) and name:web"),
        ["ing/web", "svc/web"]
    );
    // `and` binds tighter than `or`.
    assert_eq!(
        pick(&g, "kind:svc or kind:ing name:web"),
        ["ing/web", "svc/db", "svc/web"]
    );
    // `not` binds tighter than `and`.
    assert_eq!(
        pick(&g, "not kind:pod app:db"),
        [
            "eps/db-fghij",
            "pvc/storage-db-0",
            "secret/db-password",
            "sts/db",
            "svc/db"
        ]
    );
    assert_eq!(
        pick(&g, "!kind:pod app:db"),
        pick(&g, "not kind:pod app:db")
    );
    assert_eq!(
        pick(&g, "-(kind:pod) app:db"),
        pick(&g, "not kind:pod app:db")
    );
    assert_eq!(
        pick(&g, "app:db not (kind:pod or kind:svc or kind:eps)"),
        ["pvc/storage-db-0", "secret/db-password", "sts/db"]
    );
}

#[test]
fn lineage() {
    let g = graph();
    assert_eq!(
        pick(&g, "+cm/web-config"),
        [
            "cm/web-config",
            "deploy/web",
            "hpa/web",
            "ing/web",
            "netpol/default-deny",
            "pdb/web",
            "pod/web-7d9f8-aaaaa",
            "pod/web-7d9f8-bbbbb",
            "pod/web-7d9f8-ccccc",
            "rs/web-5c4b3",
            "rs/web-7d9f8",
            "svc/web"
        ]
    );
    assert_eq!(
        pick(&g, "1+cm/web-config").len(),
        7,
        "pods, replica sets, deployment"
    );
    assert_eq!(
        pick(&g, "pvc/data+"),
        ["pv/pv-data", "pvc/data", "sc/standard"]
    );
    assert_eq!(pick(&g, "pvc/data+1"), pick(&g, "pvc/data+"));
    assert_eq!(pick(&g, "pv/pv-data+1"), ["pv/pv-data", "sc/standard"]);
    let both = pick(&g, "+deploy/web+");
    assert!(both.contains(&"hpa/web".to_owned()));
    assert!(both.contains(&"sc/standard".to_owned()));
    assert!(
        both.contains(&"node/node-1".to_owned()),
        "runs on is followed"
    );
    assert!(!both.contains(&"deploy/worker".to_owned()));
    // Restricted to some edge kinds.
    let s = Selection::parse("deploy/web+").unwrap();
    let owns = BTreeSet::from([EdgeKind::Owns]);
    assert_eq!(
        labels(&g, s.select_along(&g, &owns)),
        [
            "deploy/web",
            "pod/web-7d9f8-aaaaa",
            "pod/web-7d9f8-bbbbb",
            "pod/web-7d9f8-ccccc",
            "rs/web-5c4b3",
            "rs/web-7d9f8"
        ]
    );
    // On groups.
    assert_eq!(
        pick(&g, "(pvc/data or pvc/storage-db-0)+1"),
        ["pv/pv-data", "pvc/data", "pvc/storage-db-0", "sc/standard"]
    );
    assert_eq!(
        pick(&g, "+(cm/report-config)"),
        pick(&g, "+cm/report-config")
    );
}

#[test]
fn roots_and_sinks() {
    let g = graph();
    assert_eq!(pick(&g, "roots(app:report)"), ["cj/report"]);
    assert_eq!(pick(&g, "sinks(app:report)"), ["cm/report-config"]);
    assert_eq!(pick(&g, "sinks(pvc/data+)"), ["sc/standard"]);
}

#[test]
fn problems_and_errors() {
    let g = graph();
    assert!(problems("colour:red")[0].contains("unknown filter `colour:`"));
    assert!(problems("label:a:b")[0].contains("label:a=b"));
    assert!(problems("restarts:lots")[0].contains("restarts:lots"));
    // A bad term only spoils itself.
    assert_eq!(pick(&g, "kind:sc or colour:red"), ["sc/standard"]);
    let err = |q: &str| Selection::parse(q).unwrap_err().to_string();
    assert!(err("(kind:pod").contains("missing `)`"));
    assert!(err("kind:pod)").contains("unmatched `)`"));
    assert!(err("kind:pod or").contains("both sides"));
    assert!(err("not").contains("`not` needs"));
    assert!(err("upstream(kind:pod)").contains("unknown function"));
    assert_eq!(
        problems("+deploy/web+ (app:a or not kind:b) roots(*) 2+name:x+3"),
        Vec::<String>::new()
    );
}

// -- Layout ------------------------------------------------------------------

fn all(g: &ResourceGraph) -> BTreeSet<NodeIndex> {
    (0..g.len()).collect()
}

fn laid_edges(g: &ResourceGraph, l: &crate::Layout) -> Vec<String> {
    let mut out: Vec<String> = l
        .edges
        .iter()
        .map(|e| {
            format!(
                "{} -{}-> {}",
                g.node(l.nodes[e.from].index).label(),
                e.kind.name(),
                g.node(l.nodes[e.to].index).label()
            )
        })
        .collect();
    out.sort();
    out
}

#[test]
fn uses_edges_shown_further_down_are_left_out() {
    let g = graph();
    let l = layout(&g, &all(&g), &BTreeSet::new(), &LayoutOptions::default());
    let e = laid_edges(&g, &l);
    assert!(!e.contains(&"deploy/web -uses-> cm/web-config".to_owned()));
    assert!(!e.contains(&"rs/web-7d9f8 -uses-> cm/web-config".to_owned()));
    assert!(e.contains(&"pod/web-7d9f8-aaaaa -uses-> cm/web-config".to_owned()));
    // The old replica set has no Pods: its own edge stays.
    assert!(e.contains(&"rs/web-5c4b3 -uses-> cm/web-config".to_owned()));
    // pvc → sc is shown through the volume.
    assert!(!e.contains(&"pvc/data -uses-> sc/standard".to_owned()));
    assert!(e.contains(&"pvc/storage-db-0 -uses-> sc/standard".to_owned()));
    // Without Pods, the Deployment's template edge is drawn.
    let members: BTreeSet<NodeIndex> = Selection::parse("not kind:pod and not kind:rs")
        .unwrap()
        .select(&g);
    let l = layout(&g, &members, &BTreeSet::new(), &LayoutOptions::default());
    assert!(laid_edges(&g, &l).contains(&"deploy/web -uses-> cm/web-config".to_owned()));
}

#[test]
fn nodes_show_only_when_asked() {
    let g = graph();
    let options = LayoutOptions::default();
    let l = layout(&g, &all(&g), &BTreeSet::new(), &options);
    assert!(l.nodes.iter().all(|n| g.node(n.index).kind() != "Node"));
    assert!(l.edges.iter().all(|e| e.kind != EdgeKind::RunsOn));
    let with_nodes = LayoutOptions {
        show_nodes: true,
        ..LayoutOptions::default()
    };
    let l = layout(&g, &all(&g), &BTreeSet::new(), &with_nodes);
    assert_eq!(
        l.nodes
            .iter()
            .filter(|n| g.node(n.index).kind() == "Node")
            .count(),
        2
    );
    assert_eq!(
        l.edges
            .iter()
            .filter(|e| e.kind == EdgeKind::RunsOn)
            .count(),
        5
    );
    assert_ne!(
        layout_key(&g, &all(&g), &BTreeSet::new(), &options),
        layout_key(&g, &all(&g), &BTreeSet::new(), &with_nodes)
    );
    assert_eq!(
        layout_key(&g, &all(&g), &BTreeSet::new(), &options),
        layout(&g, &all(&g), &BTreeSet::new(), &options).key
    );
}

#[test]
fn folding_an_app() {
    let g = graph();
    let folded = BTreeSet::from([Cluster::App("shop".to_owned(), "web".to_owned())]);
    let l = layout(&g, &all(&g), &folded, &LayoutOptions::default());
    let web = l.position(at(&g, "Deployment", "web")).unwrap();
    assert_eq!(l.position(at(&g, "Pod", "web-7d9f8-aaaaa")), Some(web));
    assert_eq!(l.labels[web], "web");
    assert_eq!(l.folds[&web].members.len(), 15, "{:?}", l.folds[&web]);
    // The network policy selects web's Pods: one edge into the fold.
    let netpol = l.position(at(&g, "NetworkPolicy", "default-deny")).unwrap();
    assert_eq!(l.children(netpol).iter().filter(|c| **c == web).count(), 1);
}

#[test]
fn labels_name_the_namespace_only_when_needed() {
    let deploy = |ns: &str, name: &str| {
        object(
            "apps/v1",
            "Deployment",
            Some(ns),
            name,
            &[],
            None,
            json!({}),
        )
    };
    let g = ResourceGraph::new([
        deploy("shop", "web"),
        deploy("blog", "web"),
        deploy("shop", "api"),
    ]);
    let l = layout(&g, &all(&g), &BTreeSet::new(), &LayoutOptions::default());
    let mut labels = l.labels;
    labels.sort();
    assert_eq!(labels, ["blog/deploy/web", "deploy/api", "shop/deploy/web"]);
}

#[test]
fn objects_round_trip_through_the_graph() {
    let g = graph();
    let o: &Object = &g.node(at(&g, "Deployment", "web")).object;
    assert_eq!(o.name(), "web");
}

// -- Argo ------------------------------------------------------------------------

#[test]
fn argo_apps_own_what_they_deploy_and_rollouts_route_and_use() {
    let g = ResourceGraph::new(fixture::argo());
    let app = |name: &str| {
        let i = g.find("Application", Some("argocd"), name).unwrap();
        let mut out: Vec<String> = g
            .neighbors(i, Direction::Downstream)
            .iter()
            .map(|(j, k)| format!("{} {}", k.name(), g.node(*j).label()))
            .collect();
        out.sort();
        out
    };
    assert_eq!(
        app("shop-web"),
        [
            "owns at/success-rate",
            "owns ro/web",
            "owns svc/web-canary",
            "owns svc/web-stable",
            "owns virtualservice/web",
            "uses appproj/shop",
        ]
    );
    // The annotation alone (no status.resources entry).
    assert_eq!(app("shop-api"), ["owns deploy/api", "uses appproj/shop"]);
    assert_eq!(
        edges(&g, "Rollout", "web", Direction::Downstream),
        [
            "owns ar/web-6b9f-2-2",
            "owns rs/web-5c4d",
            "owns rs/web-6b9f",
            "routes svc/web-canary",
            "routes svc/web-stable",
            "uses at/success-rate",
            "uses virtualservice/web",
        ]
    );
    // The set owns its apps (ownerReferences).
    let set = g.find("ApplicationSet", Some("argocd"), "shop").unwrap();
    assert_eq!(g.neighbors(set, Direction::Downstream).len(), 2);
    // Zones: the app's objects and what they own are the Argo CD app's.
    let zone = |kind: &str, name: &str| g.node(at(&g, kind, name)).zone.app.clone();
    assert_eq!(zone("Rollout", "web"), "shop-web");
    assert_eq!(zone("Pod", "web-6b9f-0"), "shop-web");
    assert_eq!(zone("Deployment", "api"), "shop-api");
    // Health: a paused rollout waits; a failed analysis fails.
    assert_eq!(g.node(at(&g, "Rollout", "web")).health, Health::Warning);
    assert_eq!(
        g.node(at(&g, "AnalysisRun", "web-6b9f-2-2")).health,
        Health::Failed
    );
    assert_eq!(pick(&g, "kind:ro"), ["ro/web"]);
}
