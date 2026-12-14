//! Test objects: a realistic `shop` namespace and a large synthetic cluster.
//! Shared by the unit tests (through `#[path]`) and the layout snapshots.

#![allow(dead_code)] // each test crate uses a different part

use b9s_kube_models::Object;
use serde_json::{Value, json};

/// The uid every fixture object gets: `uid-<kind>-<namespace>-<name>`.
#[must_use]
pub fn uid(kind: &str, ns: Option<&str>, name: &str) -> String {
    format!(
        "uid-{}-{}-{name}",
        kind.to_ascii_lowercase(),
        ns.unwrap_or("cluster")
    )
}

/// An object with metadata; `body` adds top-level fields (`spec`, `status`).
#[must_use]
pub fn object(
    api_version: &str,
    kind: &str,
    ns: Option<&str>,
    name: &str,
    labels: &[(&str, &str)],
    owner: Option<(&str, &str)>,
    body: Value,
) -> Object {
    let mut meta = json!({"name": name, "uid": uid(kind, ns, name)});
    if let Some(ns) = ns {
        meta["namespace"] = json!(ns);
    }
    if !labels.is_empty() {
        meta["labels"] = labels
            .iter()
            .map(|(k, v)| ((*k).to_owned(), json!(v)))
            .collect::<serde_json::Map<String, Value>>()
            .into();
    }
    if let Some((owner_kind, owner_name)) = owner {
        let api = match owner_kind {
            "Deployment" | "ReplicaSet" | "StatefulSet" | "DaemonSet" => "apps/v1",
            "Job" | "CronJob" => "batch/v1",
            _ => "v1",
        };
        meta["ownerReferences"] = json!([{
            "apiVersion": api,
            "kind": owner_kind,
            "name": owner_name,
            "uid": uid(owner_kind, ns, owner_name),
            "controller": true
        }]);
    }
    let mut value = json!({"apiVersion": api_version, "kind": kind, "metadata": meta});
    if let Value::Object(extra) = body {
        for (k, v) in extra {
            value[k] = v;
        }
    }
    Object::new(value)
}

fn container_status(name: &str, ready: bool, restarts: u64, state: &Value) -> Value {
    json!({"name": name, "ready": ready, "restartCount": restarts, "state": state})
}

/// A running, ready Pod status with one container.
#[must_use]
pub fn running() -> Value {
    json!({
        "phase": "Running",
        "containerStatuses": [container_status("app", true, 0, &json!({"running": {}}))]
    })
}

/// A crash-looping Pod status.
#[must_use]
pub fn crash_looping() -> Value {
    json!({
        "phase": "Running",
        "containerStatuses": [container_status(
            "app",
            false,
            7,
            &json!({"waiting": {"reason": "CrashLoopBackOff"}})
        )]
    })
}

fn web_pod_spec(node: &str) -> Value {
    json!({
        "nodeName": node,
        "serviceAccountName": "web",
        "containers": [{
            "name": "app",
            "image": "example.com/web:1.2.3",
            "envFrom": [{"configMapRef": {"name": "web-config"}}]
        }],
        "volumes": [
            {"name": "config", "configMap": {"name": "web-config"}},
            {"name": "tls", "secret": {"secretName": "web-tls"}},
            {"name": "data", "persistentVolumeClaim": {"claimName": "data"}}
        ]
    })
}

