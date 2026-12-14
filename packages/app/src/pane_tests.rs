//! Terminal panes: your commands with `mode = "pane"` on real local
//! pseudo-terminals (local programs only: `sh`, `printf`, `stty`, `seq`),
//! their exit status and reruns, resizing, scrollback and search (in a pod
//! shell as well, through the fake exec input), and background runs.

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use b9s_config::{CommandMode, UserCommand};
use bmux_keyboard::{KeyCode, KeyStroke, Modifiers};
use bmux_tui::event::Event;

use crate::keymap::Action;
use crate::local_pty::LocalTerminal;
use crate::msg::Msg;
use crate::shell::{SessionSource, SessionState, ShellSession};
use crate::snapshots::check;
use crate::state::{App, Focus, Launch, Modal};
use crate::streams::ShellEvent;
use crate::tests::{alt, ch, key, launch, screen, test_config};
use crate::usercmd::{CommandRun, Finished, run_captured};

const W: u16 = 120;
const H: u16 = 36;

fn pane(argv: &[&str], confirm: Option<bool>) -> UserCommand {
    UserCommand {
        command: argv.iter().map(|a| (*a).to_owned()).collect(),
        mode: CommandMode::Pane,
        confirm,
        description: String::new(),
        ..UserCommand::default()
    }
}

/// A live app on `context` with these commands.
fn live_with(context: &str, commands: Vec<(&str, UserCommand)>) -> App {
    let mut config = test_config();
    for (name, command) in commands {
        config.commands.insert(name.to_owned(), command);
    }
    let mut app = App::new(Launch {
        config,
        ..launch(context)
    });
    app.assistant.status = crate::assistant::Status::Off("frames".to_owned());
    crate::fixtures::live(&mut app);
    let _ = screen(&mut app, W, H);
    app
}

fn action(app: &App, name: &str) -> Action {
    app.keymap
        .user_actions()
        .iter()
        .find(|u| u.name == name)
        .map(|u| u.action)
        .expect("a command")
}

fn press(app: &mut App, event: &Event) {
    let _ = app.on_event(event);
}

fn typed(app: &mut App, text: &str) {
    for c in text.chars() {
        press(app, &ch(c));
    }
}

fn shift_pageup() -> Event {
    Event::Key(KeyStroke {
        key: KeyCode::PageUp,
        modifiers: Modifiers {
            shift: true,
            ..Modifiers::NONE
        },
    })
}

fn session(app: &App, id: u64) -> &ShellSession {
    app.shell
        .as_ref()
        .and_then(|p| p.sessions.iter().find(|s| s.id == id))
        .expect("the session")
}

fn newest(app: &App) -> u64 {
    app.shell
        .as_ref()
        .and_then(|p| p.newest())
        .expect("a session")
        .id
}

/// Run command `name`, saying yes when it asks: the new session's id.
fn start(app: &mut App, name: &str) -> u64 {
    let _ = app.dispatch_action(action(app, name));
    if matches!(app.modal, Some(Modal::Confirm(_))) {
        press(app, &ch('y'));
    }
    newest(app)
}

/// Lay the pane out (the terminal takes its size), then start session
/// `id`'s program on a real local terminal, as its subscription would.
fn spawn(app: &mut App, id: u64) -> LocalTerminal {
    let _ = screen(app, W, H);
    let _ = app.on_tick();
    let session = session(app, id);
    let SessionSource::Command(run) = &session.source else {
        panic!("not a command");
    };
    let (io, terminal) =
        crate::local_pty::spawn(&run.argv, &run.env, session.terminal.size()).expect("spawned");
    let _ = app.on_message(Msg::Shell {
        session: id,
        event: ShellEvent::Opened(io),
    });
    terminal
}

/// Feed the terminal's events to the app until `done` (10 s at most).
fn pump(app: &mut App, id: u64, terminal: &mut LocalTerminal, done: impl Fn(&App) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done(app) {
        assert!(
            Instant::now() < deadline,
            "timed out; the terminal shows:\n{}",
            session(app, id).terminal.text()
        );
        for event in terminal.next_events(Duration::from_millis(50)) {
            let _ = app.on_message(Msg::Shell { session: id, event });
        }
        assert!(
            !terminal.ended() || done(app),
            "it ended first:\n{}",
            session(app, id).terminal.text()
        );
    }
}

fn shows(app: &App, id: u64, text: &str) -> bool {
    session(app, id).terminal.text().contains(text)
}

fn exited(app: &App, id: u64) -> bool {
    matches!(session(app, id).state, SessionState::Exited { .. })
}

