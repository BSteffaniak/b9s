//! Headless rendering and interaction tests (no cluster, no terminal).

use std::collections::BTreeMap;

use b9s_config::{Config, ContextSettings};
use bmux_keyboard::{KeyCode, KeyStroke, Modifiers};
use bmux_tui::event::{Event, MouseButton, MouseEvent, MouseEventKind};
use bmux_tui::geometry::Point;
use bmux_tui_components::panel_window::PanelShape;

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
    App::new(launch(context))
}

pub fn screen(app: &mut App, w: u16, h: u16) -> String {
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
    assert!(text.contains("Resources will appear here"), "{text}");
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
fn cluster_actions_say_they_are_not_connected() {
    let mut app = app("staging");
    for c in ['C', 'N', 'd', 'Y', 'V'] {
        app.toasts.clear();
        press(&mut app, &ch(c));
        assert!(
            app.toasts.iter().any(|t| t.text.contains("not connected")),
            "{c}: {:?}",
            app.toasts
        );
    }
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
    assert!(app.toasts.iter().any(|t| t.text.starts_with("Describe")));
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
    let shown = app.panes.frames.iter().filter(|f| f.rect.width > 0).count();
    assert_eq!(shown, 1, "{:?}", app.panes.frames);
}

#[test]
fn copy_copies_the_context_name() {
    let mut app = app("staging");
    let _ = crate::outside::recorded();
    press(&mut app, &ch('y'));
    assert_eq!(crate::outside::recorded(), vec!["copy staging".to_owned()]);
}
