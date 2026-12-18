//! Headless rendering and interaction tests (no cluster, no terminal).

use std::collections::BTreeMap;

use b9s_config::{Config, ContextSettings};
use bmux_keyboard::{KeyCode, KeyStroke, Modifiers};
use bmux_tui::event::{Event, MouseButton, MouseEvent, MouseEventKind};
use bmux_tui::geometry::Point;
use bmux_tui_components::panel_chrome::PanelShape;

use crate::keymap::Action;
use crate::panes::PaneId;
use crate::render_to_text;
use crate::state::{App, Focus, Launch, Modal, Screen};

pub fn key(code: KeyCode) -> Event {
    Event::Key(KeyStroke {
        key: code,
        modifiers: Modifiers::NONE,
    })
}

/// A key as the terminal reports it: Shift+letter is the lowercase letter
/// with Shift (bmux's canonical form).
pub fn ch(c: char) -> Event {
    if c.is_ascii_uppercase() {
        Event::Key(KeyStroke {
            key: KeyCode::Char(c.to_ascii_lowercase()),
            modifiers: Modifiers {
                shift: true,
                ..Modifiers::NONE
            },
        })
    } else {
        key(KeyCode::Char(c))
    }
}

/// Ctrl+letter.
pub fn ctrl(c: char) -> Event {
    Event::Key(KeyStroke {
        key: KeyCode::Char(c),
        modifiers: Modifiers {
            ctrl: true,
            ..Modifiers::NONE
        },
    })
}

/// Alt+letter.
pub fn alt(c: char) -> Event {
    Event::Key(KeyStroke {
        key: KeyCode::Char(c),
        modifiers: Modifiers {
            alt: true,
            ..Modifiers::NONE
        },
    })
}

/// A config with a plain `staging` context and a protected `prod` one.
pub fn test_config() -> Config {
    let mut config = Config::default();
    config.context.insert(
        "staging".to_owned(),
        ContextSettings {
            namespace: Some("shop".to_owned()),
            ..ContextSettings::default()
        },
    );
    config.context.insert(
        "prod".to_owned(),
        ContextSettings {
            protected: true,
            ..ContextSettings::default()
        },
    );
    config
}

/// What the TUI starts with for `context` (nothing saved, no appearance).
pub fn launch(context: &str) -> Launch {
    Launch {
        config: test_config(),
        context: Some(context.to_owned()),
        ..Launch::default()
    }
}

/// An app on `context`.
pub fn app(context: &str) -> App {
    let mut app = App::new(launch(context));
    // The same frames and palette with or without the assistant built in.
    app.assistant.status = crate::assistant::Status::Off("frames".to_owned());
    app
}

pub fn screen(app: &mut App, w: u16, h: u16) -> String {
    // The same frame with or without the assistant built in (its header
    // button shows only when it is on).
    if app.assistant.status == crate::assistant::Status::Idle {
        app.assistant.status = crate::assistant::Status::Off("frames".to_owned());
    }
    render_to_text(app, w, h).join("\n")
}

fn press(app: &mut App, event: &Event) {
    let _ = app.on_event(event);
}

#[test]
fn the_shell_draws_header_tabs_panes_and_hints() {
    let mut app = app("staging");
    let text = screen(&mut app, 140, 36);
    assert!(text.contains("b9s"), "{text}");
    assert!(text.contains("staging"), "{text}");
    assert!(text.contains("ns shop"), "{text}");
    assert!(text.contains("Resources"), "{text}");
    assert!(text.contains("Events"), "{text}");
    assert!(text.contains("Port forwards"), "{text}");
    assert!(text.contains("Namespaces"), "{text}");
    assert!(text.contains("Not connected to staging"), "{text}");
    assert!(text.contains("describe"), "{text}");
    assert!(text.contains("not connected"), "{text}");
}

#[test]
fn tabs_switch_by_key_and_click_and_history_goes_back() {
    let mut app = app("staging");
    press(&mut app, &ch('2'));
    assert_eq!(app.tab, Screen::Events);
    press(&mut app, &ch('3'));
    assert_eq!(app.tab, Screen::PortForwards);
    press(&mut app, &ch('['));
    assert_eq!(app.tab, Screen::Events);
    press(&mut app, &ch(']'));
    assert_eq!(app.tab, Screen::PortForwards);
    let _ = screen(&mut app, 140, 36);
    let rect = app
        .regions
        .borrow()
        .tabs
        .iter()
        .find(|(s, _)| *s == Screen::Resources)
        .map(|(_, r)| *r)
        .unwrap();
    press(
        &mut app,
        &Event::Mouse(MouseEvent::new(
            MouseEventKind::Down(MouseButton::Left),
            Point::new(rect.x + 1, rect.y),
        )),
    );
    assert_eq!(app.tab, Screen::Resources);
}

