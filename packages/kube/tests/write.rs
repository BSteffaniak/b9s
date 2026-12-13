//! Writes, metrics and drain planning against a fake API server that records each request's
//! method, target, content type and body.

// Each test binary uses part of the shared fake server.
#[allow(dead_code)]
mod support;

use b9s_kube::{
    DeleteOptions, DrainOptions, DrainSkip, Error, PatchKind, Propagation, builtin,
    models::{Quantity, Timestamp},
};
use serde_json::{Value, json};
use support::{Answer, FakeServer, Recorded, block_on, status};

/// Echo the request body back as the object (as a dry run returns what it would store).
fn echo(request: &Recorded) -> Answer {
    Answer::Json(200, request.json())
}

#[test]
fn delete_patch_replace_create_scale() {
    let server = FakeServer::start(|request| match (request.method.as_str(), request.path()) {
        ("PUT", _) if request.json().pointer("/metadata/resourceVersion") == Some(&json!("1")) => {
            status(
                409,
                "Conflict",
                "the object has been modified; please apply your changes to the latest version and try again",
            )
        }
        ("DELETE", _) => Answer::Json(200, json!({"kind": "Status", "status": "Success"})),
        _ => echo(request),
    });
    let client = server.client();
    let deployments = builtin::deployments();
    block_on(async {
        let options = DeleteOptions {
            propagation: Some(Propagation::Foreground),
            grace_period_seconds: Some(30),
            precondition_uid: Some("uid-1".into()),
            precondition_resource_version: None,
        };
        let deleted = client
            .delete(&deployments, Some("shop"), "web", &options, true)
            .await
            .unwrap();
        assert_eq!(deleted["status"], "Success");

        for kind in [
            PatchKind::Merge,
            PatchKind::JsonMerge,
            PatchKind::Strategic,
            PatchKind::Json,
            PatchKind::apply(true),
        ] {
            let body = if kind == PatchKind::Json {
                json!([{"op": "replace", "path": "/spec/paused", "value": true}])
            } else {
                json!({"spec": {"paused": true}})
            };
            let patched = client
                .patch(&deployments, Some("shop"), "web", &kind, &body, false)
                .await
                .unwrap();
            assert_eq!(patched, body);
        }

        let object = json!({"apiVersion": "apps/v1", "kind": "Deployment",
                            "metadata": {"name": "web", "resourceVersion": "2"}});
        client
            .replace(&deployments, Some("shop"), "web", &object, false)
            .await
            .unwrap();
        let stale = json!({"metadata": {"name": "web", "resourceVersion": "1"}});
        let err = client
            .replace(&deployments, Some("shop"), "web", &stale, false)
            .await
            .unwrap_err();
        assert!(err.is_conflict(), "{err}");
        assert_eq!(err.api().unwrap().status.reason, "Conflict");

        let created = client
            .create(&deployments, Some("shop"), &object, true)
            .await
            .unwrap();
        assert_eq!(created["metadata"]["name"], "web");

        let scale = client
            .scale(&deployments, Some("shop"), "web", 3, false)
            .await
            .unwrap();
        assert_eq!(scale, json!({"spec": {"replicas": 3}}));
    });

    let requests = server.requests();
    let summary: Vec<_> = requests
        .iter()
        .map(|r| {
            format!(
                "{} {} {}",
                r.method,
                r.target,
                r.header("content-type").unwrap_or("-")
            )
        })
        .collect();
    let object = "/apis/apps/v1/namespaces/shop/deployments/web";
    assert_eq!(
        summary,
        [
            format!("DELETE {object}?dryRun=All application/json"),
            format!("PATCH {object}?fieldManager=b9s application/merge-patch+json"),
            format!("PATCH {object}?fieldManager=b9s application/merge-patch+json"),
            format!("PATCH {object}?fieldManager=b9s application/strategic-merge-patch+json"),
            format!("PATCH {object}?fieldManager=b9s application/json-patch+json"),
            format!("PATCH {object}?fieldManager=b9s&force=true application/apply-patch+yaml"),
            format!("PUT {object}?fieldManager=b9s application/json"),
            format!("PUT {object}?fieldManager=b9s application/json"),
            "POST /apis/apps/v1/namespaces/shop/deployments?dryRun=All&fieldManager=b9s application/json".to_owned(),
            format!("PATCH {object}/scale?fieldManager=b9s application/merge-patch+json"),
        ]
    );
    assert_eq!(
        requests[0].json(),
        json!({"kind": "DeleteOptions", "apiVersion": "v1", "propagationPolicy": "Foreground",
               "gracePeriodSeconds": 30, "preconditions": {"uid": "uid-1"}, "dryRun": ["All"]})
    );
    assert!(
        requests
            .iter()
            .all(|r| r.header("authorization") == Some("Bearer static"))
    );
}