/// The `shop` namespace:
///
/// * ingress `web` → service `web` → the 3 Pods of deployment `web`
///   (through replica set `web-7d9f8`; `web-5c4b3` is an old, scaled-down
///   one), which use configmap `web-config`, secret `web-tls`, PVC `data`
///   (→ PV `pv-data` → storage class `standard`) and service account `web`;
///   an HPA and a PDB for `web`;
/// * statefulset `db` with Pod `db-0`, its claim `storage-db-0`, service
///   `db` and secret `db-password`;
/// * cronjob `report` → job `report-28000000` → a completed Pod;
/// * deployment `worker` whose Pod crash-loops;
/// * a default-deny network policy over every Pod;
/// * `EndpointSlices` for both services, and nodes `node-1` and (cordoned)
///   `node-2`.
#[must_use]
#[allow(clippy::too_many_lines)] // one fixture, read top to bottom
pub fn shop() -> Vec<Object> {
    let ns = Some("shop");
    let web = [("app.kubernetes.io/name", "web")];
    let mut out = vec![
        object(
            "networking.k8s.io/v1",
            "Ingress",
            ns,
            "web",
            &web,
            None,
            json!({"spec": {
                "tls": [{"hosts": ["shop.example.com"], "secretName": "web-tls"}],
                "rules": [{"host": "shop.example.com", "http": {"paths": [
                    {"path": "/", "pathType": "Prefix",
                     "backend": {"service": {"name": "web", "port": {"number": 80}}}}
                ]}}]
            }}),
        ),
        object(
            "v1",
            "Service",
            ns,
            "web",
            &web,
            None,
            json!({"spec": {"type": "ClusterIP", "selector": {"app.kubernetes.io/name": "web"}}}),
        ),
        object(
            "discovery.k8s.io/v1",
            "EndpointSlice",
            ns,
            "web-abcde",
            &[("kubernetes.io/service-name", "web")],
            Some(("Service", "web")),
            json!({"endpoints": [
                {"addresses": ["10.0.0.1"], "conditions": {"ready": true}},
                {"addresses": ["10.0.0.2"], "conditions": {"ready": true}},
                {"addresses": ["10.0.0.3"], "conditions": {"ready": true}}
            ]}),
        ),
        object(
            "apps/v1",
            "Deployment",
            ns,
            "web",
            &web,
            None,
            json!({
                "spec": {"replicas": 3, "template": {"spec": web_pod_spec("")}},
                "status": {"replicas": 3, "readyReplicas": 3, "updatedReplicas": 3, "availableReplicas": 3}
            }),
        ),
        object(
            "apps/v1",
            "ReplicaSet",
            ns,
            "web-7d9f8",
            &web,
            Some(("Deployment", "web")),
            json!({
                "spec": {"replicas": 3, "template": {"spec": web_pod_spec("")}},
                "status": {"replicas": 3, "readyReplicas": 3}
            }),
        ),
        object(
            "apps/v1",
            "ReplicaSet",
            ns,
            "web-5c4b3",
            &web,
            Some(("Deployment", "web")),
            json!({
                "spec": {"replicas": 0, "template": {"spec": web_pod_spec("")}},
                "status": {"replicas": 0}
            }),
        ),
        object(
            "autoscaling/v2",
            "HorizontalPodAutoscaler",
            ns,
            "web",
            &web,
            None,
            json!({
                "spec": {"scaleTargetRef": {"apiVersion": "apps/v1", "kind": "Deployment", "name": "web"},
                         "minReplicas": 2, "maxReplicas": 6},
                "status": {"currentReplicas": 3, "desiredReplicas": 3}
            }),
        ),
        object(
            "policy/v1",
            "PodDisruptionBudget",
            ns,
            "web",
            &web,
            None,
            json!({"spec": {"minAvailable": 2, "selector": {"matchLabels": {"app.kubernetes.io/name": "web"}}}}),
        ),
        object(
            "v1",
            "ConfigMap",
            ns,
            "web-config",
            &[],
            None,
            json!({"data": {"LOG_LEVEL": "info", "PORT": "8080"}}),
        ),
        object(
            "v1",
            "Secret",
            ns,
            "web-tls",
            &[],
            None,
            json!({"type": "kubernetes.io/tls", "data": {"tls.crt": "", "tls.key": ""}}),
        ),
        object("v1", "ServiceAccount", ns, "web", &web, None, json!({})),
        object(
            "v1",
            "PersistentVolumeClaim",
            ns,
            "data",
            &[],
            None,
            json!({
                "spec": {"volumeName": "pv-data", "storageClassName": "standard"},
                "status": {"phase": "Bound"}
            }),
        ),
        object(
            "v1",
            "PersistentVolume",
            None,
            "pv-data",
            &[],
            None,
            json!({"spec": {"storageClassName": "standard"}, "status": {"phase": "Bound"}}),
        ),
        object(
            "storage.k8s.io/v1",
            "StorageClass",
            None,
            "standard",
            &[],
            None,
            json!({"provisioner": "example.com/disk"}),
        ),
    ];
    for (suffix, node) in [
        ("aaaaa", "node-1"),
        ("bbbbb", "node-2"),
        ("ccccc", "node-1"),
    ] {
        out.push(object(
            "v1",
            "Pod",
            ns,
            &format!("web-7d9f8-{suffix}"),
            &[
                ("app.kubernetes.io/name", "web"),
                ("pod-template-hash", "7d9f8"),
            ],
            Some(("ReplicaSet", "web-7d9f8")),
            json!({"spec": web_pod_spec(node), "status": running()}),
        ));
    }
    let db = [("app.kubernetes.io/name", "db")];
    let db_spec = json!({
        "nodeName": "node-2",
        "containers": [{"name": "db", "image": "example.com/db:16",
            "env": [{"name": "PASSWORD", "valueFrom": {"secretKeyRef": {"name": "db-password", "key": "p"}}}]}],
        "volumes": [{"name": "storage", "persistentVolumeClaim": {"claimName": "storage-db-0"}}]
    });
    out.extend([
        object(
            "apps/v1",
            "StatefulSet",
            ns,
            "db",
            &db,
            None,
            json!({
                "spec": {"replicas": 1, "template": {"spec": {
                    "containers": [{"name": "db", "image": "example.com/db:16",
                        "env": [{"name": "PASSWORD", "valueFrom": {"secretKeyRef": {"name": "db-password", "key": "p"}}}]}]
                }}, "volumeClaimTemplates": [{"metadata": {"name": "storage"}}]},
                "status": {"replicas": 1, "readyReplicas": 1, "updatedReplicas": 1}
            }),
        ),
        object(
            "v1",
            "Pod",
            ns,
            "db-0",
            &db,
            Some(("StatefulSet", "db")),
            json!({"spec": db_spec, "status": running()}),
        ),
        object(
            "v1",
            "PersistentVolumeClaim",
            ns,
            "storage-db-0",
            &db,
            None,
            json!({"spec": {"storageClassName": "standard"}, "status": {"phase": "Bound"}}),
        ),
        object(
            "v1",
            "Service",
            ns,
            "db",
            &db,
            None,
            json!({"spec": {"clusterIP": "None", "selector": {"app.kubernetes.io/name": "db"}}}),
        ),
        object(
            "discovery.k8s.io/v1",
            "EndpointSlice",
            ns,
            "db-fghij",
            &[("kubernetes.io/service-name", "db")],
            Some(("Service", "db")),
            json!({"endpoints": [{"addresses": ["10.0.1.1"], "conditions": {"ready": true}}]}),
        ),
        object(
            "v1",
            "Secret",
            ns,
            "db-password",
            &[],
            None,
            json!({"type": "Opaque", "data": {"p": ""}}),
        ),
    ]);
    let report_spec = json!({
        "containers": [{"name": "report", "image": "example.com/report:1",
            "envFrom": [{"configMapRef": {"name": "report-config"}}]}],
        "restartPolicy": "Never"
    });
    out.extend([
        object(
            "batch/v1",
            "CronJob",
            ns,
            "report",
            &[],
            None,
            json!({"spec": {"schedule": "0 * * * *",
                "jobTemplate": {"spec": {"template": {"spec": report_spec}}}}}),
        ),
        object(
            "batch/v1",
            "Job",
            ns,
            "report-28000000",
            &[],
            Some(("CronJob", "report")),
            json!({
                "spec": {"template": {"spec": report_spec}},
                "status": {"succeeded": 1, "conditions": [{"type": "Complete", "status": "True"}]}
            }),
        ),
        object(
            "v1",
            "Pod",
            ns,
            "report-28000000-x7k2p",
            &[],
            Some(("Job", "report-28000000")),
            json!({"spec": report_spec, "status": {"phase": "Succeeded"}}),
        ),
        object(
            "v1",
            "ConfigMap",
            ns,
            "report-config",
            &[],
            None,
            json!({"data": {"QUERY": "select 1"}}),
        ),
    ]);
    let worker = [("app", "worker")];
    let worker_spec = json!({
        "nodeName": "node-1",
        "containers": [{"name": "app", "image": "example.com/worker:2"}]
    });
    out.extend([
        object(
            "apps/v1",
            "Deployment",
            ns,
            "worker",
            &worker,
            None,
            json!({
                "spec": {"replicas": 1, "template": {"spec": {"containers": [{"name": "app"}]}}},
                "status": {"replicas": 1, "updatedReplicas": 1, "readyReplicas": 0}
            }),
        ),
        object(
            "apps/v1",
            "ReplicaSet",
            ns,
            "worker-6b5d",
            &worker,
            Some(("Deployment", "worker")),
            json!({"spec": {"replicas": 1}, "status": {"replicas": 1, "readyReplicas": 0}}),
        ),
        object(
            "v1",
            "Pod",
            ns,
            "worker-6b5d-qqqqq",
            &worker,
            Some(("ReplicaSet", "worker-6b5d")),
            json!({"spec": worker_spec, "status": crash_looping()}),
        ),
        object(
            "networking.k8s.io/v1",
            "NetworkPolicy",
            ns,
            "default-deny",
            &[],
            None,
            json!({"spec": {"podSelector": {}, "policyTypes": ["Ingress"]}}),
        ),
    ]);
    for (name, cordoned) in [("node-1", false), ("node-2", true)] {
        out.push(object(
            "v1",
            "Node",
            None,
            name,
            &[("kubernetes.io/hostname", name)],
            None,
            json!({
                "spec": {"unschedulable": cordoned},
                "status": {"conditions": [{"type": "Ready", "status": "True"}]}
            }),
        ));
    }
    out
}

