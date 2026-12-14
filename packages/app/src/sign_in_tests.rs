//! Signing in again: the question once per expiry, the badge, `auto` and `never`, the
//! sign-in on a real local terminal (fake commands only: `sh`, never the AWS CLI), and
//! the warning before an SSO session expires (fixture AWS files under a temp home).

use std::time::{Duration, Instant};

use b9s_config::{SignInSettings, SignInWhen};
use b9s_kube::SignInRequired;
use b9s_kube::aws_sso::AwsFiles;
use b9s_kube::models::Timestamp;
use b9s_test_support::TempDir;
use bmux_keyboard::KeyCode;

use crate::cluster::{ConnectError, Reach};
use crate::local_pty::LocalTerminal;
use crate::msg::Msg;
use crate::shell::{SessionSource, SessionState};
use crate::snapshots::check;
use crate::source::{Feed, FeedStatus, FeedUpdate};
use crate::state::{App, Focus, Launch, Modal};
use crate::streams::ShellEvent;
use crate::tests::{alt, ch, key, launch, screen, test_config};

const W: u16 = 120;
const H: u16 = 36;

/// What the auth layer reports when the AWS CLI's SSO session has expired.
fn expired(command: &[&str]) -> SignInRequired {
    SignInRequired {
        message: "exec plugin `aws` failed (exit status: 255): Error when retrieving token from \
                  sso: Token has expired and refresh failed (the AWS sign-in has expired)"
            .to_owned(),
        command: command.iter().map(|a| (*a).to_owned()).collect(),
        profile: Some("shop-dev".to_owned()),
        env: vec![("AWS_PROFILE".to_owned(), "shop-dev".to_owned())],
    }
}

fn aws_login() -> SignInRequired {
    expired(&["aws", "sso", "login", "--profile", "shop-dev"])
}

/// An app on `context` with these sign-in settings.
fn app_with(context: &str, sign_in: SignInSettings) -> App {
    let mut config = test_config();
    config.sign_in = sign_in;
    let mut app = App::new(Launch {
        config,
        ..launch(context)
    });
    app.assistant.status = crate::assistant::Status::Off("frames".to_owned());
    app.clock = Some(crate::fixtures::now());
    app
}

fn when(when: SignInWhen) -> SignInSettings {
    SignInSettings {
        when: Some(when),
        ..SignInSettings::default()
    }
}

/// Connecting failed because the sign-in expired.
fn connect_expired(app: &mut App, sign_in: &SignInRequired) {
    let _ = app.connect();
    let generation = app.cluster.generation;
    let error = b9s_kube::Error::Auth(b9s_kube::auth::AuthError::SignInRequired(Box::new(
        sign_in.clone(),
    )));
    let explained: ConnectError = crate::cluster::explain(&error);
    assert_eq!(explained.sign_in.as_ref(), Some(sign_in));
    let _ = app.on_message(Msg::Connected {
        generation,
        contexts: Vec::new(),
        result: Err(explained),
    });
}

/// A live feed failing because the sign-in expired.
fn feed_expired(app: &mut App, feed: Feed, sign_in: &SignInRequired) {
    let identity = app.feeds.get(&feed).cloned().expect("feed subscribed");
    let error = format!(
        "{}; sign in again with `{}`",
        sign_in.message,
        sign_in.command_line()
    );
    let _ = app.on_message(Msg::Feed(Box::new(FeedUpdate {
        feed,
        identity,
        status: FeedStatus::Reconnecting(error),
        snapshot: None,
        at: app.now(),
        sign_in: Some(sign_in.clone()),
    })));
}

fn press(app: &mut App, event: &bmux_tui::event::Event) {
    let _ = app.on_event(event);
}

fn sign_in_session(app: &App) -> Option<u64> {
    app.shell
        .as_ref()?
        .sessions
        .iter()
        .find_map(|s| match s.source {
            SessionSource::SignIn(_) => Some(s.id),
            _ => None,
        })
}

