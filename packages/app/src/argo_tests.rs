//! Argo CD and Argo Rollouts, driven with keys and messages against the fake
//! cluster of [`crate::write_tests`]: tables, detail tabs, the `ARGO`
//! column, write warnings, every write's payload, following, the overview's
//! problems. Nothing reaches a cluster.

use b9s_kube::models::{ApiResource, Object, argo};
use bmux_keyboard::KeyCode;
use bmux_tui::event::Event;
use serde_json::{Value, json};

use crate::actions::Check;
use crate::argo_writes::ArgoWrite;
use crate::fixtures::{connect_with, feed, graph_discovery, namespaces, now, resource};
use crate::msg::Msg;
use crate::snapshots::check as snapshot;
use crate::source::{Feed, Snapshot};
use crate::state::{App, DetailTab, Modal};
use crate::tests::{alt, ch, ctrl, key, launch, screen};
use crate::write_tests::{
    FakeApi, block_on, check_text, confirm, confirm_and_run, deployment, list, pending_write,
    run_check, select, toasts,
};
use crate::writes::{self, KubeApi, Target, Write, WriteKind};

const W: u16 = 120;
const H: u16 = 36;

fn press(app: &mut App, event: &Event) {
    let _ = app.on_event(event);
}

fn argo_resource(kind: &str, plural: &str, short: &[&str], namespaced: bool) -> ApiResource {
    let mut r = resource(argo::GROUP, kind, plural, short, namespaced);
    r.version = "v1alpha1".to_owned();
    r
}

/// Discovery with Argo CD and Argo Rollouts.
pub fn argo_discovery() -> Vec<ApiResource> {
    let mut out = graph_discovery();
    out.extend([
        argo_resource("Application", "applications", &["app", "apps"], true),
        argo_resource("ApplicationSet", "applicationsets", &["appset"], true),
        argo_resource("AppProject", "appprojects", &["appproj"], true),
        argo_resource("Rollout", "rollouts", &["ro"], true),
        argo_resource("AnalysisRun", "analysisruns", &["ar"], true),
        argo_resource("AnalysisTemplate", "analysistemplates", &["at"], true),
    ]);
    out
}

fn entry(group: &str, kind: &str, name: &str, sync: &str, health: Option<&str>) -> Value {
    let mut e = json!({"group": group, "version": "v1", "kind": kind, "namespace": "shop",
        "name": name, "status": sync});
    if let Some(h) = health {
        e["health"] = json!({"status": h});
    }
    e
}

/// An Application in `argocd` deploying into `shop`.
#[allow(clippy::needless_pass_by_value)] // fixtures read best with values
fn application(name: &str, sync: &str, health: &str, policy: Value, extra: Value) -> Object {
    let mut app = json!({
        "apiVersion": "argoproj.io/v1alpha1", "kind": "Application",
        "metadata": {"name": name, "namespace": "argocd", "uid": format!("uid-app-{name}"),
            "resourceVersion": "41", "creationTimestamp": "2026-11-01T12:00:00Z"},
        "spec": {"project": "shop",
            "destination": {"server": "https://kubernetes.default.svc", "namespace": "shop"},
            "source": {"repoURL": "https://git.example.com/shop.git", "path": name, "targetRevision": "main"},
            "syncPolicy": policy},
        "status": {
            "sync": {"status": sync, "revision": "4f2a9c1e0b7d6a5f4e3d2c1b0a9f8e7d6c5b4a39"},
            "health": {"status": health},
            "reconciledAt": "2026-12-01T11:58:00Z",
            "resources": [],
            "history": [
                {"id": 1, "revision": "1111111aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "deployedAt": "2026-11-20T09:00:00Z",
                 "initiatedBy": {"automated": true}, "source": {"repoURL": "https://git.example.com/shop.git", "path": name, "targetRevision": "main"}},
                {"id": 2, "revision": "2222222bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb", "deployedAt": "2026-11-28T09:00:00Z",
                 "initiatedBy": {"username": "admin"}, "source": {"repoURL": "https://git.example.com/shop.git", "path": name, "targetRevision": "main"}},
                {"id": 3, "revision": "4f2a9c1e0b7d6a5f4e3d2c1b0a9f8e7d6c5b4a39", "deployedAt": "2026-12-01T11:30:00Z",
                 "initiatedBy": {"automated": true}, "source": {"repoURL": "https://git.example.com/shop.git", "path": name, "targetRevision": "main"}}
            ],
            "operationState": {"phase": "Succeeded", "message": "successfully synced (all tasks run)",
                "startedAt": "2026-12-01T11:29:50Z", "finishedAt": "2026-12-01T11:30:00Z",
                "operation": {"sync": {"revision": "4f2a9c1e"}, "initiatedBy": {"automated": true}},
                "syncResult": {"revision": "4f2a9c1e0b7d6a5f4e3d2c1b0a9f8e7d6c5b4a39", "resources": [
                    {"group": "apps", "kind": "Deployment", "namespace": "shop", "name": name, "status": "Synced", "message": "deployment.apps/web configured", "syncPhase": "Sync"}
                ]}}
        }
    });
    if let Value::Object(extra) = extra {
        for (k, v) in extra {
            app["status"][k] = v;
        }
    }
    Object(app)
}