/// A large deterministic cluster of `n` objects: namespaces of apps, each a
/// deployment with a replica set and Pods, a service, a configmap and a
/// secret, some with claims and ingresses; every 17th Pod crash-loops.
#[must_use]
#[allow(clippy::too_many_lines)] // one generator, read top to bottom
pub fn synthetic(n: usize) -> Vec<Object> {
    let mut seed: u64 = 0x5eed;
    let mut rand = move |m: usize| {
        seed = seed
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        usize::try_from(seed >> 33).unwrap() % m.max(1)
    };
    let mut out = Vec::with_capacity(n + 16);
    let mut pod_count = 0usize;
    for node in 0..8 {
        out.push(object(
            "v1",
            "Node",
            None,
            &format!("node-{node}"),
            &[],
            None,
            json!({"status": {"conditions": [{"type": "Ready", "status": "True"}]}}),
        ));
    }
    let mut app_index = 0usize;
    while out.len() < n {
        let ns_name = format!("team-{}", app_index % 12);
        let ns = Some(ns_name.as_str());
        let app = format!("app-{app_index}");
        let labels = [("app.kubernetes.io/name", app.as_str())];
        let config = format!("{app}-config");
        let secret = format!("{app}-secret");
        let claim = (app_index.is_multiple_of(3)).then(|| format!("{app}-data"));
        let mut volumes = vec![
            json!({"name": "c", "configMap": {"name": config}}),
            json!({"name": "s", "secret": {"secretName": secret}}),
        ];
        if let Some(claim) = &claim {
            volumes.push(json!({"name": "d", "persistentVolumeClaim": {"claimName": claim}}));
        }
        // Some apps also read a neighbour's configmap.
        if app_index > 12 && rand(4) == 0 {
            volumes.push(
                json!({"name": "shared", "configMap": {"name": format!("app-{}-config", app_index - 12)}}),
            );
        }
        let spec = json!({"containers": [{"name": "app"}], "volumes": volumes});
        let replicas = 1 + rand(5);
        let rs = format!("{app}-{:05x}", rand(0xfffff));
        out.push(object(
            "apps/v1",
            "Deployment",
            ns,
            &app,
            &labels,
            None,
            json!({
                "spec": {"replicas": replicas, "template": {"spec": spec}},
                "status": {"replicas": replicas, "readyReplicas": replicas, "updatedReplicas": replicas}
            }),
        ));
        out.push(object(
            "apps/v1",
            "ReplicaSet",
            ns,
            &rs,
            &labels,
            Some(("Deployment", &app)),
            json!({"spec": {"replicas": replicas, "template": {"spec": spec}},
                   "status": {"replicas": replicas, "readyReplicas": replicas}}),
        ));
        for p in 0..replicas {
            pod_count += 1;
            let mut pod_spec = spec.clone();
            pod_spec["nodeName"] = json!(format!("node-{}", rand(8)));
            out.push(object(
                "v1",
                "Pod",
                ns,
                &format!("{rs}-{p}"),
                &labels,
                Some(("ReplicaSet", &rs)),
                json!({"spec": pod_spec, "status": if pod_count.is_multiple_of(17) { crash_looping() } else { running() }}),
            ));
        }
        out.push(object(
            "v1",
            "Service",
            ns,
            &app,
            &labels,
            None,
            json!({"spec": {"selector": {"app.kubernetes.io/name": app}}}),
        ));
        out.push(object(
            "v1",
            "ConfigMap",
            ns,
            &config,
            &[],
            None,
            json!({"data": {"a": "b"}}),
        ));
        out.push(object(
            "v1",
            "Secret",
            ns,
            &secret,
            &[],
            None,
            json!({"data": {"a": ""}}),
        ));
        if let Some(claim) = &claim {
            let pv = format!("pv-{app}");
            out.push(object(
                "v1",
                "PersistentVolumeClaim",
                ns,
                claim,
                &[],
                None,
                json!({"spec": {"volumeName": pv, "storageClassName": "standard"}, "status": {"phase": "Bound"}}),
            ));
            out.push(object(
                "v1",
                "PersistentVolume",
                None,
                &pv,
                &[],
                None,
                json!({"spec": {"storageClassName": "standard"}, "status": {"phase": "Bound"}}),
            ));
        }
        if app_index.is_multiple_of(5) {
            out.push(object(
                "networking.k8s.io/v1",
                "Ingress",
                ns,
                &app,
                &labels,
                None,
                json!({"spec": {"defaultBackend": {"service": {"name": app}}}}),
            ));
        }
        app_index += 1;
    }
    out.push(object(
        "storage.k8s.io/v1",
        "StorageClass",
        None,
        "standard",
        &[],
        None,
        json!({}),
    ));
    out.truncate(n);
    out
}

