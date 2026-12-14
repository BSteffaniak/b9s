//! Your commands (`[commands]`): expansion, kinds, confirmation in plain,
//! protected and read-only contexts, running in the background, and where
//! they are offered (palette, help, right-click menus). Only local shell
//! commands run here.

use b9s_config::{CommandMode, Config, ProtectedPolicy, UserCommand};
use b9s_theme::Tone;

use crate::actions::AppAction;
use crate::keymap::Action;
use crate::state::{App, Launch, Modal, PaletteTarget};
use crate::tests::{alt, ch, ctrl, launch, screen};
use crate::usercmd::{CommandRun, run_captured};

fn command(argv: &[&str]) -> UserCommand {
    UserCommand {
        command: argv.iter().map(|a| (*a).to_owned()).collect(),
        ..UserCommand::default()
    }
}

/// The test config with these commands.
fn config_with(commands: Vec<(&str, UserCommand)>) -> Config {
    let mut config = crate::tests::test_config();
    for (name, command) in commands {
        config.commands.insert(name.to_owned(), command);
    }
    config
}

/// The commands most tests use.
fn commands() -> Vec<(&'static str, UserCommand)> {
    vec![
        (
            "describe",
            UserCommand {
                key: Some("ctrl+t".to_owned()),
                kinds: vec!["po".to_owned()],
                description: "Describe it with kubectl".to_owned(),
                ..command(&[
                    "kubectl",
                    "describe",
                    "{resource}",
                    "{name}",
                    "-n",
                    "{namespace}",
                    "--context",
                    "{context}",
                    "-l",
                    "app={labels.app}",
                ])
            },
        ),
        (
            "echo",
            UserCommand {
                kinds: vec!["*".to_owned()],
                mode: CommandMode::Background,
                confirm: Some(false),
                ..command(&["sh", "-c", "echo hello from b9s; echo second; echo third"])
            },
        ),
        (
            "rollout",
            UserCommand {
                kinds: vec!["deploy".to_owned()],
                ..command(&["kubectl", "rollout", "status", "{selection}"])
            },
        ),
        (
            "select",
            UserCommand {
                kinds: vec!["pods".to_owned()],
                mode: CommandMode::Background,
                protected: ProtectedPolicy::Deny,
                ..command(&["echo", "{selection}", "{uid}"])
            },
        ),
    ]
}

fn live_with(launch: Launch) -> App {
    let mut app = App::new(launch);
    crate::fixtures::live(&mut app);
    app
}

fn live(context: &str) -> App {
    live_with(Launch {
        config: config_with(commands()),
        ..launch(context)
    })
}

fn action(app: &App, name: &str) -> Action {
    app.keymap
        .user_actions()
        .iter()
        .find(|u| u.name == name)
        .map(|u| u.action)
        .expect("a command")
}

fn toasts(app: &App) -> Vec<String> {
    app.toasts.iter().map(|t| t.text.clone()).collect()
}

/// Move the cursor to the pod `web-7d9f-abcde` (the second row).
fn on_web(app: &mut App) {
    let _ = app.on_event(&ch('j'));
    assert_eq!(app.selected_row_name().as_deref(), Some("web-7d9f-abcde"));
}

#[test]
fn arguments_expand_from_the_cursor_and_selection_splices() {
    let mut app = live("staging");
    on_web(&mut app);
    let run = app.plan_user_command(action(&app, "describe")).unwrap();
    assert_eq!(
        run.argv,
        [
            "kubectl",
            "describe",
            "pods",
            "web-7d9f-abcde",
            "-n",
            "shop",
            "--context",
            "staging",
            "-l",
            "app=web"
        ]
    );
    assert!(run.asks);
    assert_eq!(run.mode, CommandMode::Foreground);
    assert!(
        run.env
            .iter()
            .any(|(k, v)| k == "B9S_CONTEXT" && v == "staging")
    );
    assert!(
        run.env
            .iter()
            .any(|(k, v)| k == "B9S_NAMESPACE" && v == "shop")
    );
    // Marked rows: {selection} is one argument each; {uid} is the cursor's.
    let _ = app.on_event(&ch(' '));
    let _ = app.on_event(&ch('j'));
    let _ = app.on_event(&ch(' '));
    let run = app.plan_user_command(action(&app, "select")).unwrap();
    assert_eq!(
        run.argv,
        [
            "echo",
            "pods/web-7d9f-abcde",
            "pods/web-7d9f-fghij",
            "uid-web-7d9f-fghij"
        ]
    );
    assert_eq!(run.targets.len(), 2);
}

