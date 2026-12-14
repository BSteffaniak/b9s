//! The assistant on the app's side: host requests and the access levels,
//! writes through b9s's confirmation with replies (confirmed, declined,
//! merged), redaction, keys, and the dock's golden frames. The runtime's
//! side is played by running `assistant_host::prepare` with the fake
//! cluster of `write_tests`; no cluster is touched and no model is asked.

use b9s_assistant_models::{
    AppAction as Asked, AssistantEvent, HostQuery, HostRequest, ModelChoice, ObjectRef, Render,
    Transcript, TranscriptItem, reply_channel,
};
use b9s_config::AssistantAccess;
use bmux_keyboard::KeyCode;
use serde_json::json;

use crate::assistant::Status;
use crate::msg::Msg;
use crate::state::{App, Focus, Modal, PaletteMode};
use crate::tests::{ch, ctrl, key, screen};
use crate::write_tests::{FakeApi, block_on, confirm, connected, deployment, list};

const W: u16 = 120;
const H: u16 = 36;

/// Ask the app `query`; its answer, if it gave one at once.
fn ask(app: &mut App, query: HostQuery) -> Option<Result<serde_json::Value, String>> {
    let (reply, mut answer) = reply_channel();
    let _ = app.answer_host(HostRequest { query, reply });
    answer.try_recv().ok()
}

/// Ask for `asked` to be previewed or performed, running the preparation
/// as its command would; the answer channel.
fn request(app: &mut App, asked: Asked, act: bool) -> b9s_assistant_models::Answer {
    let (reply, answer) = reply_channel();
    let msg = block_on(crate::assistant_host::prepare(
        app.prep(),
        asked,
        act,
        reply,
    ));
    let _ = app.on_message(msg);
    answer
}

fn scale(name: &str, replicas: u32) -> Asked {
    Asked::Scale {
        objects: vec![ObjectRef {
            kind: "deploy".to_owned(),
            namespace: Some("shop".to_owned()),
            name: name.to_owned(),
        }],
        replicas,
    }
}

fn restart(name: &str) -> Asked {
    Asked::RolloutRestart {
        objects: vec![ObjectRef {
            kind: "deployments".to_owned(),
            namespace: None,
            name: name.to_owned(),
        }],
    }
}

/// Staging, with the shop's deployments behind a fake cluster.
fn staging() -> (App, std::sync::Arc<FakeApi>) {
    let (mut app, fake) = connected("staging", FakeApi::default());
    let objects = [
        deployment("api", 2, &[("api", "example.com/api:2.0")]),
        deployment("web", 3, &[("web", "example.com/web:1.2")]),
    ];
    for o in &objects {
        fake.put("deployments", o.clone());
    }
    list(&mut app, "deploy", &objects);
    (app, fake)
}

/// Run the open confirmation's dry run, as its command would.
fn dry_run(app: &mut App, fake: &FakeApi) {
    let (id, write) = crate::write_tests::pending_write(app);
    let checked = block_on(crate::writes::check(fake, &write));
    let _ = app.on_message(Msg::Checked { id, checked });
}

#[test]
fn the_screen_says_where_the_user_is_and_never_a_revealed_secret() {
    let (mut app, _fake) = staging();
    let summary = app.screen_summary();
    assert_eq!(summary.context, "staging");
    assert_eq!(summary.access, "full");
    assert_eq!(summary.namespace.as_deref(), Some("shop"));
    assert_eq!(summary.kind.as_deref(), Some("deployments"));
    assert!(summary.selected.is_some(), "{summary:?}");
    // A revealed Secret's values show in the detail; the assistant sees
    // neither them nor the detail's text.
    app.resources.detail.object = crate::state::Loadable::Ready(b9s_kube::models::Object(json!({
        "apiVersion": "v1", "kind": "Secret",
        "metadata": {"name": "web-db", "namespace": "shop"},
        "data": {"password": "aHVudGVyMg=="}
    })));
    app.writes.revealed = Some(crate::write_ui::Revealed {
        key: app.resources.detail.key.clone().unwrap_or_default(),
        until: u64::MAX,
    });
    let text = serde_json::to_string(&app.turn_context()).unwrap();
    assert!(
        !text.contains("hunter2") && !text.contains("aHVudGVyMg"),
        "{text}"
    );
}