/// Gateway API objects and a Helm release in `shop`: a `GatewayClass`, a
/// Gateway of it, an HTTP, gRPC, TCP and TLS route to Services, and the
/// release `web` (two revisions stored as Secrets, listed as metadata)
/// managing the Deployment and Service it installed.
#[must_use]
#[allow(clippy::too_many_lines)] // one namespace's objects, in reading order
pub fn gateway_and_helm() -> Vec<Object> {
    let ns = Some("shop");
    let gw = "gateway.networking.k8s.io/v1";
    let helm = |extra: Value| {
        let mut meta = json!({
            "labels": {"app.kubernetes.io/managed-by": "Helm", "app.kubernetes.io/name": "web"},
            "annotations": {"meta.helm.sh/release-name": "web", "meta.helm.sh/release-namespace": "shop"}
        });
        if let Value::Object(extra) = extra {
            for (k, v) in extra {
                meta[k] = v;
            }
        }
        meta
    };
    let managed = |kind: &str, api: &str, name: &str, body: Value| {
        let mut o = object(api, kind, ns, name, &[], None, body);
        let meta = helm(json!({"name": name, "namespace": "shop", "uid": uid(kind, ns, name)}));
        o.0["metadata"] = meta;
        o
    };
    let storage = |revision: u32, status: &str| {
        object(
            "v1",
            "Secret",
            ns,
            &format!("sh.helm.release.v1.web.v{revision}"),
            &[
                ("owner", "helm"),
                ("name", "web"),
                ("status", status),
                ("version", &revision.to_string()),
            ],
            None,
            json!({}),
        )
    };
    let route = |kind: &str, name: &str, backend: &str| {
        object(
            gw,
            kind,
            ns,
            name,
            &[("app.kubernetes.io/name", "web")],
            None,
            json!({"spec": {
                "parentRefs": [{"name": "public"}],
                "rules": [{"backendRefs": [{"name": backend, "port": 80}]}]
            }}),
        )
    };
    vec![
        object(
            gw,
            "GatewayClass",
            None,
            "public-lb",
            &[],
            None,
            json!({"spec": {"controllerName": "example.com/gateway"}}),
        ),
        object(
            gw,
            "Gateway",
            ns,
            "public",
            &[],
            None,
            json!({"spec": {"gatewayClassName": "public-lb", "listeners": []}}),
        ),
        route("HTTPRoute", "web", "web"),
        route("GRPCRoute", "api", "api"),
        object(
            "gateway.networking.k8s.io/v1alpha2",
            "TCPRoute",
            ns,
            "db",
            &[],
            None,
            json!({"spec": {"parentRefs": [{"name": "public"}],
                            "rules": [{"backendRefs": [{"name": "db", "port": 5432}]}]}}),
        ),
        object(
            "gateway.networking.k8s.io/v1alpha2",
            "TLSRoute",
            ns,
            "tls",
            &[],
            None,
            json!({"spec": {"parentRefs": [{"name": "public", "namespace": "shop"}],
                            "rules": [{"backendRefs": [{"kind": "Service", "name": "web"}]}]}}),
        ),
        managed(
            "Service",
            "v1",
            "web",
            json!({"spec": {"selector": {"app": "web"}}}),
        ),
        object("v1", "Service", ns, "api", &[], None, json!({})),
        object("v1", "Service", ns, "db", &[], None, json!({})),
        managed(
            "Deployment",
            "apps/v1",
            "web",
            json!({"spec": {"replicas": 1}, "status": {"replicas": 1, "readyReplicas": 1, "availableReplicas": 1, "updatedReplicas": 1}}),
        ),
        storage(1, "superseded"),
        storage(2, "deployed"),
    ]
}