#[test]
fn a_connect_failure_asks_once_and_esc_leaves_the_badge() {
    let mut app = app_with("staging", SignInSettings::default());
    connect_expired(&mut app, &aws_login());
    let Some(Modal::SignIn(asked)) = &app.modal else {
        panic!("asked: {:?}", app.modal);
    };
    assert_eq!(asked.command_line(), "aws sso login --profile shop-dev");
    let text = screen(&mut app, W, H);
    assert!(text.contains("Sign in again?"), "{text}");
    assert!(
        text.contains("The AWS SSO session for `shop-dev` has expired"),
        "{text}"
    );
    assert!(text.contains("aws sso login --profile shop-dev"), "{text}");
    check("sign_in_modal", &mut app);

    // Not now: the badge and the notice's button stay; nothing asks again.
    press(&mut app, &key(KeyCode::Escape));
    assert!(app.modal.is_none());
    assert!(app.cluster.sign_in.is_some());
    let _ = app.on_tick();
    assert!(app.modal.is_none(), "asked once per expiry");
    let text = screen(&mut app, W, H);
    assert!(text.contains("⚠ sign in"), "{text}");
    assert!(text.contains("Can't reach staging"), "{text}");
    check("sign_in_connect_error", &mut app);

    // The badge and the notice's button are clickable; W asks again.
    let regions = app.regions.borrow().keys.clone();
    assert!(
        regions
            .iter()
            .filter(|(a, _)| *a == crate::keymap::Action::SignIn)
            .count()
            >= 2,
        "the badge and the button: {regions:?}"
    );
    press(&mut app, &ch('W'));
    assert!(matches!(app.modal, Some(Modal::SignIn(_))));
}

#[test]
fn several_failing_feeds_ask_once() {
    let mut app = app_with("staging", SignInSettings::default());
    crate::fixtures::live(&mut app);
    feed_expired(&mut app, Feed::Table, &aws_login());
    assert!(matches!(app.modal, Some(Modal::SignIn(_))));
    press(&mut app, &key(KeyCode::Escape));
    feed_expired(&mut app, Feed::Namespaces, &aws_login());
    feed_expired(&mut app, Feed::Table, &aws_login());
    let _ = app.on_tick();
    assert!(app.modal.is_none(), "one question per expiry");
    let text = screen(&mut app, W, H);
    assert!(text.contains("⚠ sign in"), "{text}");
    check("sign_in_badge", &mut app);
}

#[test]
fn a_question_waits_for_another_modal() {
    let mut app = app_with("staging", SignInSettings::default());
    crate::fixtures::live(&mut app);
    press(&mut app, &ch('?'));
    assert!(matches!(app.modal, Some(Modal::Help { .. })));
    feed_expired(&mut app, Feed::Table, &aws_login());
    assert!(matches!(app.modal, Some(Modal::Help { .. })), "not stomped");
    press(&mut app, &key(KeyCode::Escape));
    let _ = app.on_tick();
    assert!(matches!(app.modal, Some(Modal::SignIn(_))));
}

#[test]
fn never_only_says_how() {
    let mut app = app_with("staging", when(SignInWhen::Never));
    connect_expired(&mut app, &aws_login());
    assert!(app.modal.is_none());
    assert!(app.cluster.sign_in.is_none());
    let text = screen(&mut app, 140, H);
    assert!(text.contains("aws sso login --profile shop-dev"), "{text}");
    assert!(!text.contains("⚠ sign in"), "{text}");
}