#[test]
fn evict_cordon_restart_set_image() {
    let server = FakeServer::start(|request| match (request.method.as_str(), request.path()) {
        ("POST", "/api/v1/namespaces/shop/pods/guarded/eviction") => status(
            429,
            "TooManyRequests",
            "Cannot evict pod as it would violate the pod's disruption budget.",
        ),
        ("GET", "/apis/apps/v1/namespaces/shop/deployments/web") => Answer::Json(
            200,
            json!({"metadata": {"name": "web"}, "spec": {"template": {"spec": {
                "initContainers": [{"name": "migrate", "image": "migrate:1"}],
                "containers": [{"name": "app", "image": "web:1"}]}}}}),
        ),
        ("GET", "/apis/batch/v1/namespaces/shop/cronjobs/web") => Answer::Json(
            200,
            json!({"metadata": {"name": "web"}, "spec": {"jobTemplate": {"spec": {"template": {"spec": {
                "containers": [{"name": "app", "image": "web:1"}]}}}}}}),
        ),
        _ => echo(request),
    });
    let client = server.client();
    let deployments = builtin::deployments();
    block_on(async {
        let eviction = client.evict("shop", "web-0", true).await.unwrap();
        assert_eq!(eviction["kind"], "Eviction");
        let err = client.evict("shop", "guarded", false).await.unwrap_err();
        assert!(matches!(err, Error::DisruptionBudget(_)), "{err}");
        assert!(err.to_string().contains("disruption budget"));

        client.cordon("node-a", true, false).await.unwrap();
        client.cordon("node-a", false, true).await.unwrap();

        let before = Timestamp::now().unix_seconds();
        let restarted = client
            .rollout_restart(&deployments, Some("shop"), "web", false)
            .await
            .unwrap();
        let stamp = restarted
            .pointer("/spec/template/metadata/annotations/kubectl.kubernetes.io~1restartedAt")
            .and_then(Value::as_str)
            .unwrap();
        assert!(Timestamp::parse(stamp).unwrap().unix_seconds() >= before);

        client
            .set_image(&deployments, Some("shop"), "web", "app", "web:2", false)
            .await
            .unwrap();
        client
            .set_image(
                &deployments,
                Some("shop"),
                "web",
                "migrate",
                "migrate:2",
                true,
            )
            .await
            .unwrap();
        let err = client
            .set_image(&deployments, Some("shop"), "web", "nope", "x:1", false)
            .await
            .unwrap_err();
        assert!(matches!(err, Error::Invalid(_)), "{err}");
        client
            .set_image(
                &builtin::cron_jobs(),
                Some("shop"),
                "web",
                "app",
                "web:3",
                false,
            )
            .await
            .unwrap();
    });
    let requests = server.requests();
    let writes: Vec<_> = requests.iter().filter(|r| r.method != "GET").collect();
    let eviction = writes[0];
    assert_eq!(
        eviction.target,
        "/api/v1/namespaces/shop/pods/web-0/eviction?dryRun=All"
    );
    assert_eq!(
        eviction.json(),
        json!({"apiVersion": "policy/v1", "kind": "Eviction",
               "metadata": {"name": "web-0", "namespace": "shop"},
               "deleteOptions": {"dryRun": ["All"]}})
    );
    assert_eq!(writes[2].target, "/api/v1/nodes/node-a?fieldManager=b9s");
    assert_eq!(writes[2].json(), json!({"spec": {"unschedulable": true}}));
    assert_eq!(
        writes[3].target,
        "/api/v1/nodes/node-a?dryRun=All&fieldManager=b9s"
    );
    assert_eq!(writes[3].json(), json!({"spec": {"unschedulable": false}}));
    assert_eq!(
        writes[4].header("content-type"),
        Some("application/merge-patch+json")
    );
    let image = writes[5];
    assert_eq!(
        image.header("content-type"),
        Some("application/strategic-merge-patch+json")
    );
    assert_eq!(
        image.json(),
        json!({"spec": {"template": {"spec": {"containers": [{"name": "app", "image": "web:2"}]}}}})
    );
    assert_eq!(
        writes[6].json(),
        json!({"spec": {"template": {"spec": {"initContainers": [{"name": "migrate", "image": "migrate:2"}]}}}})
    );
    assert!(writes[6].query().starts_with("dryRun=All"));
    // The misspelt container was refused before any write.
    assert_eq!(
        writes[7].json(),
        json!({"spec": {"jobTemplate": {"spec": {"template": {"spec": {"containers": [{"name": "app", "image": "web:3"}]}}}}}})
    );
    assert_eq!(writes.len(), 8);
}