#[test]
fn pane_commands_run_on_a_local_terminal_and_keep_the_screen_when_they_exit() {
    let script = "printf 'deploy/web: 3/3 ready\\n'; \
                  printf '\\033[32mok\\033[0m rollout complete in %s/%s\\n' \"$B9S_CONTEXT\" \"$B9S_NAMESPACE\"; \
                  test -n \"$KUBECONFIG\" && echo kubeconfig set; \
                  printf 'press enter: '; read x; exit 3";
    let mut app = live_with(
        "staging",
        vec![("rollout", pane(&["sh", "-c", script], None))],
    );
    let id = start(&mut app, "rollout");
    // In the Shell pane, with the keyboard, before it has even started.
    assert_eq!(app.focus, Focus::Shell);
    assert_eq!(app.popped_sessions().len(), 1);
    let mut terminal = spawn(&mut app, id);
    pump(&mut app, id, &mut terminal, |app| {
        shows(app, id, "press enter")
    });
    assert!(shows(&app, id, "ok rollout complete in staging/shop"));
    assert!(shows(&app, id, "kubeconfig set"), "KUBECONFIG is set");
    assert!(app.shell_has_keys(), "keys go to the program");
    check("pane_command_running", &mut app);
    // `enter` reaches the program (no shell between: `read` gets it).
    press(&mut app, &key(KeyCode::Enter));
    pump(&mut app, id, &mut terminal, |app| exited(app, id));
    assert_eq!(
        session(&app, id).state,
        SessionState::Exited {
            code: Some(3),
            message: String::new()
        }
    );
    assert!(!app.shell_has_keys());
    let footer = app.session_footer(session(&app, id)).unwrap().0;
    assert!(
        footer.starts_with("exited (code 3) — ") && footer.contains("to run it again"),
        "{footer}"
    );
    // The screen stays.
    assert!(shows(&app, id, "deploy/web: 3/3 ready"));
    check("pane_command_exited", &mut app);
}

#[test]
fn rerunning_asks_again_and_takes_over_the_tab() {
    let mut app = live_with(
        "prod",
        vec![("hello", pane(&["sh", "-c", "echo hello"], None))],
    );
    // A protected context: the name typed, the first time…
    let _ = app.dispatch_action(action(&app, "hello"));
    let Some(Modal::Confirm(confirm)) = &app.modal else {
        panic!("a confirmation");
    };
    assert!(confirm.typed.is_some());
    typed(&mut app, "prod");
    press(&mut app, &key(KeyCode::Enter));
    let first = newest(&app);
    let mut terminal = spawn(&mut app, first);
    pump(&mut app, first, &mut terminal, |app| exited(app, first));
    assert!(shows(&app, first, "hello"));
    // …and again for `enter` (rerun).
    press(&mut app, &key(KeyCode::Enter));
    let Some(Modal::Confirm(confirm)) = &app.modal else {
        panic!("asked again");
    };
    assert!(confirm.typed.is_some(), "typed again");
    // Declined: the old screen stays.
    press(&mut app, &key(KeyCode::Escape));
    assert!(app.modal.is_none());
    assert_eq!(newest(&app), first);
    press(&mut app, &key(KeyCode::Enter));
    typed(&mut app, "prod");
    let update = app.on_event(&key(KeyCode::Enter));
    let second = newest(&app);
    assert_ne!(second, first);
    let pane = app.shell.as_ref().unwrap();
    assert_eq!(pane.sessions.len(), 1, "in the same tab");
    assert!(matches!(pane.sessions[0].state, SessionState::Connecting));
    assert!(
        update
            .is_some_and(|u| !u.subscriptions.is_empty() && !u.cancelled_subscriptions.is_empty()),
        "started, and the old one stopped"
    );
    // Closing removes it.
    let mut terminal = spawn(&mut app, second);
    pump(&mut app, second, &mut terminal, |app| exited(app, second));
    press(&mut app, &key(KeyCode::Escape));
    assert!(app.shell.is_none());
    assert_ne!(app.focus, Focus::Shell);
}

#[test]
fn read_only_runs_only_pane_commands_that_do_not_ask() {
    let mut config = test_config();
    config
        .commands
        .insert("asks".to_owned(), pane(&["true"], None));
    config
        .commands
        .insert("safe".to_owned(), pane(&["true"], Some(false)));
    let mut app = App::new(Launch {
        config,
        read_only: true,
        ..launch("staging")
    });
    crate::fixtures::live(&mut app);
    let _ = app.dispatch_action(action(&app, "asks"));
    assert!(app.shell.is_none(), "refused");
    let _ = app.dispatch_action(action(&app, "safe"));
    assert!(app.shell.is_some(), "declared safe: it runs");
}