#[test]
fn quit_keys_quit() {
    let mut app = app("staging");
    assert!(app.on_event(&ch('q')).is_none());
    let mut app = self::app("staging");
    assert!(app.on_event(&ctrl('c')).is_none());
}

#[test]
fn the_palette_lists_what_works_here_and_runs_it() {
    let mut app = app("staging");
    press(&mut app, &ch(':'));
    let Some(Modal::Palette { items, .. }) = &app.modal else {
        panic!("no palette");
    };
    assert!(items.iter().any(|i| i.label == Action::Describe.label()));
    assert!(
        !items
            .iter()
            .any(|i| i.label == Action::TabResources.label()),
        "already on Resources"
    );
    for c in "events".chars() {
        press(&mut app, &ch(c));
    }
    press(&mut app, &key(KeyCode::Enter));
    assert!(app.modal.is_none());
    assert_eq!(app.tab, Screen::Events);
}

#[test]
fn typing_in_a_filter_does_not_run_global_keys() {
    let mut app = app("staging");
    press(&mut app, &ch('/'));
    assert!(app.editing());
    for c in "q2:".chars() {
        press(&mut app, &ch(c));
    }
    assert_eq!(app.resources.list.filter.value(), "q2:");
    assert_eq!(app.tab, Screen::Resources);
    press(&mut app, &key(KeyCode::Enter));
    assert!(!app.editing());
    press(&mut app, &key(KeyCode::Escape));
    assert!(app.resources.list.filter.is_empty(), "escape clears");
}

#[test]
fn panes_take_focus_and_window_keys() {
    let mut app = app("staging");
    let _ = screen(&mut app, 140, 36);
    assert_eq!(app.focused_pane(), Some(PaneId::Resources));
    press(&mut app, &key(KeyCode::Tab));
    assert_eq!(app.focus, Focus::Detail);
    press(&mut app, &key(KeyCode::Escape));
    assert_eq!(app.focus, Focus::List);
    press(&mut app, &ch('h'));
    assert_eq!(app.focus, Focus::Sidebar);
    press(&mut app, &ch('l'));
    // ctrl+w c closes the detail; the layout menu brings it back.
    press(&mut app, &key(KeyCode::Tab));
    press(&mut app, &ctrl('w'));
    press(&mut app, &ch('c'));
    let _ = screen(&mut app, 140, 36);
    assert!(app.panes.frame(PaneId::ResourceDetail).is_none());
    assert!(!app.pane_open(PaneId::ResourceDetail));
    let _ = app.layout_row(crate::panes::LayoutRow::Pane(PaneId::ResourceDetail));
    let _ = screen(&mut app, 140, 36);
    assert!(app.panes.frame(PaneId::ResourceDetail).is_some());
}

#[test]
fn rebinding_in_keys_changes_dispatch_and_hints() {
    let mut config = test_config();
    config.keys = toml::from_str::<BTreeMap<String, BTreeMap<String, String>>>(
        "[resources]\nx = \"describe\"\n[global]\nQ = \"quit\"\n",
    )
    .unwrap();
    let mut app = App::new(Launch {
        config,
        context: Some("staging".to_owned()),
        ..Launch::default()
    });
    assert_eq!(app.keymap.key(Action::Describe).as_deref(), Some("x"));
    press(&mut app, &ch('x'));
    assert_eq!(app.focus, Focus::Detail, "x describes");
    assert!(app.on_event(&ch('q')).is_some(), "q no longer quits");
    assert!(app.on_event(&ch('Q')).is_none(), "Q does");
    let text = screen(&mut app, 140, 36);
    assert!(text.contains(" x  describe"), "{text}");
}

#[test]
fn bad_key_bindings_fall_back_to_the_defaults_with_a_warning() {
    let mut config = test_config();
    config.keys.insert(
        "assets".to_owned(),
        BTreeMap::from([("x".to_owned(), "graph".to_owned())]),
    );
    let app = App::new(Launch {
        config,
        context: Some("staging".to_owned()),
        ..Launch::default()
    });
    assert_eq!(app.keymap.key(Action::Describe).as_deref(), Some("d"));
    assert!(app.toasts.iter().any(|t| t.text.contains("no such scope")));
}

#[test]
fn a_protected_context_says_so() {
    let mut app = app("prod");
    assert!(app.context.protected);
    let text = screen(&mut app, 140, 36);
    assert!(text.contains("prod · protected"), "{text}");
}

#[test]
fn help_opens_at_the_screen_and_closes() {
    let mut app = app("staging");
    press(&mut app, &ch('?'));
    assert!(matches!(app.modal, Some(Modal::Help { .. })));
    let text = screen(&mut app, 140, 36);
    assert!(text.contains("Resources"), "{text}");
    assert!(text.contains("Describe the resource"), "{text}");
    press(&mut app, &ch('q'));
    assert!(app.modal.is_none());
}