#[test]
fn kinds_decide_where_a_command_is_offered() {
    let mut app = live("staging");
    on_web(&mut app);
    let here: Vec<String> = app
        .user_commands_here()
        .iter()
        .filter_map(|a| app.keymap.user(*a).map(|u| u.name.clone()))
        .collect();
    assert_eq!(
        here,
        ["describe", "echo", "select"],
        "rollout is for deploy"
    );
    let _ = app.show_kind("deploy");
    crate::fixtures::feed(
        &mut app,
        crate::source::Feed::Table,
        crate::source::Snapshot::Table(deployments()),
    );
    let here: Vec<String> = app
        .user_commands_here()
        .iter()
        .filter_map(|a| app.keymap.user(*a).map(|u| u.name.clone()))
        .collect();
    assert_eq!(here, ["echo", "rollout"]);
    let run = app.plan_user_command(action(&app, "rollout")).unwrap();
    assert_eq!(
        run.argv,
        ["kubectl", "rollout", "status", "deployments.apps/web"]
    );
    // A command for pods refuses with a reason when run here anyway.
    let error = app.plan_user_command(action(&app, "describe")).unwrap_err();
    assert!(error.contains("nothing it applies to"), "{error}");
}

fn deployments() -> b9s_kube::models::Table {
    use serde_json::json;
    b9s_kube::models::Table {
        column_definitions: vec![b9s_kube::models::TableColumn {
            name: "Name".to_owned(),
            ..b9s_kube::models::TableColumn::default()
        }],
        rows: vec![b9s_kube::models::TableRow {
            cells: vec![json!("web")],
            object: Some(b9s_kube::models::Object::new(json!({
                "metadata": {"name": "web", "namespace": "shop", "uid": "uid-deploy-web"}
            }))),
        }],
        metadata: json!({}),
    }
}

#[test]
fn a_command_key_asks_first_and_shows_the_argv() {
    let mut app = live("staging");
    on_web(&mut app);
    let _ = app.on_event(&ctrl('t'));
    let Some(Modal::Confirm(confirm)) = &app.modal else {
        panic!("a confirmation: {:?}", toasts(&app));
    };
    assert!(confirm.typed.is_none(), "yes/no in an unprotected context");
    assert_eq!(confirm.title, "Run Describe it with kubectl");
    let AppAction::Command(run) = &confirm.action else {
        panic!("a command");
    };
    assert_eq!(run.name, "describe");
    let text = screen(&mut app, 120, 36);
    assert!(
        text.contains(
            "runs: kubectl describe pods web-7d9f-abcde -n shop --context staging -l app=web"
        ),
        "{text}"
    );
    let _ = app.on_event(&ch('n'));
    assert!(app.modal.is_none());
}

#[test]
fn protected_contexts_type_the_name_or_refuse() {
    let mut app = live("prod");
    on_web(&mut app);
    let _ = app.dispatch_action(action(&app, "describe"));
    let Some(Modal::Confirm(confirm)) = &app.modal else {
        panic!("a confirmation");
    };
    assert!(confirm.typed.is_some(), "typed in a protected context");
    app.modal = None;
    // Even a command that does not ask asks there.
    let _ = app.dispatch_action(action(&app, "echo"));
    assert!(matches!(&app.modal, Some(Modal::Confirm(c)) if c.typed.is_some()));
    app.modal = None;
    // `protected = "deny"` never runs there.
    let _ = app.dispatch_action(action(&app, "select"));
    assert!(app.modal.is_none());
    assert!(
        toasts(&app)
            .iter()
            .any(|t| t.contains("does not run in protected contexts")),
        "{:?}",
        toasts(&app)
    );
}

#[test]
fn read_only_runs_only_commands_that_do_not_ask() {
    let mut app = live_with(Launch {
        config: config_with(commands()),
        read_only: true,
        ..launch("staging")
    });
    on_web(&mut app);
    let _ = app.dispatch_action(action(&app, "describe"));
    assert!(app.modal.is_none());
    assert!(
        toasts(&app)
            .iter()
            .any(|t| t.contains("only commands with `confirm = false` run")),
        "{:?}",
        toasts(&app)
    );
    // `echo` does not ask: it starts at once (a runtime command).
    let update = app.dispatch_action(action(&app, "echo"));
    assert!(app.modal.is_none());
    assert!(!update.commands.is_empty(), "started");
}

