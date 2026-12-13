//! A read-only look at a real cluster, rendered headless:
//!
//! ```sh
//! B9S_PREVIEW_CONTEXT=<context> cargo test -p b9s_app live_preview -- --ignored --nocapture
//! ```
//!
//! Connects as the app does ([`crate::cluster::connect`]), lists the kind
//! (`B9S_PREVIEW_KIND`, default `pods`) in `B9S_PREVIEW_NAMESPACE` (default:
//! the context's) through the feeds' reflectors
//! ([`crate::source::first_update`]), fetches the
//! first row, and prints a 160×45 frame of the table and of its Describe
//! tab. With `B9S_PREVIEW_GRAPH=1` it then switches to the graph, lists
//! every kind it relates once (Secrets and `ConfigMaps` as metadata only)
//! and prints a frame of it with the pane maximized. Only GET requests;
//! never run it against a protected context.

use crate::msg::Msg;
use crate::source::Feed;
use crate::state::{App, Launch};

const W: u16 = 160;
const H: u16 = 45;

#[test]
#[ignore = "talks to a real cluster; set B9S_PREVIEW_CONTEXT"]
fn live_preview() {
    let Ok(context) = std::env::var("B9S_PREVIEW_CONTEXT") else {
        eprintln!("B9S_PREVIEW_CONTEXT is not set; skipping");
        return;
    };
    let config = b9s_config::load().map_or_default(|l| l.config);
    assert!(
        !config.context_settings(&context).protected,
        "{context} is protected: the preview runs only against unprotected contexts"
    );
    let mut app = App::new(Launch {
        config,
        context: Some(context.clone()),
        namespace: std::env::var("B9S_PREVIEW_NAMESPACE").ok(),
        ..Launch::default()
    });
    if let Ok(kind) = std::env::var("B9S_PREVIEW_KIND") {
        app.resources.kind = kind;
    }
    let runtime = switchy_async::Builder::new().build().expect("runtime");
    let _ = app.connect();
    let generation = app.cluster.generation;
    let msg = runtime.block_on(crate::cluster::connect(context, generation));
    let _ = app.on_message(msg);
    if let crate::cluster::Reach::Error(e) = app.cluster.reach.clone() {
        println!("{}", crate::render_to_text(&mut app, W, H).join("\n"));
        panic!("connecting failed: {} ({})", e.message, e.hint);
    }
    // Run each feed once, as its subscription's first list would.
    let specs = app.wanted_feeds();
    for spec in specs {
        let update = runtime.block_on(crate::source::first_update(&spec));
        let _ = app.on_message(Msg::Feed(Box::new(update)));
    }
    let _ = crate::render_to_text(&mut app, W, H);
    println!("── Resources ──");
    println!("{}", crate::render_to_text(&mut app, W, H).join("\n"));
    assert!(app.feeds.contains_key(&Feed::Table));

    // The first row's Describe tab.
    let _ = app.show_detail(crate::state::DetailTab::Describe);
    let key = app.resources.detail.key.clone();
    let (Some(key), Some(client), Some(resource), Some(row)) = (
        key,
        app.cluster.client.clone(),
        app.resources.resource.clone(),
        app.selected_row().cloned(),
    ) else {
        println!("(no rows to describe)");
        return;
    };
    let name = crate::browse::row_name(&row, Some(0));
    let namespace = row.namespace().map(str::to_owned);
    let result = runtime
        .block_on(client.get(&resource, namespace.as_deref(), &name))
        .map(Box::new)
        .map_err(|e| e.to_string());
    let _ = app.on_message(Msg::Object { key, result });
    println!("── Describe ──");
    println!("{}", crate::render_to_text(&mut app, W, H).join("\n"));

    if std::env::var_os("B9S_PREVIEW_GRAPH").is_none() {
        return;
    }
    let _ = app.toggle_graph();
    let spec = app
        .wanted_feeds()
        .into_iter()
        .find(|s| s.feed == Feed::Graph)
        .expect("the graph's feed");
    let update = runtime.block_on(crate::source::first_graph(&spec));
    let _ = app.on_message(Msg::Feed(Box::new(update)));
    let _ = crate::render_to_text(&mut app, W, H);
    let _ = app.run_action(crate::keymap::Action::PaneMaximize);
    let _ = crate::render_to_text(&mut app, W, H);
    println!("── Graph ──");
    println!("{}", crate::render_to_text(&mut app, W, H).join("\n"));
}