#[test]
fn the_context_menu_offers_what_works_on_a_pane() {
    let mut app = app("staging");
    let _ = screen(&mut app, 140, 36);
    let pane = app.panes.frame(PaneId::Resources).unwrap().rect;
    press(
        &mut app,
        &Event::Mouse(MouseEvent::new(
            MouseEventKind::Down(MouseButton::Right),
            Point::new(pane.x + 4, pane.y + 4),
        )),
    );
    let Some(Modal::Context(menu)) = &app.modal else {
        panic!("no context menu");
    };
    assert!(menu.items.iter().any(|i| i.action == Action::Describe));
    let text = screen(&mut app, 140, 36);
    assert!(text.contains("Describe the resource"), "{text}");
}

#[test]
fn narrow_terminals_show_the_focused_pane_and_tiny_ones_a_note() {
    let mut app = app("staging");
    let text = screen(&mut app, 80, 24);
    assert!(!text.contains("Namespaces"), "{text}");
    let text = screen(&mut app, 40, 10);
    assert!(text.contains("b9s needs at least"), "{text}");
}

#[test]
fn maximizing_a_pane_hides_the_others() {
    let mut app = app("staging");
    let _ = screen(&mut app, 140, 36);
    press(&mut app, &ctrl('w'));
    press(&mut app, &ch('o'));
    let _ = screen(&mut app, 140, 36);
    assert_eq!(app.panes.shape(PaneId::Resources), PanelShape::Maximized);
    let shown = app.panes.frames().len();
    assert_eq!(shown, 1, "{:?}", app.panes.frames());
}

#[test]
fn copy_copies_the_context_name() {
    let mut app = app("staging");
    let _ = crate::outside::recorded();
    press(&mut app, &ch('y'));
    assert_eq!(crate::outside::recorded(), vec!["copy staging".to_owned()]);
}

// -- The live browser (fixture cluster) ----------------------------------------

use crate::fixtures;
use crate::source::{Feed, Snapshot};
use crate::state::{DetailTab, Loadable};

fn type_text(app: &mut App, text: &str) {
    for c in text.chars() {
        press(app, &ch(c));
    }
}

fn names(app: &App) -> Vec<String> {
    let table = app.resources.table.as_ref().unwrap();
    app.resources
        .visible
        .iter()
        .map(|i| table.rows[*i].name().unwrap().to_owned())
        .collect()
}

#[test]
fn connecting_shows_the_version_and_lists_the_kind() {
    let mut app = app("staging");
    let _ = app.connect();
    let text = screen(&mut app, 140, 36);
    assert!(text.contains("Connecting to staging"), "{text}");
    assert!(text.contains("connecting"), "{text}");
    fixtures::live(&mut app);
    let text = screen(&mut app, 140, 36);
    assert!(text.contains("v1.31.2"), "{text}");
    assert!(text.contains("web-7d9f-abcde"), "{text}");
    assert!(text.contains("◇ pods · shop · 4"), "{text}");
    assert!(!text.contains("NAMESPACE"), "one namespace: {text}");
    assert!(!text.contains("NODE"), "Node is a wide column: {text}");
    // Wide adds the priority columns.
    press(&mut app, &ch('w'));
    assert!(app.columns().len() == 7, "{:?}", app.columns());
    let text = screen(&mut app, 200, 36);
    assert!(text.contains("NODE"), "{text}");
}

#[test]
fn a_connect_error_says_why_and_r_retries() {
    let mut app = app("staging");
    let _ = app.connect();
    let generation = app.cluster.generation;
    let _ = app.on_message(crate::msg::Msg::Connected {
        generation,
        contexts: Vec::new(),
        result: Err(crate::cluster::ConnectError {
            message: "exec plugin `aws` failed (exit status: 255): the SSO session has expired"
                .to_owned(),
            hint: "Signing in failed: sign in again, then retry".to_owned(),
            sign_in: None,
        }),
    });
    let text = screen(&mut app, 140, 36);
    assert!(text.contains("Can't reach staging"), "{text}");
    assert!(text.contains("session has expired"), "{text}");
    assert!(text.contains("retry"), "{text}");
    press(&mut app, &ch('r'));
    assert_eq!(app.cluster.generation, generation + 1);
    assert_eq!(app.cluster.reach, crate::cluster::Reach::Connecting);
}

#[test]
fn stale_results_are_dropped() {
    let mut app = app("staging");
    fixtures::connect(&mut app);
    let identity = app.feeds[&Feed::Table].clone();
    let _ = app.on_message(crate::msg::Msg::Feed(Box::new(crate::source::FeedUpdate {
        feed: Feed::Table,
        identity: format!("{identity}-old"),
        status: crate::source::FeedStatus::Live,
        snapshot: Some(Snapshot::Table(fixtures::pods())),
        at: b9s_kube::models::Timestamp::now(),
        sign_in: None,
    })));
    assert!(app.resources.table.is_none());
}

