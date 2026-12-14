//! Headless tests of the resource graph: what it subscribes and shows,
//! keys, mouse, marks, find, and the detail it drives.

use b9s_graph::{EdgeKind, NodeKey};
use bmux_keyboard::{KeyCode, KeyStroke, Modifiers};
use bmux_tui::event::{Event, MouseButton, MouseEvent, MouseEventKind, MouseModifiers};
use bmux_tui::geometry::Point;
use bmux_tui_components::plane::PlaneCamera;

use crate::fixtures;
use crate::graph_view::ResourceView;
use crate::source::{Feed, GraphSnapshot, Snapshot};
use crate::state::{App, DetailTab, Focus, Modal};
use crate::tests::{app, ch, ctrl, key, screen, type_in};

const W: u16 = 160;
const H: u16 = 44;

fn press(app: &mut App, event: &Event) {
    let _ = app.on_event(event);
}

/// `kind namespace/name` in the shop.
fn shop(group: &str, kind: &str, name: &str) -> NodeKey {
    NodeKey::new(group, kind, Some("shop"), name)
}

/// The shop's graph, drawn once.
fn graph_app() -> App {
    let mut app = app("staging");
    fixtures::shop_graph(&mut app);
    let _ = screen(&mut app, W, H);
    app
}

/// The screen cell at the middle of `key`'s node, centering the camera on
/// it at `zoom`.
fn node_cell(app: &mut App, key: &NodeKey, zoom: f64) -> (u16, u16) {
    let view = &mut app.resources.graph;
    let pos = view.position(key).expect("laid out");
    view.focus(pos, Some(zoom));
    view.plane.settle();
    let _ = screen(app, W, H);
    let view = &app.resources.graph;
    let (x, y) = view.layout.as_ref().unwrap().center(pos);
    let (sx, sy) = view.plane.to_screen(x, y);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let cell = (sx as u16, sy as u16);
    cell
}

fn mouse(kind: MouseEventKind, x: u16, y: u16, ctrl: bool, alt: bool) -> Event {
    let mut event = MouseEvent::new(kind, Point::new(x, y));
    event.modifiers = MouseModifiers {
        shift: false,
        alt,
        ctrl,
    };
    Event::Mouse(event)
}

fn click(app: &mut App, x: u16, y: u16) {
    press(
        app,
        &mouse(MouseEventKind::Down(MouseButton::Left), x, y, false, false),
    );
    press(
        app,
        &mouse(MouseEventKind::Up(MouseButton::Left), x, y, false, false),
    );
}

fn shift(code: KeyCode) -> Event {
    Event::Key(KeyStroke {
        key: code,
        modifiers: Modifiers {
            shift: true,
            ..Modifiers::NONE
        },
    })
}

#[test]
fn v_switches_to_the_graph_and_subscribes_its_kinds() {
    let mut app = app("staging");
    fixtures::connect_with(&mut app, fixtures::graph_discovery());
    press(&mut app, &ch('V'));
    assert_eq!(app.resources.view, ResourceView::Graph);
    let spec = app
        .wanted_feeds()
        .into_iter()
        .find(|s| s.feed == Feed::Graph)
        .expect("the graph's feed");
    let kinds: Vec<(&str, bool)> = spec
        .graph
        .iter()
        .map(|k| (k.resource.plural.as_str(), k.metadata_only))
        .collect();
    // Secrets and ConfigMaps are listed as metadata only; nodes only with
    // the nodes layer; kinds the server lacks are left out.
    assert!(kinds.contains(&("secrets", true)), "{kinds:?}");
    assert!(kinds.contains(&("configmaps", true)), "{kinds:?}");
    assert!(kinds.contains(&("pods", false)), "{kinds:?}");
    assert!(!kinds.iter().any(|(p, _)| *p == "nodes"), "{kinds:?}");
    assert!(!kinds.iter().any(|(p, _)| *p == "httproutes"), "{kinds:?}");
    assert!(app.feeds.contains_key(&Feed::Graph));
    press(&mut app, &ctrl('g'));
    press(&mut app, &ch('n'));
    let spec = app
        .wanted_feeds()
        .into_iter()
        .find(|s| s.feed == Feed::Graph)
        .unwrap();
    assert!(spec.graph.iter().any(|k| k.resource.plural == "nodes"));
    press(&mut app, &ch('V'));
    assert_eq!(app.resources.view, ResourceView::Table);
    assert!(
        !app.feeds.contains_key(&Feed::Graph),
        "off screen, it stops"
    );
}

