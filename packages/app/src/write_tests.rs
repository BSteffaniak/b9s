//! Writes driven with keys and messages, against a fake [`KubeApi`]: the
//! runtime's side is played by running the seam's async functions
//! (`writes::check`, `writes::execute`, `writes::edit_file`) with the fake
//! and sending what their commands would send. No cluster is ever touched.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use b9s_kube::models::{Object, Table, TableColumn, TableRow};
use b9s_kube::{DeleteOptions, DrainOptions, DrainPlan, DrainReport, Error, PatchKind};
use bmux_keyboard::KeyCode;
use bmux_tui::event::Event;
use serde_json::{Value, json};

use crate::actions::{AppAction, Check};
use crate::fixtures::{connect_with, feed, graph_discovery, namespaces};
use crate::keymap::Action;
use crate::msg::Msg;
use crate::snapshots::check as snapshot;
use crate::source::{Feed, Snapshot};
use crate::state::{App, Focus, Launch, Modal};
use crate::tests::{alt, ch, ctrl, key, launch, screen};
use crate::write_ui::WriteFetch;
use crate::writes::{self, ApiFuture, KubeApi, Target, Write, WriteKind};

const W: u16 = 120;
const H: u16 = 36;

fn block_on<F: std::future::Future>(future: F) -> F::Output {
    switchy_async::Builder::new()
        .build()
        .expect("runtime")
        .block_on(future)
}

fn press(app: &mut App, event: &Event) {
    let _ = app.on_event(event);
}

fn typed(app: &mut App, text: &str) {
    for c in text.chars() {
        press(app, &ch(c));
    }
}

fn status(code: u16, reason: &str, message: &str) -> Error {
    Error::from_status(
        code,
        "/fake",
        json!({"kind": "Status", "apiVersion": "v1", "status": "Failure",
               "message": message, "reason": reason, "code": code})
        .to_string()
        .as_bytes(),
    )
}

/// A cluster that records what it is asked and answers from a few maps.
#[derive(Debug, Default)]
pub struct FakeApi {
    /// Every request, in order (`delete shop/web dry`).
    pub calls: Mutex<Vec<String>>,
    /// Objects `get` finds, by `plural/namespace/name`.
    pub objects: Mutex<BTreeMap<String, Object>>,
    /// What `list` returns.
    pub pods: Vec<Object>,
    /// Requests that fail: (name, also in the dry run, status, message).
    pub failures: Mutex<Vec<(String, bool, u16, String)>>,
    /// The drain plan.
    pub plan: Option<DrainPlan>,
    running: AtomicUsize,
    /// The most requests in flight at once.
    pub most: AtomicUsize,
}

impl FakeApi {
    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    fn put(&self, plural: &str, object: Object) {
        let key = format!(
            "{plural}/{}/{}",
            object.namespace().unwrap_or_default(),
            object.name()
        );
        self.objects.lock().unwrap().insert(key, object);
    }

    fn fail(&self, name: &str, dry_too: bool, code: u16, message: &str) {
        self.failures
            .lock()
            .unwrap()
            .push((name.to_owned(), dry_too, code, message.to_owned()));
    }

    /// Record a request, take a moment, and fail it if asked to.
    async fn call(&self, what: String, name: &str, dry_run: bool) -> Result<(), Error> {
        let now = self.running.fetch_add(1, Ordering::SeqCst) + 1;
        self.most.fetch_max(now, Ordering::SeqCst);
        self.calls
            .lock()
            .unwrap()
            .push(format!("{what}{}", if dry_run { " dry" } else { "" }));
        switchy_async::time::sleep(Duration::from_millis(2)).await;
        self.running.fetch_sub(1, Ordering::SeqCst);
        let failure = self
            .failures
            .lock()
            .unwrap()
            .iter()
            .find(|(n, dry_too, _, _)| n == name && (*dry_too || !dry_run))
            .cloned();
        match failure {
            Some((_, _, code, message)) => Err(status(code, "Refused", &message)),
            None => Ok(()),
        }
    }

    fn object(&self, plural: &str, namespace: Option<&str>, name: &str) -> Option<Object> {
        self.objects
            .lock()
            .unwrap()
            .get(&format!(
                "{plural}/{}/{name}",
                namespace.unwrap_or_default()
            ))
            .cloned()
    }
}

fn at(namespace: Option<&str>, name: &str) -> String {
    namespace.map_or_else(|| name.to_owned(), |ns| format!("{ns}/{name}"))
}