#[test]
fn the_filter_narrows_rows_and_flags_unknown_terms() {
    let mut app = app("staging");
    fixtures::live(&mut app);
    press(&mut app, &ch('/'));
    type_text(&mut app, "status:crash");
    assert_eq!(names(&app), vec!["web-7d9f-fghij"]);
    press(&mut app, &ctrl('u'));
    type_text(&mut app, "!status:running label:app=web");
    assert_eq!(names(&app), vec!["web-7d9f-fghij"]);
    press(&mut app, &ctrl('u'));
    type_text(&mut app, "restarts:>3");
    assert_eq!(names(&app), vec!["web-7d9f-fghij"]);
    press(&mut app, &ctrl('u'));
    type_text(&mut app, "colour:red wrk");
    assert_eq!(names(&app), vec!["worker-6b8c-klmno"]);
    assert_eq!(app.resources.problems.len(), 1);
    let text = screen(&mut app, 140, 36);
    assert!(text.contains("⚠ unknown filter `colour:`"), "{text}");
}

#[test]
fn suggestions_complete_with_live_values() {
    let mut app = app("staging");
    fixtures::live(&mut app);
    press(&mut app, &ch('/'));
    type_text(&mut app, "status:");
    let labels: Vec<_> = app
        .filter_help
        .items
        .iter()
        .map(|s| s.label.clone())
        .collect();
    assert!(
        labels.contains(&"status:CrashLoopBackOff".to_owned()),
        "{labels:?}"
    );
    // Down highlights the first, enter uses it.
    press(&mut app, &key(KeyCode::Down));
    assert_eq!(app.filter_pick, 1);
    let first = app.filter_help.items[0].text.clone();
    press(&mut app, &key(KeyCode::Enter));
    assert_eq!(app.resources.list.filter.value(), first);
    assert!(app.editing(), "using a suggestion keeps typing");
}

#[test]
fn sorting_by_a_column_and_reversing() {
    let mut app = app("staging");
    fixtures::live(&mut app);
    let _ = screen(&mut app, 140, 36);
    let rect = app
        .regions
        .borrow()
        .columns
        .iter()
        .find(|(n, _)| n == "Status")
        .map(|(_, r)| *r)
        .unwrap();
    press(
        &mut app,
        &Event::Mouse(MouseEvent::new(
            MouseEventKind::Down(MouseButton::Left),
            Point::new(rect.x, rect.y),
        )),
    );
    assert_eq!(
        names(&app),
        vec![
            "worker-6b8c-klmno",
            "web-7d9f-fghij",
            "api-5c4b-xyz12",
            "web-7d9f-abcde"
        ]
    );
    press(&mut app, &alt('o'));
    assert_eq!(names(&app)[0], "web-7d9f-abcde");
    // o moves to the next column.
    press(&mut app, &ch('o'));
    assert_eq!(app.resources.sort.as_ref().unwrap().column, "Restarts");
    let text = screen(&mut app, 200, 36);
    assert!(text.contains("RESTARTS ▲"), "{text}");
}

#[test]
fn the_palette_jumps_to_a_kind_by_short_name() {
    let mut app = app("staging");
    fixtures::live(&mut app);
    press(&mut app, &ch(':'));
    type_text(&mut app, "deploy");
    let Some(Modal::Palette { items, .. }) = &app.modal else {
        panic!("no palette");
    };
    assert_eq!(items[0].label, "deployments");
    assert!(items[0].hint.contains("deploy"), "{:?}", items[0]);
    press(&mut app, &key(KeyCode::Enter));
    assert_eq!(app.resources.kind, "deployments");
    assert_eq!(
        app.resources.resource.as_ref().map(|r| r.kind.as_str()),
        Some("Deployment")
    );
    assert!(app.resources.table.is_none(), "the pods are gone");
    assert!(app.feeds[&Feed::Table].contains("apps/deployments"));
    // The core group wins a shared name; the other is named with its group.
    press(&mut app, &ch(':'));
    type_text(&mut app, "ev");
    let Some(Modal::Palette { items, .. }) = &app.modal else {
        panic!("no palette");
    };
    assert_eq!(items[0].label, "events");
    assert!(items.iter().any(|i| i.label == "events.events.k8s.io"));
}