#[test]
fn an_empty_filter_shows_the_kind_and_what_connects_to_it() {
    let app = graph_app();
    let view = &app.resources.graph;
    let graph = view.graph.as_ref().unwrap();
    let kinds: std::collections::BTreeSet<&str> =
        view.members.iter().map(|i| graph.node(*i).kind()).collect();
    for kind in [
        "Pod",
        "ReplicaSet",
        "Deployment",
        "Service",
        "Ingress",
        "ConfigMap",
        "Secret",
    ] {
        assert!(kinds.contains(kind), "{kind} in {kinds:?}");
    }
    let text = screen(&mut graph_app(), W, H);
    assert!(text.contains("◇ Graph · shop"), "{text}");
}

#[test]
fn the_filter_is_read_as_a_selection() {
    let mut app = graph_app();
    press(&mut app, &ch('/'));
    type_in(&mut app, "kind:deploy");
    let view = &app.resources.graph;
    let graph = view.graph.as_ref().unwrap();
    let names: Vec<String> = view
        .members
        .iter()
        .map(|i| graph.node(*i).label())
        .collect();
    assert_eq!(names, ["deploy/web", "deploy/worker"]);
    // Lineage and the table's terms work the same.
    press(&mut app, &key(KeyCode::Escape));
    press(&mut app, &ch('/'));
    type_in(&mut app, "+name:db-0");
    let view = &app.resources.graph;
    let graph = view.graph.as_ref().unwrap();
    let names: Vec<String> = view
        .members
        .iter()
        .map(|i| graph.node(*i).label())
        .collect();
    assert!(names.contains(&"sts/db".to_owned()), "{names:?}");
    assert!(names.contains(&"pod/db-0".to_owned()), "{names:?}");
    assert!(!names.contains(&"deploy/web".to_owned()), "{names:?}");
    // A term the graph does not know is flagged.
    press(&mut app, &key(KeyCode::Escape));
    press(&mut app, &ch('/'));
    type_in(&mut app, "bogus:x");
    assert_ne!(app.filter_problems(), [] as [String; 0]);
}

#[test]
fn a_click_selects_and_a_second_opens_the_detail() {
    let mut app = graph_app();
    let web = shop("apps", "Deployment", "web");
    let (x, y) = node_cell(&mut app, &web, 1.0);
    click(&mut app, x, y);
    assert_eq!(app.resources.graph.selected.as_ref(), Some(&web));
    let target = app.detail_target().expect("the detail follows");
    assert_eq!(target.resource.kind, "Deployment");
    assert_eq!(target.name, "web");
    assert_eq!(app.focus, Focus::List);
    // Far enough apart in time not to be a double click.
    app.last_click = None;
    click(&mut app, x, y);
    assert_eq!(app.focus, Focus::Detail, "a second click opens the detail");
    // A click on empty canvas clears the selection.
    app.focus = Focus::List;
    let canvas = app.regions.borrow().graph.unwrap();
    click(&mut app, canvas.x + 1, canvas.y + 1);
    assert!(app.resources.graph.selected.is_none());
}

#[test]
fn ctrl_click_marks_and_alt_click_marks_the_paths_between() {
    let mut app = graph_app();
    let ingress = shop("networking.k8s.io", "Ingress", "web");
    let rs = shop("apps", "ReplicaSet", "web-7d9f8");
    let (x, y) = node_cell(&mut app, &ingress, 0.6);
    press(
        &mut app,
        &mouse(MouseEventKind::Down(MouseButton::Left), x, y, true, false),
    );
    press(
        &mut app,
        &mouse(MouseEventKind::Up(MouseButton::Left), x, y, true, false),
    );
    assert!(app.resources.graph.marked.contains(&ingress));
    let (x, y) = node_cell(&mut app, &shop("", "Pod", "web-7d9f8-aaaaa"), 0.6);
    press(
        &mut app,
        &mouse(MouseEventKind::Down(MouseButton::Left), x, y, false, true),
    );
    press(
        &mut app,
        &mouse(MouseEventKind::Up(MouseButton::Left), x, y, false, true),
    );
    let marked = &app.resources.graph.marked;
    assert!(marked.contains(&shop("", "Service", "web")), "{marked:?}");
    assert!(
        !marked.contains(&rs),
        "not on a path from the ingress: {marked:?}"
    );
    // Escape clears them.
    press(&mut app, &key(KeyCode::Escape));
    assert!(app.resources.graph.marked.is_empty());
}