#[test]
fn auto_starts_signing_in_once() {
    let mut app = app_with("staging", when(SignInWhen::Auto));
    crate::fixtures::live(&mut app);
    feed_expired(&mut app, Feed::Table, &aws_login());
    assert!(app.modal.is_none());
    let id = sign_in_session(&app).expect("signing in");
    assert_eq!(app.cluster.sign_in.as_ref().unwrap().running, Some(id));
    assert_eq!(app.focus, Focus::Shell);
    feed_expired(&mut app, Feed::Table, &aws_login());
    assert_eq!(app.shell.as_ref().unwrap().sessions.len(), 1, "once");
    let session = &app.shell.as_ref().unwrap().sessions[0];
    let SessionSource::SignIn(run) = &session.source else {
        panic!("a sign-in");
    };
    assert_eq!(
        run.env,
        vec![("AWS_PROFILE".to_owned(), "shop-dev".to_owned())]
    );
    assert_eq!(
        session.label(),
        "⟲ sign in · staging · aws sso login --profile shop-dev"
    );
}

#[test]
fn protected_and_read_only_contexts_sign_in_without_a_typed_name() {
    let mut app = app_with("prod", SignInSettings::default());
    app.read_only_flag = true;
    connect_expired(&mut app, &aws_login());
    press(&mut app, &key(KeyCode::Enter));
    assert!(app.modal.is_none(), "no typed confirmation");
    assert!(sign_in_session(&app).is_some());
}

#[test]
fn always_signs_in_and_says_how_not_to_be_asked() {
    let mut app = app_with("staging", SignInSettings::default());
    connect_expired(&mut app, &aws_login());
    press(&mut app, &alt('a'));
    assert!(sign_in_session(&app).is_some());
    assert!(
        app.toasts
            .iter()
            .any(|t| t.text.contains("when = \"auto\"")
                && t.text.contains("[context.staging.sign_in]")),
        "{:?}",
        app.toasts
    );
    assert_eq!(app.config.sign_in.when, None, "nothing written");
}

/// Start the sign-in session's program on a real local terminal, as its
/// subscription would.
fn spawn(app: &mut App, id: u64) -> LocalTerminal {
    let _ = screen(app, W, H);
    let _ = app.on_tick();
    let session = app
        .shell
        .as_ref()
        .and_then(|p| p.sessions.iter().find(|s| s.id == id))
        .expect("the session");
    let SessionSource::SignIn(run) = &session.source else {
        panic!("not a sign-in");
    };
    let (io, terminal) =
        crate::local_pty::spawn(&run.argv, &run.env, session.terminal.size()).expect("spawned");
    let _ = app.on_message(Msg::Shell {
        session: id,
        event: ShellEvent::Opened(io),
    });
    terminal
}

fn pump(app: &mut App, id: u64, terminal: &mut LocalTerminal, done: impl Fn(&App) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done(app) {
        assert!(Instant::now() < deadline, "timed out");
        for event in terminal.next_events(Duration::from_millis(50)) {
            let _ = app.on_message(Msg::Shell { session: id, event });
        }
    }
}

fn state(app: &App, id: u64) -> Option<SessionState> {
    app.shell
        .as_ref()?
        .sessions
        .iter()
        .find(|s| s.id == id)
        .map(|s| s.state.clone())
}

fn shows(app: &App, id: u64, text: &str) -> bool {
    app.shell
        .as_ref()
        .and_then(|p| p.sessions.iter().find(|s| s.id == id))
        .is_some_and(|s| s.terminal.text().contains(text))
}