#[test]
fn namespaces_switch_from_the_sidebar_and_the_picker() {
    let mut app = app("staging");
    fixtures::live(&mut app);
    let _ = screen(&mut app, 140, 36);
    press(&mut app, &ch('h'));
    assert_eq!(app.focus, Focus::Sidebar);
    press(&mut app, &ch('g'));
    press(&mut app, &key(KeyCode::Enter));
    assert_eq!(app.namespace, None, "all namespaces is first");
    assert!(app.feeds[&Feed::Table].ends_with("|*"));
    fixtures::feed(&mut app, Feed::Table, Snapshot::Table(fixtures::pods()));
    let text = screen(&mut app, 140, 36);
    assert!(text.contains("NAMESPACE"), "{text}");
    // N opens the picker at `ns `.
    press(&mut app, &ch('N'));
    type_text(&mut app, "pay");
    press(&mut app, &key(KeyCode::Enter));
    assert_eq!(app.namespace.as_deref(), Some("payments"));
    press(&mut app, &ch('0'));
    assert_eq!(app.namespace, None);
}

#[test]
fn the_detail_describes_shows_yaml_and_events() {
    let mut app = app("staging");
    fixtures::live(&mut app);
    let _ = screen(&mut app, 140, 36);
    press(&mut app, &ch('j'));
    assert_eq!(app.selected_row_name().as_deref(), Some("web-7d9f-abcde"));
    assert_eq!(
        app.resources.detail.key.as_deref(),
        Some("uid-web-7d9f-abcde")
    );
    assert_eq!(app.resources.detail.object, Loadable::Loading);
    let _ = app.on_message(crate::msg::Msg::Object {
        key: "uid-web-7d9f-abcde".to_owned(),
        result: Ok(Box::new(fixtures::web_pod())),
    });
    let text = screen(&mut app, 160, 40);
    assert!(text.contains("QoS Class: Burstable"), "{text}");
    press(&mut app, &ch('Y'));
    assert_eq!(app.resources.detail.tab, DetailTab::Yaml);
    assert_eq!(app.focus, Focus::Detail);
    let text = screen(&mut app, 160, 40);
    assert!(text.contains("apiVersion: v1"), "{text}");
    assert!(!text.contains("managedFields"), "{text}");
    press(&mut app, &ch('E'));
    assert_eq!(app.resources.detail.events, Loadable::Loading);
    let _ = app.on_message(crate::msg::Msg::ObjectEvents {
        key: "uid-web-7d9f-abcde".to_owned(),
        result: Ok(fixtures::events()),
    });
    let text = screen(&mut app, 160, 40);
    assert!(text.contains("BackOff"), "{text}");
    // A stale object is dropped.
    let _ = app.on_message(crate::msg::Msg::Object {
        key: "uid-other".to_owned(),
        result: Err("nope".to_owned()),
    });
    assert!(app.resources.detail.object.ready().is_some());
}

#[test]
fn switching_contexts_starts_over_and_comes_back() {
    let mut app = app("staging");
    fixtures::live(&mut app);
    press(&mut app, &ch(':'));
    type_text(&mut app, "deploy");
    press(&mut app, &key(KeyCode::Enter));
    press(&mut app, &ch('/'));
    type_text(&mut app, "web");
    press(&mut app, &key(KeyCode::Enter));
    let generation = app.cluster.generation;
    // C opens the context picker.
    press(&mut app, &ch('C'));
    type_text(&mut app, "prod");
    let Some(Modal::Palette { items, .. }) = &app.modal else {
        panic!("no picker");
    };
    assert_eq!(items[0].label, "prod");
    assert!(items[0].hint.contains("protected"), "{:?}", items[0]);
    press(&mut app, &key(KeyCode::Enter));
    assert_eq!(app.context_name.as_deref(), Some("prod"));
    assert!(app.context.protected);
    assert_eq!(app.cluster.generation, generation + 1);
    assert_eq!(app.cluster.reach, crate::cluster::Reach::Connecting);
    assert!(app.resources.table.is_none());
    assert!(app.feeds.is_empty());
    assert_eq!(app.resources.kind, "pods");
    assert!(app.resources.list.filter.is_empty());
    fixtures::connect(&mut app);
    assert_eq!(
        app.namespace.as_deref(),
        Some("shop"),
        "the context's namespace"
    );
    // Back to staging: where it was left.
    press(&mut app, &ch('C'));
    type_text(&mut app, "staging");
    press(&mut app, &key(KeyCode::Enter));
    assert_eq!(app.context_name.as_deref(), Some("staging"));
    assert_eq!(app.resources.kind, "deployments");
    assert_eq!(app.resources.list.filter.value(), "web");
}