/// Argo CD and Argo Rollouts: an `ApplicationSet` owning two
/// `Application`s in `argocd`, which deploy into `shop` a canary `Rollout`
/// (its `ReplicaSets`, pods, stable and canary Services, an Istio
/// `VirtualService`, an `AnalysisRun` and its template) and a Deployment
/// tracked only by its tracking-id annotation.
#[must_use]
#[allow(clippy::too_many_lines)] // one fixture, read top to bottom
pub fn argo() -> Vec<Object> {
    let argo_api = "argoproj.io/v1alpha1";
    let ns = Some("shop");
    let entry = |group: &str, kind: &str, name: &str| {
        json!({"group": group, "version": "v1", "kind": kind, "namespace": "shop", "name": name,
               "status": "Synced", "health": {"status": "Healthy"}})
    };
    let app = |name: &str, resources: Value| {
        let mut o = object(
            argo_api,
            "Application",
            Some("argocd"),
            name,
            &[],
            None,
            json!({"spec": {"project": "shop", "destination": {"namespace": "shop"}},
                   "status": {"sync": {"status": "Synced"}, "health": {"status": "Healthy"},
                              "resources": resources}}),
        );
        o.0["metadata"]["ownerReferences"] = json!([{"apiVersion": argo_api, "kind": "ApplicationSet",
            "name": "shop", "uid": uid("ApplicationSet", Some("argocd"), "shop"), "controller": true}]);
        o
    };
    let rs = |hash: &str, replicas: u64| {
        object(
            "apps/v1",
            "ReplicaSet",
            ns,
            &format!("web-{hash}"),
            &[
                ("app.kubernetes.io/name", "web"),
                ("rollouts-pod-template-hash", hash),
            ],
            None,
            json!({"spec": {"replicas": replicas}, "status": {"replicas": replicas, "readyReplicas": replicas}}),
        )
    };
    let owned_by_rollout = |mut o: Object| {
        o.0["metadata"]["ownerReferences"] = json!([{"apiVersion": argo_api, "kind": "Rollout",
            "name": "web", "uid": uid("Rollout", ns, "web"), "controller": true}]);
        o
    };
    let pod = |hash: &str, i: u32| {
        object(
            "v1",
            "Pod",
            ns,
            &format!("web-{hash}-{i}"),
            &[
                ("app.kubernetes.io/name", "web"),
                ("rollouts-pod-template-hash", hash),
            ],
            Some(("ReplicaSet", &format!("web-{hash}"))),
            json!({"spec": {"containers": [{"name": "web"}]}, "status": running()}),
        )
    };
    let mut api = object(
        "apps/v1",
        "Deployment",
        ns,
        "api",
        &[("app.kubernetes.io/name", "api")],
        None,
        json!({"spec": {"replicas": 1}, "status": {"replicas": 1, "readyReplicas": 1, "availableReplicas": 1, "updatedReplicas": 1}}),
    );
    api.0["metadata"]["annotations"] =
        json!({"argocd.argoproj.io/tracking-id": "shop-api:apps/Deployment:shop/api"});
    vec![
        object(
            argo_api,
            "ApplicationSet",
            Some("argocd"),
            "shop",
            &[],
            None,
            json!({"spec": {"generators": [{"list": {"elements": [{"app": "web"}, {"app": "api"}]}}]}}),
        ),
        object(
            argo_api,
            "AppProject",
            Some("argocd"),
            "shop",
            &[],
            None,
            json!({}),
        ),
        app(
            "shop-web",
            json!([
                entry("argoproj.io", "Rollout", "web"),
                entry("", "Service", "web-stable"),
                entry("", "Service", "web-canary"),
                entry("networking.istio.io", "VirtualService", "web"),
                entry("argoproj.io", "AnalysisTemplate", "success-rate"),
            ]),
        ),
        app("shop-api", json!([])),
        object(
            argo_api,
            "Rollout",
            ns,
            "web",
            &[("app.kubernetes.io/name", "web")],
            None,
            json!({"spec": {"replicas": 3, "strategy": {"canary": {
                    "stableService": "web-stable", "canaryService": "web-canary",
                    "trafficRouting": {"istio": {"virtualService": {"name": "web"}}},
                    "steps": [{"setWeight": 20}, {"pause": {}}, {"analysis": {"templates": [{"templateName": "success-rate"}]}}]}}},
                   "status": {"phase": "Paused", "currentStepIndex": 1, "readyReplicas": 3}}),
        ),
        owned_by_rollout(rs("5c4d", 3)),
        owned_by_rollout(rs("6b9f", 1)),
        pod("5c4d", 0),
        pod("5c4d", 1),
        pod("6b9f", 0),
        object(
            "v1",
            "Service",
            ns,
            "web-stable",
            &[],
            None,
            json!({"spec": {"selector": {"app.kubernetes.io/name": "web"}}}),
        ),
        object(
            "v1",
            "Service",
            ns,
            "web-canary",
            &[],
            None,
            json!({"spec": {"selector": {"app.kubernetes.io/name": "web"}}}),
        ),
        object(
            "networking.istio.io/v1",
            "VirtualService",
            ns,
            "web",
            &[],
            None,
            json!({}),
        ),
        object(
            argo_api,
            "AnalysisTemplate",
            ns,
            "success-rate",
            &[],
            None,
            json!({}),
        ),
        owned_by_rollout(object(
            argo_api,
            "AnalysisRun",
            ns,
            "web-6b9f-2-2",
            &[("rollout-type", "Step")],
            None,
            json!({"status": {"phase": "Failed"}}),
        )),
        api,
    ]
}