#[test]
fn signing_in_in_a_pane_reconnects() {
    // A fake sign-in: shows a code, waits for enter, succeeds.
    let script = "echo \"Open https://example.com/device and enter the code: ABCD-EFGH\"; \
                  echo \"profile $AWS_PROFILE\"; read x; exit 0";
    let mut app = app_with(
        "staging",
        SignInSettings {
            command: Some(vec!["sh".into(), "-c".into(), script.into()]),
            ..SignInSettings::default()
        },
    );
    crate::fixtures::live(&mut app);
    feed_expired(&mut app, Feed::Table, &aws_login());
    let Some(Modal::SignIn(asked)) = &app.modal else {
        panic!("asked");
    };
    assert_eq!(asked.command[0], "sh", "the configured command");
    press(&mut app, &key(KeyCode::Enter));
    let id = sign_in_session(&app).expect("signing in");
    let mut terminal = spawn(&mut app, id);
    pump(&mut app, id, &mut terminal, |app| {
        shows(app, id, "profile shop-dev")
    });
    assert!(shows(&app, id, "ABCD-EFGH"), "the code is visible");
    assert!(app.sign_in_badge().unwrap().0.contains("signing in"));
    check("sign_in_pane", &mut app);

    // enter reaches the program; it exits 0: signed in, the feeds restart.
    press(&mut app, &key(KeyCode::Enter));
    pump(&mut app, id, &mut terminal, |app| {
        matches!(state(app, id), Some(SessionState::Exited { .. }))
    });
    assert!(app.cluster.sign_in.is_none());
    assert!(app.sign_in_badge().is_none());
    assert!(
        app.toasts.iter().any(|t| t.text == "Signed in to staging"),
        "{:?}",
        app.toasts
    );
    assert_eq!(app.cluster.reach, Reach::Live);
    assert_eq!(
        app.resources.status,
        Some(FeedStatus::Listing),
        "the table is listed again"
    );
    // The tab closes after a moment (unless it is being scrolled).
    let _ = app.on_message(Msg::SignInPaneDone { session: id });
    assert!(sign_in_session(&app).is_none());
}

#[test]
fn a_failed_sign_in_keeps_the_badge() {
    let mut app = app_with(
        "staging",
        SignInSettings {
            command: Some(vec!["sh".into(), "-c".into(), "echo denied; exit 3".into()]),
            ..SignInSettings::default()
        },
    );
    connect_expired(&mut app, &aws_login());
    press(&mut app, &key(KeyCode::Enter));
    let id = sign_in_session(&app).expect("signing in");
    let mut terminal = spawn(&mut app, id);
    pump(&mut app, id, &mut terminal, |app| {
        matches!(state(app, id), Some(SessionState::Exited { .. }))
    });
    let needed = app.cluster.sign_in.as_ref().expect("still needed");
    assert_eq!(needed.running, None);
    assert_eq!(app.sign_in_badge().unwrap().0, "⚠ sign in");
    assert!(app.toasts.iter().any(|t| t.text.contains("exited with 3")));
    let session = &app.shell.as_ref().unwrap().sessions[0];
    let footer = app.session_footer(session).unwrap().0;
    assert!(footer.contains("to sign in again"), "{footer}");
    // The tab stays.
    let _ = app.on_message(Msg::SignInPaneDone { session: id });
    assert!(sign_in_session(&app).is_some());
}

/// A client whose user signs in with `aws eks get-token` as profile `shop-dev`.
fn aws_client(context: &str) -> b9s_kube::Client {
    let config = b9s_kube::Kubeconfig::from_yaml(
        &format!(
            "apiVersion: v1
kind: Config
clusters:
- name: example
  cluster:
    server: https://example.com
contexts:
- name: {context}
  context:
    cluster: example
    user: example
users:
- name: example
  user:
    exec:
      apiVersion: client.authentication.k8s.io/v1beta1
      command: aws
      args: [eks, get-token, --cluster-name, web]
      env:
      - name: AWS_PROFILE
        value: shop-dev
"
        ),
        None,
    )
    .expect("kubeconfig");
    b9s_kube::Client::from_kubeconfig(&config, context).expect("client")
}