#[test]
fn the_events_screen_lists_newest_first_and_filters() {
    let mut app = app("staging");
    fixtures::live(&mut app);
    press(&mut app, &ch('2'));
    assert!(app.feeds.contains_key(&Feed::Events));
    assert!(
        !app.feeds.contains_key(&Feed::Table),
        "the table is off screen"
    );
    fixtures::feed(
        &mut app,
        Feed::Events,
        Snapshot::Objects(fixtures::events()),
    );
    let reasons: Vec<_> = app
        .events
        .visible
        .iter()
        .map(|i| app.events.items[*i].str_at("/reason").unwrap().to_owned())
        .collect();
    assert_eq!(reasons, vec!["BackOff", "Scheduled", "Pulled"]);
    press(&mut app, &ch('/'));
    type_text(&mut app, "type:warning");
    assert_eq!(app.events.visible.len(), 1);
    press(&mut app, &ctrl('u'));
    type_text(&mut app, "obj:api-*");
    assert_eq!(app.events.visible.len(), 1);
    let text = screen(&mut app, 140, 36);
    assert!(text.contains("pod/api-5c4b-xyz12"), "{text}");
}

// -- Marking several rows ------------------------------------------------------

fn marked(app: &App) -> Vec<String> {
    app.resources.marks.iter().map(|(_, n)| n.clone()).collect()
}

/// A left press (or release) on row `row` of the table, with modifiers.
fn table_mouse(
    app: &mut App,
    row: usize,
    kind: MouseEventKind,
    modifiers: bmux_tui::event::MouseModifiers,
) {
    let _ = screen(app, 140, 36);
    let list = app
        .regions
        .borrow()
        .lists
        .iter()
        .find(|l| l.kind == crate::state::ListKind::Table)
        .copied()
        .unwrap();
    let y = list.rect.y + u16::try_from(row - list.first).unwrap();
    let mut event = MouseEvent::new(kind, Point::new(list.rect.x + 2, y));
    event.modifiers = modifiers;
    press(app, &Event::Mouse(event));
}

const CTRL: bmux_tui::event::MouseModifiers = bmux_tui::event::MouseModifiers {
    shift: false,
    alt: false,
    ctrl: true,
};
const ALT: bmux_tui::event::MouseModifiers = bmux_tui::event::MouseModifiers {
    shift: false,
    alt: true,
    ctrl: false,
};

#[test]
fn marks_survive_live_updates_and_resorts() {
    let mut app = app("staging");
    fixtures::live(&mut app);
    press(&mut app, &key(KeyCode::Char(' ')));
    press(&mut app, &ch('j'));
    press(&mut app, &key(KeyCode::Char(' ')));
    assert_eq!(marked(&app), ["api-5c4b-xyz12", "web-7d9f-abcde"]);
    // Sorting by status reorders the rows; the marks stay with theirs.
    let _ = app.sort_by("Status", Some(true));
    assert_eq!(names(&app)[0], "web-7d9f-abcde");
    // A live update with the rows reordered and one changed keeps them.
    let mut table = fixtures::pods();
    table.rows.reverse();
    table.rows[0].cells[2] = serde_json::json!("Error");
    fixtures::feed(&mut app, Feed::Table, Snapshot::Table(table.clone()));
    assert_eq!(marked(&app), ["api-5c4b-xyz12", "web-7d9f-abcde"]);
    let selected: Vec<String> = app
        .selected_objects()
        .iter()
        .map(|r| r.name().unwrap().to_owned())
        .collect();
    assert_eq!(
        selected,
        ["web-7d9f-abcde", "api-5c4b-xyz12"],
        "table order"
    );
    let text = screen(&mut app, 140, 36);
    assert!(text.contains("✓ 2 marked"), "{text}");
    // A row that goes away loses its mark.
    table.rows.retain(|r| r.name() != Some("api-5c4b-xyz12"));
    fixtures::feed(&mut app, Feed::Table, Snapshot::Table(table));
    assert_eq!(marked(&app), ["web-7d9f-abcde"]);
    // The detail keeps following the cursor, not the marks.
    let cursor = app.selected_row_name().unwrap();
    assert!(screen(&mut app, 140, 36).contains(&format!("≡ {cursor}")));
}

#[test]
fn ranges_extend_from_the_anchor_by_key_and_click() {
    let mut app = app("staging");
    fixtures::live(&mut app);
    press(&mut app, &ch('j'));
    press(&mut app, &key(KeyCode::Char(' ')));
    press(&mut app, &ch('G'));
    press(&mut app, &ch('S'));
    assert_eq!(
        marked(&app),
        ["web-7d9f-abcde", "web-7d9f-fghij", "worker-6b8c-klmno"]
    );
    // esc clears the marks before anything else.
    press(&mut app, &key(KeyCode::Escape));
    assert!(app.resources.marks.is_empty());

    // ctrl+click toggles one row; alt+click marks the range from it.
    let down = MouseEventKind::Down(MouseButton::Left);
    let up = MouseEventKind::Up(MouseButton::Left);
    table_mouse(&mut app, 0, down, CTRL);
    table_mouse(&mut app, 0, up, CTRL);
    assert_eq!(marked(&app), ["api-5c4b-xyz12"]);
    table_mouse(&mut app, 2, down, ALT);
    assert_eq!(
        marked(&app),
        ["api-5c4b-xyz12", "web-7d9f-abcde", "web-7d9f-fghij"]
    );
    assert_eq!(app.resources.list.rows.selected, 2, "alt+click moves there");
    // ctrl+drag toggles every row it covers.
    table_mouse(&mut app, 1, down, CTRL);
    table_mouse(&mut app, 3, up, CTRL);
    assert_eq!(marked(&app), ["api-5c4b-xyz12", "worker-6b8c-klmno"]);
    // A plain click starts over.
    table_mouse(&mut app, 1, down, bmux_tui::event::MouseModifiers::NONE);
    assert!(app.resources.marks.is_empty());
}