#[test]
fn dot_focuses_and_zero_fits() {
    let mut app = graph_app();
    let fit = app.resources.graph.plane.camera();
    let web = shop("apps", "Deployment", "web");
    let _ = app.go_to_node(web.clone());
    let _ = screen(&mut app, W, H);
    press(&mut app, &ch('.'));
    let _ = screen(&mut app, W, H);
    let focused = app.resources.graph.plane.camera();
    assert!(focused.zoom > fit.zoom, "{focused:?} vs {fit:?}");
    let pos = app.resources.graph.position(&web).unwrap();
    let (cx, cy) = app.resources.graph.layout.as_ref().unwrap().center(pos);
    assert!((focused.x - cx).abs() < 1.0 && (focused.y - cy).abs() < 1.0);
    press(&mut app, &ch('0'));
    let _ = screen(&mut app, W, H);
    let refit = app.resources.graph.plane.camera();
    assert!(refit.zoom < focused.zoom, "{refit:?}");
    assert_eq!(
        app.namespace.as_deref(),
        Some("shop"),
        "0 fits, in the graph"
    );
}

#[test]
fn hjkl_moves_to_the_nearest_object() {
    let mut app = graph_app();
    let web = shop("apps", "Deployment", "web");
    let _ = node_cell(&mut app, &web, 0.6);
    let _ = app.go_to_node(web.clone());
    let _ = screen(&mut app, W, H);
    press(&mut app, &ch('l'));
    let right = app.resources.graph.selected.clone().unwrap();
    assert_eq!(right.group_kind.kind, "ReplicaSet", "{right}");
    press(&mut app, &ch('h'));
    assert_eq!(app.resources.graph.selected.as_ref(), Some(&web));
    press(&mut app, &ch('j'));
    let below = app.resources.graph.selected.clone().unwrap();
    assert_ne!(below, web);
    // HJKL pan without moving the selection.
    let before = app.resources.graph.plane.camera();
    press(&mut app, &ch('L'));
    let _ = screen(&mut app, W, H);
    assert!(app.resources.graph.plane.camera().x > before.x);
    assert_eq!(app.resources.graph.selected.as_ref(), Some(&below));
    press(&mut app, &shift(KeyCode::Left));
    let _ = screen(&mut app, W, H);
    assert!((app.resources.graph.plane.camera().x - before.x).abs() < 1e-6);
}

#[test]
fn folding_an_app_draws_it_as_one_node() {
    let mut app = graph_app();
    let _ = app.go_to_node(shop("apps", "Deployment", "web"));
    let before = app.resources.graph.layout.as_ref().unwrap().nodes.len();
    press(&mut app, &ch('z'));
    let layout = app.resources.graph.layout.clone().unwrap();
    assert_eq!(layout.folds.len(), 1);
    assert!(layout.nodes.len() < before);
    assert!(app.cursor_folded().is_some());
    // enter on a fold unfolds it.
    press(&mut app, &key(KeyCode::Enter));
    assert!(
        app.resources
            .graph
            .layout
            .as_ref()
            .unwrap()
            .folds
            .is_empty()
    );
    press(&mut app, &ch('Z'));
    assert!(
        !app.resources
            .graph
            .layout
            .as_ref()
            .unwrap()
            .folds
            .is_empty()
    );
    press(&mut app, &ch('Z'));
    assert!(
        app.resources
            .graph
            .layout
            .as_ref()
            .unwrap()
            .folds
            .is_empty()
    );
}

#[test]
fn edge_kinds_toggle() {
    let mut app = graph_app();
    let uses = |app: &App| {
        app.resources
            .graph
            .layout
            .as_ref()
            .unwrap()
            .edges
            .iter()
            .any(|e| e.kind == EdgeKind::Uses)
    };
    assert!(uses(&app));
    press(&mut app, &ctrl('g'));
    press(&mut app, &ch('u'));
    assert!(!uses(&app));
    assert!(screen(&mut app, W, H).contains("no uses edges"));
    press(&mut app, &ctrl('g'));
    press(&mut app, &ch('u'));
    assert!(uses(&app));
}

#[test]
fn find_flies_to_an_object() {
    let mut app = graph_app();
    press(&mut app, &ctrl('f'));
    assert!(matches!(
        app.modal,
        Some(Modal::Palette {
            mode: crate::state::PaletteMode::Find,
            ..
        })
    ));
    type_in(&mut app, "db-0");
    press(&mut app, &key(KeyCode::Enter));
    assert!(app.modal.is_none());
    assert_eq!(
        app.resources.graph.selected.as_ref(),
        Some(&shop("", "Pod", "db-0"))
    );
    assert!(app.graph_selection_point().is_some(), "it is on screen");
}

