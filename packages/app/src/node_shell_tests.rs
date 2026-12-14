//! The node shell: the context's gate, the confirmation with the server's
//! dry run of the pod, attaching, and deleting the pod after (against the
//! fake cluster of `write_tests`; nothing is created anywhere).

use bmux_keyboard::KeyCode;
use bmux_tui::event::Event;

use crate::actions::{AppAction, Check};
use crate::msg::Msg;
use crate::node_shell::NodeShellPlan;
use crate::state::{App, Launch, Modal};
use crate::tests::{ch, key, launch};
use crate::write_tests::{FakeApi, block_on, check_text, confirm, connected, on_nodes, toasts};
use crate::writes::KubeApi;

fn press(app: &mut App, event: &Event) {
    let _ = app.on_event(event);
}

/// `context` with the node shell allowed.
fn allowed(context: &str) -> Launch {
    let mut launch = launch(context);
    launch
        .config
        .context
        .entry(context.to_owned())
        .or_default()
        .node_shell = true;
    launch
}

fn connected_launch(launch: &Launch) -> (App, std::sync::Arc<FakeApi>) {
    let context = launch.context.clone().unwrap_or_default();
    let (mut app, fake) = connected(&context, FakeApi::default());
    app.config = launch.config.clone();
    app.context = launch.config.context_settings(&context);
    (app, fake)
}

fn plan(app: &App) -> NodeShellPlan {
    match &confirm(app).action {
        AppAction::NodeShell(plan) => (**plan).clone(),
        other => panic!("not a node shell: {other:?}"),
    }
}

fn dry_run(app: &mut App, fake: &FakeApi) {
    let (id, plan) = (confirm(app).id, plan(app));
    let checked = block_on(crate::node_shell::check(fake, &plan));
    let _ = app.on_message(Msg::Checked { id, checked });
}

#[test]
fn off_unless_the_context_allows_it() {
    let (mut app, _fake) = connected("staging", FakeApi::default());
    on_nodes(&mut app);
    press(&mut app, &ch('s'));
    assert!(app.modal.is_none());
    assert!(
        toasts(&app)
            .iter()
            .any(|t| t.contains("node_shell = true under [context.\"staging\"]")),
        "{:?}",
        toasts(&app)
    );
}

#[test]
fn the_confirmation_shows_the_dry_run_pod_then_attaches_and_cleans_up() {
    let (mut app, fake) = connected_launch(&allowed("staging"));
    on_nodes(&mut app);
    press(&mut app, &ch('s'));
    let open = confirm(&app);
    assert_eq!(open.title, "Open a shell on node node-1");
    assert!(open.typed.is_none(), "staging asks yes or no");
    assert_eq!(open.check, Check::Pending, "a dry run first");
    let lines: Vec<&str> = open.lines.iter().map(|l| l.text.as_str()).collect();
    assert!(
        lines
            .iter()
            .any(|l| l.contains("PRIVILEGED pod on node node-1")),
        "{lines:?}"
    );
    dry_run(&mut app, &fake);
    let text = check_text(&app);
    assert!(text.contains("hostPID: true"), "{text}");
    assert!(text.contains("privileged: true"), "{text}");
    assert!(text.contains("image: busybox:1.36"), "{text}");
    assert!(
        text.contains("b9s.dev/node-shell: 'true'")
            || text.contains("b9s.dev/node-shell: \"true\""),
        "{text}"
    );
    let plan = plan(&app);
    assert!(
        fake.calls()
            .iter()
            .any(|c| c == &format!("create pods default/{} dry", plan.pod)),
        "{:?}",
        fake.calls()
    );
    crate::snapshots::check("node_shell_confirm", &mut app);
    // Confirm: the pod is created, then attached once it runs.
    press(&mut app, &ch('y'));
    assert!(app.modal.is_none());
    let created = block_on(fake.create(
        &b9s_kube::builtin::pods(),
        Some(&plan.namespace),
        &plan.object,
        false,
    ));
    assert!(created.is_ok());
    let _ = app.on_message(Msg::NodeShellCreated {
        plan: Box::new(plan.clone()),
        result: Ok(()),
    });
    assert_eq!(app.node_shells.leftovers.lock().unwrap().len(), 1);
    let _ = app.on_message(Msg::NodeShellReady {
        plan: Box::new(plan.clone()),
        result: Ok(()),
    });
    let session = app
        .shell
        .as_ref()
        .expect("a session")
        .sessions
        .last()
        .unwrap();
    assert_eq!(
        session.plan().unwrap().kind,
        crate::streams::SessionKind::Attach
    );
    assert_eq!(session.plan().unwrap().pod, plan.pod);
    assert_eq!(session.plan().unwrap().container.as_deref(), Some("shell"));
    let id = session.id;
    assert_eq!(app.node_of_session(id), Some("node-1"));
    // The shell exits: its pod is deleted (the command's work, run here).
    let _ = app.on_message(Msg::Shell {
        session: id,
        event: crate::streams::ShellEvent::Exited {
            code: Some(0),
            message: String::new(),
        },
    });
    assert_eq!(app.node_of_session(id), None);
    let deleted = block_on(crate::node_shell::delete(
        fake.as_ref(),
        &plan.namespace,
        &plan.pod,
    ));
    let _ = app.on_message(Msg::NodeShellDeleted {
        namespace: plan.namespace.clone(),
        pod: plan.pod.clone(),
        result: deleted,
    });
    assert_eq!(app.node_shells.leftovers.lock().unwrap().len(), 0);
    assert!(
        fake.calls()
            .iter()
            .any(|c| c.starts_with(&format!("delete default/{}", plan.pod))),
        "{:?}",
        fake.calls()
    );
}

#[test]
fn a_pod_that_never_runs_is_deleted() {
    let (mut app, fake) = connected_launch(&allowed("staging"));
    on_nodes(&mut app);
    press(&mut app, &ch('s'));
    let plan = plan(&app);
    press(&mut app, &key(KeyCode::Escape));
    let _ = app.on_message(Msg::NodeShellCreated {
        plan: Box::new(plan.clone()),
        result: Ok(()),
    });
    let _ = app.on_message(Msg::NodeShellReady {
        plan: Box::new(plan),
        result: Err("pod/x: ImagePullBackOff".to_owned()),
    });
    assert!(app.shell.is_none());
    assert!(toasts(&app).iter().any(|t| t.contains("ImagePullBackOff")));
    // Exit cleanup deletes what is left.
    block_on(crate::node_shell::cleanup(&app.node_shells.leftovers));
    assert_eq!(app.node_shells.leftovers.lock().unwrap().len(), 0);
    assert!(
        fake.calls()
            .iter()
            .any(|c| c.starts_with("delete default/b9s-node-shell-node-1-"))
    );
}

#[test]
fn protected_contexts_need_the_name_and_read_only_refuses() {
    let (mut app, _fake) = connected_launch(&allowed("prod"));
    on_nodes(&mut app);
    press(&mut app, &ch('s'));
    assert!(confirm(&app).typed.is_some(), "the name typed");
    press(&mut app, &key(KeyCode::Escape));
    app.read_only_flag = true;
    press(&mut app, &ch('s'));
    assert!(!matches!(app.modal, Some(Modal::Confirm(_))));
    assert!(toasts(&app).iter().any(|t| t.contains("read-only")));
}