/// `web`: automated with self-heal, its Deployment out of sync and a
/// `ConfigMap` git no longer has.
fn web_app() -> Object {
    application(
        "web",
        "OutOfSync",
        "Healthy",
        json!({"automated": {"selfHeal": true}}),
        json!({"resources": [
            entry("apps", "Deployment", "web", "OutOfSync", Some("Healthy")),
            entry("", "Service", "web", "Synced", Some("Healthy")),
            entry("", "ConfigMap", "web-flags", "Synced", None),
            {"version": "v1", "kind": "ConfigMap", "namespace": "shop", "name": "web-old", "status": "OutOfSync", "requiresPruning": true},
            {"group": "batch", "version": "v1", "kind": "Job", "namespace": "shop", "name": "web-migrate", "status": "Synced", "hook": true, "health": {"status": "Healthy"}}
        ]}),
    )
}

/// `cart`: manual sync, degraded, its last sync failed.
fn cart_app() -> Object {
    let mut app = application(
        "cart",
        "OutOfSync",
        "Degraded",
        json!(null),
        json!({"resources": [entry("apps", "Deployment", "cart", "OutOfSync", Some("Degraded"))]}),
    );
    app.0["status"]["operationState"]["phase"] = json!("Failed");
    app.0["status"]["operationState"]["message"] =
        json!("one or more objects failed to apply: deployment.apps/cart: field is immutable");
    app
}

fn apps() -> Vec<Object> {
    let mut api = application(
        "api",
        "Synced",
        "Healthy",
        json!({"automated": {"prune": true, "selfHeal": true}}),
        json!({"resources": [entry("apps", "Deployment", "api", "Synced", Some("Healthy"))]}),
    );
    api.0["spec"]["source"] =
        json!({"repoURL": "https://charts.example.com", "chart": "api", "targetRevision": "1.4.2"});
    api.0["status"]["sync"]["revision"] = json!("1.4.2");
    let mut billing = application(
        "billing",
        "Synced",
        "Progressing",
        json!({"automated": {}}),
        json!({}),
    );
    billing.0["metadata"]["namespace"] = json!("team-a");
    billing.0["status"]["operationState"]["phase"] = json!("Running");
    billing.0["status"]["operationState"]["message"] =
        json!("waiting for healthy state of apps/Deployment/billing");
    billing.0["operation"] = json!({"sync": {}});
    vec![api, cart_app(), web_app(), billing]
}

/// Connected to `staging` with Argo CD and Rollouts, the Applications fed.
fn argo_connected(fake: FakeApi) -> (App, std::sync::Arc<FakeApi>) {
    let mut app = App::new(launch("staging"));
    app.assistant.status = crate::assistant::Status::Off("frames".to_owned());
    connect_with(&mut app, argo_discovery());
    feed(&mut app, Feed::Namespaces, Snapshot::Table(namespaces()));
    let fake = std::sync::Arc::new(fake);
    app.api = Some(std::sync::Arc::clone(&fake) as std::sync::Arc<dyn KubeApi>);
    for a in apps() {
        fake.put("applications", a);
    }
    feed(&mut app, Feed::Argo, Snapshot::Objects(apps()));
    let _ = screen(&mut app, W, H);
    (app, fake)
}

/// Maximize the focused pane (golden frames show a table or a detail
/// whole).
fn maximize(app: &mut App) {
    press(app, &ctrl('w'));
    press(app, &ch('o'));
}

/// The `argocd` namespace's Applications listed, `name` selected.
fn on_apps(app: &mut App, name: &str) {
    let _ = app.set_namespace(Some("argocd".to_owned()));
    let all: Vec<Object> = apps()
        .into_iter()
        .filter(|a| a.namespace() == Some("argocd"))
        .collect();
    list(app, "applications", &all);
    select(app, name);
    let _ = app.sync_detail();
}

#[test]
fn the_apps_table_reads_sync_health_and_policy() {
    let (mut app, _) = argo_connected(FakeApi::default());
    on_apps(&mut app, "web");
    maximize(&mut app);
    let frame = screen(&mut app, W, H);
    for expected in [
        "SYNC",
        "HEALTH",
        "LAST SYNC",
        "OutOfSync",
        "auto · heal",
        "api 1.4.2",
        "2/5",
        "4f2a9c1",
    ] {
        assert!(frame.contains(expected), "{expected}\n{frame}");
    }
    snapshot("argo_apps", &mut app);
}

