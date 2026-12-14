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
//! and prints a frame of it with the pane maximized. With
//! `B9S_PREVIEW_LOGS=1` it opens the logs of the first running pod (every
//! container, the last 50 lines, not followed) and prints the logs pane
//! maximized; `B9S_PREVIEW_REDACT=1` prints each log line as `…`. With
//! `B9S_PREVIEW_CONTAINERS=1` it opens the first pod's containers
//! (`enter`) and prints them maximized; `B9S_PREVIEW_KIND=workloads` lists
//! the workloads. An Argo row (`applications.argoproj.io`,
//! `rollouts.argoproj.io`, …) also prints its Argo tabs maximized (a
//! rollout's `AnalysisRuns` listed once). Only GET
//! requests; never run it against a protected context.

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
    let msg = runtime.block_on(crate::cluster::connect(context, generation, None));
    let _ = app.on_message(msg);
    if let crate::cluster::Reach::Error(e) = app.cluster.reach.clone() {
        println!("{}", crate::render_to_text(&mut app, W, H).join("\n"));
        panic!("connecting failed: {} ({})", e.message, e.hint);
    }
    // Run each feed once, as its subscription's first list would.
    let specs = app.wanted_feeds();
    for spec in specs {
        // Synthetic kinds (`helm`, `rbac`) list their sources' reflectors.
        let update = if spec.synthetic.is_some() {
            runtime.block_on(crate::source::first_graph(&spec))
        } else {
            runtime.block_on(crate::source::first_update(&spec))
        };
        let _ = app.on_message(Msg::Feed(Box::new(update)));
    }
    let _ = crate::render_to_text(&mut app, W, H);
    println!("── Resources ──");
    println!("{}", crate::render_to_text(&mut app, W, H).join("\n"));
    assert!(app.feeds.contains_key(&Feed::Table));
    // A synthetic kind's detail is not previewed (a Helm release's would
    // decode its values).
    if app
        .resources
        .resource
        .as_ref()
        .and_then(crate::synthetic::of)
        .is_some()
    {
        return;
    }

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

    preview_argo(&mut app, &runtime, &client, &resource, &name);
    preview_overview(&mut app, &runtime, &client);
    if std::env::var_os("B9S_PREVIEW_CONTAINERS").is_some() {
        preview_containers(&mut app, &runtime);
    }
    if std::env::var_os("B9S_PREVIEW_LOGS").is_some() {
        preview_logs(&mut app, &runtime, &client);
    }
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

/// The first pod's containers (`enter`), listed once, the table maximized;
/// then back.
fn preview_containers(app: &mut App, runtime: &switchy_async::runtime::Runtime) {
    let _ = app.run_action(crate::keymap::Action::Open);
    if !app.in_containers() {
        println!("(not a pod: no containers to preview)");
        return;
    }
    let spec = app
        .wanted_feeds()
        .into_iter()
        .find(|s| s.feed == Feed::Table)
        .expect("the containers' feed");
    let update = runtime.block_on(crate::source::first_graph(&spec));
    let _ = app.on_message(Msg::Feed(Box::new(update)));
    let _ = app.run_action(crate::keymap::Action::PaneMaximize);
    let _ = crate::render_to_text(app, W, H);
    println!("── Containers ──");
    println!("{}", crate::render_to_text(app, W, H).join("\n"));
    let _ = app.run_action(crate::keymap::Action::PaneMaximize);
    let _ = app.run_action(crate::keymap::Action::Escape);
}

/// The overview: its kinds listed once, node metrics read once (both
/// read-only), then back to the resources.
fn preview_overview(
    app: &mut App,
    runtime: &switchy_async::runtime::Runtime,
    client: &b9s_kube::Client,
) {
    let _ = app.run_action(crate::keymap::Action::TabOverview);
    let Some(spec) = app
        .wanted_feeds()
        .into_iter()
        .find(|s| s.feed == Feed::Overview)
    else {
        println!("(nothing to summarize)");
        return;
    };
    let update = runtime.block_on(crate::source::first_graph(&spec));
    let _ = app.on_message(Msg::Feed(Box::new(update)));
    if let Some(identity) = app.metrics_feed.clone() {
        let nodes = runtime
            .block_on(client.node_metrics())
            .map_err(|e| e.to_string());
        let _ = app.on_message(Msg::Metrics(Box::new(crate::metrics::MetricsUpdate {
            identity,
            pods: Ok(None),
            nodes,
            asked_pods: false,
            asked_nodes: true,
        })));
    }
    println!("── Overview ──");
    println!("{}", crate::render_to_text(app, W, H).join("\n"));
    let _ = app.run_action(crate::keymap::Action::TabResources);
}