#[test]
fn access_levels_are_enforced_by_the_app_too() {
    // `prod` is protected: the assistant may read, not write.
    let (mut prod, _fake) = connected("prod", FakeApi::default());
    assert_eq!(prod.assistant_access(), AssistantAccess::Read);
    let screen_answer = ask(&mut prod, HostQuery::Screen).expect("answered");
    assert_eq!(screen_answer.unwrap()["access"], "read");
    let refused = ask(&mut prod, HostQuery::Act(scale("web", 1))).expect("answered");
    assert!(refused.unwrap_err().contains("assistant = \"read\""));
    assert!(prod.modal.is_none(), "no confirmation opened");
    let refused = ask(&mut prod, HostQuery::Preview(scale("web", 1))).expect("answered");
    assert!(refused.is_err());

    // `off` answers nothing at all.
    let mut launch = crate::tests::launch("staging");
    launch.config.context.get_mut("staging").unwrap().assistant = Some(AssistantAccess::Off);
    let mut off = App::new(launch);
    let refused = ask(&mut off, HostQuery::Screen).expect("answered");
    assert!(refused.unwrap_err().contains("off"));
}

#[test]
fn a_write_is_previewed_confirmed_and_reported_back() {
    let (mut app, fake) = staging();
    let mut preview = request(&mut app, scale("web", 5), false);
    let preview = preview.try_recv().expect("answered").expect("previewed");
    assert_eq!(preview["title"], "Scale deployment/web to 5");
    assert!(
        preview["dry_run"].to_string().contains("3 → 5"),
        "{preview}"
    );
    assert!(app.modal.is_none(), "a preview opens nothing");

    let mut answer = request(&mut app, scale("web", 5), true);
    let open = confirm(&app);
    assert_eq!(open.replies.len(), 1);
    assert!(open.typed.is_none(), "staging asks yes or no");
    // Confirm: the write's command carries the reply to `Written`.
    dry_run(&mut app, &fake);
    let Some(Modal::Confirm(open)) = app.modal.take() else {
        panic!("no confirmation");
    };
    let open = *open;
    let crate::actions::AppAction::Write(write) = open.action else {
        panic!("not a write");
    };
    let outcomes = block_on(crate::writes::execute(fake.as_ref(), &write));
    let _ = app.on_message(Msg::Written {
        write: Box::new(write),
        outcomes,
        replies: open.replies,
    });
    let done = answer.try_recv().expect("answered").expect("ok");
    assert_eq!(done["ok"], true);
    assert!(done["result"].to_string().contains("web"), "{done}");
    assert!(
        fake.calls
            .lock()
            .unwrap()
            .iter()
            .any(|c| c.starts_with("scale shop/web")),
        "{:?}",
        fake.calls.lock().unwrap()
    );
    assert!(
        app.screen_summary().recent[0].contains("Scale deployment/web to 5"),
        "{:?}",
        app.screen_summary().recent
    );
}