#[test]
fn triggers_a_cronjob() {
    let server = FakeServer::start(|request| match request.method.as_str() {
        "GET" => Answer::Json(
            200,
            json!({"apiVersion": "batch/v1", "kind": "CronJob",
                   "metadata": {"name": "nightly", "namespace": "shop", "uid": "cron-uid"},
                   "spec": {"schedule": "0 3 * * *", "jobTemplate": {
                       "metadata": {"labels": {"app": "nightly"}, "annotations": {"team": "shop"}},
                       "spec": {"backoffLimit": 2, "template": {"spec": {
                           "restartPolicy": "Never",
                           "containers": [{"name": "job", "image": "nightly:1"}]}}}}}}),
        ),
        _ => Answer::Json(201, request.json()),
    });
    let client = server.client();
    let job = block_on(client.trigger_cronjob("shop", "nightly", true)).unwrap();
    let name = job["metadata"]["name"].as_str().unwrap();
    assert!(name.starts_with("nightly-manual-"), "{name}");
    assert_eq!(name.len(), "nightly-manual-".len() + 5);
    assert_eq!(
        job["metadata"]["annotations"],
        json!({"team": "shop", "cronjob.kubernetes.io/instantiate": "manual"})
    );
    assert_eq!(job["metadata"]["labels"], json!({"app": "nightly"}));
    assert_eq!(
        job["metadata"]["ownerReferences"],
        json!([{"apiVersion": "batch/v1", "kind": "CronJob", "name": "nightly",
                "uid": "cron-uid", "controller": true, "blockOwnerDeletion": true}])
    );
    assert_eq!(job["spec"]["backoffLimit"], 2);
    assert_eq!(
        job["spec"]["template"]["spec"]["containers"][0]["image"],
        "nightly:1"
    );
    assert_eq!(job["kind"], "Job");
    let post = &server.requests()[1];
    assert_eq!(post.method, "POST");
    assert_eq!(
        post.target,
        "/apis/batch/v1/namespaces/shop/jobs?dryRun=All&fieldManager=b9s"
    );
}