impl KubeApi for FakeApi {
    fn get<'a>(
        &'a self,
        resource: &'a b9s_kube::models::ApiResource,
        namespace: Option<&'a str>,
        name: &'a str,
    ) -> ApiFuture<'a, Object> {
        Box::pin(async move {
            self.call(format!("get {}", at(namespace, name)), "", false)
                .await?;
            self.object(&resource.plural, namespace, name)
                .ok_or_else(|| status(404, "NotFound", &format!("{name} not found")))
        })
    }

    fn list<'a>(
        &'a self,
        resource: &'a b9s_kube::models::ApiResource,
        namespace: Option<&'a str>,
        label_selector: Option<&'a str>,
    ) -> ApiFuture<'a, Vec<Object>> {
        Box::pin(async move {
            self.call(
                format!(
                    "list {} {} {}",
                    resource.plural,
                    namespace.unwrap_or("*"),
                    label_selector.unwrap_or_default()
                ),
                "",
                false,
            )
            .await?;
            Ok(self.pods.clone())
        })
    }

    fn delete<'a>(
        &'a self,
        _resource: &'a b9s_kube::models::ApiResource,
        namespace: Option<&'a str>,
        name: &'a str,
        options: &'a DeleteOptions,
        dry_run: bool,
    ) -> ApiFuture<'a, Value> {
        Box::pin(async move {
            self.call(
                format!(
                    "delete {} {} grace={:?}",
                    at(namespace, name),
                    options.propagation.map_or("-", |p| p.as_str()),
                    options.grace_period_seconds
                ),
                name,
                dry_run,
            )
            .await?;
            Ok(json!({"kind": "Status", "status": "Success"}))
        })
    }

    fn patch<'a>(
        &'a self,
        _resource: &'a b9s_kube::models::ApiResource,
        namespace: Option<&'a str>,
        name: &'a str,
        _kind: &'a PatchKind,
        body: &'a Value,
        dry_run: bool,
    ) -> ApiFuture<'a, Value> {
        Box::pin(async move {
            self.call(
                format!("patch {} {body}", at(namespace, name)),
                name,
                dry_run,
            )
            .await?;
            Ok(body.clone())
        })
    }

    fn replace<'a>(
        &'a self,
        _resource: &'a b9s_kube::models::ApiResource,
        namespace: Option<&'a str>,
        name: &'a str,
        object: &'a Value,
        dry_run: bool,
    ) -> ApiFuture<'a, Value> {
        Box::pin(async move {
            self.call(
                format!(
                    "replace {} rv={} replicas={}",
                    at(namespace, name),
                    object
                        .pointer("/metadata/resourceVersion")
                        .and_then(Value::as_str)
                        .unwrap_or("-"),
                    object.pointer("/spec/replicas").unwrap_or(&Value::Null)
                ),
                name,
                dry_run,
            )
            .await?;
            Ok(object.clone())
        })
    }

    fn scale<'a>(
        &'a self,
        _resource: &'a b9s_kube::models::ApiResource,
        namespace: Option<&'a str>,
        name: &'a str,
        replicas: u32,
        dry_run: bool,
    ) -> ApiFuture<'a, Value> {
        Box::pin(async move {
            self.call(
                format!("scale {} {replicas}", at(namespace, name)),
                name,
                dry_run,
            )
            .await?;
            Ok(json!({"kind": "Scale", "spec": {"replicas": replicas}}))
        })
    }

    fn evict<'a>(
        &'a self,
        namespace: &'a str,
        pod: &'a str,
        dry_run: bool,
    ) -> ApiFuture<'a, Value> {
        Box::pin(async move {
            self.call(format!("evict {namespace}/{pod}"), pod, dry_run)
                .await?;
            Ok(json!({}))
        })
    }

    fn cordon<'a>(
        &'a self,
        node: &'a str,
        unschedulable: bool,
        dry_run: bool,
    ) -> ApiFuture<'a, Value> {
        Box::pin(async move {
            self.call(format!("cordon {node} {unschedulable}"), node, dry_run)
                .await?;
            Ok(json!({"spec": {"unschedulable": unschedulable}}))
        })
    }

    fn rollout_restart<'a>(
        &'a self,
        resource: &'a b9s_kube::models::ApiResource,
        namespace: Option<&'a str>,
        name: &'a str,
        dry_run: bool,
    ) -> ApiFuture<'a, Value> {
        Box::pin(async move {
            self.call(format!("restart {}", at(namespace, name)), name, dry_run)
                .await?;
            Ok(self
                .object(&resource.plural, namespace, name)
                .map_or(Value::Null, Object::into_value))
        })
    }

    fn set_image<'a>(
        &'a self,
        resource: &'a b9s_kube::models::ApiResource,
        namespace: Option<&'a str>,
        name: &'a str,
        container: &'a str,
        image: &'a str,
        dry_run: bool,
    ) -> ApiFuture<'a, Value> {
        Box::pin(async move {
            self.call(
                format!("set-image {} {container}={image}", at(namespace, name)),
                name,
                dry_run,
            )
            .await?;
            let mut object = self
                .object(&resource.plural, namespace, name)
                .map_or(Value::Null, Object::into_value);
            if let Some(containers) = object
                .pointer_mut("/spec/template/spec/containers")
                .and_then(Value::as_array_mut)
            {
                for c in containers {
                    if c["name"] == container {
                        c["image"] = json!(image);
                    }
                }
            }
            Ok(object)
        })
    }

    fn trigger_cronjob<'a>(
        &'a self,
        namespace: &'a str,
        name: &'a str,
        dry_run: bool,
    ) -> ApiFuture<'a, Value> {
        Box::pin(async move {
            self.call(format!("trigger {namespace}/{name}"), name, dry_run)
                .await?;
            Ok(
                json!({"kind": "Job", "metadata": {"name": format!("{name}-manual-x7k2p"), "namespace": namespace}}),
            )
        })
    }

    fn drain_plan<'a>(&'a self, node: &'a str) -> ApiFuture<'a, DrainPlan> {
        Box::pin(async move {
            self.call(format!("drain-plan {node}"), node, false).await?;
            Ok(self.plan.clone().expect("a drain plan"))
        })
    }

    fn drain<'a>(
        &'a self,
        plan: &'a DrainPlan,
        options: &'a DrainOptions,
    ) -> ApiFuture<'a, DrainReport> {
        Box::pin(async move {
            self.call(
                format!(
                    "drain {} force={} empty-dir={}",
                    plan.node, options.force, options.delete_empty_dir_data
                ),
                &plan.node,
                false,
            )
            .await?;
            Ok(DrainReport {
                evicted: plan.to_evict(options).into_iter().cloned().collect(),
                failed: Vec::new(),
            })
        })
    }
}

// -- Fixtures ------------------------------------------------------------------

fn column(name: &str) -> TableColumn {
    TableColumn {
        name: name.to_owned(),
        type_: "string".to_owned(),
        format: String::new(),
        description: String::new(),
        priority: 0,
    }
}