/// The logs of the first running pod, read once (no follow).
fn preview_logs(
    app: &mut App,
    runtime: &switchy_async::runtime::Runtime,
    client: &b9s_kube::Client,
) {
    let Some(table) = app.resources.table.clone() else {
        println!("(no pods listed)");
        return;
    };
    let status = table.column_index("Status");
    let running = app
        .resources
        .visible
        .iter()
        .position(|i| status.is_some_and(|c| table.rows[*i].cell_text(c) == "Running"));
    let Some(position) = running else {
        println!("(no running pod)");
        return;
    };
    app.resources.list.rows.selected = position;
    let _ = app.open_logs();
    let Some(view) = app.logs.as_ref() else {
        println!("(logs did not open)");
        return;
    };
    let stream = view.stream;
    let targets = view.targets.clone();
    let result = runtime.block_on(crate::streams::resolve_pods(client, &targets));
    let _ = app.on_message(Msg::LogsResolved { stream, result });
    // Several containers: every one.
    if let Some(crate::state::Modal::Choice(choice)) = app.modal.take() {
        let _ = app.choose(choice);
    }
    let Some(plan) = app.logs.as_ref().and_then(|v| v.plan.clone()) else {
        println!("(no log plan)");
        return;
    };
    let stream = app.logs.as_ref().map_or(0, |v| v.stream);
    let redact = std::env::var_os("B9S_PREVIEW_REDACT").is_some();
    let options = b9s_kube::LogOptions {
        follow: false,
        tail_lines: Some(50),
        ..plan.options.clone()
    };
    for (i, source) in plan.sources.iter().enumerate() {
        let options = b9s_kube::LogOptions {
            container: source.container.clone(),
            ..options.clone()
        };
        let lines = runtime.block_on(async {
            let mut out = Vec::new();
            match client.logs(&source.namespace, &source.pod, &options).await {
                Ok(mut s) => {
                    while let Some(Ok(mut line)) = s.next().await {
                        if redact {
                            line.text = "…".to_owned();
                        }
                        out.push((i, line));
                    }
                }
                Err(e) => println!("({}: {e})", source.pod),
            }
            out
        });
        let _ = app.on_message(Msg::Logs {
            stream,
            event: crate::streams::LogEvent::Lines(lines),
        });
    }
    let _ = crate::render_to_text(app, W, H);
    let _ = app.run_action(crate::keymap::Action::PaneMaximize);
    println!("── Logs ──");
    println!("{}", crate::render_to_text(app, W, H).join("\n"));
    let _ = app.close_logs();
}

/// An Argo row's own tabs (Summary, Resources, History; Steps, Analysis),
/// the detail maximized; then back to Describe.
fn preview_argo(
    app: &mut App,
    runtime: &switchy_async::runtime::Runtime,
    client: &b9s_kube::Client,
    resource: &b9s_kube::models::ApiResource,
    name: &str,
) {
    use crate::state::DetailTab as T;
    let Some(tabs) = App::argo_tabs(resource) else {
        return;
    };
    let _ = app.run_action(crate::keymap::Action::PaneMaximize);
    for tab in tabs {
        if !matches!(
            tab,
            T::ArgoSummary
                | T::ArgoResources
                | T::ArgoHistory
                | T::RolloutSteps
                | T::RolloutAnalysis
        ) {
            continue;
        }
        let _ = app.show_detail(tab);
        // What the tab lists besides the object (a rollout's runs, an
        // ApplicationSet's apps), listed once.
        let kind = if crate::argo::is(resource, b9s_kube::models::rollouts::ROLLOUT) {
            Some(b9s_kube::models::rollouts::ANALYSIS_RUN)
        } else if crate::argo::is(resource, b9s_kube::models::argo::APPLICATION_SET) {
            Some(b9s_kube::models::argo::APPLICATION)
        } else {
            None
        };
        if let (Some(kind), Some(key)) = (kind, app.resources.detail.key.clone())
            && let Some(related) = b9s_kube::discovery::find(
                &app.cluster.resources,
                kind,
                &std::collections::BTreeMap::new(),
            )
            .cloned()
        {
            let namespace = app
                .selected_row()
                .and_then(|r| r.namespace().map(str::to_owned));
            let result = runtime
                .block_on(client.list(&related, namespace.as_deref(), None, None))
                .map_err(|e| e.to_string());
            let _ = app.on_related(&key, result);
        }
        let _ = crate::render_to_text(app, W, H);
        println!("── {name}: {} ──", tab.label());
        println!("{}", crate::render_to_text(app, W, H).join("\n"));
    }
    let _ = app.run_action(crate::keymap::Action::PaneMaximize);
    let _ = app.show_detail(T::Describe);
}