#[test]
fn the_resources_and_history_tabs_mark_jump_and_list() {
    let (mut app, _) = argo_connected(FakeApi::default());
    on_apps(&mut app, "web");
    press(&mut app, &ch('M'));
    assert_eq!(app.detail_tab(), DetailTab::ArgoResources);
    press(&mut app, &key(KeyCode::Down));
    press(&mut app, &key(KeyCode::Down));
    press(&mut app, &key(KeyCode::Down));
    press(&mut app, &ch(' '));
    assert_eq!(app.resources.detail.argo_marks.len(), 1, "web-old marked");
    maximize(&mut app);
    snapshot("argo_app_resources", &mut app);
    press(&mut app, &alt('h'));
    assert_eq!(app.detail_tab(), DetailTab::ArgoHistory);
    snapshot("argo_app_history", &mut app);
    // Summary.
    press(&mut app, &ch('I'));
    let frame = screen(&mut app, W, H);
    assert!(frame.contains("successfully synced"), "{frame}");
    assert!(
        frame.contains("https://git.example.com/shop.git · web @ main"),
        "{frame}"
    );
    // Enter on a resource jumps to its row.
    press(&mut app, &ch('M'));
    app.resources.detail.argo_cursor = 0;
    press(&mut app, &key(KeyCode::Enter));
    assert_eq!(app.resources.kind, "deployments");
    assert_eq!(app.namespace.as_deref(), Some("shop"));
    assert_eq!(app.resources.restore.as_deref(), Some("web"));
}

#[test]
fn a_sync_previews_what_changes_takes_options_and_sets_the_operation() {
    let (mut app, fake) = argo_connected(FakeApi::default());
    on_apps(&mut app, "web");
    press(&mut app, &ch('M'));
    for _ in 0..3 {
        press(&mut app, &key(KeyCode::Down));
    }
    press(&mut app, &ch(' '));
    press(&mut app, &alt('y'));
    assert_eq!(confirm(&app).title, "Sync application/web");
    run_check(&mut app, &fake);
    let text = check_text(&app);
    assert!(text.contains("only the 1 resource marked"), "{text}");
    assert!(text.contains("kept: prune is off"), "{text}");
    assert!(
        fake.calls()
            .iter()
            .any(|c| c.starts_with("replace argocd/web rv=41")
                && c.ends_with(" dry")
                && c.contains("operation=")),
        "{:?}",
        fake.calls()
    );
    snapshot("argo_sync_confirm", &mut app);
    // Prune, then the dry run again.
    press(&mut app, &alt('r'));
    assert!(matches!(confirm(&app).check, Check::Pending));
    run_check(&mut app, &fake);
    assert!(
        check_text(&app).contains("pruned: deleted"),
        "{}",
        check_text(&app)
    );
    confirm_and_run(&mut app, &fake, &ch('y'));
    let call = fake
        .calls()
        .into_iter()
        .find(|c| c.starts_with("replace argocd/web") && !c.ends_with(" dry"))
        .expect("the sync stored");
    let operation: Value = serde_json::from_str(call.split_once("operation=").unwrap().1).unwrap();
    assert_eq!(
        operation,
        json!({"sync": {"source": {"repoURL": "https://git.example.com/shop.git", "path": "web", "targetRevision": "main"},
            "prune": true,
            "resources": [{"group": "", "kind": "ConfigMap", "name": "web-old", "namespace": "shop"}]},
            "initiatedBy": {"username": "b9s"}})
    );
    assert_eq!(app.writes.follows.len(), 1, "the sync is followed");
    let (id, following) = app
        .writes
        .follows
        .iter()
        .next()
        .map(|(i, f)| (*i, f.clone()))
        .unwrap();
    assert_eq!(following.spec.resource.kind, "Application");
    // The controller takes it, then finishes.
    let mut running = web_app();
    running.0["operation"] = json!({"sync": {}});
    running.0["status"]["operationState"]["phase"] = json!("Running");
    let _ = app.on_message(Msg::Followed {
        id,
        object: Some(Box::new(running)),
    });
    assert!(app.writes.follows.contains_key(&id));
    let _ = app.on_message(Msg::Followed {
        id,
        object: Some(Box::new(web_app())),
    });
    assert!(!app.writes.follows.contains_key(&id));
    assert!(
        toasts(&app)
            .iter()
            .any(|t| t.contains("synced: successfully synced")),
        "{:?}",
        toasts(&app)
    );
}

#[test]
fn a_sync_is_refused_while_an_operation_runs() {
    let (mut app, fake) = argo_connected(FakeApi::default());
    let mut busy = web_app();
    busy.0["operation"] = json!({"sync": {}});
    fake.put("applications", busy);
    on_apps(&mut app, "web");
    press(&mut app, &alt('y'));
    run_check(&mut app, &fake);
    assert!(check_text(&app).contains("BLOCKED another operation is already in progress"));
    press(&mut app, &ch('y'));
    assert!(app.modal.is_some(), "cannot confirm");
}