/// Fixture AWS files under a temp home: `shop-dev` signs in through the sso-session
/// `shop`, whose cached token expires at `expires_at` (with a refresh token or not).
fn aws_home(expires_at: Timestamp, refresh: bool) -> (TempDir, AwsFiles) {
    let dir = TempDir::new();
    let files = AwsFiles::under_home(dir.path());
    std::fs::create_dir_all(&files.cache_dir).unwrap();
    std::fs::write(
        &files.config,
        "[profile shop-dev]\nsso_session = shop\n\n[sso-session shop]\nsso_start_url = https://example.com/start\n",
    )
    .unwrap();
    let refresh = if refresh {
        r#","refreshToken":"hunter2-refresh""#
    } else {
        ""
    };
    std::fs::write(
        files
            .cache_dir
            .join(format!("{}.json", b9s_kube::models::sha1::hex(b"shop"))),
        format!(
            r#"{{"accessToken":"hunter2","expiresAt":"{}"{refresh}}}"#,
            expires_at.to_rfc3339()
        ),
    )
    .unwrap();
    (dir, files)
}

/// Live on an AWS context, the SSO expiry read from `files`.
fn live_aws(app: &mut App, files: &AwsFiles) {
    let _ = app.connect();
    let generation = app.cluster.generation;
    let _ = app.on_message(Msg::Connected {
        generation,
        contexts: Vec::new(),
        result: Ok(Box::new(crate::cluster::Connected {
            client: aws_client("staging"),
            version: "v1.31.2".to_owned(),
            resources: crate::fixtures::discovery(),
        })),
    });
    crate::fixtures::feed(
        app,
        Feed::Table,
        crate::source::Snapshot::Table(crate::fixtures::pods()),
    );
    app.aws_files = Some(files.clone());
    let exec = app
        .cluster
        .client
        .as_ref()
        .unwrap()
        .exec_config()
        .unwrap()
        .clone();
    let expiry = b9s_kube::aws_sso::plugin_expiry_with(&exec, files, None);
    let _ = app.on_message(Msg::SsoExpiry {
        generation,
        expiry: expiry.map(Box::new),
    });
}

#[test]
fn warns_before_the_sso_session_expires() {
    let now = crate::fixtures::now();
    let (_home, files) = aws_home(Timestamp::from_unix(now.unix_seconds() + 12 * 60), false);
    let mut app = app_with("staging", SignInSettings::default());
    live_aws(&mut app, &files);
    let sso = app.cluster.sso.as_ref().expect("read");
    assert!(!format!("{sso:?}").contains("hunter2"));
    assert_eq!(app.sign_in_badge().unwrap().0, "⚠ SSO expires in 12m");
    assert!(app.modal.is_none(), "only a warning");
    check("sso_expiring", &mut app);
    // A click asks.
    press(&mut app, &ch('W'));
    let Some(Modal::SignIn(asked)) = &app.modal else {
        panic!("asked");
    };
    assert_eq!(asked.command_line(), "aws sso login --profile shop-dev");

    // Outside warn_before: nothing.
    let mut app = app_with(
        "staging",
        SignInSettings {
            warn_before: Some("5m".into()),
            ..SignInSettings::default()
        },
    );
    live_aws(&mut app, &files);
    assert_eq!(app.sign_in_badge(), None);
}

#[test]
fn past_the_expiry_signing_in_is_needed_before_the_plugin_fails() {
    let now = crate::fixtures::now();
    let (_home, files) = aws_home(Timestamp::from_unix(now.unix_seconds() - 60), false);
    let mut app = app_with("staging", SignInSettings::default());
    live_aws(&mut app, &files);
    assert!(app.cluster.sign_in.is_some());
    assert!(matches!(app.modal, Some(Modal::SignIn(_))));
}

#[test]
fn sessions_that_renew_themselves_show_nothing() {
    let now = crate::fixtures::now();
    let (_home, files) = aws_home(Timestamp::from_unix(now.unix_seconds() - 60), true);
    let mut app = app_with("staging", SignInSettings::default());
    live_aws(&mut app, &files);
    assert!(app.cluster.sso.as_ref().unwrap().refreshes);
    assert_eq!(app.sign_in_badge(), None);
    assert!(app.cluster.sign_in.is_none());
}