/// A Deployment, whole (as the reflector's table rows carry it).
fn deployment(name: &str, replicas: u64, containers: &[(&str, &str)]) -> Object {
    Object(json!({
        "apiVersion": "apps/v1",
        "kind": "Deployment",
        "metadata": {
            "name": name, "namespace": "shop", "uid": format!("uid-deploy-{name}"),
            "resourceVersion": "7", "generation": 2,
            "labels": {"app": name, "tier": "front"},
            "managedFields": [{"manager": "kubectl"}]
        },
        "spec": {
            "replicas": replicas,
            "selector": {"matchLabels": {"app": name}},
            "strategy": {"type": "RollingUpdate"},
            "template": {
                "metadata": {"labels": {"app": name}},
                "spec": {"containers": containers.iter().map(|(c, i)| json!({"name": c, "image": i})).collect::<Vec<_>>()}
            }
        },
        "status": {"observedGeneration": 2, "replicas": replicas, "readyReplicas": replicas,
                   "updatedReplicas": replicas, "availableReplicas": replicas}
    }))
}

fn pod(name: &str) -> Object {
    Object(json!({"apiVersion": "v1", "kind": "Pod",
        "metadata": {"name": name, "namespace": "shop", "labels": {"app": "web"}}}))
}

/// Show `kind` with `objects` as its table (Name, Ready, Age).
fn list(app: &mut App, kind: &str, objects: &[Object]) {
    let _ = app.show_kind(kind);
    let rows = objects
        .iter()
        .map(|o| TableRow {
            cells: vec![json!(o.name()), json!("1/1"), json!("3d")],
            object: Some(o.clone()),
        })
        .collect();
    feed(
        app,
        Feed::Table,
        Snapshot::Table(Table {
            column_definitions: vec![column("Name"), column("Ready"), column("Age")],
            rows,
            metadata: json!({"resourceVersion": "100"}),
        }),
    );
}

/// Connected to `context` with a fake cluster behind writes.
fn connected(context: &str, fake: FakeApi) -> (App, Arc<FakeApi>) {
    connected_with(launch(context), fake)
}

fn connected_with(launch: Launch, fake: FakeApi) -> (App, Arc<FakeApi>) {
    let mut app = App::new(launch);
    connect_with(&mut app, graph_discovery());
    feed(&mut app, Feed::Namespaces, Snapshot::Table(namespaces()));
    let fake = Arc::new(fake);
    app.api = Some(Arc::clone(&fake) as Arc<dyn KubeApi>);
    let _ = screen(&mut app, W, H);
    (app, fake)
}

/// The shop's Deployments listed (`api`, `cart`, `web`), `web` selected.
fn on_web(app: &mut App, fake: &FakeApi) {
    let objects = [
        deployment("api", 2, &[("api", "example.com/api:2.0")]),
        deployment("cart", 1, &[("cart", "example.com/cart:0.9")]),
        deployment(
            "web",
            3,
            &[
                ("web", "example.com/web:1.2"),
                ("metrics", "example.com/exporter:0.4"),
            ],
        ),
    ];
    for o in &objects {
        fake.put("deployments", o.clone());
    }
    list(app, "deploy", &objects);
    select(app, "web");
}

fn select(app: &mut App, name: &str) {
    let table = app.resources.table.as_ref().unwrap();
    let position = app
        .resources
        .visible
        .iter()
        .position(|i| table.rows[*i].cells[0] == json!(name))
        .unwrap();
    app.resources.list.rows.selected = position;
}

fn confirm(app: &App) -> &crate::actions::Confirm {
    match &app.modal {
        Some(Modal::Confirm(confirm)) => confirm,
        other => panic!("no confirmation: {other:?}"),
    }
}

fn pending_write(app: &App) -> (u64, Write) {
    let confirm = confirm(app);
    match &confirm.action {
        AppAction::Write(write) => (confirm.id, write.clone()),
        other => panic!("not a write: {other:?}"),
    }
}

/// Run the open confirmation's dry run, as its command would.
fn run_check(app: &mut App, fake: &FakeApi) {
    let (id, write) = pending_write(app);
    let checked = block_on(writes::check(fake, &write));
    let _ = app.on_message(Msg::Checked { id, checked });
}

fn check_text(app: &App) -> String {
    match &confirm(app).check {
        Check::Done(checked) => checked
            .lines
            .iter()
            .map(|l| l.text.clone())
            .chain(checked.blocked.iter().map(|b| format!("BLOCKED {b}")))
            .collect::<Vec<_>>()
            .join("\n"),
        other => panic!("no dry run yet: {other:?}"),
    }
}

/// Confirm (yes) and run the write, as its command would.
fn confirm_and_run(app: &mut App, fake: &FakeApi, yes: &Event) {
    let (_, write) = pending_write(app);
    press(app, yes);
    assert!(app.modal.is_none(), "confirmed");
    let outcomes = block_on(writes::execute(fake, &write));
    let _ = app.on_message(Msg::Written {
        write: Box::new(write),
        outcomes,
    });
}

fn toasts(app: &App) -> Vec<String> {
    app.toasts.iter().map(|t| t.text.clone()).collect()
}

// -- Delete --------------------------------------------------------------------

#[test]
fn delete_previews_the_dry_run_and_cascade_then_deletes() {
    let (mut app, fake) = connected(
        "staging",
        FakeApi {
            pods: vec![pod("web-1"), pod("web-2"), pod("web-3")],
            ..FakeApi::default()
        },
    );
    on_web(&mut app, &fake);
    press(&mut app, &ctrl('d'));
    assert!(matches!(confirm(&app).check, Check::Pending));
    assert!(
        screen(&mut app, W, H).contains("Asking the server (dry run)"),
        "the dry run is on its way"
    );
    press(&mut app, &ch('y'));
    assert!(app.modal.is_some(), "no confirming before the dry run");
    run_check(&mut app, &fake);
    let text = check_text(&app);
    assert!(
        text.contains("3 pods owned: deleted with it (in the background)"),
        "{text}"
    );
    assert!(
        fake.calls()
            .contains(&"delete shop/web Background grace=None dry".to_owned()),
        "{:?}",
        fake.calls()
    );
    assert!(confirm(&app).typed.is_none(), "unprotected: yes or no");
    snapshot("write_delete_confirm", &mut app);

    // Options: propagation, then the dry run again.
    press(&mut app, &alt('p'));
    assert!(matches!(confirm(&app).check, Check::Pending));
    run_check(&mut app, &fake);
    assert!(check_text(&app).contains("deleted first, then it"));

    confirm_and_run(&mut app, &fake, &ch('y'));
    assert!(
        fake.calls()
            .contains(&"delete shop/web Foreground grace=None".to_owned())
    );
    assert!(
        toasts(&app)
            .iter()
            .any(|t| t == "shop/deployment/web: deleted"),
        "{:?}",
        toasts(&app)
    );
}