#[test]
fn only_marked_rows_show_and_copy_names() {
    let mut app = app("staging");
    fixtures::live(&mut app);
    press(&mut app, &ch('O'));
    assert!(!app.resources.only_marked, "nothing marked");
    press(&mut app, &key(KeyCode::Char(' ')));
    press(&mut app, &ch('G'));
    press(&mut app, &key(KeyCode::Char(' ')));
    press(&mut app, &ch('O'));
    assert_eq!(names(&app), ["api-5c4b-xyz12", "worker-6b8c-klmno"]);
    // Wide enough for the whole title beside the window controls.
    let text = screen(&mut app, 160, 36);
    assert!(text.contains("only marked"), "{text}");
    let _ = crate::outside::recorded();
    press(&mut app, &ch('y'));
    assert_eq!(
        crate::outside::recorded(),
        ["copy pod/api-5c4b-xyz12\npod/worker-6b8c-klmno"]
    );
    // esc clears the marks and shows every row again.
    press(&mut app, &key(KeyCode::Escape));
    assert_eq!(names(&app).len(), 4);
    // Across namespaces, names carry theirs.
    let _ = app.set_namespace(None);
    fixtures::feed(&mut app, Feed::Table, Snapshot::Table(fixtures::pods()));
    press(&mut app, &key(KeyCode::Char(' ')));
    let _ = crate::outside::recorded();
    press(&mut app, &ch('y'));
    assert_eq!(crate::outside::recorded(), ["copy shop/pod/api-5c4b-xyz12"]);
}

#[test]
fn marks_belong_to_the_kind_and_namespace() {
    let mut app = app("staging");
    fixtures::live(&mut app);
    press(&mut app, &key(KeyCode::Char(' ')));
    assert_eq!(marked(&app).len(), 1);
    let _ = app.set_namespace(Some("payments".to_owned()));
    assert!(app.resources.marks.is_empty());
    fixtures::feed(&mut app, Feed::Table, Snapshot::Table(fixtures::pods()));
    press(&mut app, &key(KeyCode::Char(' ')));
    let _ = app.show_kind("deploy");
    assert!(app.resources.marks.is_empty());
}

// -- Saved filters --------------------------------------------------------------

pub fn type_in(app: &mut App, text: &str) {
    for c in text.chars() {
        press(app, &key(KeyCode::Char(c)));
    }
}

/// Filter the pods with `filter` and save it as `label` (ctrl+s).
pub fn save_filter(app: &mut App, filter: &str, label: &str) {
    press(app, &ch('/'));
    press(app, &ctrl('u'));
    type_in(app, filter);
    press(app, &key(KeyCode::Enter));
    press(app, &ctrl('s'));
    assert!(matches!(app.modal, Some(Modal::FilterEditor(_))));
    type_in(app, label);
    press(app, &key(KeyCode::Enter));
    assert!(app.modal.is_none(), "saved");
}

#[test]
fn saving_a_filter_previews_it_and_stars_the_filter_row() {
    let dir = b9s_test_support::TempDir::new();
    let path = dir.path().join("state.toml");
    let launch = || Launch {
        panes: Some(crate::panes::Panes::new(
            &crate::panes::SavedPanes::default(),
            Some(path.clone()),
        )),
        ..launch("staging")
    };
    let mut app = App::new(launch());
    fixtures::live(&mut app);
    let text = screen(&mut app, 140, 36);
    assert!(!text.contains("☆ save"), "no filter, nothing to save");
    press(&mut app, &ch('/'));
    type_in(&mut app, "name:web-*");
    press(&mut app, &key(KeyCode::Enter));
    assert!(screen(&mut app, 140, 36).contains("☆ save"));
    press(&mut app, &ctrl('s'));
    let Some(Modal::FilterEditor(editor)) = &app.modal else {
        panic!("no editor");
    };
    assert_eq!(editor.preview, "2 of 4 pods here");
    assert_eq!(editor.filter.value(), "name:web-*");
    // Typing the filter updates the preview as it goes.
    press(&mut app, &key(KeyCode::Tab));
    type_in(&mut app, "f");
    let Some(Modal::FilterEditor(editor)) = &app.modal else {
        panic!("no editor");
    };
    assert_eq!(editor.preview, "0 of 4 pods here");
    press(&mut app, &key(KeyCode::Backspace));
    press(&mut app, &key(KeyCode::Escape));
    press(&mut app, &key(KeyCode::Enter));
    let Some(Modal::FilterEditor(editor)) = &app.modal else {
        panic!("no editor");
    };
    assert!(
        editor.error.as_deref().unwrap().contains("empty"),
        "a label first"
    );
    press(&mut app, &key(KeyCode::Tab));
    type_in(&mut app, "web pods");
    press(&mut app, &key(KeyCode::Enter));
    assert!(app.modal.is_none());
    let text = screen(&mut app, 140, 36);
    assert!(text.contains("★ web pods"), "{text}");
    // Kept in the state file, for every context.
    assert_eq!(crate::session::read(&path).filters[0].label, "web pods");
    let app = App::new(launch());
    assert_eq!(
        app.favorites(b9s_config::FilterScreen::Resources)[0].filter,
        "name:web-*"
    );
}