#[test]
fn typing_and_resizing_reach_the_local_terminal() {
    let script = "stty size; read x; echo \"got $x\"; stty size";
    let mut app = live_with(
        "staging",
        vec![("size", pane(&["sh", "-c", script], Some(false)))],
    );
    let id = start(&mut app, "size");
    let mut terminal = spawn(&mut app, id);
    let (cols, rows) = session(&app, id).terminal.size();
    let first = format!("{rows} {cols}");
    pump(&mut app, id, &mut terminal, |app| shows(app, id, &first));
    // A narrower window: the pane, its terminal and the program's follow.
    let _ = screen(&mut app, 100, 30);
    let _ = app.on_tick();
    let (cols2, rows2) = session(&app, id).terminal.size();
    assert_ne!((cols2, rows2), (cols, rows));
    assert_eq!(session(&app, id).remote_size, Some((cols2, rows2)));
    typed(&mut app, "hi");
    press(&mut app, &key(KeyCode::Enter));
    pump(&mut app, id, &mut terminal, |app| exited(app, id));
    assert!(shows(&app, id, "got hi"));
    assert!(shows(&app, id, &format!("{rows2} {cols2}")), "the new size");
}

#[test]
fn scrollback_scrolls_searches_and_is_bounded() {
    let script = "for i in $(seq 1 200); do echo line $i; done; echo needle-here; \
                  for i in $(seq 1 60); do echo after $i; done";
    let mut app = live_with(
        "staging",
        vec![("lines", pane(&["sh", "-c", script], Some(false)))],
    );
    app.config.ui.shell_scrollback = 150;
    let id = start(&mut app, "lines");
    let mut terminal = spawn(&mut app, id);
    pump(&mut app, id, &mut terminal, |app| exited(app, id));
    let s = session(&app, id);
    let kept = s.content_rows() - s.view_rows();
    assert!(kept <= 150, "history bounded: {kept}");
    assert!(!shows(&app, id, "line 10\n"), "the oldest rows are gone");
    // Scroll mode.
    press(&mut app, &shift_pageup());
    assert!(app.shell_scrolling());
    let bottom = session(&app, id).first_row();
    press(&mut app, &key(KeyCode::PageUp));
    assert_eq!(
        session(&app, id).first_row(),
        bottom - session(&app, id).view_rows()
    );
    // Search: the newest match on or above the view is shown.
    press(&mut app, &ch('/'));
    assert!(matches!(app.modal, Some(Modal::Prompt { .. })));
    typed(&mut app, "needle");
    press(&mut app, &key(KeyCode::Enter));
    let s = session(&app, id);
    let scroll = s.scrollback.as_ref().unwrap();
    assert_eq!(scroll.matches.len(), 1);
    assert_eq!(scroll.current, Some(0));
    let row = scroll.matches[0].row;
    assert!(row >= s.first_row() && row < s.first_row() + s.view_rows());
    let frame = screen(&mut app, W, H);
    assert!(frame.contains("needle-here"), "{frame}");
    assert!(frame.contains("match 1 of 1"), "{frame}");
    // Many matches: n goes down, N up, both wrap.
    press(&mut app, &ch('/'));
    for _ in 0.."needle".len() {
        press(&mut app, &key(KeyCode::Backspace));
    }
    typed(&mut app, "after 5");
    press(&mut app, &key(KeyCode::Enter));
    let matches = |app: &App| {
        session(app, id)
            .scrollback
            .as_ref()
            .map(|s| (s.current, s.matches.len()))
            .unwrap()
    };
    // `after 5` and `after 50`–`after 59`: the first is on view.
    assert_eq!(matches(&app), (Some(0), 11));
    press(&mut app, &ch('n'));
    assert_eq!(matches(&app), (Some(1), 11));
    press(&mut app, &ch('N'));
    press(&mut app, &ch('N'));
    assert_eq!(matches(&app), (Some(10), 11), "wraps");
    // Back to the live screen.
    press(&mut app, &ch('q'));
    assert!(!app.shell_scrolling());
    assert!(session(&app, id).scrollback.is_none());
}