#[test]
fn force_delete_warns_and_sends_grace_zero() {
    let (mut app, fake) = connected("staging", FakeApi::default());
    on_web(&mut app, &fake);
    press(&mut app, &ctrl('k'));
    let lines: Vec<String> = confirm(&app).lines.iter().map(|l| l.text.clone()).collect();
    assert!(lines.iter().any(|l| l.starts_with("FORCE")), "{lines:?}");
    assert_eq!(confirm(&app).title, "Force-delete deployment/web");
    run_check(&mut app, &fake);
    confirm_and_run(&mut app, &fake, &key(KeyCode::Enter));
    assert!(
        fake.calls()
            .contains(&"delete shop/web Background grace=Some(0)".to_owned())
    );
}

#[test]
fn a_refused_dry_run_blocks_confirming() {
    let fake = FakeApi::default();
    fake.fail("web", true, 403, "deployments \"web\" is forbidden");
    let (mut app, fake) = connected("staging", fake);
    on_web(&mut app, &fake);
    press(&mut app, &ctrl('d'));
    run_check(&mut app, &fake);
    let text = check_text(&app);
    assert!(text.contains("is forbidden"), "{text}");
    assert!(text.contains("BLOCKED the server refused it"), "{text}");
    press(&mut app, &ch('y'));
    assert!(app.modal.is_some(), "still open");
    assert!(toasts(&app).iter().any(|t| t.starts_with("Cannot confirm")));
    assert!(
        !fake
            .calls()
            .iter()
            .any(|c| c == "delete shop/web Background grace=None"),
        "nothing deleted"
    );
}

#[test]
fn protected_contexts_need_the_name_typed_for_every_write() {
    let (mut app, fake) = connected("prod", FakeApi::default());
    on_web(&mut app, &fake);
    press(&mut app, &ctrl('d'));
    assert!(confirm(&app).typed.is_some());
    run_check(&mut app, &fake);
    snapshot("write_delete_protected", &mut app);
    // The options' keys work while typing.
    press(&mut app, &alt('p'));
    assert!(matches!(confirm(&app).check, Check::Pending));
    run_check(&mut app, &fake);
    // y types; it does not confirm.
    typed(&mut app, "y");
    assert!(app.modal.is_some());
    press(&mut app, &key(KeyCode::Backspace));
    typed(&mut app, "staging");
    press(&mut app, &key(KeyCode::Enter));
    assert!(app.modal.is_some(), "the wrong name");
    assert!(toasts(&app).iter().any(|t| t == "type `prod` to confirm"));
    for _ in 0.."staging".len() {
        press(&mut app, &key(KeyCode::Backspace));
    }
    typed(&mut app, "prod");
    confirm_and_run(&mut app, &fake, &key(KeyCode::Enter));
    assert!(
        fake.calls()
            .contains(&"delete shop/web Foreground grace=None".to_owned()),
        "{:?}",
        fake.calls()
    );
}

#[test]
fn read_only_refuses_writes_with_a_reason() {
    let (mut app, fake) = connected_with(
        Launch {
            read_only: true,
            ..launch("staging")
        },
        FakeApi::default(),
    );
    on_web(&mut app, &fake);
    for event in [ctrl('d'), ch('e'), alt('s'), ch('R'), alt('l')] {
        press(&mut app, &event);
        assert!(app.modal.is_none(), "{event:?} refused");
    }
    assert!(
        toasts(&app)
            .iter()
            .any(|t| t.contains("staging is read-only (--read-only)")),
        "{:?}",
        toasts(&app)
    );
    assert!(!Action::Delete.available(&app), "the palette hides it");
    assert_eq!(fake.calls(), Vec::<String>::new());
    assert!(
        screen(&mut app, W, H).contains("read-only"),
        "the header says so"
    );
}

#[test]
fn bulk_writes_list_everything_run_concurrently_and_report_failures() {
    let fake = FakeApi::default();
    fake.fail(
        "api",
        false,
        403,
        "deployments \"api\" is forbidden: User cannot delete",
    );
    let (mut app, fake) = connected("staging", fake);
    on_web(&mut app, &fake);
    // Mark all three.
    for name in ["api", "cart", "web"] {
        select(&mut app, name);
        press(&mut app, &key(KeyCode::Char(' ')));
    }
    press(&mut app, &ctrl('d'));
    assert_eq!(confirm(&app).title, "Delete 3 objects");
    let text = screen(&mut app, W, H);
    assert!(text.contains("• shop/deployment/cart"), "{text}");
    run_check(&mut app, &fake);
    snapshot("write_bulk_confirm", &mut app);
    confirm_and_run(&mut app, &fake, &ch('y'));
    assert!(
        toasts(&app)
            .iter()
            .any(|t| t == "1 of 3 failed (Delete 3 objects)"),
        "{:?}",
        toasts(&app)
    );
    let Some(Modal::Text { lines, .. }) = &app.modal else {
        panic!("the results");
    };
    assert!(
        lines[0].starts_with("✗ shop/deployment/api: forbidden"),
        "{lines:?}"
    );
    assert!(lines.iter().any(|l| l == "✓ shop/deployment/web: deleted"));
    snapshot("write_results", &mut app);
    // Every one was tried.
    let deletes = fake
        .calls()
        .iter()
        .filter(|c| c.starts_with("delete") && !c.ends_with("dry"))
        .count();
    assert_eq!(deletes, 3);
}