#[test]
fn background_commands_toast_how_they_ended_and_keep_their_output() {
    let mut app = live("staging");
    let run = app.plan_user_command(action(&app, "echo")).unwrap();
    let finished = run_captured(&run);
    assert_eq!(finished.code, Some(0));
    assert_eq!(finished.output, "hello from b9s\nsecond\nthird\n");
    let _ = app.on_message(crate::msg::Msg::CommandFinished(Box::new(finished)));
    let toast = app.toasts.back().unwrap();
    assert_eq!(toast.tone, Tone::Success);
    assert_eq!(
        toast.text,
        "echo done: hello from b9s · second (alt+u: all of it)"
    );
    // The whole output, on demand: the runs, then the run.
    let _ = app.on_event(&alt('u'));
    let Some(Modal::Choice(runs)) = &app.modal else {
        panic!("the runs");
    };
    assert_eq!(runs.items.len(), 1);
    assert!(runs.items[0].1.ends_with("done"), "{:?}", runs.items);
    let _ = app.on_event(&crate::tests::key(bmux_keyboard::KeyCode::Enter));
    let Some(Modal::Text { title, lines, .. }) = &app.modal else {
        panic!("the output");
    };
    assert_eq!(title, "echo · done");
    assert_eq!(
        lines[lines.len() - 3..],
        ["hello from b9s", "second", "third"]
    );
    assert!(lines[0].starts_with("$ sh -c"), "{lines:?}");
    // A failing command says so.
    let failing = CommandRun {
        argv: vec!["sh".into(), "-c".into(), "echo nope >&2; exit 3".into()],
        ..run
    };
    let finished = run_captured(&failing);
    let _ = app.on_message(crate::msg::Msg::CommandFinished(Box::new(finished)));
    let toast = app.toasts.back().unwrap();
    assert_eq!(toast.tone, Tone::Error);
    assert_eq!(toast.text, "echo exited 3: nope");
    // A program that does not exist.
    let missing = CommandRun {
        argv: vec!["b9s-no-such-program".into()],
        ..failing
    };
    let finished = run_captured(&missing);
    assert!(finished.error.is_some());
}

#[test]
fn commands_are_in_the_palette_help_and_menus() {
    let mut app = live("staging");
    on_web(&mut app);
    let items = crate::commands::palette_items(&app, "kubectl");
    assert!(
        items.iter().any(|i| i.label == "Describe it with kubectl"
            && i.hint == "your command · describe"
            && i.key.as_deref() == Some("^T")
            && matches!(i.target, PaletteTarget::Command(Action::User(_)))),
        "{:?}",
        items.iter().map(|i| &i.label).collect::<Vec<_>>()
    );
    let help = crate::view::modals::help_lines(&app.keymap);
    let section = help
        .iter()
        .position(|l| {
            matches!(l, crate::view::modals::HelpLine::Section(s)
                if *s == crate::view::modals::YOUR_COMMANDS)
        })
        .expect("a section");
    assert!(matches!(
        &help[section + 1],
        crate::view::modals::HelpLine::Row(keys, what)
            if keys == "^T" && what == "Describe it with kubectl (describe)"
    ));
    // Right-click on the table: the commands for the row's kind.
    let _ = screen(&mut app, 120, 36);
    let _ = app.open_context_menu_here();
    let Some(Modal::Context(menu)) = &app.modal else {
        panic!("a menu");
    };
    let labels: Vec<&str> = menu.items.iter().map(|i| i.label.as_str()).collect();
    assert!(labels.contains(&"▸ Describe it with kubectl"), "{labels:?}");
    assert!(!labels.iter().any(|l| l.contains("rollout")), "{labels:?}");
}

#[test]
fn broken_commands_are_not_offered() {
    let app = live_with(Launch {
        config: config_with(vec![
            ("typo", command(&["kubectl", "get", "{nmae}"])),
            ("empty", command(&[])),
        ]),
        ..launch("staging")
    });
    assert_eq!(app.user_commands_here(), Vec::<Action>::new());
}