#[test]
fn marks_and_the_cursor_carry_between_table_and_graph() {
    let mut app = app("staging");
    fixtures::connect_with(&mut app, fixtures::graph_discovery());
    fixtures::feed(&mut app, Feed::Table, Snapshot::Table(fixtures::pods()));
    // Mark the first pod in the table, then switch.
    press(&mut app, &key(KeyCode::Char(' ')));
    press(&mut app, &ch('j'));
    press(&mut app, &ch('V'));
    let view = &app.resources.graph;
    assert!(view.marked.contains(&shop("", "Pod", "api-5c4b-xyz12")));
    assert_eq!(view.selected, Some(shop("", "Pod", "web-7d9f-abcde")));
    // A pod marked in the graph shows marked in the table.
    app.resources
        .graph
        .marked
        .insert(shop("", "Pod", "worker-6b8c-klmno"));
    app.resources.graph.selected = Some(shop("", "Pod", "web-7d9f-fghij"));
    press(&mut app, &ch('V'));
    assert_eq!(app.resources.marks.len(), 2);
    assert_eq!(app.selected_row_name().as_deref(), Some("web-7d9f-fghij"));
}

#[test]
fn hidden_kinds_and_the_detail_of_any_kind() {
    let mut app = app("staging");
    fixtures::shop_graph(&mut app);
    let identity = app.feeds.get(&Feed::Graph).cloned().unwrap();
    let mut snapshot = GraphSnapshot::of(fixtures::objects::shop());
    snapshot.hidden = vec![
        crate::graph_view::HiddenKind {
            plural: "secrets".to_owned(),
            reason: "no access".to_owned(),
        },
        crate::graph_view::HiddenKind {
            plural: "networkpolicies".to_owned(),
            reason: "no access".to_owned(),
        },
    ];
    let _ = app.on_message(crate::msg::Msg::Feed(Box::new(crate::source::FeedUpdate {
        feed: Feed::Graph,
        identity,
        status: crate::source::FeedStatus::Live,
        snapshot: Some(Snapshot::Graph(snapshot)),
        at: app.now(),
        sign_in: None,
    })));
    let text = screen(&mut app, W, H);
    assert!(text.contains("2 kinds hidden"), "{text}");
    assert!(
        crate::view::graph_title(&app).contains("2 kinds hidden: no access"),
        "{text}"
    );
    // A Secret's detail: its YAML is masked.
    let secret = shop("", "Secret", "web-tls");
    let _ = app.go_to_node(secret);
    let target = app.detail_target().unwrap();
    assert_eq!(target.resource.plural, "secrets");
    let _ = app.show_detail(DetailTab::Yaml);
    let key = app.resources.detail.key.clone().unwrap();
    let whole = b9s_kube::models::Object::new(serde_json::json!({
        "apiVersion": "v1", "kind": "Secret",
        "metadata": {"name": "web-tls", "namespace": "shop"},
        "data": {"tls.key": "c2VjcmV0"},
        "stringData": {"password": "hunter2"},
    }));
    let _ = app.on_message(crate::msg::Msg::Object {
        key,
        result: Ok(Box::new(whole)),
    });
    let text = screen(&mut app, W, H);
    assert!(!text.contains("c2VjcmV0"), "{text}");
    assert!(!text.contains("hunter2"), "{text}");
    assert!(text.contains("tls.key: ••••"), "{text}");
}

#[test]
fn a_new_graph_keeps_the_selection_where_it_was() {
    let mut app = graph_app();
    let web = shop("apps", "Deployment", "web");
    let (x, y) = node_cell(&mut app, &web, 0.8);
    click(&mut app, x, y);
    // A new object appears (another app): the layout changes, the
    // selection stays at the same screen cell.
    let mut objects = fixtures::objects::shop();
    objects.push(fixtures::objects::object(
        "apps/v1",
        "Deployment",
        Some("shop"),
        "audit",
        &[("app.kubernetes.io/name", "audit")],
        None,
        serde_json::json!({"spec": {"replicas": 1}, "status": {"replicas": 1, "readyReplicas": 1}}),
    ));
    fixtures::feed(
        &mut app,
        Feed::Graph,
        Snapshot::Graph(GraphSnapshot::of(fixtures::as_listed(objects))),
    );
    let _ = screen(&mut app, W, H);
    let view = &app.resources.graph;
    let pos = view.position(&web).unwrap();
    let (wx, wy) = view.layout.as_ref().unwrap().center(pos);
    let (sx, sy) = view.plane.to_screen(wx, wy);
    assert!((sx - f64::from(x)).abs() < 1.5 && (sy - f64::from(y)).abs() < 1.5);
    assert_eq!(view.selected.as_ref(), Some(&web));
}

