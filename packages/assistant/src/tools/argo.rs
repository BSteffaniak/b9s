//! Argo CD and Argo Rollouts tools: reading `Applications` and `Rollouts`,
//! and their actions.
//!
//! The reads go to the CRDs (`argoproj.io`) through
//! [`Cluster`](super::Cluster), never Argo CD's own API server, and return
//! summaries: an app's sources are `repo · path @ revision` lines, never its
//! spec (inline Helm values can hold secrets). The writes are
//! [`AppAction`]s the app previews (the server's dry run) and confirms like
//! the user's own (`b9s_app::argo_writes` mirrors what the argocd CLI and
//! `kubectl argo rollouts` write). Where the cluster has no Argo CRDs, each
//! tool says so.

use b9s_assistant_models::{AppAction, ObjectRef};
use b9s_kube::models::argo::{self, AppSummary};
use b9s_kube::models::rollouts::{self, AnalysisSummary, RolloutSummary, StepState};
use b9s_kube::models::{ApiResource, Object, Timestamp};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use super::actions::perform;
use super::kube::{resources, scope};
use super::{ToolEnv, ToolError, ToolSpec, limit, run, schema, tool_error};

/// The Argo tools.
pub const SPECS: [ToolSpec; 12] = [
    ToolSpec {
        name: "argo_apps",
        description: "Argo CD Applications (read from the cluster's CRDs): sync and health, revision, last sync, sync policy (auto · heal · prune, or manual), project, destination, out-of-sync count and the running or last operation. `namespace` defaults to every namespace; `problems` keeps only apps that are OutOfSync, not Healthy, or whose operation failed.",
        read_only: true,
        schema: schema::<AppsInput>,
    },
    ToolSpec {
        name: "argo_app",
        description: "One Argo CD Application in detail: sources (repo · path @ revision), destination, sync policy, conditions, the operation and its per-object results, its managed objects with sync and health (out-of-sync first; prune candidates marked), and its history (newest first; ids for b9s.argo_rollback). `namespace` defaults to argocd.",
        read_only: true,
        schema: schema::<AppInput>,
    },
    ToolSpec {
        name: "rollouts",
        description: "Argo Rollouts: strategy, phase and message, step x/y and canary weight, replicas, stable and canary pod hashes, images. With `name`, also the canary steps (the current one marked), the blue-green services and the rollout's AnalysisRuns with each metric's phase, counts and last values.",
        read_only: true,
        schema: schema::<RolloutsInput>,
    },
    ToolSpec {
        name: "argo_refresh",
        description: "Ask Argo CD to refresh an Application (the argocd.argoproj.io/refresh annotation; `hard` regenerates the manifests). Confirmed by the user in b9s.",
        read_only: false,
        schema: schema::<RefreshInput>,
    },
    ToolSpec {
        name: "argo_sync",
        description: "Sync an Argo CD Application, as `argocd app sync` does: its `operation` set through the Kubernetes API. `prune` deletes what git no longer has; `dry_run` is Argo CD's own; `revision` overrides the target revision; `resources` (`group/kind/namespace/name`, `/Service/shop/web` for the core group) syncs only those. Refused while an operation runs. The user sees the out-of-sync objects and confirms in b9s.",
        read_only: false,
        schema: schema::<SyncInput>,
    },
    ToolSpec {
        name: "argo_rollback",
        description: "Roll an Argo CD Application back to a history id (b9s.argo_app lists them), as `argocd app rollback` does. Refused while automated sync is on (turn it off first with b9s.argo_autosync). Confirmed by the user in b9s.",
        read_only: false,
        schema: schema::<RollbackInput>,
    },
    ToolSpec {
        name: "argo_autosync",
        description: "Turn an Argo CD Application's sync policy on or off: `setting` is `automated` (auto-sync, the default), `self_heal` or `prune`. A merge patch of spec.syncPolicy, previewed with the server's dry run and confirmed by the user in b9s.",
        read_only: false,
        schema: schema::<PolicyInput>,
    },
    ToolSpec {
        name: "rollout_promote",
        description: "Promote Argo Rollouts past their current pause or step (`full`: skip every remaining step and analysis), as `kubectl argo rollouts promote` does. Confirmed by the user in b9s.",
        read_only: false,
        schema: schema::<PromoteInput>,
    },
    ToolSpec {
        name: "rollout_abort",
        description: "Abort Argo Rollouts' updates: traffic goes back to the stable version (`kubectl argo rollouts abort`). Confirmed by the user in b9s.",
        read_only: false,
        schema: schema::<RolloutsActionInput>,
    },
    ToolSpec {
        name: "rollout_retry",
        description: "Retry aborted Argo Rollouts (`kubectl argo rollouts retry rollout`). Confirmed by the user in b9s.",
        read_only: false,
        schema: schema::<RolloutsActionInput>,
    },
    ToolSpec {
        name: "rollout_pause",
        description: "Pause Argo Rollouts (`kubectl argo rollouts pause`: spec.paused). Confirmed by the user in b9s.",
        read_only: false,
        schema: schema::<RolloutsActionInput>,
    },
    ToolSpec {
        name: "rollout_resume",
        description: "Resume Argo Rollouts paused by hand (`kubectl argo rollouts resume`). A rollout waiting at a pause step needs b9s.rollout_promote instead. Confirmed by the user in b9s.",
        read_only: false,
        schema: schema::<RolloutsActionInput>,
    },
];

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AppsInput {
    /// The namespace the Applications live in (else every namespace).
    #[serde(default)]
    namespace: Option<String>,
    /// Only apps with a problem.
    #[serde(default)]
    problems: Option<bool>,
    /// Most apps returned (default 100).
    #[serde(default)]
    limit: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AppInput {
    /// The Application's namespace (else `argocd`).
    #[serde(default)]
    namespace: Option<String>,
    /// The Application.
    name: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RolloutsInput {
    /// The namespace (else the one shown).
    #[serde(default)]
    namespace: Option<String>,
    /// Every namespace.
    #[serde(default)]
    all_namespaces: Option<bool>,
    /// One rollout, in detail.
    #[serde(default)]
    name: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RefreshInput {
    /// The Application.
    app: AppInput,
    /// A hard refresh (manifests generated again).
    #[serde(default)]
    hard: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SyncInput {
    /// The Application.
    app: AppInput,
    /// Prune what git no longer has.
    #[serde(default)]
    prune: Option<bool>,
    /// Argo CD's own dry run.
    #[serde(default)]
    dry_run: Option<bool>,
    /// The revision (else the app's target revision).
    #[serde(default)]
    revision: Option<String>,
    /// Only these objects: `group/kind/namespace/name`.
    #[serde(default)]
    resources: Option<Vec<String>>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RollbackInput {
    /// The Application.
    app: AppInput,
    /// The history id.
    id: i64,
    /// Prune.
    #[serde(default)]
    prune: Option<bool>,
    /// Argo CD's own dry run.
    #[serde(default)]
    dry_run: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PolicyInput {
    /// The Application.
    app: AppInput,
    /// `automated` (default), `self_heal` or `prune`.
    #[serde(default)]
    setting: Option<String>,
    /// On or off.
    enabled: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RolloutTarget {
    /// The namespace (else the one shown).
    #[serde(default)]
    namespace: Option<String>,
    /// The rollout.
    name: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PromoteInput {
    /// The rollouts.
    rollouts: Vec<RolloutTarget>,
    /// Skip every remaining step and analysis.
    #[serde(default)]
    full: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RolloutsActionInput {
    /// The rollouts.
    rollouts: Vec<RolloutTarget>,
}

const APPLICATIONS: &str = "applications.argoproj.io";
const ROLLOUTS: &str = "rollouts.argoproj.io";

/// Run Argo tool `name`, or `None` when it is not one.
pub async fn call(env: &ToolEnv, name: &str, arguments: Value) -> Option<Result<Value, ToolError>> {
    Some(match name {
        "argo_apps" => run(arguments, |input: AppsInput| apps(env, input)).await,
        "argo_app" => run(arguments, |input: AppInput| app(env, input)).await,
        "rollouts" => run(arguments, |input: RolloutsInput| rollouts_read(env, input)).await,
        "argo_refresh" => {
            run(arguments, |input: RefreshInput| async move {
                perform(
                    env,
                    AppAction::ArgoRefresh {
                        app: app_ref(input.app),
                        hard: input.hard.unwrap_or(false),
                    },
                )
                .await
            })
            .await
        }
        "argo_sync" => {
            run(arguments, |input: SyncInput| async move {
                perform(
                    env,
                    AppAction::ArgoSync {
                        app: app_ref(input.app),
                        prune: input.prune.unwrap_or(false),
                        dry_run: input.dry_run.unwrap_or(false),
                        revision: input.revision.filter(|r| !r.trim().is_empty()),
                        resources: input.resources.unwrap_or_default(),
                    },
                )
                .await
            })
            .await
        }
        "argo_rollback" => {
            run(arguments, |input: RollbackInput| async move {
                perform(
                    env,
                    AppAction::ArgoRollback {
                        app: app_ref(input.app),
                        id: input.id,
                        prune: input.prune.unwrap_or(false),
                        dry_run: input.dry_run.unwrap_or(false),
                    },
                )
                .await
            })
            .await
        }
        "argo_autosync" => {
            run(arguments, |input: PolicyInput| async move {
                let setting = input.setting.unwrap_or_else(|| "automated".to_owned());
                if !matches!(setting.as_str(), "automated" | "self_heal" | "prune") {
                    return Err(tool_error(
                        "INVALID_ARGUMENTS",
                        format!(
                            "no sync policy setting `{setting}`: automated, self_heal or prune"
                        ),
                    ));
                }
                perform(
                    env,
                    AppAction::ArgoSyncPolicy {
                        app: app_ref(input.app),
                        setting,
                        enabled: input.enabled,
                    },
                )
                .await
            })
            .await
        }
        "rollout_promote" => {
            run(arguments, |input: PromoteInput| async move {
                let command = if input.full == Some(true) {
                    "promote_full"
                } else {
                    "promote"
                };
                rollout_command(env, input.rollouts, command).await
            })
            .await
        }
        "rollout_abort" | "rollout_retry" | "rollout_pause" | "rollout_resume" => {
            let command = name.trim_start_matches("rollout_").to_owned();
            run(arguments, |input: RolloutsActionInput| async move {
                rollout_command(env, input.rollouts, &command).await
            })
            .await
        }
        _ => return None,
    })
}

fn app_ref(app: AppInput) -> ObjectRef {
    ObjectRef {
        kind: APPLICATIONS.to_owned(),
        namespace: app
            .namespace
            .filter(|n| !n.trim().is_empty())
            .or_else(|| Some(argo::DEFAULT_NAMESPACE.to_owned())),
        name: app.name,
    }
}

async fn rollout_command(
    env: &ToolEnv,
    targets: Vec<RolloutTarget>,
    command: &str,
) -> Result<Value, ToolError> {
    if targets.is_empty() {
        return Err(tool_error("INVALID_ARGUMENTS", "name at least one rollout"));
    }
    let rollouts = targets
        .into_iter()
        .map(|t| ObjectRef {
            kind: ROLLOUTS.to_owned(),
            namespace: t.namespace.filter(|n| !n.trim().is_empty()),
            name: t.name,
        })
        .collect();
    perform(
        env,
        AppAction::Rollout {
            rollouts,
            command: command.to_owned(),
        },
    )
    .await
}

/// The served `argoproj.io` resource for `kind`.
async fn argo_resource(env: &ToolEnv, kind: &str) -> Result<ApiResource, ToolError> {
    resources(env)
        .await?
        .iter()
        .find(|r| r.group == argo::GROUP && r.kind == kind)
        .cloned()
        .ok_or_else(|| {
            tool_error(
                "NOT_INSTALLED",
                format!(
                    "this cluster serves no {kind} ({}): Argo {} is not installed here",
                    argo::GROUP,
                    if kind == argo::APPLICATION {
                        "CD"
                    } else {
                        "Rollouts"
                    }
                ),
            )
        })
}

fn time(t: Option<Timestamp>) -> Option<String> {
    t.map(Timestamp::to_rfc3339)
}

/// Whether an app has a problem the overview would show.
fn troubled(s: &AppSummary) -> bool {
    s.sync == "OutOfSync"
        || !matches!(s.health.as_str(), "Healthy" | "")
        || s.operation
            .as_ref()
            .is_some_and(argo::OperationState::failed)
        || !s.condition_errors().is_empty()
}

fn app_row(object: &Object) -> Value {
    let s = AppSummary::of(object);
    json!({
        "namespace": object.namespace().unwrap_or_default(),
        "name": object.name(),
        "project": s.project,
        "sync": s.sync,
        "health": s.health,
        "revision": s.revision,
        "chart": s.chart,
        "last_sync": time(s.last_sync),
        "policy": s.policy.markers(),
        "destination": format!("{}/{}", s.destination, s.destination_namespace),
        "out_of_sync": s.out_of_sync,
        "resources": s.resources,
        "operation": s.operation.as_ref().map(|o| json!({
            "phase": o.phase,
            "message": o.message,
        })),
        "errors": s.condition_errors().iter().map(|(t, m)| format!("{t}: {m}")).collect::<Vec<_>>(),
    })
}

async fn apps(env: &ToolEnv, input: AppsInput) -> Result<Value, ToolError> {
    let resource = argo_resource(env, argo::APPLICATION).await?;
    let namespace = input.namespace.filter(|n| !n.trim().is_empty());
    let mut list = env
        .cluster()?
        .list(&resource, namespace.as_deref(), None, None)
        .await?;
    if input.problems == Some(true) {
        list.retain(|o| troubled(&AppSummary::of(o)));
    }
    let total = list.len();
    list.truncate(limit(input.limit, 100, 500));
    let rows: Vec<Value> = list.iter().map(app_row).collect();
    Ok(json!({ "total": total, "apps": rows }))
}

async fn app(env: &ToolEnv, input: AppInput) -> Result<Value, ToolError> {
    let resource = argo_resource(env, argo::APPLICATION).await?;
    let namespace = input
        .namespace
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| argo::DEFAULT_NAMESPACE.to_owned());
    let object = env
        .cluster()?
        .get(&resource, Some(&namespace), &input.name)
        .await?;
    let value = object.value();
    let mut row = app_row(&object);
    let mut managed = argo::resources(value);
    managed.sort_by_key(|r| (!r.out_of_sync(), !r.requires_pruning));
    row["sources"] = json!(argo::source_lines(value));
    row["conditions"] = json!(
        AppSummary::of(&object)
            .conditions
            .iter()
            .map(|(t, m)| json!({"type": t, "message": m}))
            .collect::<Vec<_>>()
    );
    row["operation"] = argo::OperationState::of(value).map_or(Value::Null, |o| {
        json!({
            "phase": o.phase,
            "message": o.message,
            "started": time(o.started_at),
            "finished": time(o.finished_at),
            "initiated_by": o.initiated_by,
            "revision": o.revision,
            "retries": o.retry_count,
            "results": o.results.iter().map(|r| json!({
                "object": r.label,
                "status": r.status,
                "message": r.message,
                "hook_type": r.hook_type,
                "hook_phase": if r.hook_type.is_empty() { "" } else { r.hook_phase.as_str() },
                "sync_phase": r.sync_phase,
            })).collect::<Vec<_>>(),
        })
    });
    row["managed"] = json!(
        managed
            .iter()
            .take(300)
            .map(|r| json!({
                "object": format!("{}/{}", if r.group.is_empty() { "" } else { &r.group }, r.label()),
                "sync": r.status,
                "health": r.health,
                "health_message": r.health_message,
                "hook": r.hook,
                "requires_pruning": r.requires_pruning,
            }))
            .collect::<Vec<_>>()
    );
    row["history"] = json!(
        argo::history(value)
            .iter()
            .take(20)
            .map(|h| json!({
                "id": h.id,
                "revision": h.revision,
                "deployed": time(h.deployed_at),
                "initiated_by": h.initiated_by,
            }))
            .collect::<Vec<_>>()
    );
    Ok(row)
}

fn rollout_row(object: &Object) -> Value {
    let s = RolloutSummary::of(object);
    json!({
        "namespace": object.namespace().unwrap_or_default(),
        "name": object.name(),
        "strategy": s.strategy,
        "phase": s.phase,
        "message": s.message,
        "step": s.step.map(|_| s.step_text()),
        "weight": s.weight,
        "replicas": {
            "desired": s.desired,
            "ready": s.ready,
            "updated": s.updated,
            "available": s.available,
        },
        "stable_hash": s.stable,
        "canary_hash": s.canary,
        "images": s.images,
        "paused": s.paused,
        "aborted": s.aborted,
        "pauses": s.pauses.iter().map(|(reason, _)| reason).collect::<Vec<_>>(),
    })
}

async fn rollouts_read(env: &ToolEnv, input: RolloutsInput) -> Result<Value, ToolError> {
    let resource = argo_resource(env, rollouts::ROLLOUT).await?;
    let cluster = env.cluster()?;
    let Some(name) = input.name.filter(|n| !n.trim().is_empty()) else {
        let namespace = scope(env, input.namespace, input.all_namespaces);
        let list = cluster
            .list(&resource, namespace.as_deref(), None, None)
            .await?;
        let rows: Vec<Value> = list.iter().map(rollout_row).collect();
        return Ok(json!({ "rollouts": rows }));
    };
    let namespace = scope(env, input.namespace, None).unwrap_or_else(|| "default".to_owned());
    let object = cluster.get(&resource, Some(&namespace), &name).await?;
    let value = object.value();
    let mut row = rollout_row(&object);
    row["steps"] = json!(
        rollouts::steps(value)
            .iter()
            .map(|s| json!({
                "index": s.index,
                "step": s.text,
                "state": match s.state {
                    StepState::Done => "done",
                    StepState::Current => "current",
                    StepState::Pending => "pending",
                },
                "until": time(s.until),
            }))
            .collect::<Vec<_>>()
    );
    row["services"] = json!(
        rollouts::services(value)
            .into_iter()
            .map(|(role, name)| json!({"role": role, "name": name}))
            .collect::<Vec<_>>()
    );
    // Its AnalysisRuns, newest first (absent where the CRD is).
    let runs = if let Ok(analysis) = argo_resource(env, rollouts::ANALYSIS_RUN).await
        && let Ok(list) = cluster.list(&analysis, Some(&namespace), None, None).await
    {
        let mut mine: Vec<AnalysisSummary> = list
            .iter()
            .filter(|run| rollouts::run_of(run, &object))
            .map(|run| AnalysisSummary::of(run, 3))
            .collect();
        mine.sort_by_key(|a| std::cmp::Reverse(a.started));
        mine.iter()
            .take(10)
            .map(|a| {
                json!({
                    "name": a.name,
                    "phase": a.phase,
                    "message": a.message,
                    "kind": a.kind,
                    "step": a.step,
                    "revision": a.revision,
                    "started": time(a.started),
                    "metrics": a.metrics.iter().map(|m| json!({
                        "name": m.name,
                        "phase": m.phase,
                        "count": m.count,
                        "successful": m.successful,
                        "failed": m.failed,
                        "inconclusive": m.inconclusive,
                        "errors": m.errors,
                        "last_values": m.values,
                        "message": m.message,
                    })).collect::<Vec<_>>(),
                })
            })
            .collect()
    } else {
        Vec::new()
    };
    row["analysis_runs"] = json!(runs);
    Ok(row)
}

#[cfg(test)]
mod tests {
    use b9s_assistant_models::{AppAction, AssistantEvent, HostQuery, ObjectRef};
    use b9s_config_models::AssistantAccess;
    use serde_json::json;

    use super::super::cluster::fake::FakeCluster;
    use super::super::invoke;
    use super::super::tests::{completed, completed_text, env_with, failed};

    /// `shop` plus Argo: app `web` (auto-synced, its Deployment out of
    /// sync, inline Helm values holding `hunter2`), app `cart` (synced),
    /// and canary rollout `api` paused at step 2 with a failed run.
    fn argo() -> (
        FakeCluster,
        super::ToolEnv,
        tokio::sync::mpsc::UnboundedReceiver<AssistantEvent>,
    ) {
        let fake = FakeCluster::shop();
        fake.add(vec![
            json!({"apiVersion": "argoproj.io/v1alpha1", "kind": "Application",
                "metadata": {"name": "web", "namespace": "argocd"},
                "spec": {"project": "default",
                    "source": {"repoURL": "https://git.example.com/shop.git", "path": "web", "targetRevision": "main",
                        "helm": {"values": "db:\n  password: hunter2\n"}},
                    "destination": {"server": "https://kubernetes.default.svc", "namespace": "shop"},
                    "syncPolicy": {"automated": {"selfHeal": true}}},
                "status": {"sync": {"status": "OutOfSync", "revision": "0123456789abcdef0123"},
                    "health": {"status": "Healthy"},
                    "resources": [
                        {"group": "apps", "version": "v1", "kind": "Deployment", "namespace": "shop", "name": "web",
                         "status": "OutOfSync", "health": {"status": "Healthy"}},
                        {"version": "v1", "kind": "Secret", "namespace": "shop", "name": "web-db", "status": "Synced"}],
                    "history": [
                        {"id": 1, "revision": "aaaaaaaaaaaaaaaa", "deployedAt": "2026-12-01T09:00:00Z"},
                        {"id": 2, "revision": "bbbbbbbbbbbbbbbb", "deployedAt": "2026-12-01T10:00:00Z"}]}}),
            json!({"apiVersion": "argoproj.io/v1alpha1", "kind": "Application",
                "metadata": {"name": "cart", "namespace": "argocd"},
                "spec": {"project": "default", "destination": {"server": "https://kubernetes.default.svc", "namespace": "shop"}},
                "status": {"sync": {"status": "Synced"}, "health": {"status": "Healthy"}}}),
            json!({"apiVersion": "argoproj.io/v1alpha1", "kind": "Rollout",
                "metadata": {"name": "api", "namespace": "shop", "uid": "r1"},
                "spec": {"replicas": 4, "strategy": {"canary": {
                        "canaryService": "api-canary", "stableService": "api-stable",
                        "steps": [{"setWeight": 20}, {"pause": {}}, {"setWeight": 60}, {"pause": {"duration": "5m"}}]}},
                    "template": {"spec": {"containers": [{"name": "api", "image": "api:2"}]}}},
                "status": {"phase": "Paused", "message": "CanaryPauseStep", "currentStepIndex": 1,
                    "stableRS": "aaa111", "currentPodHash": "bbb222",
                    "readyReplicas": 4, "updatedReplicas": 1, "availableReplicas": 4,
                    "pauseConditions": [{"reason": "CanaryPauseStep", "startTime": "2026-12-01T10:00:00Z"}]}}),
            json!({"apiVersion": "argoproj.io/v1alpha1", "kind": "AnalysisRun",
                "metadata": {"name": "api-bbb222-2", "namespace": "shop",
                    "ownerReferences": [{"apiVersion": "argoproj.io/v1alpha1", "kind": "Rollout", "name": "api", "uid": "r1", "controller": true}]},
                "status": {"phase": "Failed", "startedAt": "2026-12-01T10:01:00Z", "metricResults": [
                    {"name": "success-rate", "phase": "Failed", "count": 3, "failed": 2, "successful": 1,
                     "measurements": [{"value": "0.99"}, {"value": "0.81"}, {"value": "0.72"}]}]}}),
        ]);
        let (env, rx) = env_with(&fake, AssistantAccess::Full);
        let mut context = (*env.env()).clone();
        context.resources = std::sync::Arc::new(FakeCluster::argo_resources());
        env.set_env(context);
        (fake, env, rx)
    }

    #[tokio::test]
    async fn apps_read_sync_health_policy_and_hide_values() {
        let (_fake, env, _rx) = argo();
        let apps = completed(invoke(&env, "b9s.argo_apps", "{}").await);
        assert_eq!(apps["total"], 2);
        let web = &apps["apps"][0];
        assert_eq!(web["name"], "web");
        assert_eq!(web["sync"], "OutOfSync");
        assert_eq!(web["policy"], "auto · heal");
        assert_eq!(web["out_of_sync"], 1);
        assert_eq!(web["revision"], "0123456");
        let troubled = completed(invoke(&env, "b9s.argo_apps", r#"{"problems": true}"#).await);
        assert_eq!(troubled["total"], 1);

        let app = completed(invoke(&env, "b9s.argo_app", r#"{"name": "web"}"#).await);
        assert_eq!(
            app["managed"][0]["object"], "apps/shop/Deployment/web",
            "out of sync first"
        );
        assert_eq!(app["history"][0]["id"], 2, "newest first");
        assert_eq!(
            app["sources"][0],
            "https://git.example.com/shop.git · web @ main"
        );
        for (tool, args) in [
            ("b9s.argo_apps", "{}"),
            ("b9s.argo_app", r#"{"name": "web"}"#),
            ("b9s.rollouts", r#"{"name": "api"}"#),
        ] {
            let text = completed_text(invoke(&env, tool, args).await);
            assert!(!text.contains("hunter2"), "{tool}: {text}");
        }
    }

    #[tokio::test]
    async fn rollouts_read_steps_and_analysis() {
        let (_fake, env, _rx) = argo();
        let list = completed(invoke(&env, "b9s.rollouts", "{}").await);
        let api = &list["rollouts"][0];
        assert_eq!(api["phase"], "Paused");
        assert_eq!(api["step"], "1/4");
        assert_eq!(api["weight"], 20);
        assert_eq!(api["stable_hash"], "aaa111");
        let one = completed(invoke(&env, "b9s.rollouts", r#"{"name": "api"}"#).await);
        assert_eq!(one["steps"][1]["state"], "current");
        assert_eq!(one["analysis_runs"][0]["phase"], "Failed");
        assert_eq!(
            one["analysis_runs"][0]["metrics"][0]["last_values"],
            json!(["0.99", "0.81", "0.72"])
        );
    }

    #[tokio::test]
    async fn without_argo_the_tools_say_so() {
        let (env, _rx) = env_with(&FakeCluster::shop(), AssistantAccess::Full);
        for (tool, args) in [
            ("b9s.argo_apps", "{}"),
            ("b9s.argo_app", r#"{"name": "web"}"#),
            ("b9s.rollouts", "{}"),
        ] {
            assert_eq!(failed(invoke(&env, tool, args).await).0, "NOT_INSTALLED");
        }
    }

    #[tokio::test]
    async fn writes_go_through_the_app_and_respect_the_access_level() {
        let (_fake, env, mut rx) = argo();
        let app = tokio::spawn(async move {
            let mut seen = Vec::new();
            while let Some(AssistantEvent::Host(request)) = rx.recv().await {
                seen.push(request.query);
                let _ = request.reply.send(Ok(json!("ok")));
            }
            seen
        });
        completed(
            invoke(
                &env,
                "b9s.argo_sync",
                r#"{"app": {"name": "web"}, "prune": true, "resources": ["apps/Deployment/shop/web"]}"#,
            )
            .await,
        );
        completed(
            invoke(
                &env,
                "b9s.rollout_promote",
                r#"{"rollouts": [{"name": "api"}], "full": true}"#,
            )
            .await,
        );
        completed(
            invoke(
                &env,
                "b9s.rollout_abort",
                r#"{"rollouts": [{"name": "api"}]}"#,
            )
            .await,
        );
        assert_eq!(
            failed(
                invoke(
                    &env,
                    "b9s.argo_autosync",
                    r#"{"app": {"name": "web"}, "setting": "everything", "enabled": false}"#
                )
                .await
            )
            .0,
            "INVALID_ARGUMENTS"
        );
        let mut read = (*env.env()).clone();
        read.access = AssistantAccess::Read;
        env.set_env(read);
        assert_eq!(
            failed(invoke(&env, "b9s.argo_refresh", r#"{"app": {"name": "web"}}"#).await).0,
            "READ_ONLY"
        );
        drop(env);
        let seen = app.await.unwrap();
        let sync = AppAction::ArgoSync {
            app: ObjectRef {
                kind: "applications.argoproj.io".to_owned(),
                namespace: Some("argocd".to_owned()),
                name: "web".to_owned(),
            },
            prune: true,
            dry_run: false,
            revision: None,
            resources: vec!["apps/Deployment/shop/web".to_owned()],
        };
        let rollout = |command: &str| AppAction::Rollout {
            rollouts: vec![ObjectRef {
                kind: "rollouts.argoproj.io".to_owned(),
                namespace: None,
                name: "api".to_owned(),
            }],
            command: command.to_owned(),
        };
        assert_eq!(
            seen,
            [
                HostQuery::Preview(sync.clone()),
                HostQuery::Act(sync),
                HostQuery::Preview(rollout("promote_full")),
                HostQuery::Act(rollout("promote_full")),
                HostQuery::Preview(rollout("abort")),
                HostQuery::Act(rollout("abort")),
            ]
        );
    }
}