#[test]
fn the_panel_applies_edits_renames_and_deletes() {
    let mut app = app("staging");
    fixtures::live(&mut app);
    save_filter(&mut app, "name:web-*", "web");
    save_filter(&mut app, "@web status:running", "web up");
    // Clear the filter, then apply `web` from the panel.
    press(&mut app, &key(KeyCode::Escape));
    assert_eq!(names(&app).len(), 4);
    press(&mut app, &alt('f'));
    let Some(Modal::Favorites(panel)) = &app.modal else {
        panic!("no panel");
    };
    assert_eq!(panel.rows.selected, 0);
    press(&mut app, &key(KeyCode::Enter));
    assert_eq!(app.resources.list.filter.value(), "name:web-*");
    assert_eq!(names(&app).len(), 2);
    // Rename `web`: `web up` and the filter row follow.
    press(&mut app, &alt('f'));
    press(&mut app, &ch('e'));
    press(&mut app, &key(KeyCode::Tab));
    press(&mut app, &ctrl('u'));
    type_in(&mut app, "web-pods");
    press(&mut app, &key(KeyCode::Enter));
    assert!(
        matches!(app.modal, Some(Modal::Favorites(_))),
        "back to the panel"
    );
    let up = app
        .favorite(b9s_config::FilterScreen::Resources, "web up")
        .unwrap();
    assert_eq!(up.filter, "@web-pods status:running");
    assert!(
        app.toasts
            .iter()
            .any(|t| t.text.contains("1 filter that uses it"))
    );
    // d twice deletes the highlighted one.
    press(&mut app, &ch('j'));
    press(&mut app, &ch('d'));
    assert_eq!(app.saved_filters.len(), 2, "armed");
    press(&mut app, &ch('d'));
    assert_eq!(app.saved_filters.len(), 1);
    press(&mut app, &key(KeyCode::Escape));
    assert!(app.modal.is_none());
}

#[test]
fn declared_filters_are_read_only_and_the_palette_applies_any() {
    let mut config = test_config();
    config.filters.events.insert(
        "warnings".to_owned(),
        b9s_config::SavedFilter {
            filter: "type:warning".to_owned(),
            description: Some("what went wrong".to_owned()),
            ..b9s_config::SavedFilter::default()
        },
    );
    let mut app = App::new(Launch {
        config,
        ..launch("staging")
    });
    fixtures::live(&mut app);
    press(&mut app, &ch('2'));
    press(&mut app, &alt('f'));
    press(&mut app, &ch('d'));
    assert!(app.toasts.iter().any(|t| t.text.contains("declared")));
    press(&mut app, &ch('e'));
    let Some(Modal::FilterEditor(editor)) = &app.modal else {
        panic!("no editor");
    };
    assert!(editor.read_only);
    press(&mut app, &key(KeyCode::Enter));
    let Some(Modal::FilterEditor(editor)) = &app.modal else {
        panic!("still open");
    };
    assert!(editor.error.as_deref().unwrap().contains("declared"));
    press(&mut app, &key(KeyCode::Escape));
    press(&mut app, &key(KeyCode::Escape));
    assert!(app.modal.is_none());
    // From resources, the palette applies the events filter there.
    press(&mut app, &ch('1'));
    press(&mut app, &ch(':'));
    type_in(&mut app, "warnings");
    let Some(Modal::Palette { items, .. }) = &app.modal else {
        panic!("no palette");
    };
    assert_eq!(items[0].label, "★ warnings");
    press(&mut app, &key(KeyCode::Enter));
    assert_eq!(app.tab, Screen::Events);
    assert_eq!(app.events.list.filter.value(), "type:warning");
}