#[test]
fn the_assistant_suspends_and_resumes_cronjobs_through_the_confirmation() {
    let (mut app, fake) = staging();
    let nightly = serde_json::from_value::<b9s_kube::models::Object>(json!({
        "apiVersion": "batch/v1", "kind": "CronJob",
        "metadata": {"name": "nightly", "namespace": "shop"},
        "spec": {"schedule": "0 3 * * *", "suspend": false}
    }))
    .unwrap();
    fake.put("cronjobs", nightly);
    let suspend = |suspend: bool, kind: &str, name: &str| Asked::SuspendCronJob {
        objects: vec![ObjectRef {
            kind: kind.to_owned(),
            namespace: Some("shop".to_owned()),
            name: name.to_owned(),
        }],
        suspend,
    };
    let mut answer = request(&mut app, suspend(true, "cj", "nightly"), true);
    let open = confirm(&app);
    assert_eq!(open.title, "Suspend cronjob/nightly");
    assert_eq!(open.replies.len(), 1, "always asks");
    dry_run(&mut app, &fake);
    let Some(Modal::Confirm(open)) = app.modal.take() else {
        panic!("no confirmation");
    };
    let open = *open;
    let crate::actions::AppAction::Write(write) = open.action else {
        panic!("not a write");
    };
    let outcomes = block_on(crate::writes::execute(fake.as_ref(), &write));
    let _ = app.on_message(Msg::Written {
        write: Box::new(write),
        outcomes,
        replies: open.replies,
    });
    assert_eq!(
        answer.try_recv().expect("answered").expect("ok")["ok"],
        true
    );
    assert!(
        fake.calls
            .lock()
            .unwrap()
            .iter()
            .any(|c| c == r#"patch shop/nightly {"spec":{"suspend":true}}"#),
        "{:?}",
        fake.calls.lock().unwrap()
    );
    // Not a CronJob: refused before anything opens.
    let mut refused = request(&mut app, suspend(false, "deploy", "web"), true);
    let error = refused.try_recv().expect("answered").unwrap_err();
    assert!(error.contains("not a CronJob"), "{error}");
    assert!(app.modal.is_none());
    // Read access refuses it like every write.
    app.context.assistant = Some(AssistantAccess::Read);
    let refused = ask(&mut app, HostQuery::Act(suspend(false, "cj", "nightly"))).expect("answered");
    assert!(refused.unwrap_err().contains("assistant = \"read\""));
}

#[test]
fn declining_tells_the_assistant_and_writes_nothing() {
    let (mut app, fake) = staging();
    let mut answer = request(&mut app, restart("web"), true);
    assert!(matches!(app.modal, Some(Modal::Confirm(_))));
    let _ = app.on_event(&key(KeyCode::Escape));
    assert!(app.modal.is_none());
    assert_eq!(
        answer.try_recv().expect("answered").unwrap_err(),
        "the user declined"
    );
    assert!(
        !fake
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|c| c.contains("restart") && !c.ends_with("dry")),
        "{:?}",
        fake.calls.lock().unwrap()
    );
    assert!(app.screen_summary().recent[0].starts_with("0s ago: declined"));
}

#[test]
fn writes_asked_together_join_one_confirmation() {
    let (mut app, fake) = staging();
    let mut first = request(&mut app, restart("web"), true);
    let mut second = request(&mut app, restart("api"), true);
    let open = confirm(&app);
    assert_eq!(open.replies.len(), 2);
    assert_eq!(open.title, "Restart 2 objects");
    // Another kind of write waits for the user.
    let mut third = request(&mut app, scale("web", 1), true);
    assert!(
        third
            .try_recv()
            .expect("answered")
            .unwrap_err()
            .contains("already asking")
    );
    confirm_and_finish_with_replies(&mut app, &fake);
    for answer in [&mut first, &mut second] {
        assert_eq!(answer.try_recv().expect("answered").unwrap()["ok"], true);
    }
}

/// Confirm and finish, handing the confirmation's replies to `Written`.
fn confirm_and_finish_with_replies(app: &mut App, fake: &FakeApi) {
    dry_run(app, fake);
    let Some(Modal::Confirm(open)) = app.modal.take() else {
        panic!("no confirmation");
    };
    let open = *open;
    let crate::actions::AppAction::Write(write) = open.action else {
        panic!("not a write");
    };
    let outcomes = block_on(crate::writes::execute(fake, &write));
    let _ = app.on_message(Msg::Written {
        write: Box::new(write),
        outcomes,
        replies: open.replies,
    });
}