#[test]
fn many_targets_run_at_most_eight_at_once() {
    let fake = FakeApi::default();
    let targets: Vec<Target> = (0..30)
        .map(|i| Target {
            resource: graph_discovery()
                .into_iter()
                .find(|r| r.plural == "deployments")
                .unwrap(),
            namespace: Some("shop".to_owned()),
            name: format!("web-{i}"),
            object: None,
        })
        .collect();
    let write = Write {
        kind: WriteKind::Restart,
        targets,
    };
    let outcomes = block_on(writes::execute(&fake, &write));
    assert_eq!(outcomes.len(), 30);
    assert!(outcomes.iter().all(|o| o.result.is_ok()));
    let most = fake.most.load(Ordering::SeqCst);
    assert!(most <= writes::PARALLEL && most > 1, "{most}");
}

#[test]
fn delete_is_offered_only_where_the_server_allows_it() {
    let (mut app, fake) = connected("staging", FakeApi::default());
    on_web(&mut app, &fake);
    assert!(Action::Delete.available(&app));
    assert!(Action::Scale.available(&app));
    assert!(!Action::Cordon.available(&app), "nodes only");
    assert!(!Action::TriggerCronJob.available(&app));
    if let Some(resource) = app.resources.resource.as_mut() {
        resource.verbs.retain(|v| v != "delete");
    }
    assert!(!Action::Delete.available(&app));
    press(&mut app, &ctrl('d'));
    assert!(app.modal.is_none());
}

// -- Scale, restart, image, labels ---------------------------------------------

#[test]
fn scale_prompts_prefilled_previews_and_follows_the_rollout() {
    let (mut app, fake) = connected("staging", FakeApi::default());
    on_web(&mut app, &fake);
    press(&mut app, &alt('s'));
    let Some(Modal::Prompt { field, .. }) = &app.modal else {
        panic!("the replicas prompt");
    };
    assert_eq!(field.value(), "3");
    press(&mut app, &key(KeyCode::Backspace));
    typed(&mut app, "5");
    press(&mut app, &key(KeyCode::Enter));
    assert_eq!(confirm(&app).title, "Scale deployment/web to 5");
    run_check(&mut app, &fake);
    assert_eq!(check_text(&app), "replicas 3 → 5");
    confirm_and_run(&mut app, &fake, &ch('y'));
    assert!(fake.calls().contains(&"scale shop/web 5".to_owned()));
    let (&id, following) = app.writes.follows.iter().next().expect("followed");
    assert_eq!(following.spec.label(), "deployment/web");
    // The header counts what is followed.
    let header = crate::tests::screen(&mut app, 140, 36);
    assert!(
        header
            .lines()
            .next()
            .is_some_and(|l| l.contains("⟳ 1 rollout")),
        "{header}"
    );
    // Rolling, then done, while the terminal is in the background.
    let rolling = |updated: u64, available: u64| {
        let mut o = deployment("web", 5, &[("web", "example.com/web:1.2")]);
        o.0["metadata"]["generation"] = json!(3);
        o.0["status"] = json!({"observedGeneration": 3, "replicas": 5,
            "updatedReplicas": updated, "availableReplicas": available});
        Some(Box::new(o))
    };
    let _ = app.on_message(Msg::Followed {
        id,
        object: rolling(5, 3),
    });
    assert_eq!(app.writes.follows[&id].status, "3 of 5 available");
    let _ = crate::outside::recorded();
    app.terminal_focused = false;
    let _ = app.on_message(Msg::Followed {
        id,
        object: rolling(5, 5),
    });
    assert!(app.writes.follows.is_empty());
    assert!(
        toasts(&app)
            .iter()
            .any(|t| t == "deployment/web rolled out (5 available)")
    );
    assert_eq!(
        crate::outside::recorded(),
        vec!["notify b9s: deployment/web rolled out (5 available)".to_owned()]
    );
}

#[test]
fn a_stalled_rollout_says_so() {
    let (mut app, fake) = connected("staging", FakeApi::default());
    on_web(&mut app, &fake);
    press(&mut app, &ch('R'));
    assert_eq!(confirm(&app).title, "Restart deployment/web");
    run_check(&mut app, &fake);
    assert_eq!(
        check_text(&app),
        "every pod is replaced (RollingUpdate, 3 replicas)"
    );
    confirm_and_run(&mut app, &fake, &ch('y'));
    let id = *app.writes.follows.keys().next().unwrap();
    let mut stuck = deployment("web", 3, &[("web", "example.com/web:1.2")]);
    stuck.0["status"]["conditions"] = json!([{"type": "Progressing", "status": "False",
        "reason": "ProgressDeadlineExceeded", "message": "ReplicaSet \"web-7d9f\" has timed out progressing."}]);
    let _ = app.on_message(Msg::Followed {
        id,
        object: Some(Box::new(stuck)),
    });
    assert!(
        toasts(&app)
            .iter()
            .any(|t| t.starts_with("deployment/web stalled: ProgressDeadlineExceeded"))
    );
    // A follow that never finishes gives up.
    let _ = app.on_message(Msg::Followed { id, object: None });
    let _ = app.follow(writes::FollowSpec {
        resource: app.resources.resource.clone().unwrap(),
        namespace: Some("shop".to_owned()),
        name: "api".to_owned(),
        job: false,
    });
    for _ in 0..=(crate::write_ui::FOLLOW_SECS * crate::update::TICKS_PER_SEC) {
        let _ = app.on_tick();
    }
    assert!(app.writes.follows.is_empty());
    assert!(
        toasts(&app)
            .iter()
            .any(|t| t.contains("no longer followed"))
    );
}