#[test]
fn plans_and_runs_a_drain() {
    let pods = json!({"kind": "PodList", "metadata": {}, "items": [
        {"metadata": {"name": "ds-pod", "namespace": "kube-system",
                      "ownerReferences": [{"apiVersion": "apps/v1", "kind": "DaemonSet", "name": "agent", "uid": "1", "controller": true}]},
         "status": {"phase": "Running"}},
        {"metadata": {"name": "static-pod", "namespace": "kube-system",
                      "annotations": {"kubernetes.io/config.mirror": "abc"}},
         "status": {"phase": "Running"}},
        {"metadata": {"name": "bare", "namespace": "shop"}, "status": {"phase": "Running"}},
        {"metadata": {"name": "cache-0", "namespace": "shop",
                      "ownerReferences": [{"apiVersion": "apps/v1", "kind": "StatefulSet", "name": "cache", "uid": "2", "controller": true}]},
         "spec": {"volumes": [{"name": "tmp", "emptyDir": {}}]},
         "status": {"phase": "Running"}},
        {"metadata": {"name": "web-1", "namespace": "shop",
                      "ownerReferences": [{"apiVersion": "apps/v1", "kind": "ReplicaSet", "name": "web-5d", "uid": "3", "controller": true}]},
         "status": {"phase": "Running"}},
        {"metadata": {"name": "done", "namespace": "shop"}, "status": {"phase": "Succeeded"}}
    ]});
    let server =
        FakeServer::start(
            move |request| match (request.method.as_str(), request.path()) {
                ("GET", "/api/v1/pods") => Answer::Json(200, pods.clone()),
                ("POST", "/api/v1/namespaces/shop/pods/web-1/eviction") => status(
                    429,
                    "TooManyRequests",
                    "Cannot evict pod as it would violate the pod's disruption budget.",
                ),
                _ => echo(request),
            },
        );
    let client = server.client();
    let (plan, report, refused) = block_on(async {
        let plan = client.drain_plan("node-a").await.unwrap();
        let refused = client
            .drain(&plan, &DrainOptions::default())
            .await
            .unwrap_err();
        let options = DrainOptions {
            force: true,
            delete_empty_dir_data: true,
            dry_run: true,
        };
        let report = client.drain(&plan, &options).await.unwrap();
        (plan, report, refused)
    });

    let find = |name: &str| plan.pods.iter().find(|p| p.name == name).unwrap();
    assert_eq!(find("ds-pod").skip, Some(DrainSkip::DaemonSet));
    assert_eq!(find("static-pod").skip, Some(DrainSkip::Mirror));
    assert!(find("bare").unmanaged && find("bare").skip.is_none());
    assert!(find("cache-0").empty_dir && !find("cache-0").unmanaged);
    assert!(find("done").finished);
    assert_eq!(plan.skipped().count(), 2);

    let blockers: Vec<_> = plan
        .blockers(&DrainOptions::default())
        .iter()
        .map(|p| p.name.as_str())
        .collect();
    assert_eq!(blockers, ["bare", "cache-0"]);
    assert!(matches!(refused, Error::Invalid(_)));
    assert!(refused.to_string().contains("shop/bare"));
    let forced = DrainOptions {
        force: true,
        ..DrainOptions::default()
    };
    let blockers: Vec<_> = plan
        .blockers(&forced)
        .iter()
        .map(|p| p.name.as_str())
        .collect();
    assert_eq!(blockers, ["cache-0"]);

    let evicted: Vec<_> = report.evicted.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(evicted, ["bare", "cache-0", "done"]);
    assert_eq!(report.failed.len(), 1);
    assert_eq!(report.failed[0].0.name, "web-1");
    assert!(matches!(report.failed[0].1, Error::DisruptionBudget(_)));

    let requests = server.requests();
    assert_eq!(
        requests[0].target,
        "/api/v1/pods?limit=500&fieldSelector=spec.nodeName%3Dnode-a"
    );
    let writes: Vec<_> = requests
        .iter()
        .filter(|r| r.method != "GET")
        .map(|r| format!("{} {}", r.method, r.target))
        .collect();
    // Refused without writing; then cordon and evict in order, all dry-run.
    assert_eq!(
        writes,
        [
            "PATCH /api/v1/nodes/node-a?dryRun=All&fieldManager=b9s",
            "POST /api/v1/namespaces/shop/pods/bare/eviction?dryRun=All",
            "POST /api/v1/namespaces/shop/pods/cache-0/eviction?dryRun=All",
            "POST /api/v1/namespaces/shop/pods/done/eviction?dryRun=All",
            "POST /api/v1/namespaces/shop/pods/web-1/eviction?dryRun=All",
        ]
    );
}

#[test]
fn metrics_parse_and_report_unavailable() {
    let server = FakeServer::start(|request| match request.path() {
        "/apis/metrics.k8s.io/v1beta1/namespaces/shop/pods" => Answer::Json(
            200,
            json!({"kind": "PodMetricsList", "items": [
                {"metadata": {"name": "web-0", "namespace": "shop"}, "timestamp": "2024-01-02T03:04:05Z",
                 "window": "15s", "containers": [{"name": "app", "usage": {"cpu": "12m", "memory": "100Mi"}}]}
            ]}),
        ),
        "/apis/metrics.k8s.io/v1beta1/nodes" => Answer::Json(
            200,
            json!({"kind": "NodeMetricsList", "items": [
                {"metadata": {"name": "node-a"}, "window": "20s", "usage": {"cpu": "1500m", "memory": "4Gi"}}
            ]}),
        ),
        "/apis/metrics.k8s.io/v1beta1/pods" => status(
            503,
            "ServiceUnavailable",
            "the server is currently unable to handle the request",
        ),
        _ => status(
            404,
            "NotFound",
            "the server could not find the requested resource",
        ),
    });
    let client = server.client();
    block_on(async {
        let pods = client.pod_metrics(Some("shop")).await.unwrap().unwrap();
        assert_eq!(pods.len(), 1);
        assert_eq!(pods[0].containers[0].cpu, Quantity::from_millis(12));
        assert_eq!(pods[0].memory(), Quantity::from_units(100 << 20));
        assert_eq!(pods[0].window, "15s");
        let nodes = client.node_metrics().await.unwrap().unwrap();
        assert_eq!(nodes[0].name, "node-a");
        assert_eq!(nodes[0].cpu, Quantity::from_millis(1500));
        assert!(client.pod_metrics(None).await.unwrap().is_none());
        assert!(client.pod_metrics(Some("other")).await.unwrap().is_none());
    });
}