#[test]
fn protected_contexts_at_full_access_still_ask_for_the_name() {
    let mut launch = crate::tests::launch("prod");
    launch.config.context.get_mut("prod").unwrap().assistant = Some(AssistantAccess::Full);
    let mut app = App::new(launch);
    crate::fixtures::connect_with(&mut app, crate::fixtures::graph_discovery());
    let fake = std::sync::Arc::new(FakeApi::default());
    fake.put(
        "deployments",
        deployment("web", 3, &[("web", "example.com/web:1.2")]),
    );
    app.api = Some(std::sync::Arc::clone(&fake) as std::sync::Arc<dyn crate::writes::KubeApi>);
    let mut answer = request(&mut app, scale("web", 0), true);
    assert!(confirm(&app).typed.is_some(), "the context's name typed");
    let _ = app.on_event(&key(KeyCode::Escape));
    assert!(answer.try_recv().expect("answered").is_err());
}

#[test]
fn exec_is_confirmed_every_time() {
    let (mut app, _fake) = staging();
    let mut answer = request(
        &mut app,
        Asked::Exec {
            pod: ObjectRef {
                kind: "pod".to_owned(),
                namespace: None,
                name: "web-1".to_owned(),
            },
            container: None,
            command: vec!["cat".to_owned(), "/etc/resolv.conf".to_owned()],
        },
        true,
    );
    let open = confirm(&app);
    assert_eq!(open.title, "Run a command in web-1");
    assert!(
        open.lines
            .iter()
            .any(|l| l.text.contains("runs: cat /etc/resolv.conf")),
        "{:?}",
        open.lines
    );
    let _ = app.on_event(&ch('n'));
    assert!(answer.try_recv().expect("answered").is_err());
}

#[test]
fn secrets_are_redacted_before_the_app_describes_them() {
    let (mut app, _fake) = staging();
    let secret = json!({"apiVersion": "v1", "kind": "Secret", "type": "Opaque",
        "metadata": {"name": "web-db", "namespace": "shop"},
        "data": {"password": "aHVudGVyMg=="}});
    let answer = ask(
        &mut app,
        HostQuery::Render(Render::Describe(Box::new(secret))),
    )
    .expect("answered")
    .expect("described");
    let text = answer["text"].as_str().unwrap();
    assert!(text.contains("web-db"), "{text}");
    assert!(
        !text.contains("hunter2") && !text.contains("aHVudGVyMg"),
        "{text}"
    );
    // Patching a Secret is refused before anything is fetched.
    let mut refused = request(
        &mut app,
        Asked::Patch {
            object: ObjectRef {
                kind: "secrets".to_owned(),
                namespace: None,
                name: "web-db".to_owned(),
            },
            patch: json!({"data": {"password": null}}),
        },
        false,
    );
    let why = refused.try_recv().expect("answered").unwrap_err();
    assert!(
        why.contains("does not patch Secrets") || why.contains("no kind"),
        "{why}"
    );
}

#[test]
fn the_dock_opens_with_ctrl_k_and_kill_moved_to_alt_k() {
    let (mut app, _fake) = staging();
    assert_eq!(
        app.keymap.key(crate::keymap::Action::Assistant).as_deref(),
        Some("^K")
    );
    assert_eq!(
        app.keymap.key(crate::keymap::Action::Kill).as_deref(),
        Some("alt+k")
    );
    let _ = app.on_event(&ctrl('k'));
    assert!(app.assistant.open);
    assert_eq!(app.focus, Focus::Assistant);
    // Printable keys type into the composer, even global ones.
    for c in "q?".chars() {
        let _ = app.on_event(&ch(c));
    }
    assert_eq!(app.assistant.composer.value(), "q?");
    // Inside the composer ctrl+k deletes to the end.
    let _ = app.on_event(&key(KeyCode::Home));
    let _ = app.on_event(&ctrl('k'));
    assert_eq!(app.assistant.composer.value(), "");
    assert!(app.assistant.open);
    let _ = app.on_event(&key(KeyCode::Escape));
    assert_eq!(app.focus, Focus::List);
    let _ = app.on_event(&ctrl('k'));
    assert!(!app.assistant.open, "toggled closed");
}