#[test]
fn a_pod_shell_scrolls_and_searches_its_history() {
    let mut app = crate::tests::app("staging");
    crate::stream_tests::on_web_pod(&mut app);
    let io = crate::stream_tests::open_shell(&mut app);
    let _ = screen(&mut app, W, H);
    let _ = app.on_tick();
    let id = crate::stream_tests::session_id(&app);
    let mut output = String::new();
    for i in 1..=80 {
        let _ = write!(output, "GET /api/cart/{i} 200 {}ms\r\n", i % 17);
    }
    output.push_str("GET /api/checkout 500 timeout\r\n");
    for i in 1..=30 {
        let _ = write!(output, "GET /health 200 {i}ms\r\n");
    }
    output.push_str("root@web-7d9f-abcde:/app# ");
    let _ = app.on_message(Msg::Shell {
        session: id,
        event: ShellEvent::Output(output.into_bytes()),
    });
    let _ = io.take();
    press(&mut app, &shift_pageup());
    assert!(app.shell_scrolling());
    assert!(io.take().is_empty(), "scroll mode keys stay in b9s");
    press(&mut app, &ch('/'));
    typed(&mut app, "checkout");
    press(&mut app, &key(KeyCode::Enter));
    check("shell_scroll_search", &mut app);
    // `y` copies the rows on screen (the clipboard may be missing here).
    let text = session(&app, id).visible_text();
    assert!(text.contains("GET /api/checkout 500 timeout"), "{text}");
    press(&mut app, &key(KeyCode::Escape));
    assert!(!app.shell_scrolling());
    // Typing goes to the shell again.
    press(&mut app, &ch('l'));
    assert_eq!(io.take(), vec!["write l"]);
}

#[test]
fn background_runs_keep_their_output_bounded_and_interleaved() {
    let run = CommandRun {
        name: "seq".to_owned(),
        description: String::new(),
        argv: vec!["sh".into(), "-c".into(), "seq 1 6000".into()],
        env: Vec::new(),
        mode: CommandMode::Background,
        asks: false,
        targets: Vec::new(),
        rerun_of: None,
    };
    let finished = run_captured(&run);
    assert_eq!(finished.code, Some(0));
    assert_eq!(finished.dropped, 1000);
    assert_eq!(finished.output.lines().count(), crate::usercmd::MAX_LINES);
    assert_eq!(finished.output.lines().next(), Some("1001"));
    let mixed = run_captured(&CommandRun {
        argv: vec![
            "sh".into(),
            "-c".into(),
            "echo out; echo err >&2; printf '\\033[31mred\\033[0m\\n'".into(),
        ],
        ..run
    });
    assert_eq!(mixed.output, "out\nerr\n\u{1b}[31mred\u{1b}[0m\n");
    // The run is kept; the pager shows its colors as colors.
    let mut app = crate::tests::app("staging");
    let _ = app.on_message(Msg::CommandFinished(Box::new(mixed)));
    let _ = app.on_event(&alt('u'));
    press(&mut app, &key(KeyCode::Enter));
    let frame = screen(&mut app, W, H);
    // The output's line (the argv above it spells the escape out).
    assert!(
        frame
            .lines()
            .any(|l| l.contains("│ red ") && !l.contains('\u{1b}')),
        "{frame}"
    );
}

#[test]
fn snapshot_command_runs() {
    let mut app = crate::tests::app("staging");
    crate::fixtures::live(&mut app);
    let now = crate::fixtures::now();
    let at = |ago: i64| b9s_kube::models::Timestamp::from_unix(now.unix_seconds() - ago);
    let runs = [
        (
            "top-pod",
            vec!["kubectl", "top", "pod", "web-7d9f-abcde", "-n", "shop"],
            vec!["shop/pod/web-7d9f-abcde"],
            Some(0),
            "NAME             CPU(cores)   MEMORY(bytes)\nweb-7d9f-abcde   3m           41Mi\n",
            at(600),
            Duration::from_millis(1400),
        ),
        (
            "rollout",
            vec!["kubectl", "rollout", "status", "deployments.apps/web"],
            vec!["shop/deployment/web", "shop/deployment/api"],
            Some(1),
            "error: deployment \"web\" exceeded its progress deadline\n",
            at(240),
            Duration::from_secs(605),
        ),
        (
            "echo",
            vec!["sh", "-c", "echo hello from b9s"],
            vec![],
            Some(0),
            "hello from b9s\n",
            at(30),
            Duration::from_millis(20),
        ),
    ];
    for (name, argv, targets, code, output, started, took) in runs {
        let _ = app.on_message(Msg::CommandFinished(Box::new(Finished {
            name: name.to_owned(),
            foreground: false,
            code,
            output: output.to_owned(),
            dropped: 0,
            error: None,
            argv: argv.iter().map(|a| (*a).to_owned()).collect(),
            targets: targets.iter().map(|t| (*t).to_owned()).collect(),
            started,
            took,
        })));
    }
    app.toasts.clear();
    let _ = app.on_event(&alt('u'));
    check("command_runs", &mut app);
    press(&mut app, &ch('j'));
    press(&mut app, &key(KeyCode::Enter));
    let Some(Modal::Text { title, lines, .. }) = &app.modal else {
        panic!("the run");
    };
    assert_eq!(title, "rollout · exited 1");
    assert_eq!(
        lines[..3],
        [
            "$ kubectl rollout status deployments.apps/web",
            "on shop/deployment/web, shop/deployment/api",
            "started 11:56:00 (4m ago) · took 10m 5s · exited 1",
        ]
    );
}
