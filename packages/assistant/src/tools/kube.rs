//! The read tools: the screen, discovery, objects, events, logs, the graph,
//! health, usage, RBAC, Helm releases, saved filters and port-forwards.
//!
//! Each reads the cluster through [`Cluster`](super::Cluster) (or asks the
//! app for what only it knows) and returns compact JSON. Whatever they
//! return is redacted afterwards ([`super::redact`]); the objects they read
//! are redacted as soon as they arrive too, so a Secret's values are not
//! even passed to the app to describe.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use b9s_assistant_models::{HostQuery, Render, Screen, Target};
use b9s_graph::{ResourceGraph, Selection};
use b9s_kube::LogOptions;
use b9s_kube::models::{ApiResource, Object, Timestamp};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::redact::redact;
use super::{NoInput, ToolEnv, ToolError, ToolSpec, limit, run, schema, tool_error};

/// Every read tool.
pub const SPECS: [ToolSpec; 19] = [
    ToolSpec {
        name: "read_screen",
        description: "What the user is looking at in b9s now: the context (and whether it is protected), the namespace, the tab, the kind and filter, the selected object, the Detail tab, the logs' query and level counts, the graph's selection, marked rows, and what the user did recently.",
        read_only: true,
        schema: schema::<NoInput>,
    },
    ToolSpec {
        name: "open",
        description: "Take the user's screen somewhere: `what` is `kind` (a kind's table, with `namespace` and a b9s `filter`), `object` (one object with a Detail `tab`: describe, yaml, events or logs), `graph` (the graph with a `selection` such as `+deploy/web+`), `overview`, `events` or `port_forwards`. It never switches context.",
        read_only: true,
        schema: schema::<OpenInput>,
    },
    ToolSpec {
        name: "list_kinds",
        description: "The kinds the cluster serves (discovery): name (`plural.group`), kind, namespaced, short names, verbs. `filter` keeps names containing it.",
        read_only: true,
        schema: schema::<ListKindsInput>,
    },
    ToolSpec {
        name: "list",
        description: "List objects of a kind as `kubectl get` shows them (the server's table columns). `namespace` (else the one shown; `all_namespaces` for every one), `label_selector`, `field_selector`, and a b9s selection `filter` (`status:crashloop`, `restarts:>3`, `name:web-*`, `label:app=web`). Capped by `limit` (default 200).",
        read_only: true,
        schema: schema::<ListInput>,
    },
    ToolSpec {
        name: "get",
        description: "One object as YAML (`kubectl get -o yaml`, managedFields left out). Secret values are never shown: each becomes `<redacted, N bytes>`.",
        read_only: true,
        schema: schema::<ObjectInput>,
    },
    ToolSpec {
        name: "describe",
        description: "`kubectl describe` of one object, as b9s shows it (conditions, containers, state, mounts, owners).",
        read_only: true,
        schema: schema::<ObjectInput>,
    },
    ToolSpec {
        name: "events",
        description: "Events of one object (`kind` and `name`) or of a namespace, warnings first, newest first. Capped by `limit` (default 50).",
        read_only: true,
        schema: schema::<EventsInput>,
    },
    ToolSpec {
        name: "logs",
        description: "Log lines of a pod, or of a workload's or CronJob's pods (`kind` defaults to pod), parsed as b9s parses them: each line's level when its format states one (JSON, logfmt, klog, the user's formats), and counts per level. `container`, `previous` (before the last restart), `since_seconds`, `tail` (lines per container, default 200), and a b9s logs `query` (`level:warn`, `f.status:>=500`, words, `!word`, `or`).",
        read_only: true,
        schema: schema::<LogsInput>,
    },
    ToolSpec {
        name: "related",
        description: "Objects related through owners, selectors, routes and uses, with b9s's graph selection syntax: `+deploy/web+` (web and everything up and downstream), `svc/api+` (what the service routes to), `+pod/web-1` (what owns or selects it), `status:failed`. Returns the nodes with their health and the edges between them.",
        read_only: true,
        schema: schema::<RelatedInput>,
    },
    ToolSpec {
        name: "used_by",
        description: "What uses a Secret, ConfigMap, PersistentVolumeClaim, ServiceAccount, PriorityClass or StorageClass: the pods, and the workloads whose pod templates reference it, with how (env, envFrom, volume, projected volume, imagePullSecrets, serviceAccountName, priorityClassName, volumeClaimTemplates, storageClassName). Names only: no values.",
        read_only: true,
        schema: schema::<ObjectInput>,
    },
    ToolSpec {
        name: "problems",
        description: "The overview's summary of a namespace (or every namespace): nodes (ready, cordoned), pod counts, what is failing or degraded (crash loops, image pulls, unready workloads, failed jobs, pending claims) and recent warning events.",
        read_only: true,
        schema: schema::<ScopeInput>,
    },
    ToolSpec {
        name: "metrics",
        description: "CPU and memory use from metrics-server (`kubectl top`): pods in a namespace (or every namespace), and nodes with `nodes`.",
        read_only: true,
        schema: schema::<MetricsInput>,
    },
    ToolSpec {
        name: "who_can",
        description: "Who RBAC lets do something: `query` as `verb resource [name] [-n namespace | -A]` (`get pods -n shop`, `delete deployments.apps`). Lists subjects with the binding and role that grant it.",
        read_only: true,
        schema: schema::<QueryInput>,
    },
    ToolSpec {
        name: "what_can",
        description: "What a subject may do under RBAC: `subject` as `ServiceAccount shop/ci`, `User alice` or `Group devs`.",
        read_only: true,
        schema: schema::<SubjectInput>,
    },
    ToolSpec {
        name: "can_i",
        description: "Ask the server whether the user b9s runs as may do something (`kubectl auth can-i`): `query` as `verb resource [name] [-n namespace]`.",
        read_only: true,
        schema: schema::<QueryInput>,
    },
    ToolSpec {
        name: "helm_releases",
        description: "Helm releases in a namespace (or every namespace): name, revision, status, last updated. Release values and manifests are never shown.",
        read_only: true,
        schema: schema::<ScopeInput>,
    },
    ToolSpec {
        name: "helm_history",
        description: "A Helm release's revisions: revision, status, chart, app version, description, updated. Values and manifests are never shown.",
        read_only: true,
        schema: schema::<ReleaseInput>,
    },
    ToolSpec {
        name: "saved_filters",
        description: "The user's saved filters: label and filter (`@label` in a filter expands to it).",
        read_only: true,
        schema: schema::<NoInput>,
    },
    ToolSpec {
        name: "port_forwards",
        description: "The port-forwards b9s started: id, target, local address, state, traffic.",
        read_only: true,
        schema: schema::<NoInput>,
    },
];