#[test]
fn a_pending_permission_takes_the_keys() {
    let (mut app, _fake) = staging();
    app.assistant.status = Status::Ready("test".to_owned());
    let _ = app.on_assistant_event(AssistantEvent::Transcript(permission_transcript()));
    assert!(app.assistant.open, "a prompt opens the dock");
    assert_eq!(app.focus, Focus::Assistant);
    assert_eq!(
        app.scopes(),
        [
            crate::keymap::Scope::Always,
            crate::keymap::Scope::Permission,
            crate::keymap::Scope::Global
        ]
    );
}

fn sample_models() -> Vec<ModelChoice> {
    vec![
        ModelChoice {
            provider: "openai".to_owned(),
            model: "fast-1".to_owned(),
            label: "Fast 1".to_owned(),
            efforts: Vec::new(),
            input_usd_per_million: Some(0.25),
            output_usd_per_million: Some(2.0),
        },
        ModelChoice {
            provider: "openai".to_owned(),
            model: "deep-2".to_owned(),
            label: "Deep 2".to_owned(),
            efforts: vec!["low".to_owned(), "medium".to_owned(), "high".to_owned()],
            input_usd_per_million: Some(3.0),
            output_usd_per_million: Some(15.0),
        },
    ]
}

fn conversation_transcript() -> Transcript {
    Transcript {
        session_id: "s-1".to_owned(),
        title: Some("Why is web crash-looping?".to_owned()),
        items: vec![
            TranscriptItem::User {
                text: "why is web crash-looping?".to_owned(),
            },
            TranscriptItem::Tool {
                name: "b9s.logs".to_owned(),
                status: "done".to_owned(),
                summary: "web".to_owned(),
                result: Some("12 lines".to_owned()),
            },
            TranscriptItem::Tool {
                name: "b9s.get".to_owned(),
                status: "done".to_owned(),
                summary: "web-db".to_owned(),
                result: Some("yaml: kind: Secret".to_owned()),
            },
            TranscriptItem::Assistant {
                text: "web cannot reach its database: `DB_HOST` points at `db.shop` but the Service is `postgres`.\n\nFix the env var, then restart the rollout.".to_owned(),
                streaming: false,
            },
        ],
        turn_active: false,
        thinking: None,
        model: Some("Deep 2".to_owned()),
        pending_permissions: Vec::new(),
        cost: Some("$0.04".to_owned()),
        error: None,
    }
}

fn permission_transcript() -> Transcript {
    let mut t = conversation_transcript();
    t.items.push(TranscriptItem::Permission {
        request_id: "p-1".to_owned(),
        tool: "web.fetch".to_owned(),
        summary: "https://example.com/docs/crashloopbackoff".to_owned(),
    });
    t.pending_permissions = vec!["p-1".to_owned()];
    t
}

/// The dock open on staging, with `transcript`.
fn dock(transcript: Option<Transcript>) -> App {
    let (mut app, _fake) = staging();
    app.assistant.status = Status::Ready("embedded · bcode test".to_owned());
    app.assistant.models = sample_models();
    app.assistant.model = Some(1);
    app.assistant.effort = Some("high".to_owned());
    app.assistant.open = true;
    app.focus = Focus::Assistant;
    app.assistant.transcript = transcript;
    let _ = screen(&mut app, W, H);
    app
}

#[test]
fn golden_dock_closed() {
    let (mut app, _fake) = staging();
    app.assistant.status = Status::Ready("embedded · bcode test".to_owned());
    crate::snapshots::check("assistant_closed", &mut app);
}