#[test]
fn set_image_picks_the_container_and_prefills_its_image() {
    let (mut app, fake) = connected("staging", FakeApi::default());
    on_web(&mut app, &fake);
    press(&mut app, &ch('i'));
    let Some(Modal::Choice(choice)) = &app.modal else {
        panic!("the container picker");
    };
    assert_eq!(choice.items[0].0, "web");
    press(&mut app, &key(KeyCode::Enter));
    let Some(Modal::Prompt { field, .. }) = &app.modal else {
        panic!("the image prompt");
    };
    assert_eq!(field.value(), "example.com/web:1.2");
    for _ in 0..3 {
        press(&mut app, &key(KeyCode::Backspace));
    }
    typed(&mut app, "1.3");
    press(&mut app, &key(KeyCode::Enter));
    run_check(&mut app, &fake);
    assert_eq!(
        check_text(&app),
        "web: example.com/web:1.2 → example.com/web:1.3"
    );
    confirm_and_run(&mut app, &fake, &ch('y'));
    assert!(
        fake.calls()
            .contains(&"set-image shop/web web=example.com/web:1.3".to_owned())
    );
}

#[test]
fn labels_take_key_value_and_removals() {
    let (mut app, fake) = connected("staging", FakeApi::default());
    on_web(&mut app, &fake);
    press(&mut app, &alt('l'));
    typed(&mut app, "oops");
    press(&mut app, &key(KeyCode::Enter));
    assert!(matches!(app.modal, Some(Modal::Prompt { .. })), "kept open");
    for _ in 0..4 {
        press(&mut app, &key(KeyCode::Backspace));
    }
    typed(&mut app, "team=shop tier-");
    press(&mut app, &key(KeyCode::Enter));
    run_check(&mut app, &fake);
    assert_eq!(check_text(&app), "+ team=shop\n- tier (was front)");
    confirm_and_run(&mut app, &fake, &ch('y'));
    assert!(fake.calls().contains(
        &r#"patch shop/web {"metadata":{"labels":{"team":"shop","tier":null}}}"#.to_owned()
    ));
}

#[test]
fn a_cronjob_runs_and_its_job_is_followed() {
    let (mut app, fake) = connected("staging", FakeApi::default());
    let cron = Object(json!({"apiVersion": "batch/v1", "kind": "CronJob",
        "metadata": {"name": "nightly", "namespace": "shop"},
        "spec": {"schedule": "0 3 * * *", "jobTemplate": {"spec": {"template": {"spec": {"containers": [{"name": "report", "image": "example.com/report:1"}]}}}}}}));
    list(&mut app, "cronjobs", &[cron]);
    press(&mut app, &ch('t'));
    run_check(&mut app, &fake);
    assert!(check_text(&app).starts_with("creates Job nightly-manual-x7k2p"));
    confirm_and_run(&mut app, &fake, &ch('y'));
    let (&id, following) = app.writes.follows.iter().next().unwrap();
    assert!(following.spec.job);
    assert_eq!(following.spec.label(), "job/nightly-manual-x7k2p");
    let job = Object(
        json!({"kind": "Job", "metadata": {"name": "nightly-manual-x7k2p"},
        "status": {"succeeded": 1, "conditions": [{"type": "Complete", "status": "True"}]}}),
    );
    let _ = app.on_message(Msg::Followed {
        id,
        object: Some(Box::new(job)),
    });
    assert!(
        toasts(&app)
            .iter()
            .any(|t| t == "job/nightly-manual-x7k2p completed")
    );
}

// -- Nodes ---------------------------------------------------------------------

fn drain_fake() -> FakeApi {
    let pod = |name: &str, extra: Value| {
        let mut o = json!({"apiVersion": "v1", "kind": "Pod",
            "metadata": {"name": name, "namespace": "shop",
                "ownerReferences": [{"apiVersion": "apps/v1", "kind": "ReplicaSet", "name": "web-7d9f", "uid": "rs", "controller": true}]},
            "spec": {"nodeName": "node-1"}, "status": {"phase": "Running"}});
        if let (Some(target), Some(extra)) = (o.as_object_mut(), extra.as_object()) {
            for (k, v) in extra {
                if k == "metadata" {
                    target["metadata"]
                        .as_object_mut()
                        .unwrap()
                        .extend(v.as_object().unwrap().clone());
                } else {
                    target.insert(k.clone(), v.clone());
                }
            }
        }
        Object(o)
    };
    let pods = vec![
        pod("web-7d9f-abcde", json!({})),
        pod(
            "cache-0",
            json!({"spec": {"nodeName": "node-1", "volumes": [{"name": "tmp", "emptyDir": {}}]}}),
        ),
        pod("debug", json!({"metadata": {"ownerReferences": []}})),
        pod(
            "fluentd-x2",
            json!({"metadata": {"namespace": "kube-system", "ownerReferences": [{"apiVersion": "apps/v1", "kind": "DaemonSet", "name": "fluentd", "uid": "ds", "controller": true}]}}),
        ),
    ];
    FakeApi {
        plan: Some(DrainPlan::new("node-1", &pods)),
        ..FakeApi::default()
    }
}

fn on_nodes(app: &mut App) {
    let node = |name: &str| {
        Object(
            json!({"apiVersion": "v1", "kind": "Node", "metadata": {"name": name},
            "spec": {}, "status": {}}),
        )
    };
    list(app, "nodes", &[node("node-1"), node("node-2")]);
    select(app, "node-1");
}