#[test]
fn rollback_needs_auto_sync_off_and_goes_to_a_history_entry() {
    let (mut app, fake) = argo_connected(FakeApi::default());
    on_apps(&mut app, "web");
    press(&mut app, &alt('r'));
    // Refused as Argo CD refuses it; turning auto-sync off is offered.
    assert_eq!(
        confirm(&app).title,
        "Turn auto-sync off for application/web"
    );
    assert!(
        toasts(&app)
            .iter()
            .any(|t| t.contains("rollback cannot be initiated when auto-sync is enabled"))
    );
    run_check(&mut app, &fake);
    let text = check_text(&app);
    assert!(text.contains("-automated:"), "{text}");
    confirm_and_run(&mut app, &fake, &ch('y'));
    assert!(
        fake.calls()
            .contains(&r#"patch argocd/web {"spec":{"syncPolicy":{"automated":null}}}"#.to_owned()),
        "{:?}",
        fake.calls()
    );
    // A manual app: choose the entry.
    select(&mut app, "cart");
    let _ = app.sync_detail();
    press(&mut app, &alt('r'));
    assert!(matches!(app.modal, Some(Modal::Choice(_))));
    press(&mut app, &key(KeyCode::Enter));
    run_check(&mut app, &fake);
    let text = check_text(&app);
    assert!(
        text.contains("back to deployment 2: revision 2222222"),
        "{text}"
    );
    confirm_and_run(&mut app, &fake, &ch('y'));
    let call = fake
        .calls()
        .into_iter()
        .find(|c| c.starts_with("replace argocd/cart") && !c.ends_with(" dry"))
        .expect("stored");
    assert!(call.contains(r#""syncStrategy":{"apply":{}}"#), "{call}");
    assert!(
        call.contains(r#""revision":"2222222bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb""#),
        "{call}"
    );
}

#[test]
fn refresh_terminate_and_policy_payloads() {
    let fake = FakeApi::default();
    for a in apps() {
        fake.put("applications", a);
    }
    let target = |name: &str, ns: &str| Target {
        resource: argo_resource("Application", "applications", &[], true),
        namespace: Some(ns.to_owned()),
        name: name.to_owned(),
        object: None,
    };
    let run = |write: ArgoWrite, t: Target| {
        block_on(writes::execute(
            &fake,
            &Write {
                kind: WriteKind::Argo(Box::new(write)),
                targets: vec![t],
            },
        ))
    };
    let out = run(ArgoWrite::Refresh { hard: true }, target("web", "argocd"));
    assert!(out[0].result.is_ok());
    assert!(
        out[0].follow.is_none(),
        "a refresh starts no operation to follow"
    );
    let call = fake.calls().pop().unwrap();
    assert!(
        call.contains(r#""argocd.argoproj.io/refresh":"hard""#)
            && call.contains("refresh-timestamp"),
        "{call}"
    );
    let out = run(ArgoWrite::Terminate, target("billing", "team-a"));
    assert!(out[0].result.is_ok(), "{:?}", out[0].result);
    assert!(
        fake.calls()
            .pop()
            .unwrap()
            .contains(r#""value":"Terminating""#)
    );
    let out = run(ArgoWrite::Terminate, target("web", "argocd"));
    assert!(
        out[0]
            .result
            .as_ref()
            .unwrap_err()
            .contains("No operation is in progress")
    );
    let _ = run(
        ArgoWrite::Policy(argo::PolicyChange::SelfHeal(true)),
        target("cart", "argocd"),
    );
    assert_eq!(
        fake.calls().pop().unwrap(),
        r#"patch argocd/cart {"spec":{"syncPolicy":{"automated":{"enabled":false,"selfHeal":true}}}}"#
    );
}

// -- The ARGO column and warnings -------------------------------------------------

/// A Deployment Argo CD tracks (`app`'s tracking id).
fn tracked(name: &str, app: &str) -> Object {
    let mut d = deployment(name, 3, &[(name, &format!("example.com/{name}:1.0"))]);
    d.0["metadata"]["annotations"] =
        json!({argo::TRACKING_ID: format!("{app}:apps/Deployment:shop/{name}")});
    d
}

fn on_deployments(app: &mut App, fake: &FakeApi) {
    let objects = [
        tracked("api", "api"),
        tracked("web", "web"),
        deployment("worker", 1, &[("worker", "example.com/worker:3")]),
    ];
    for o in &objects {
        fake.put("deployments", o.clone());
    }
    let _ = app.set_namespace(Some("shop".to_owned()));
    list(app, "deploy", &objects);
    select(app, "web");
}

#[test]
fn managed_rows_get_the_argo_column() {
    let (mut app, fake) = argo_connected(FakeApi::default());
    on_deployments(&mut app, &fake);
    maximize(&mut app);
    let frame = screen(&mut app, W, H);
    assert!(frame.contains("ARGO"), "{frame}");
    assert!(frame.contains("web · OutOfSync"), "{frame}");
    assert!(frame.contains("api · Synced"), "{frame}");
    snapshot("argo_column", &mut app);
    // With the label method (argocd-cm), the annotation no longer counts.
    let generation = app.cluster.generation;
    let _ = app.on_message(Msg::ArgoConfig {
        generation,
        result: Ok(argo::Tracking {
            method: argo::TrackingMethod::Label,
            ..argo::Tracking::default()
        }),
    });
    assert!(!screen(&mut app, W, H).contains("ARGO"));
}

#[test]
fn writes_to_managed_objects_warn_once_per_app() {
    let (mut app, fake) = argo_connected(FakeApi::default());
    on_deployments(&mut app, &fake);
    press(&mut app, &ch('R'));
    let lines: Vec<String> = confirm(&app).lines.iter().map(|l| l.text.clone()).collect();
    assert!(
        lines.contains(
            &"Managed by Argo CD app `web`: automated sync with selfHeal will revert this"
                .to_owned()
        ),
        "{lines:?}"
    );
    run_check(&mut app, &fake);
    snapshot("argo_write_warning", &mut app);
    press(&mut app, &ch('n'));
    // Several objects: one line per app.
    press(&mut app, &ch(' '));
    select(&mut app, "api");
    press(&mut app, &ch(' '));
    select(&mut app, "worker");
    press(&mut app, &ch(' '));
    press(&mut app, &ctrl('d'));
    let lines: Vec<String> = confirm(&app).lines.iter().map(|l| l.text.clone()).collect();
    let argo: Vec<&String> = lines
        .iter()
        .filter(|l| l.starts_with("Managed by Argo CD"))
        .collect();
    assert_eq!(argo.len(), 2, "{lines:?}");
    assert!(
        argo.iter()
            .any(|l| l.contains("`web`") && l.contains("selfHeal")),
        "{argo:?}"
    );
    // `api` prunes automatically and heals: the heal line wins.
    assert!(argo.iter().any(|l| l.contains("`api`")), "{argo:?}");
    press(&mut app, &ch('n'));
    // A manual app's deleted object comes back on the next sync.
    let index = argo::ManagedIndex::new(&apps(), argo::Tracking::default());
    let write = Write {
        kind: WriteKind::Delete(writes::DeleteChoice::default()),
        targets: vec![Target {
            resource: resource("apps", "Deployment", "deployments", &[], true),
            namespace: Some("shop".to_owned()),
            name: "cart".to_owned(),
            object: Some(tracked("cart", "cart")),
        }],
    };
    assert_eq!(
        crate::argo::managed_warnings(&index, &write),
        ["Managed by Argo CD app `cart`: Argo CD will recreate it on the next sync"]
    );
}

#[test]
fn without_argo_nothing_shows() {
    let mut app = App::new(launch("staging"));
    connect_with(&mut app, graph_discovery());
    assert!(!app.feeds.contains_key(&Feed::Argo));
    assert!(
        app.cluster
            .find("applications", &std::collections::BTreeMap::new())
            .is_none()
    );
    assert!(!crate::keymap::Action::ArgoSync.available(&app));
}

// -- Rollouts --------------------------------------------------------------------

fn canary() -> Object {
    Object(json!({
        "apiVersion": "argoproj.io/v1alpha1", "kind": "Rollout",
        "metadata": {"name": "web", "namespace": "shop", "uid": "uid-ro-web", "generation": 3,
            "creationTimestamp": "2026-11-20T12:00:00Z", "resourceVersion": "9"},
        "spec": {"replicas": 5, "selector": {"matchLabels": {"app": "web"}},
            "strategy": {"canary": {
                "canaryService": "web-canary", "stableService": "web-stable",
                "trafficRouting": {"istio": {"virtualService": {"name": "web"}}},
                "steps": [
                    {"setWeight": 20},
                    {"pause": {}},
                    {"analysis": {"templates": [{"templateName": "success-rate"}]}},
                    {"setWeight": 50},
                    {"pause": {"duration": "10m"}}
                ]}},
            "template": {"metadata": {"labels": {"app": "web"}},
                "spec": {"containers": [{"name": "web", "image": "example.com/web:2.1"}]}}},
        "status": {"observedGeneration": "3", "phase": "Paused", "message": "CanaryPauseStep",
            "currentStepIndex": 1, "currentPodHash": "6b9f7c", "stableRS": "5c4d8a",
            "replicas": 6, "readyReplicas": 6, "updatedReplicas": 1, "availableReplicas": 6,
            "pauseConditions": [{"reason": "CanaryPauseStep", "startTime": "2026-12-01T11:50:00Z"}],
            "controllerPause": true,
            "canary": {"weights": {"canary": {"weight": 20, "podTemplateHash": "6b9f7c"}, "stable": {"weight": 80}}}}
    }))
}

fn blue_green() -> Object {
    Object(json!({
        "apiVersion": "argoproj.io/v1alpha1", "kind": "Rollout",
        "metadata": {"name": "api", "namespace": "shop", "uid": "uid-ro-api", "generation": 2,
            "creationTimestamp": "2026-11-10T12:00:00Z"},
        "spec": {"replicas": 2, "strategy": {"blueGreen": {"activeService": "api", "previewService": "api-preview"}},
            "template": {"spec": {"containers": [{"name": "api", "image": "example.com/api:4.0"}]}}},
        "status": {"observedGeneration": "2", "phase": "Healthy", "currentPodHash": "77aa", "stableRS": "77aa",
            "replicas": 2, "readyReplicas": 2, "updatedReplicas": 2, "availableReplicas": 2}
    }))
}

fn degraded() -> Object {
    let mut ro = canary();
    ro.0["metadata"]["name"] = json!("cart");
    ro.0["metadata"]["uid"] = json!("uid-ro-cart");
    ro.0["status"]["phase"] = json!("Degraded");
    ro.0["status"]["abort"] = json!(true);
    ro.0["status"]["message"] = json!("RolloutAborted: Rollout aborted update to revision 4");
    ro.0["status"]["pauseConditions"] = json!(null);
    ro.0["status"]["controllerPause"] = json!(false);
    ro
}

fn analysis_run(name: &str, phase: &str) -> Object {
    Object(json!({
        "apiVersion": "argoproj.io/v1alpha1", "kind": "AnalysisRun",
        "metadata": {"name": name, "namespace": "shop",
            "labels": {"rollout-type": "Step", "step-index": "2", "rollouts-pod-template-hash": "6b9f7c"},
            "annotations": {"rollout.argoproj.io/revision": "4"},
            "ownerReferences": [{"apiVersion": "argoproj.io/v1alpha1", "kind": "Rollout", "name": "web", "uid": "uid-ro-web", "controller": true}]},
        "spec": {"metrics": [{"name": "success-rate"}]},
        "status": {"phase": phase, "message": if phase == "Failed" { "metric \"success-rate\" assessed Failed due to failed (2) > failureLimit (1)" } else { "" },
            "startedAt": "2026-12-01T11:40:00Z",
            "metricResults": [{"name": "success-rate", "phase": phase, "count": 3, "successful": 1, "failed": 2,
                "measurements": [{"phase": "Successful", "value": "[0.99]"}, {"phase": "Failed", "value": "[0.81]"},
                    {"phase": "Failed", "value": "[0.72]", "message": "below 0.95"}]}]}
    }))
}

fn on_rollouts(app: &mut App, fake: &FakeApi) {
    let objects = [blue_green(), degraded(), canary()];
    for o in &objects {
        fake.put("rollouts", o.clone());
    }
    let _ = app.set_namespace(Some("shop".to_owned()));
    list(app, "rollouts", &objects);
    select(app, "web");
    let _ = app.sync_detail();
}

#[test]
fn the_rollouts_table_and_its_steps_and_analysis_tabs() {
    let (mut app, fake) = argo_connected(FakeApi::default());
    on_rollouts(&mut app, &fake);
    maximize(&mut app);
    let frame = screen(&mut app, W, H);
    for expected in [
        "STRATEGY",
        "STEP",
        "WEIGHT",
        "1/5",
        "20%",
        "Aborted",
        "blueGreen",
        "6b9f7c",
    ] {
        assert!(frame.contains(expected), "{expected}\n{frame}");
    }
    snapshot("argo_rollouts", &mut app);
    maximize(&mut app);
    press(&mut app, &ch('I'));
    maximize(&mut app);
    assert_eq!(app.detail_tab(), DetailTab::RolloutSteps);
    snapshot("argo_rollout_steps", &mut app);
    press(&mut app, &ch('K'));
    assert_eq!(app.detail_tab(), DetailTab::RolloutAnalysis);
    let key = app.resources.detail.key.clone().unwrap();
    let _ = app.on_message(Msg::Related {
        key,
        result: Ok(vec![
            analysis_run("web-6b9f7c-4-2", "Failed"),
            analysis_run("other", "Running"),
        ]),
    });
    let frame = screen(&mut app, W, H);
    assert!(frame.contains("below 0.95"), "{frame}");
    snapshot("argo_rollout_analysis", &mut app);
}

#[test]
fn promote_patches_status_through_the_subresource_and_follows() {
    let (mut app, fake) = argo_connected(FakeApi::default());
    on_rollouts(&mut app, &fake);
    press(&mut app, &ch('p'));
    assert_eq!(confirm(&app).title, "Promote rollout/web");
    run_check(&mut app, &fake);
    assert!(
        fake.calls().contains(
            &r#"patch-status shop/web {"status":{"pauseConditions":null}} dry"#.to_owned()
        ),
        "{:?}",
        fake.calls()
    );
    let text = check_text(&app);
    assert!(
        text.contains("step 1/5 → next: analysis: success-rate"),
        "{text}"
    );
    snapshot("argo_promote_confirm", &mut app);
    confirm_and_run(&mut app, &fake, &ch('y'));
    assert!(
        fake.calls()
            .contains(&r#"patch-status shop/web {"status":{"pauseConditions":null}}"#.to_owned())
    );
    let (id, _) = app
        .writes
        .follows
        .iter()
        .next()
        .map(|(i, f)| (*i, f.clone()))
        .expect("followed");
    let mut healthy = canary();
    healthy.0["status"]["phase"] = json!("Healthy");
    let _ = app.on_message(Msg::Followed {
        id,
        object: Some(Box::new(healthy)),
    });
    assert!(
        toasts(&app)
            .iter()
            .any(|t| t == "rollout/web rolled out (Healthy)"),
        "{:?}",
        toasts(&app)
    );
}

#[test]
fn without_a_status_subresource_promote_sends_spec_and_status_together() {
    let (mut app, fake) = argo_connected(FakeApi {
        no_status: true,
        ..FakeApi::default()
    });
    on_rollouts(&mut app, &fake);
    press(&mut app, &ch('P'));
    run_check(&mut app, &fake);
    assert!(
        check_text(&app).contains("no status subresource"),
        "{}",
        check_text(&app)
    );
    assert!(
        fake.calls().contains(
            &r#"patch shop/web {"spec":{"paused":false},"status":{"promoteFull":true}} dry"#
                .to_owned()
        ),
        "{:?}",
        fake.calls()
    );
}

#[test]
fn rollout_writes_mirror_the_plugin() {
    let fake = FakeApi {
        pods: vec![
            Object(
                json!({"metadata": {"name": "web-5c4d8a", "namespace": "shop",
                "annotations": {"rollout.argoproj.io/revision": "3"},
                "ownerReferences": [{"kind": "Rollout", "name": "web", "uid": "uid-ro-web", "controller": true}]},
                "spec": {"template": {"metadata": {"labels": {"app": "web", "rollouts-pod-template-hash": "5c4d8a"}},
                    "spec": {"containers": [{"name": "web", "image": "example.com/web:2.0"}]}}}}),
            ),
            Object(
                json!({"metadata": {"name": "web-6b9f7c", "namespace": "shop",
                "annotations": {"rollout.argoproj.io/revision": "4"},
                "ownerReferences": [{"kind": "Rollout", "name": "web", "uid": "uid-ro-web", "controller": true}]},
                "spec": {"template": {"metadata": {"labels": {"app": "web", "rollouts-pod-template-hash": "6b9f7c"}},
                    "spec": {"containers": [{"name": "web", "image": "example.com/web:2.1"}]}}}}),
            ),
        ],
        ..FakeApi::default()
    };
    fake.put("rollouts", canary());
    fake.put("rollouts", degraded());
    let target = |name: &str| Target {
        resource: argo_resource("Rollout", "rollouts", &[], true),
        namespace: Some("shop".to_owned()),
        name: name.to_owned(),
        object: None,
    };
    let run = |write: ArgoWrite, name: &str| {
        block_on(writes::execute(
            &fake,
            &Write {
                kind: WriteKind::Argo(Box::new(write)),
                targets: vec![target(name)],
            },
        ))
    };
    let last = || fake.calls().pop().unwrap();
    assert!(run(ArgoWrite::Abort, "web")[0].result.is_ok());
    assert_eq!(last(), r#"patch-status shop/web {"status":{"abort":true}}"#);
    assert!(
        run(ArgoWrite::Retry, "cart")[0].follow.is_some(),
        "a retry is followed"
    );
    assert_eq!(
        last(),
        r#"patch-status shop/cart {"status":{"abort":false}}"#
    );
    let _ = run(ArgoWrite::Pause, "web");
    assert_eq!(last(), r#"patch shop/web {"spec":{"paused":true}}"#);
    let resumed = run(ArgoWrite::Resume, "web");
    assert!(
        resumed[0]
            .result
            .as_ref()
            .unwrap_err()
            .contains("not paused by hand")
    );
    let _ = run(ArgoWrite::Restart, "web");
    assert!(last().starts_with(r#"patch shop/web {"spec":{"restartAt":"#));
    let _ = run(
        ArgoWrite::SetImage {
            container: "web".to_owned(),
            image: "example.com/web:2.2".to_owned(),
        },
        "web",
    );
    assert!(last().starts_with("replace shop/web rv=9"));
    let undone = run(ArgoWrite::Undo { revision: 0 }, "web");
    assert_eq!(undone[0].result, Ok("back to revision 3".to_owned()));
    let call = last();
    assert!(
        call.contains(r#""op":"replace","path":"/spec/template""#)
            && call.contains("example.com/web:2.0"),
        "{call}"
    );
    assert!(!call.contains("rollouts-pod-template-hash"), "{call}");
}

#[test]
fn restart_and_set_image_keys_use_the_plugin_on_rollouts() {
    let (mut app, fake) = argo_connected(FakeApi::default());
    on_rollouts(&mut app, &fake);
    press(&mut app, &ch('R'));
    let (_, write) = pending_write(&app);
    assert_eq!(write.kind, WriteKind::Argo(Box::new(ArgoWrite::Restart)));
    press(&mut app, &ch('n'));
    press(&mut app, &ch('i'));
    // One container: straight to the image prompt.
    assert!(matches!(app.modal, Some(Modal::Prompt { .. })));
}

#[test]
fn the_overview_lists_argo_problems() {
    let find = |kind: &str| {
        argo_discovery()
            .into_iter()
            .find(|r| r.kind == kind)
            .unwrap()
    };
    let mut out_of_sync_long = web_app();
    out_of_sync_long.0["status"]["operationState"]["finishedAt"] = json!("2026-12-01T11:00:00Z");
    let mut set = Object(
        json!({"apiVersion": "argoproj.io/v1alpha1", "kind": "ApplicationSet",
        "metadata": {"name": "shop", "namespace": "argocd"},
        "spec": {"template": {"spec": {"destination": {"namespace": "shop"}}}},
        "status": {"conditions": [{"type": "ErrorOccurred", "status": "True", "message": "failed to get params for second generator"}]}}),
    );
    let kinds = vec![
        (
            find("Application"),
            vec![out_of_sync_long, cart_app(), apps()[0].clone()],
        ),
        (find("ApplicationSet"), vec![set.clone()]),
        (find("Rollout"), vec![canary(), degraded(), blue_green()]),
        (
            find("AnalysisRun"),
            vec![analysis_run("web-6b9f7c-4-2", "Failed")],
        ),
    ];
    let summary = crate::overview::summarize_at(&kinds, Vec::new(), Some("shop"), now());
    let problems: Vec<String> = summary
        .problems
        .iter()
        .map(|p| format!("{} {} {}", p.kind, p.name, p.reason))
        .collect();
    assert!(
        problems
            .iter()
            .any(|p| p.starts_with("Application cart sync Failed")),
        "{problems:#?}"
    );
    assert!(
        problems
            .iter()
            .any(|p| p.starts_with("Application web OutOfSync (auto-sync")),
        "{problems:#?}"
    );
    assert!(
        !problems.iter().any(|p| p.contains("Application api")),
        "{problems:#?}"
    );
    assert!(
        problems
            .iter()
            .any(|p| p.starts_with("ApplicationSet shop")),
        "{problems:#?}"
    );
    assert!(
        problems
            .iter()
            .any(|p| p.starts_with("Rollout web Paused at step 1/5")),
        "{problems:#?}"
    );
    assert!(
        problems
            .iter()
            .any(|p| p.starts_with("Rollout cart Aborted")),
        "{problems:#?}"
    );
    assert!(
        problems
            .iter()
            .any(|p| p.starts_with("AnalysisRun web-6b9f7c-4-2 Failed")),
        "{problems:#?}"
    );
    // A recent auto-sync is not yet a problem; another namespace's apps
    // are not this one's.
    let recent = summary_with(&kinds[..1], "payments");
    assert_eq!(recent.problems, []);
    set.0["status"]["conditions"] = json!([]);
}

fn summary_with(kinds: &[(ApiResource, Vec<Object>)], ns: &str) -> crate::overview::Summary {
    crate::overview::summarize_at(kinds, Vec::new(), Some(ns), now())
}

#[test]
fn rollout_logs_know_each_pods_side() {
    let mut view = crate::logs::LogsView::new(
        1,
        vec![crate::streams::StreamTarget {
            resource: argo_resource("Rollout", "rollouts", &[], true),
            namespace: "shop".to_owned(),
            name: "web".to_owned(),
            object: Some(canary()),
        }],
        1000,
    );
    let pod = |name: &str, hash: &str| crate::streams::PodInfo {
        namespace: "shop".to_owned(),
        name: name.to_owned(),
        containers: vec!["web".to_owned()],
        labels: [("rollouts-pod-template-hash".to_owned(), hash.to_owned())].into(),
    };
    view.pods = vec![pod("web-5c4d8a-1", "5c4d8a"), pod("web-6b9f7c-1", "6b9f7c")];
    let (sources, labels) = view.sources_for();
    view.sources = labels;
    view.read_with(&sources, &b9s_logs::Rules::default());
    assert_eq!(view.sources, ["stable web-5c4d8a-1", "canary web-6b9f7c-1"]);
    assert_eq!(view.names[1].revision, "canary");
}