#[test]
fn golden_dock_with_a_conversation() {
    let mut app = dock(Some(conversation_transcript()));
    crate::snapshots::check("assistant_conversation", &mut app);
}

#[test]
fn golden_dock_with_a_permission_prompt() {
    let mut app = dock(Some(permission_transcript()));
    crate::snapshots::check("assistant_permission", &mut app);
}

#[test]
fn golden_model_picker() {
    let mut app = dock(None);
    let _ = app.on_event(&crate::tests::alt('m'));
    assert!(matches!(
        app.modal,
        Some(Modal::Palette {
            mode: PaletteMode::Models,
            ..
        })
    ));
    crate::snapshots::check("assistant_models", &mut app);
}

fn exec_resolv() -> Asked {
    Asked::Exec {
        pod: ObjectRef {
            kind: "pod".to_owned(),
            namespace: Some("shop".to_owned()),
            name: "web-1".to_owned(),
        },
        container: Some("app".to_owned()),
        command: vec!["cat".to_owned(), "/etc/resolv.conf".to_owned()],
    }
}

#[test]
fn the_assistants_exec_is_shown_live_in_a_read_only_tab() {
    let (mut app, _fake) = staging();
    let mut answer = request(&mut app, exec_resolv(), true);
    assert!(app.shell.is_none(), "nothing runs before it is confirmed");
    let update = app.on_event(&ch('y')).expect("handled");
    assert!(!update.subscriptions.is_empty(), "the exec runs");
    let pane = app.shell.as_ref().expect("a tab for it");
    let id = pane.sessions[0].id;
    assert!(pane.sessions[0].popped);
    // Laid out (the terminal takes the pane's size) as the output starts.
    let _ = screen(&mut app, W, H);
    let _ = app.on_tick();
    // Its output as the exec streams it (the fake exec path: the
    // subscription's events, without a cluster).
    let _ = app.on_message(Msg::Shell {
        session: id,
        event: crate::streams::ShellEvent::Opened(std::sync::Arc::new(
            crate::stream_tests::FakeIo::default(),
        )),
    });
    let _ = app.on_message(Msg::Shell {
        session: id,
        event: crate::streams::ShellEvent::Output(crate::exec_run::crlf(
            b"search shop.svc.cluster.local svc.cluster.local cluster.local\nnameserver 10.96.0.10\noptions ndots:5\n",
        )),
    });
    // Read-only: focused, it still takes no keys.
    app.focus = Focus::Shell;
    assert!(!app.shell_has_keys());
    let frame = screen(&mut app, W, H);
    assert_eq!(
        crate::view::shell::title(&app),
        "✦ assistant · shop/web-1 (app) · cat /etc/resolv.conf · running"
    );
    assert!(frame.contains("nameserver 10.96.0.10"), "{frame}");
    let _ = app.on_message(Msg::Shell {
        session: id,
        event: crate::streams::ShellEvent::Exited {
            code: Some(0),
            message: String::new(),
        },
    });
    crate::snapshots::check("assistant_exec_pane", &mut app);
    // Closing the tab is display only: the exec's own stream goes on.
    let update = app.on_event(&key(KeyCode::Escape)).expect("handled");
    assert!(app.shell.is_none());
    assert!(
        update
            .cancelled_subscriptions
            .iter()
            .all(|k| !k.as_str().starts_with("exec-run-")),
        "{:?}",
        update.cancelled_subscriptions
    );
    assert!(answer.try_recv().is_err(), "answered when the exec ends");
}

#[test]
fn show_exec_off_runs_the_exec_without_a_tab() {
    let (mut app, _fake) = staging();
    app.config.assistant.show_exec = false;
    let _answer = request(&mut app, exec_resolv(), true);
    let update = app.on_event(&ch('y')).expect("handled");
    assert!(!update.subscriptions.is_empty(), "the exec runs");
    assert!(app.shell.is_none());
}