/// The kinds `related` lists, by `(group, plural)` (b9s's graph's, as in
/// the app's `graph_input::GRAPH_KINDS`, without Nodes).
const GRAPH_KINDS: &[(&str, &str)] = &[
    ("", "pods"),
    ("apps", "replicasets"),
    ("apps", "deployments"),
    ("apps", "statefulsets"),
    ("apps", "daemonsets"),
    ("batch", "jobs"),
    ("batch", "cronjobs"),
    ("", "services"),
    ("networking.k8s.io", "ingresses"),
    ("", "configmaps"),
    ("", "secrets"),
    ("", "persistentvolumeclaims"),
    ("", "serviceaccounts"),
    ("autoscaling", "horizontalpodautoscalers"),
    ("policy", "poddisruptionbudgets"),
    ("networking.k8s.io", "networkpolicies"),
    ("gateway.networking.k8s.io", "gateways"),
    ("gateway.networking.k8s.io", "httproutes"),
];

/// Most pods `logs` reads.
const MAX_LOG_PODS: usize = 8;
/// Most lines `logs` returns in all.
const MAX_LOG_LINES: usize = 2000;

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct OpenInput {
    /// `kind`, `object`, `graph`, `overview`, `events` or `port_forwards`.
    what: String,
    /// The kind (for `kind` and `object`).
    #[serde(default)]
    kind: Option<String>,
    /// The namespace (`""`: every namespace).
    #[serde(default)]
    namespace: Option<String>,
    /// The object's name (for `object`).
    #[serde(default)]
    name: Option<String>,
    /// The Detail tab (for `object`): describe, yaml, events, logs.
    #[serde(default)]
    tab: Option<String>,
    /// A b9s filter (for `kind`).
    #[serde(default)]
    filter: Option<String>,
    /// A graph selection (for `graph`).
    #[serde(default)]
    selection: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ListKindsInput {
    /// Keep names containing this.
    #[serde(default)]
    filter: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ListInput {
    /// The kind (`pods`, `deploy`, `Deployment`, `ingresses.networking.k8s.io`).
    kind: String,
    /// The namespace (else the one shown).
    #[serde(default)]
    namespace: Option<String>,
    /// Every namespace.
    #[serde(default)]
    all_namespaces: Option<bool>,
    /// A label selector (`app=web,tier!=db`).
    #[serde(default)]
    label_selector: Option<String>,
    /// A field selector (`status.phase=Running`).
    #[serde(default)]
    field_selector: Option<String>,
    /// A b9s selection (`status:crashloop restarts:>3`).
    #[serde(default)]
    filter: Option<String>,
    /// Most rows (default 200, at most 1000).
    #[serde(default)]
    limit: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ObjectInput {
    /// The kind.
    kind: String,
    /// The namespace (else the one shown, else `default`).
    #[serde(default)]
    namespace: Option<String>,
    /// The name.
    name: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct EventsInput {
    /// The object's kind (with `name`).
    #[serde(default)]
    kind: Option<String>,
    /// The object's name.
    #[serde(default)]
    name: Option<String>,
    /// The namespace (else the one shown).
    #[serde(default)]
    namespace: Option<String>,
    /// Most events (default 50, at most 500).
    #[serde(default)]
    limit: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct LogsInput {
    /// `pod` (default), a workload kind (`deploy`, `sts`, `ds`, `rs`, `job`) or `cronjob`.
    #[serde(default)]
    kind: Option<String>,
    /// The name.
    name: String,
    /// The namespace (else the one shown).
    #[serde(default)]
    namespace: Option<String>,
    /// One container (else every container).
    #[serde(default)]
    container: Option<String>,
    /// The previous container's logs (before its last restart).
    #[serde(default)]
    previous: Option<bool>,
    /// Only lines newer than this.
    #[serde(default)]
    since_seconds: Option<i64>,
    /// Lines per container (default 200, at most 2000).
    #[serde(default)]
    tail: Option<u32>,
    /// A b9s logs query (`level:warn`, `f.status:>=500`, words).
    #[serde(default)]
    query: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RelatedInput {
    /// A b9s graph selection (`+deploy/web+`).
    selection: String,
    /// The namespace (else the one shown).
    #[serde(default)]
    namespace: Option<String>,
    /// Every namespace.
    #[serde(default)]
    all_namespaces: Option<bool>,
    /// Most nodes (default 100, at most 400).
    #[serde(default)]
    limit: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ScopeInput {
    /// The namespace (else the one shown).
    #[serde(default)]
    namespace: Option<String>,
    /// Every namespace.
    #[serde(default)]
    all_namespaces: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct MetricsInput {
    /// The namespace (else the one shown).
    #[serde(default)]
    namespace: Option<String>,
    /// Every namespace.
    #[serde(default)]
    all_namespaces: Option<bool>,
    /// Nodes too.
    #[serde(default)]
    nodes: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct QueryInput {
    /// `verb resource [name] [-n namespace | -A]`.
    query: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SubjectInput {
    /// `ServiceAccount shop/ci`, `User alice`, `Group devs`.
    subject: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ReleaseInput {
    /// The release's namespace (else the one shown).
    #[serde(default)]
    namespace: Option<String>,
    /// The release.
    release: String,
}

/// Run read tool `name`, or `None` when it is not one.
pub async fn call(env: &ToolEnv, name: &str, arguments: Value) -> Option<Result<Value, ToolError>> {
    Some(match name {
        "read_screen" => run(arguments, |NoInput {}| env.host(HostQuery::Screen)).await,
        "open" => run(arguments, |input: OpenInput| open(env, input)).await,
        "list_kinds" => run(arguments, |input: ListKindsInput| list_kinds(env, input)).await,
        "list" => run(arguments, |input: ListInput| list(env, input)).await,
        "get" => run(arguments, |input: ObjectInput| get(env, input)).await,
        "describe" => run(arguments, |input: ObjectInput| describe(env, input)).await,
        "events" => run(arguments, |input: EventsInput| events(env, input)).await,
        "logs" => run(arguments, |input: LogsInput| logs(env, input)).await,
        "related" => run(arguments, |input: RelatedInput| related(env, input)).await,
        "used_by" => run(arguments, |input: ObjectInput| used_by(env, input)).await,
        "problems" => {
            run(arguments, |input: ScopeInput| async move {
                let namespace = scope(env, input.namespace, input.all_namespaces);
                env.host(HostQuery::Render(Render::Problems { namespace }))
                    .await
            })
            .await
        }
        "metrics" => run(arguments, |input: MetricsInput| metrics(env, input)).await,
        "who_can" => run(arguments, |input: QueryInput| who_can(env, input)).await,
        "what_can" => run(arguments, |input: SubjectInput| what_can(env, input)).await,
        "can_i" => run(arguments, |input: QueryInput| can_i(env, input)).await,
        "helm_releases" => run(arguments, |input: ScopeInput| helm_releases(env, input)).await,
        "helm_history" => run(arguments, |input: ReleaseInput| helm_history(env, input)).await,
        "saved_filters" => {
            run(arguments, |NoInput {}| async {
                Ok(json!({ "filters": env.saved_filters() }))
            })
            .await
        }
        "port_forwards" => run(arguments, |NoInput {}| env.host(HostQuery::PortForwards)).await,
        _ => return None,
    })
}

// -- Helpers -----------------------------------------------------------------

/// The namespace to read: every one with `all`, else the one asked for,
/// else the one shown (`None`: every namespace).
pub(super) fn scope(env: &ToolEnv, namespace: Option<String>, all: Option<bool>) -> Option<String> {
    if all == Some(true) {
        return None;
    }
    namespace
        .filter(|n| !n.trim().is_empty())
        .or_else(|| env.env().namespace.clone())
}

/// Discovery: the app's, else asked for.
pub(super) async fn resources(env: &ToolEnv) -> Result<Arc<Vec<ApiResource>>, ToolError> {
    let context = env.env();
    if !context.resources.is_empty() {
        return Ok(Arc::clone(&context.resources));
    }
    Ok(Arc::new(env.cluster()?.discover().await?))
}

/// The resource `kind` names.
async fn resolve(env: &ToolEnv, kind: &str) -> Result<ApiResource, ToolError> {
    let resources = resources(env).await?;
    b9s_kube::discovery::find(&resources, kind, &env.env().aliases)
        .cloned()
        .ok_or_else(|| {
            tool_error(
                "UNKNOWN_KIND",
                format!("the cluster serves no kind `{kind}` (b9s.list_kinds lists them)"),
            )
        })
}

/// The namespace for one object of `resource`: the one asked for, else
/// the one shown, else `default` (`None` for cluster-scoped kinds).
fn object_namespace(
    env: &ToolEnv,
    resource: &ApiResource,
    namespace: Option<String>,
) -> Option<String> {
    resource.namespaced.then(|| {
        namespace
            .filter(|n| !n.trim().is_empty())
            .or_else(|| env.env().namespace.clone())
            .unwrap_or_else(|| "default".to_owned())
    })
}

/// `object`, redacted, without `managedFields`.
fn cleaned(object: Object) -> Value {
    let mut value = object.into_value();
    if let Some(meta) = value.get_mut("metadata").and_then(Value::as_object_mut) {
        meta.remove("managedFields");
    }
    redact(&mut value);
    value
}

/// An age like `kubectl get` shows (`5m`, `3h`, `2d`).
fn age(from: Option<Timestamp>, now: Timestamp) -> String {
    from.map_or_else(String::new, |from| from.age_at(now))
}

/// A kind resolver for selections, from discovery.
fn kind_names(resources: &[ApiResource]) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for r in resources {
        for name in std::iter::once(&r.plural)
            .chain(std::iter::once(&r.singular))
            .chain(r.short_names.iter())
        {
            out.entry(name.to_ascii_lowercase())
                .or_insert_with(|| r.kind.clone());
        }
    }
    out
}

fn parse_selection(text: &str, resources: &[ApiResource]) -> Result<Selection, ToolError> {
    let names = kind_names(resources);
    Selection::parse_with(text, &|name| names.get(&name.to_ascii_lowercase()).cloned())
        .map_err(|e| tool_error("INVALID_SELECTION", e.to_string()))
}

// -- Tools -------------------------------------------------------------------

async fn open(env: &ToolEnv, input: OpenInput) -> Result<Value, ToolError> {
    let namespace = input.namespace.clone();
    let target = match input.what.as_str() {
        "kind" => Target::Kind {
            kind: input
                .kind
                .ok_or_else(|| tool_error("INVALID_ARGUMENTS", "`kind` needs a kind"))?,
            namespace,
            filter: input.filter,
        },
        "object" => Target::Object {
            kind: input
                .kind
                .ok_or_else(|| tool_error("INVALID_ARGUMENTS", "`object` needs a kind"))?,
            namespace,
            name: input
                .name
                .ok_or_else(|| tool_error("INVALID_ARGUMENTS", "`object` needs a name"))?,
            tab: input.tab,
        },
        "graph" => Target::Graph {
            selection: input.selection,
        },
        "overview" => Target::Screen {
            screen: Screen::Overview,
        },
        "events" => Target::Screen {
            screen: Screen::Events,
        },
        "port_forwards" => Target::Screen {
            screen: Screen::PortForwards,
        },
        other => {
            return Err(tool_error(
                "INVALID_ARGUMENTS",
                format!(
                    "`what` is kind, object, graph, overview, events or port_forwards, not `{other}`"
                ),
            ));
        }
    };
    env.host(HostQuery::Open(target)).await
}

async fn list_kinds(env: &ToolEnv, input: ListKindsInput) -> Result<Value, ToolError> {
    let resources = resources(env).await?;
    let filter = input.filter.unwrap_or_default().to_ascii_lowercase();
    let kinds: Vec<Value> = resources
        .iter()
        .filter(|r| {
            filter.is_empty()
                || r.plural.contains(&filter)
                || r.kind.to_ascii_lowercase().contains(&filter)
                || r.group.contains(&filter)
        })
        .map(|r| {
            json!({
                "name": if r.group.is_empty() { r.plural.clone() } else { format!("{}.{}", r.plural, r.group) },
                "kind": r.kind,
                "version": r.version,
                "namespaced": r.namespaced,
                "short_names": r.short_names,
                "verbs": r.verbs,
            })
        })
        .collect();
    Ok(json!({ "kinds": kinds }))
}

async fn list(env: &ToolEnv, input: ListInput) -> Result<Value, ToolError> {
    let resource = resolve(env, &input.kind).await?;
    let namespace = if resource.namespaced {
        scope(env, input.namespace, input.all_namespaces)
    } else {
        None
    };
    let cluster = env.cluster()?;
    let max = limit(input.limit, 200, 1000);
    // A b9s selection picks the rows through the graph's reading of them.
    let keep: Option<BTreeSet<(String, String)>> = match input.filter.as_deref() {
        Some(filter) if !filter.trim().is_empty() => {
            let resources = resources(env).await?;
            let selection = parse_selection(filter, &resources)?;
            let objects = cluster
                .list(
                    &resource,
                    namespace.as_deref(),
                    input.label_selector.as_deref(),
                    input.field_selector.as_deref(),
                )
                .await?;
            let objects = objects.into_iter().map(|o| Object(cleaned(o)));
            let graph = ResourceGraph::new(objects);
            Some(
                selection
                    .select(&graph)
                    .into_iter()
                    .map(|i| {
                        let node = graph.node(i);
                        (
                            node.namespace().unwrap_or_default().to_owned(),
                            node.name().to_owned(),
                        )
                    })
                    .collect(),
            )
        }
        _ => None,
    };
    let table = cluster
        .list_table(
            &resource,
            namespace.as_deref(),
            input.label_selector.as_deref(),
            input.field_selector.as_deref(),
        )
        .await?;
    let columns: Vec<String> = table
        .column_definitions
        .iter()
        .filter(|c| c.priority == 0)
        .map(|c| c.name.clone())
        .collect();
    let indices: Vec<usize> = table
        .column_definitions
        .iter()
        .enumerate()
        .filter(|(_, c)| c.priority == 0)
        .map(|(i, _)| i)
        .collect();
    let mut rows = Vec::new();
    let mut total = 0;
    for row in &table.rows {
        let ns = row.namespace().unwrap_or_default().to_owned();
        let name = row.name().unwrap_or_default().to_owned();
        if let Some(keep) = &keep
            && !keep.contains(&(ns.clone(), name))
        {
            continue;
        }
        total += 1;
        if rows.len() >= max {
            continue;
        }
        let mut cells = serde_json::Map::new();
        if namespace.is_none() && resource.namespaced {
            cells.insert("Namespace".to_owned(), json!(ns));
        }
        for (column, index) in columns.iter().zip(&indices) {
            cells.insert(column.clone(), json!(row.cell_text(*index)));
        }
        rows.push(Value::Object(cells));
    }
    Ok(json!({
        "kind": resource.kind,
        "namespace": namespace.unwrap_or_else(|| "(every namespace)".to_owned()),
        "total": total,
        "rows": rows,
    }))
}

async fn get(env: &ToolEnv, input: ObjectInput) -> Result<Value, ToolError> {
    let resource = resolve(env, &input.kind).await?;
    let namespace = object_namespace(env, &resource, input.namespace);
    let object = env
        .cluster()?
        .get(&resource, namespace.as_deref(), &input.name)
        .await?;
    Ok(json!({ "yaml": b9s_yaml::to_string(&cleaned(object)) }))
}

async fn describe(env: &ToolEnv, input: ObjectInput) -> Result<Value, ToolError> {
    let resource = resolve(env, &input.kind).await?;
    let namespace = object_namespace(env, &resource, input.namespace);
    let object = env
        .cluster()?
        .get(&resource, namespace.as_deref(), &input.name)
        .await?;
    env.host(HostQuery::Render(Render::Describe(Box::new(cleaned(
        object,
    )))))
    .await
}

async fn events(env: &ToolEnv, input: EventsInput) -> Result<Value, ToolError> {
    let resource = resolve(env, "events").await?;
    let namespace = scope(env, input.namespace, None);
    let mut fields = Vec::new();
    if let Some(name) = &input.name {
        fields.push(format!("involvedObject.name={name}"));
    }
    if let (Some(kind), Some(_)) = (&input.kind, &input.name) {
        // The involved object's kind as the API writes it (`Pod`).
        let kind = match resolve(env, kind).await {
            Ok(r) => r.kind,
            Err(_) => kind.clone(),
        };
        fields.push(format!("involvedObject.kind={kind}"));
    }
    let field_selector = (!fields.is_empty()).then(|| fields.join(","));
    let mut events = env
        .cluster()?
        .list(
            &resource,
            namespace.as_deref(),
            None,
            field_selector.as_deref(),
        )
        .await?;
    let at = |e: &Object| {
        e.str_at("/lastTimestamp")
            .or_else(|| e.str_at("/eventTime"))
            .or_else(|| e.str_at("/metadata/creationTimestamp"))
            .unwrap_or_default()
            .to_owned()
    };
    events.sort_by(|a, b| {
        let warning = |e: &Object| e.str_at("/type") != Some("Warning");
        warning(a).cmp(&warning(b)).then_with(|| at(b).cmp(&at(a)))
    });
    let max = limit(input.limit, 50, 500);
    let total = events.len();
    let out: Vec<Value> = events
        .iter()
        .take(max)
        .map(|e| {
            json!({
                "type": e.str_at("/type"),
                "reason": e.str_at("/reason"),
                "object": format!(
                    "{}/{}",
                    e.str_at("/involvedObject/kind").unwrap_or_default(),
                    e.str_at("/involvedObject/name").unwrap_or_default()
                ),
                "namespace": e.namespace(),
                "message": e.str_at("/message"),
                "count": e.pointer("/count"),
                "last": at(e),
            })
        })
        .collect();
    Ok(json!({ "total": total, "events": out }))
}

/// The pods a logs call reads: the pod, or the pods a workload selects
/// (a `CronJob`'s through its Jobs).
async fn log_pods(
    env: &ToolEnv,
    kind: &str,
    namespace: &str,
    name: &str,
) -> Result<Vec<Object>, ToolError> {
    let cluster = env.cluster()?;
    let pods = resolve(env, "pods").await?;
    let resource = resolve(env, kind).await?;
    if resource.kind == "Pod" {
        return Ok(vec![cluster.get(&pods, Some(namespace), name).await?]);
    }
    let selector = |object: &Object| -> Option<String> {
        let labels = object.pointer("/spec/selector/matchLabels")?.as_object()?;
        let parts: Vec<String> = labels
            .iter()
            .filter_map(|(k, v)| Some(format!("{k}={}", v.as_str()?)))
            .collect();
        (!parts.is_empty()).then(|| parts.join(","))
    };
    if resource.kind == "CronJob" {
        let jobs = resolve(env, "jobs").await?;
        let mut out = Vec::new();
        for job in cluster.list(&jobs, Some(namespace), None, None).await? {
            if job.owner_references().iter().any(|o| o.name == name) {
                let label = format!("job-name={}", job.name());
                out.extend(
                    cluster
                        .list(&pods, Some(namespace), Some(&label), None)
                        .await?,
                );
            }
        }
        return Ok(out);
    }
    let object = cluster.get(&resource, Some(namespace), name).await?;
    let label = selector(&object).ok_or_else(|| {
        tool_error(
            "NO_PODS",
            format!(
                "{} {name} selects no pods (no spec.selector.matchLabels)",
                resource.kind
            ),
        )
    })?;
    cluster
        .list(&pods, Some(namespace), Some(&label), None)
        .await
}

async fn logs(env: &ToolEnv, input: LogsInput) -> Result<Value, ToolError> {
    let namespace = scope(env, input.namespace, None).unwrap_or_else(|| "default".to_owned());
    let kind = input.kind.unwrap_or_else(|| "pod".to_owned());
    let mut pods = log_pods(env, &kind, &namespace, &input.name).await?;
    let total_pods = pods.len();
    pods.truncate(MAX_LOG_PODS);
    let tail = limit(input.tail, 200, 2000);
    let query = input
        .query
        .as_deref()
        .filter(|q| !q.trim().is_empty())
        .map(|q| {
            let saved = env.saved_filters();
            b9s_logs::Query::parse(q, &|label| saved.get(label).cloned())
        });
    let cluster = env.cluster()?;
    let rules = Arc::clone(&env.env().log_rules);
    let mut lines = Vec::new();
    let mut counts: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut errors = Vec::new();
    for pod in &pods {
        let containers: Vec<String> = input.container.as_ref().map_or_else(
            || {
                pod.pointer("/spec/containers")
                    .and_then(Value::as_array)
                    .map_or_else(Vec::new, |cs| {
                        cs.iter()
                            .filter_map(|c| c.get("name")?.as_str().map(str::to_owned))
                            .collect()
                    })
            },
            |c| vec![c.clone()],
        );
        let labels = pod.labels();
        for container in containers {
            let options = LogOptions {
                container: Some(container.clone()),
                previous: input.previous.unwrap_or(false),
                since_seconds: input.since_seconds,
                tail_lines: Some(i64::try_from(tail).unwrap_or(200)),
                ..LogOptions::default()
            };
            let read = match cluster.logs(&namespace, pod.name(), &options).await {
                Ok(read) => read,
                Err(e) => {
                    errors.push(format!("{}/{container}: {}", pod.name(), e.message));
                    continue;
                }
            };
            let detector = rules.detector(&b9s_logs::SourceFacts {
                namespace: &namespace,
                pod: pod.name(),
                container: Some(&container),
                labels: &labels,
            });
            for text in read {
                let record = detector.parse(&text);
                if let Some(query) = &query
                    && !query.matches(&b9s_logs::Facts {
                        text: &text,
                        record: &record,
                        pod: pod.name(),
                        container: &container,
                        revision: "",
                    })
                {
                    continue;
                }
                let level = record.level.map_or("none", b9s_logs::Level::name);
                *counts.entry(level).or_default() += 1;
                if lines.len() < MAX_LOG_LINES {
                    lines.push(json!({
                        "pod": pod.name(),
                        "container": container,
                        "level": record.level.map(b9s_logs::Level::name),
                        "text": text,
                    }));
                }
            }
        }
    }
    let mut out = json!({
        "namespace": namespace,
        "pods": pods.iter().map(Object::name).collect::<Vec<_>>(),
        "levels": counts,
        "lines": lines,
    });
    if total_pods > pods.len() {
        out["note"] = json!(format!("read {} of {total_pods} pods", pods.len()));
    }
    if !errors.is_empty() {
        out["errors"] = json!(errors);
    }
    if let Some(query) = &query
        && !query.problems.is_empty()
    {
        out["query_problems"] = json!(query.problems);
    }
    Ok(out)
}

async fn related(env: &ToolEnv, input: RelatedInput) -> Result<Value, ToolError> {
    let resources = resources(env).await?;
    let selection = parse_selection(&input.selection, &resources)?;
    let namespace = scope(env, input.namespace, input.all_namespaces);
    let cluster = env.cluster()?;
    let mut objects = Vec::new();
    for (group, plural) in GRAPH_KINDS {
        let Some(resource) = resources.iter().find(|r| {
            r.group == *group && r.plural == *plural && r.verbs.iter().any(|v| v == "list")
        }) else {
            continue;
        };
        // Secrets and ConfigMaps relate by name: their metadata is enough.
        let listed = if matches!(*plural, "secrets" | "configmaps") {
            cluster
                .list_metadata(resource, namespace.as_deref(), None)
                .await
        } else {
            cluster
                .list(resource, namespace.as_deref(), None, None)
                .await
        };
        match listed {
            Ok(list) => objects.extend(list.into_iter().map(|o| Object(cleaned(o)))),
            Err(e) if e.code == "FORBIDDEN" || e.code == "NOT_FOUND" => {}
            Err(e) => return Err(e),
        }
    }
    let graph = ResourceGraph::new(objects);
    let selected = selection.select(&graph);
    let max = limit(input.limit, 100, 400);
    let shown: BTreeSet<usize> = selected.iter().copied().take(max).collect();
    let nodes: Vec<Value> = shown
        .iter()
        .map(|i| {
            let node = graph.node(*i);
            json!({
                "object": node.label(),
                "namespace": node.namespace(),
                "health": node.health.name(),
                "status": node.status_text,
                "ready": node.ready.map(|(r, w)| format!("{r}/{w}")),
                "restarts": node.restarts,
            })
        })
        .collect();
    let edges: Vec<Value> = graph
        .edges()
        .iter()
        .filter(|e| shown.contains(&e.from) && shown.contains(&e.to))
        .map(|e| {
            json!({
                "from": graph.node(e.from).label(),
                "to": graph.node(e.to).label(),
                "kind": e.kind.name(),
            })
        })
        .collect();
    Ok(json!({
        "selection": input.selection,
        "matched": selected.len(),
        "nodes": nodes,
        "edges": edges,
    }))
}

/// The kinds whose pod specs (or claims) can use something: `(group,
/// plural)`.
const USER_KINDS: [(&str, &str); 10] = [
    ("", "pods"),
    ("apps", "deployments"),
    ("apps", "statefulsets"),
    ("apps", "daemonsets"),
    ("apps", "replicasets"),
    ("", "replicationcontrollers"),
    ("batch", "jobs"),
    ("batch", "cronjobs"),
    ("", "persistentvolumeclaims"),
    ("", "persistentvolumes"),
];

async fn used_by(env: &ToolEnv, input: ObjectInput) -> Result<Value, ToolError> {
    let resource = resolve(env, &input.kind).await?;
    if !b9s_graph::used_by::applies(&resource.group, &resource.kind) {
        return Err(tool_error(
            "INVALID_ARGUMENTS",
            format!(
                "used_by answers for Secrets, ConfigMaps, PersistentVolumeClaims, ServiceAccounts, PriorityClasses and StorageClasses, not {}",
                resource.kind
            ),
        ));
    }
    let namespace = resource.namespaced.then(|| {
        input
            .namespace
            .filter(|n| !n.trim().is_empty())
            .or_else(|| env.env().namespace.clone())
            .unwrap_or_else(|| "default".to_owned())
    });
    let resources = resources(env).await?;
    let cluster = env.cluster()?;
    let storage = resource.kind == "StorageClass";
    let mut objects = Vec::new();
    let mut hidden = Vec::new();
    for (group, plural) in USER_KINDS {
        if !storage && matches!(plural, "persistentvolumeclaims" | "persistentvolumes") {
            continue;
        }
        let Some(kind) = resources.iter().find(|r| {
            r.group == group && r.plural == plural && r.verbs.iter().any(|v| v == "list")
        }) else {
            continue;
        };
        let scope = if kind.namespaced {
            namespace.as_deref()
        } else {
            None
        };
        match cluster.list(kind, scope, None, None).await {
            Ok(list) => objects.extend(list.into_iter().map(|o| {
                let mut o = o;
                o.fill_type(&kind.api_version(), &kind.kind);
                o
            })),
            Err(e) if e.code == "FORBIDDEN" || e.code == "NOT_FOUND" => {
                hidden.push(plural.to_owned());
            }
            Err(e) => return Err(e),
        }
    }
    let users =
        b9s_graph::used_by::used_by(&resource.kind, namespace.as_deref(), &input.name, &objects);
    // A Deployment's ReplicaSets are the Deployment's.
    let users: Vec<Value> = users
        .iter()
        .filter(|u| {
            u.kind != "ReplicaSet"
                || !objects.iter().any(|o| {
                    o.kind() == Some("ReplicaSet")
                        && o.name() == u.name
                        && !o.owner_references().is_empty()
                })
        })
        .map(|u| {
            json!({
                "object": u.label(),
                "namespace": u.namespace,
                "via": u.via,
            })
        })
        .collect();
    let mut out = json!({
        "object": format!("{}/{}", resource.kind.to_ascii_lowercase(), input.name),
        "namespace": namespace,
        "used_by": users,
    });
    if !hidden.is_empty() {
        out["not_listed"] = json!(hidden);
    }
    Ok(out)
}

async fn metrics(env: &ToolEnv, input: MetricsInput) -> Result<Value, ToolError> {
    let namespace = scope(env, input.namespace, input.all_namespaces);
    let cluster = env.cluster()?;
    let pods = cluster.pod_metrics(namespace.as_deref()).await?;
    let mut out = json!({
        "namespace": namespace.clone().unwrap_or_else(|| "(every namespace)".to_owned()),
    });
    match pods {
        Some(pods) => out["pods"] = json!(pods),
        None => out["note"] = json!("metrics-server is not available in this cluster"),
    }
    if input.nodes == Some(true) {
        out["nodes"] = json!(cluster.node_metrics().await?);
    }
    Ok(out)
}

/// Every role and binding the user may list.
async fn rbac(env: &ToolEnv) -> Result<b9s_graph::rbac::Rbac, ToolError> {
    let cluster = env.cluster()?;
    let mut objects = Vec::new();
    for kind in [
        "roles.rbac.authorization.k8s.io",
        "rolebindings.rbac.authorization.k8s.io",
        "clusterroles.rbac.authorization.k8s.io",
        "clusterrolebindings.rbac.authorization.k8s.io",
    ] {
        let resource = resolve(env, kind).await?;
        objects.extend(cluster.list(&resource, None, None, None).await?);
    }
    Ok(b9s_graph::rbac::Rbac::from_objects(&objects))
}

fn grant_json(grant: &b9s_graph::rbac::Grant) -> Value {
    json!({
        "subject": grant.subject.to_string(),
        "binding": grant.binding,
        "role": grant.role,
        "verbs": grant.rule.verbs,
        "resources": grant.rule.resources_text(),
        "namespace": grant.namespace.clone().unwrap_or_else(|| "(every namespace)".to_owned()),
    })
}

async fn parse_rbac_query(env: &ToolEnv, text: &str) -> Result<b9s_graph::rbac::Query, ToolError> {
    let resources = resources(env).await?;
    let aliases = env.env().aliases.clone();
    b9s_graph::rbac::parse_query(text, |what| {
        b9s_kube::discovery::find(&resources, what, &aliases)
            .map(|r| (r.group.clone(), r.plural.clone()))
    })
    .map_err(|e| tool_error("INVALID_ARGUMENTS", e))
}

async fn who_can(env: &ToolEnv, input: QueryInput) -> Result<Value, ToolError> {
    let query = parse_rbac_query(env, &input.query).await?;
    let grants = rbac(env).await?.who_can(&query);
    Ok(json!({
        "query": input.query,
        "grants": grants.iter().map(grant_json).collect::<Vec<_>>(),
    }))
}

async fn what_can(env: &ToolEnv, input: SubjectInput) -> Result<Value, ToolError> {
    let subject = b9s_graph::rbac::Subject::parse(&input.subject)
        .map_err(|e| tool_error("INVALID_ARGUMENTS", e))?;
    let grants = rbac(env).await?.what_can(&subject);
    Ok(json!({
        "subject": subject.to_string(),
        "grants": grants.iter().map(grant_json).collect::<Vec<_>>(),
    }))
}

async fn can_i(env: &ToolEnv, input: QueryInput) -> Result<Value, ToolError> {
    let query = parse_rbac_query(env, &input.query).await?;
    let spec = query.non_resource_url.as_ref().map_or_else(
        || {
            json!({"resourceAttributes": {
                "verb": query.verb,
                "group": query.group,
                "resource": query.resource,
                "subresource": query.subresource,
                "name": query.name,
                "namespace": query.namespace,
            }})
        },
        |url| json!({"nonResourceAttributes": {"verb": query.verb, "path": url}}),
    );
    let review = env.cluster()?.access_review(&spec).await?;
    Ok(json!({
        "query": input.query,
        "allowed": review.pointer("/status/allowed").and_then(Value::as_bool).unwrap_or(false),
        "denied": review.pointer("/status/denied"),
        "reason": review.pointer("/status/reason"),
    }))
}

/// Helm's storage records in `namespace` (metadata only: no payloads).
async fn helm_records(env: &ToolEnv, namespace: Option<&str>) -> Result<Vec<Object>, ToolError> {
    let cluster = env.cluster()?;
    let mut out = Vec::new();
    for kind in ["secrets", "configmaps"] {
        let resource = resolve(env, kind).await?;
        match cluster
            .list_metadata(&resource, namespace, Some("owner=helm"))
            .await
        {
            Ok(list) => out.extend(list),
            Err(e) if e.code == "FORBIDDEN" || e.code == "NOT_FOUND" => {}
            Err(e) => return Err(e),
        }
    }
    Ok(out)
}

#[derive(Serialize)]
struct ReleaseRow {
    namespace: String,
    name: String,
    revision: u32,
    status: String,
    updated: Option<String>,
    revisions: usize,
}

async fn helm_releases(env: &ToolEnv, input: ScopeInput) -> Result<Value, ToolError> {
    let namespace = scope(env, input.namespace, input.all_namespaces);
    let records = helm_records(env, namespace.as_deref()).await?;
    let releases: Vec<ReleaseRow> = b9s_kube::models::helm::summaries(&records)
        .iter()
        .map(|s| {
            let latest = s.latest();
            ReleaseRow {
                namespace: s.namespace.clone(),
                name: s.name.clone(),
                revision: latest.revision,
                status: latest.status.clone(),
                updated: latest.updated.map(Timestamp::to_rfc3339),
                revisions: s.revisions.len(),
            }
        })
        .collect();
    Ok(json!({ "releases": releases }))
}

async fn helm_history(env: &ToolEnv, input: ReleaseInput) -> Result<Value, ToolError> {
    let namespace = scope(env, input.namespace, None).unwrap_or_else(|| "default".to_owned());
    let records = helm_records(env, Some(&namespace)).await?;
    let summary = b9s_kube::models::helm::summaries(&records)
        .into_iter()
        .find(|s| s.name == input.release)
        .ok_or_else(|| {
            tool_error(
                "NOT_FOUND",
                format!("no Helm release {} in {namespace}", input.release),
            )
        })?;
    let cluster = env.cluster()?;
    let now = Timestamp::now();
    let mut revisions = Vec::new();
    for record in &summary.revisions {
        let mut row = json!({
            "revision": record.revision,
            "status": record.status,
            "updated": record.updated.map(Timestamp::to_rfc3339),
            "age": age(record.updated, now),
        });
        // The chart and description need the payload: decoded here, and
        // only those fields leave (never values or manifests).
        let storage = resolve(env, &record.driver.kind().to_ascii_lowercase()).await?;
        if let Ok(object) = cluster
            .get(&storage, Some(&namespace), &record.storage)
            .await
            && let Ok(release) = b9s_kube::models::helm::decode_storage(&object)
        {
            row["chart"] = json!(release.chart());
            row["app_version"] = json!(release.app_version());
            row["description"] = json!(release.description());
        }
        revisions.push(row);
    }
    Ok(json!({
        "namespace": namespace,
        "release": input.release,
        "revisions": revisions,
    }))
}

#[cfg(test)]
mod tests {
    use b9s_assistant_models::{AssistantEvent, HostQuery, Render};
    use b9s_config_models::AssistantAccess;

    use super::super::cluster::fake::FakeCluster;
    use super::super::invoke;
    use super::super::tests::{completed, completed_text, env_with, failed};

    /// Every read tool's whole output, for the redaction check.
    async fn every_read(env: &super::ToolEnv) -> Vec<String> {
        let mut out = Vec::new();
        for (tool, args) in [
            ("b9s.list_kinds", "{}"),
            ("b9s.list", r#"{"kind": "secrets"}"#),
            ("b9s.list", r#"{"kind": "secrets", "filter": "name:web*"}"#),
            ("b9s.list", r#"{"kind": "configmaps"}"#),
            ("b9s.get", r#"{"kind": "secret", "name": "web-db"}"#),
            (
                "b9s.get",
                r#"{"kind": "secret", "name": "sh.helm.release.v1.web.v2"}"#,
            ),
            ("b9s.events", "{}"),
            ("b9s.logs", r#"{"name": "web-1"}"#),
            ("b9s.related", r#"{"selection": "+deploy/web+"}"#),
            ("b9s.used_by", r#"{"kind": "secret", "name": "web-db"}"#),
            ("b9s.metrics", r#"{"nodes": true}"#),
            ("b9s.who_can", r#"{"query": "get secrets -n shop"}"#),
            ("b9s.what_can", r#"{"subject": "ServiceAccount shop/ci"}"#),
            ("b9s.helm_releases", "{}"),
            ("b9s.helm_history", r#"{"release": "web"}"#),
            ("b9s.saved_filters", "{}"),
        ] {
            out.push(format!(
                "{tool}: {}",
                completed_text(invoke(env, tool, args).await)
            ));
        }
        out
    }

    #[tokio::test]
    async fn secret_values_never_reach_the_model() {
        let fake = FakeCluster::shop();
        let (env, _rx) = env_with(&fake, AssistantAccess::Full);
        for output in every_read(&env).await {
            assert!(!output.contains("hunter2"), "{output}");
            assert!(!output.contains("aHVudGVyMg"), "{output}");
        }
        let secret =
            completed(invoke(&env, "b9s.get", r#"{"kind": "secret", "name": "web-db"}"#).await);
        let yaml = secret["yaml"].as_str().unwrap();
        assert!(yaml.contains("password: <redacted, 7 bytes>"), "{yaml}");
        assert!(!yaml.contains("managedFields"));
    }

    #[tokio::test]
    async fn used_by_names_what_uses_a_secret_and_never_its_values() {
        let fake = FakeCluster::shop();
        let (env, _rx) = env_with(&fake, AssistantAccess::Full);
        let out = completed(
            invoke(
                &env,
                "b9s.used_by",
                r#"{"kind": "secret", "namespace": "shop", "name": "web-db"}"#,
            )
            .await,
        );
        assert_eq!(out["object"], "secret/web-db");
        assert_eq!(
            out["used_by"],
            serde_json::json!([{"object": "deployment/web", "namespace": "shop", "via": ["env"]}])
        );
        assert!(!out.to_string().contains("hunter2"));
        assert!(!out.to_string().contains("aHVudGVyMg"));
        // Only the kinds it answers for.
        let (_, error) =
            failed(invoke(&env, "b9s.used_by", r#"{"kind": "deploy", "name": "web"}"#).await);
        assert!(error.contains("used_by answers for"), "{error}");
        // Read access suffices; off refuses.
        let (env, _rx) = env_with(&fake, AssistantAccess::Read);
        let _ = completed(
            invoke(
                &env,
                "b9s.used_by",
                r#"{"kind": "cm", "name": "web-config"}"#,
            )
            .await,
        );
    }

    #[tokio::test]
    async fn describe_sends_the_app_a_redacted_object() {
        let fake = FakeCluster::shop();
        let (env, mut rx) = env_with(&fake, AssistantAccess::Full);
        let call = tokio::spawn({
            let env = env.clone();
            async move {
                invoke(
                    &env,
                    "b9s.describe",
                    r#"{"kind": "secret", "name": "web-db"}"#,
                )
                .await
            }
        });
        let Some(AssistantEvent::Host(request)) = rx.recv().await else {
            panic!("expected a host request");
        };
        let HostQuery::Render(Render::Describe(object)) = &request.query else {
            panic!("{:?}", request.query);
        };
        assert!(!object.to_string().contains("hunter2"), "{object}");
        let _ = request
            .reply
            .send(Ok(serde_json::json!({"text": "Name: web-db"})));
        let out = completed(call.await.unwrap());
        assert_eq!(out["text"], "Name: web-db");
    }

    #[tokio::test]
    async fn lists_read_tables_and_selections() {
        let fake = FakeCluster::shop();
        let (env, _rx) = env_with(&fake, AssistantAccess::Read);
        let pods = completed(invoke(&env, "b9s.list", r#"{"kind": "po"}"#).await);
        assert_eq!(pods["kind"], "Pod");
        assert_eq!(pods["rows"][0]["Name"], "web-1");
        let none = completed(
            invoke(
                &env,
                "b9s.list",
                r#"{"kind": "pods", "filter": "status:running name:api*"}"#,
            )
            .await,
        );
        assert_eq!(none["total"], 0);
        let crash = completed(
            invoke(
                &env,
                "b9s.list",
                r#"{"kind": "pods", "filter": "restarts:>3"}"#,
            )
            .await,
        );
        assert_eq!(crash["total"], 1);
        assert_eq!(
            failed(invoke(&env, "b9s.list", r#"{"kind": "widgets"}"#).await).0,
            "UNKNOWN_KIND"
        );
    }

    #[tokio::test]
    async fn logs_are_parsed_counted_and_queried() {
        let fake = FakeCluster::shop();
        let (env, _rx) = env_with(&fake, AssistantAccess::Read);
        let all = completed(invoke(&env, "b9s.logs", r#"{"kind": "deploy", "name": "web"}"#).await);
        assert_eq!(all["pods"][0], "web-1");
        assert_eq!(all["levels"]["error"], 1);
        assert_eq!(all["levels"]["info"], 1);
        assert_eq!(all["levels"]["none"], 1);
        let errors = completed(
            invoke(
                &env,
                "b9s.logs",
                r#"{"name": "web-1", "query": "level:error f.status:>=500"}"#,
            )
            .await,
        );
        let lines = errors["lines"].as_array().unwrap();
        assert_eq!(lines.len(), 1, "{errors}");
        assert_eq!(lines[0]["level"], "error");
    }

    #[tokio::test]
    async fn events_related_rbac_and_helm() {
        let fake = FakeCluster::shop();
        let (env, _rx) = env_with(&fake, AssistantAccess::Read);
        let events =
            completed(invoke(&env, "b9s.events", r#"{"kind": "pod", "name": "web-1"}"#).await);
        assert_eq!(events["events"][0]["reason"], "BackOff", "warnings first");
        let related =
            completed(invoke(&env, "b9s.related", r#"{"selection": "+pod/web-1"}"#).await);
        let nodes = related["nodes"].to_string();
        assert!(nodes.contains("deploy/web"), "{nodes}");
        let who = completed(
            invoke(
                &env,
                "b9s.who_can",
                r#"{"query": "patch deployments -n shop"}"#,
            )
            .await,
        );
        assert!(who["grants"].to_string().contains("ci"), "{who}");
        let can = completed(invoke(&env, "b9s.can_i", r#"{"query": "get pods -n shop"}"#).await);
        assert_eq!(can["allowed"], true);
        let releases = completed(invoke(&env, "b9s.helm_releases", "{}").await);
        assert_eq!(releases["releases"][0]["revision"], 2);
        let history = completed(invoke(&env, "b9s.helm_history", r#"{"release": "web"}"#).await);
        assert_eq!(history["revisions"][1]["chart"], "web-1.2.0");
        assert_eq!(history["revisions"][1]["app_version"], "2.0");
        assert!(!history.to_string().contains("dbPassword"));
        // Helm's storage was listed as metadata only.
        assert!(
            fake.requests()
                .iter()
                .any(|r| r.starts_with("metadata secrets shop")),
            "{:?}",
            fake.requests()
        );
    }
}