#[test]
fn drain_shows_the_plan_and_its_blockers_and_options_unblock_it() {
    let (mut app, fake) = connected("staging", drain_fake());
    on_nodes(&mut app);
    assert!(Action::Drain.available(&app));
    press(&mut app, &alt('d'));
    run_check(&mut app, &fake);
    let text = check_text(&app);
    assert!(text.contains("evict shop/web-7d9f-abcde"), "{text}");
    assert!(
        text.contains("kube-system/fluentd-x2  (DaemonSet)"),
        "{text}"
    );
    assert!(
        text.contains("shop/debug: not managed by a controller; needs force"),
        "{text}"
    );
    assert!(text.contains("shop/cache-0: uses emptyDir"), "{text}");
    assert!(
        text.contains("BLOCKED 2 pods block the drain on node-1"),
        "{text}"
    );
    snapshot("write_drain_plan", &mut app);
    press(&mut app, &alt('f'));
    press(&mut app, &alt('e'));
    run_check(&mut app, &fake);
    let text = check_text(&app);
    assert!(!text.contains("BLOCKED"), "{text}");
    assert!(
        text.contains("evict shop/debug  (no controller: gone for good)"),
        "{text}"
    );
    confirm_and_run(&mut app, &fake, &ch('y'));
    assert!(
        fake.calls()
            .contains(&"drain node-1 force=true empty-dir=true".to_owned())
    );
    assert!(
        toasts(&app)
            .iter()
            .any(|t| t == "node/node-1: cordoned, 3 pods evicted"),
        "{:?}",
        toasts(&app)
    );
}

#[test]
fn cordon_and_evict() {
    let (mut app, fake) = connected("staging", FakeApi::default());
    on_nodes(&mut app);
    press(&mut app, &ch('c'));
    run_check(&mut app, &fake);
    assert_eq!(check_text(&app), "schedulable → unschedulable");
    confirm_and_run(&mut app, &fake, &ch('y'));
    assert!(fake.calls().contains(&"cordon node-1 true".to_owned()));
    // Evict: pods only; a budget's refusal shows in the dry run.
    list(&mut app, "pods", &[pod("web-7d9f-abcde")]);
    fake.fail(
        "web-7d9f-abcde",
        true,
        429,
        "Cannot evict pod as it would violate the pod's disruption budget.",
    );
    press(&mut app, &alt('e'));
    run_check(&mut app, &fake);
    assert!(
        check_text(&app).contains("violate the pod's disruption budget"),
        "{}",
        check_text(&app)
    );
}

// -- Edit ----------------------------------------------------------------------

/// `e` on web, the object fetched: the editor is about to open.
fn start_edit(
    app: &mut App,
    fake: &FakeApi,
    dir: &std::path::Path,
) -> crate::write_ui::EditSession {
    app.writes.edit_dir = Some(dir.to_owned());
    press(app, &ch('e'));
    let target = app.write_targets().remove(0);
    let object = block_on(fake.get(&target.resource, Some("shop"), "web")).unwrap();
    let _ = app.on_message(Msg::WriteFetched {
        purpose: WriteFetch::Edit,
        target: Box::new(target),
        result: Ok(Box::new(object)),
    });
    app.writes.editing.clone().expect("the editor opens")
}

/// Run `editor` on the session's file, as the edit command would.
fn edit_with(app: &mut App, session: crate::write_ui::EditSession, editor: &str) {
    let result = block_on(writes::edit_file(
        None,
        editor.to_owned(),
        session.path.clone(),
        session.written.clone(),
    ));
    let _ = app.on_message(Msg::Edited {
        session: Box::new(session),
        result,
    });
}

/// A shell command that rewrites the file (`$1`) with awk.
fn rewrite(program: &str) -> String {
    format!("f() {{ awk '{program}' \"$1\" > \"$1.new\" && mv \"$1.new\" \"$1\"; }}; f")
}

#[test]
fn edit_round_trip_previews_the_diff_and_replaces_at_the_version_read() {
    let dir = b9s_test_support::TempDir::new();
    let (mut app, fake) = connected("staging", FakeApi::default());
    on_web(&mut app, &fake);
    let session = start_edit(&mut app, &fake, dir.path());
    assert!(session.path.starts_with(dir.path()));
    assert!(!session.written.contains("managedFields"));
    assert!(!session.written.contains("readyReplicas"), "no status");
    edit_with(
        &mut app,
        session.clone(),
        &rewrite("{ sub(/replicas: 3/, \"replicas: 5\") } 1"),
    );
    assert!(!session.path.exists(), "the file is removed once read");
    run_check(&mut app, &fake);
    let text = check_text(&app);
    assert!(text.contains("-  replicas: 3\n+  replicas: 5"), "{text}");
    snapshot("write_edit_diff", &mut app);
    confirm_and_run(&mut app, &fake, &ch('y'));
    assert!(
        fake.calls()
            .contains(&"replace shop/web rv=7 replicas=5".to_owned()),
        "{:?}",
        fake.calls()
    );
}

#[test]
fn an_unchanged_edit_cancels_quietly() {
    let dir = b9s_test_support::TempDir::new();
    let (mut app, fake) = connected("staging", FakeApi::default());
    on_web(&mut app, &fake);
    let session = start_edit(&mut app, &fake, dir.path());
    edit_with(&mut app, session.clone(), "true");
    assert!(app.modal.is_none());
    assert!(
        toasts(&app)
            .iter()
            .any(|t| t == "Edit cancelled: nothing changed")
    );
    assert!(!session.path.exists());
}

#[test]
fn invalid_yaml_reopens_the_editor_with_the_error_on_top() {
    let dir = b9s_test_support::TempDir::new();
    let (mut app, fake) = connected("staging", FakeApi::default());
    on_web(&mut app, &fake);
    let session = start_edit(&mut app, &fake, dir.path());
    edit_with(
        &mut app,
        session,
        &rewrite("{ sub(/replicas: 3/, \"replicas: [3\") } 1"),
    );
    assert!(app.modal.is_none());
    let again = app.writes.editing.clone().unwrap();
    assert!(
        again.written.starts_with("# b9s: line "),
        "{}",
        again.written
    );
    assert!(again.written.contains("replicas: [3"), "the edit is kept");
    // Saving it unchanged now cancels.
    edit_with(&mut app, again, "true");
    assert!(
        toasts(&app)
            .iter()
            .any(|t| t == "Edit cancelled: nothing changed")
    );
}