#[test]
fn a_live_relayout_without_a_selection_keeps_the_camera() {
    let mut app = graph_app();
    app.resources.graph.selected = None;
    let web = shop("apps", "Deployment", "web");
    let (x, y) = node_cell(&mut app, &web, 1.3);
    let before = app.resources.graph.plane.camera();
    // The cluster changes shape on its own (a new app): no framing, the
    // zoom stays and what was in the middle stays there.
    let mut objects = fixtures::objects::shop();
    objects.push(fixtures::objects::object(
        "apps/v1",
        "Deployment",
        Some("shop"),
        "audit",
        &[("app.kubernetes.io/name", "audit")],
        None,
        serde_json::json!({"spec": {"replicas": 1}, "status": {"replicas": 1, "readyReplicas": 1}}),
    ));
    fixtures::feed(
        &mut app,
        Feed::Graph,
        Snapshot::Graph(GraphSnapshot::of(fixtures::as_listed(objects))),
    );
    let _ = screen(&mut app, W, H);
    let view = &app.resources.graph;
    assert!(view.selected.is_none());
    assert!((view.plane.camera().zoom - before.zoom).abs() < 1e-9);
    let pos = view.position(&web).unwrap();
    let (wx, wy) = view.layout.as_ref().unwrap().center(pos);
    let (sx, sy) = view.plane.to_screen(wx, wy);
    assert!((sx - f64::from(x)).abs() < 1.5 && (sy - f64::from(y)).abs() < 1.5);
}

#[test]
fn an_empty_graph_still_listing_says_so_instead_of_nothing() {
    let mut app = graph_app();
    // A newer feed (another namespace or kind set) is listing: the old
    // graph has nothing for it yet.
    app.resources.graph.status = Some(crate::source::FeedStatus::Listing);
    app.resources.graph.members.clear();
    app.resources.graph.build();
    let text = screen(&mut app, W, H);
    assert!(!text.contains("Nothing to show"), "{text}");
    assert!(text.contains("Listing what the graph relates"), "{text}");
    // Listed and truly empty: now it says there is nothing.
    app.resources.graph.status = Some(crate::source::FeedStatus::Live);
    let text = screen(&mut app, W, H);
    assert!(!text.contains("Listing what the graph relates"), "{text}");
}

/// Draw the shop's graph with the camera at `zoom` over `key` (the middle
/// of the graph when `None`).
pub fn shop_frame(app: &mut App, key: Option<&NodeKey>, zoom: f64, w: u16, h: u16) -> String {
    let _ = screen(app, w, h);
    let view = &mut app.resources.graph;
    let layout = view.layout.clone().unwrap();
    let (x, y) = key.and_then(|k| view.position(k)).map_or_else(
        || {
            (
                f64::midpoint(layout.bounds.min_x, layout.bounds.max_x),
                f64::midpoint(layout.bounds.min_y, layout.bounds.max_y),
            )
        },
        |p| layout.center(p),
    );
    view.plane.set_target(PlaneCamera { x, y, zoom });
    view.plane.settle();
    screen(app, w, h)
}

#[test]
fn every_zoom_draws_dots_pills_or_cards() {
    let mut app = graph_app();
    let web = shop("apps", "Deployment", "web");
    let dots = shop_frame(&mut app, None, 0.08, W, H);
    assert!(
        dots.chars().any(|c| ('\u{2801}'..='\u{28ff}').contains(&c)),
        "{dots}"
    );
    let pills = shop_frame(&mut app, Some(&web), 0.6, W, H);
    assert!(pills.contains("deploy/web"), "{pills}");
    let cards = shop_frame(&mut app, Some(&web), 1.2, W, H);
    assert!(cards.contains("ready 3/3"), "{cards}");
    assert!(cards.contains('╭'), "{cards}");
}

#[test]
fn the_chips_key_caps_are_buttons() {
    let mut app = graph_app();
    let web = shop("apps", "Deployment", "web");
    let _ = app.go_to_node(web.clone());
    let _ = screen(&mut app, W, H);
    let rect = app
        .regions
        .borrow()
        .keys
        .iter()
        .find(|(a, _)| *a == crate::keymap::Action::GraphDetails)
        .map(|(_, r)| *r)
        .expect("the chip's details button");
    click(&mut app, rect.x + 1, rect.y);
    assert_eq!(app.focus, Focus::Detail, "it opened the detail");
    assert_eq!(
        app.resources.graph.selected.as_ref(),
        Some(&web),
        "not a canvas click"
    );
}