#[test]
fn an_edit_that_conflicts_offers_the_servers_version() {
    let dir = b9s_test_support::TempDir::new();
    let fake = FakeApi::default();
    fake.fail(
        "web",
        false,
        409,
        "Operation cannot be fulfilled on deployments.apps \"web\": the object has been modified",
    );
    let (mut app, fake) = connected("staging", fake);
    on_web(&mut app, &fake);
    let session = start_edit(&mut app, &fake, dir.path());
    edit_with(
        &mut app,
        session,
        &rewrite("{ sub(/replicas: 3/, \"replicas: 4\") } 1"),
    );
    run_check(&mut app, &fake);
    confirm_and_run_reopen(&mut app, &fake);
    assert!(
        toasts(&app)
            .iter()
            .any(|t| t == "deployment/web changed on the server since you opened it")
    );
    assert!(matches!(confirm(&app).action, AppAction::Reopen(_)));
    // Yes: fetch it again and open the editor.
    press(&mut app, &ch('y'));
    assert!(app.modal.is_none());
}

/// Confirm an edit whose replace fails, as its command would.
fn confirm_and_run_reopen(app: &mut App, fake: &FakeApi) {
    let (_, write) = pending_write(app);
    press(app, &ch('y'));
    let outcomes = block_on(writes::execute(fake, &write));
    assert!(outcomes[0].conflict);
    let _ = app.on_message(Msg::Written {
        write: Box::new(write),
        outcomes,
    });
}

#[test]
fn secrets_are_not_edited() {
    let (mut app, _fake) = connected("staging", FakeApi::default());
    list(&mut app, "secrets", &[secret()]);
    assert!(!Action::Edit.available(&app));
    press(&mut app, &ch('e'));
    assert!(app.modal.is_none());
}

// -- Secrets -------------------------------------------------------------------

fn secret() -> Object {
    Object(json!({"apiVersion": "v1", "kind": "Secret",
        "metadata": {"name": "web-db", "namespace": "shop", "uid": "uid-secret-web-db"},
        "type": "Opaque",
        "data": {"password": b9s_kube::models::base64::encode("hunter2"), "user": b9s_kube::models::base64::encode("web")}}))
}

/// The Secret listed, selected, its detail fetched.
fn on_secret(app: &mut App) {
    list(app, "secrets", &[secret()]);
    let _ = app.show_detail(crate::state::DetailTab::Yaml);
    let key = app.resources.detail.key.clone().expect("the detail's key");
    let _ = app.on_message(Msg::Object {
        key,
        result: Ok(Box::new(secret())),
    });
}

#[test]
fn revealing_a_secret_shows_its_values_for_a_minute_and_only_that_secret() {
    let (mut app, _fake) = connected("staging", FakeApi::default());
    on_secret(&mut app);
    let yaml = app.resources.detail.yaml.join("\n");
    assert!(yaml.contains("password: ••••"), "{yaml}");
    assert!(Action::RevealSecret.available(&app));
    press(&mut app, &ch('x'));
    assert!(app.modal.is_none(), "unprotected: at once");
    let yaml = app.resources.detail.yaml.join("\n");
    assert!(yaml.contains("password: hunter2"), "{yaml}");
    assert!(screen(&mut app, W, H).contains("password: hunter2"));
    // Describe too.
    press(&mut app, &ch('d'));
    assert!(screen(&mut app, W, H).contains("hunter2"));
    // Copying asks first.
    app.focus = Focus::Detail;
    let _ = crate::outside::recorded();
    press(&mut app, &ch('y'));
    assert!(matches!(confirm(&app).action, AppAction::CopySecret { .. }));
    press(&mut app, &ch('y'));
    assert_eq!(
        crate::outside::recorded(),
        vec!["copy password=hunter2\nuser=web\n".to_owned()]
    );
    // A minute later: hidden.
    for _ in 0..=(crate::write_ui::REVEAL_SECS * crate::update::TICKS_PER_SEC) {
        let _ = app.on_tick();
    }
    assert!(!app.secret_revealed());
    let yaml = app.resources.detail.yaml.join("\n");
    assert!(yaml.contains("password: ••••"), "{yaml}");
    press(&mut app, &ch('d'));
    let text = screen(&mut app, W, H);
    assert!(!text.contains("hunter2"), "{text}");
    assert!(text.contains("7 bytes"), "{text}");
}

#[test]
fn a_new_selection_hides_the_values_again() {
    let (mut app, _fake) = connected("staging", FakeApi::default());
    on_secret(&mut app);
    press(&mut app, &ch('x'));
    assert!(app.secret_revealed());
    // Another object selected (the detail follows the selection).
    let mut other = secret();
    other.0["metadata"]["name"] = json!("web-tls");
    other.0["metadata"]["uid"] = json!("uid-secret-web-tls");
    list(&mut app, "secrets", &[secret(), other]);
    select(&mut app, "web-tls");
    let _ = app.sync_detail();
    assert!(!app.secret_revealed());
    assert!(app.writes.revealed.is_none());
}

#[test]
fn protected_contexts_ask_before_revealing() {
    let (mut app, _fake) = connected("prod", FakeApi::default());
    on_secret(&mut app);
    press(&mut app, &ch('x'));
    let confirm = confirm(&app);
    assert!(confirm.typed.is_none(), "yes or no, not typed");
    assert!(!app.secret_revealed());
    press(&mut app, &ch('y'));
    assert!(app.secret_revealed());
}
