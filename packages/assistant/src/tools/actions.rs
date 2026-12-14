// Copied from bdag (packages/assistant/src/tools/actions.rs): `perform` and its
// tests' scripted app. The actions are b9s's.
//! The write tools. None of them writes: each previews its write in the
//! app ([`HostQuery::Preview`], the server's dry run) and then asks the app
//! to perform it ([`HostQuery::Act`]), which opens b9s's own confirmation
//! (the context's name typed where it is protected). The user can always
//! decline, and the app refuses below `assistant = "full"`.

use std::collections::BTreeMap;

use b9s_assistant_models::{AppAction, HostQuery, ObjectRef};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{ToolEnv, ToolError, ToolSpec, run, schema, tool_error};

/// Every write tool.
pub const SPECS: [ToolSpec; 20] = [
    ToolSpec {
        name: "delete",
        description: "Delete objects (`kubectl delete`). `propagation`: background (default), foreground or orphan; `grace_seconds` (0 forces). Previewed with the server's dry run and confirmed by the user in b9s.",
        read_only: false,
        schema: schema::<DeleteInput>,
    },
    ToolSpec {
        name: "scale",
        description: "Set the replicas of Deployments, StatefulSets or ReplicaSets. Confirmed by the user in b9s.",
        read_only: false,
        schema: schema::<ScaleInput>,
    },
    ToolSpec {
        name: "rollout_restart",
        description: "Restart workloads' pods (`kubectl rollout restart`). Confirmed by the user in b9s.",
        read_only: false,
        schema: schema::<ObjectsInput>,
    },
    ToolSpec {
        name: "set_image",
        description: "Point a container of a workload (or pod) at an image (`kubectl set image`). Confirmed by the user in b9s.",
        read_only: false,
        schema: schema::<SetImageInput>,
    },
    ToolSpec {
        name: "label",
        description: "Add, change or remove labels: `changes` as `key=value` or `key-`. Confirmed by the user in b9s.",
        read_only: false,
        schema: schema::<MetaInput>,
    },
    ToolSpec {
        name: "annotate",
        description: "Add, change or remove annotations: `changes` as `key=value` or `key-`. Confirmed by the user in b9s.",
        read_only: false,
        schema: schema::<MetaInput>,
    },
    ToolSpec {
        name: "patch",
        description: "Change one object with a JSON merge patch (`patch` as JSON or YAML text); the user sees the diff and confirms in b9s. Not for Secrets.",
        read_only: false,
        schema: schema::<PatchInput>,
    },
    ToolSpec {
        name: "apply",
        description: "Server-side apply manifests (`manifest`: YAML or JSON, several documents separated by `---`), as b9s's field manager; `force` takes fields other managers hold. Confirmed by the user in b9s after the server's dry run.",
        read_only: false,
        schema: schema::<ApplyInput>,
    },
    ToolSpec {
        name: "trigger_cronjob",
        description: "Run a CronJob now (`kubectl create job --from=cronjob/…`). Confirmed by the user in b9s.",
        read_only: false,
        schema: schema::<OneObjectInput>,
    },
    ToolSpec {
        name: "suspend_cronjob",
        description: "Suspend CronJobs: no new Jobs start until resumed (running Jobs keep running). A merge patch of `spec.suspend`, previewed with the server's dry run and confirmed by the user in b9s.",
        read_only: false,
        schema: schema::<ObjectsInput>,
    },
    ToolSpec {
        name: "resume_cronjob",
        description: "Resume suspended CronJobs: Jobs start again on their schedule. A merge patch of `spec.suspend`, previewed with the server's dry run and confirmed by the user in b9s.",
        read_only: false,
        schema: schema::<ObjectsInput>,
    },
    ToolSpec {
        name: "cordon",
        description: "Cordon nodes (no new pods scheduled). Confirmed by the user in b9s.",
        read_only: false,
        schema: schema::<NodesInput>,
    },
    ToolSpec {
        name: "uncordon",
        description: "Uncordon nodes (schedulable again). Confirmed by the user in b9s.",
        read_only: false,
        schema: schema::<NodesInput>,
    },
    ToolSpec {
        name: "drain",
        description: "Drain a node: cordon it and evict its pods (their disruption budgets allowing). `force` evicts pods no controller manages; `delete_empty_dir_data` evicts pods with emptyDir volumes (their data is lost). The user sees the plan and confirms in b9s.",
        read_only: false,
        schema: schema::<DrainInput>,
    },
    ToolSpec {
        name: "evict",
        description: "Evict pods (their disruption budgets allowing). Confirmed by the user in b9s.",
        read_only: false,
        schema: schema::<ObjectsInput>,
    },
    ToolSpec {
        name: "port_forward",
        description: "Forward a local port to a pod, service or workload (`port` by number or name; `local_port`, else any free one). Confirmed by the user in b9s; b9s.port_forwards lists them.",
        read_only: false,
        schema: schema::<PortForwardInput>,
    },
    ToolSpec {
        name: "stop_port_forward",
        description: "Stop a port-forward b9s started (`id` from b9s.port_forwards). Confirmed by the user in b9s.",
        read_only: false,
        schema: schema::<StopForwardInput>,
    },
    ToolSpec {
        name: "helm_rollback",
        description: "Roll a Helm release back to an earlier revision (b9s.helm_history lists them). Confirmed by the user in b9s.",
        read_only: false,
        schema: schema::<RollbackInput>,
    },
    ToolSpec {
        name: "helm_uninstall",
        description: "Uninstall a Helm release: what it manages, then its history. Confirmed by the user in b9s.",
        read_only: false,
        schema: schema::<ReleaseInput>,
    },
    ToolSpec {
        name: "exec_command",
        description: "Run a command in a container without a terminal (`kubectl exec -- …`) and return its output. Anything can run in a container, so the user confirms every one in b9s (the context's name typed where it is protected). Prefer the read tools.",
        read_only: false,
        schema: schema::<ExecInput>,
    },
];

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Target {
    /// The kind (`deploy`, `pod`, `cronjobs.batch`).
    kind: String,
    /// The namespace (else the one shown; none for cluster-scoped kinds).
    #[serde(default)]
    namespace: Option<String>,
    /// The name.
    name: String,
}

impl From<Target> for ObjectRef {
    fn from(target: Target) -> Self {
        Self {
            kind: target.kind,
            namespace: target.namespace.filter(|n| !n.trim().is_empty()),
            name: target.name,
        }
    }
}

fn refs(targets: Vec<Target>) -> Result<Vec<ObjectRef>, ToolError> {
    if targets.is_empty() {
        return Err(tool_error("INVALID_ARGUMENTS", "name at least one object"));
    }
    Ok(targets.into_iter().map(ObjectRef::from).collect())
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct DeleteInput {
    /// What to delete.
    objects: Vec<Target>,
    /// `background` (default), `foreground` or `orphan`.
    #[serde(default)]
    propagation: Option<String>,
    /// Seconds of grace (0 forces).
    #[serde(default)]
    grace_seconds: Option<i64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ScaleInput {
    /// The workloads.
    objects: Vec<Target>,
    /// The replica count.
    replicas: u32,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ObjectsInput {
    /// The objects.
    objects: Vec<Target>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct OneObjectInput {
    /// The object.
    object: Target,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SetImageInput {
    /// The workload or pod.
    object: Target,
    /// The container.
    container: String,
    /// The image (`registry/app:tag`).
    image: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct MetaInput {
    /// The objects.
    objects: Vec<Target>,
    /// `key=value` to set, `key-` to remove.
    changes: Vec<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PatchInput {
    /// The object.
    object: Target,
    /// A JSON merge patch, as JSON or YAML text.
    patch: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ApplyInput {
    /// The manifests (YAML or JSON).
    manifest: String,
    /// Take fields other managers hold.
    #[serde(default)]
    force: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct NodesInput {
    /// Node names.
    nodes: Vec<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct DrainInput {
    /// The node.
    node: String,
    /// Evict pods no controller manages.
    #[serde(default)]
    force: Option<bool>,
    /// Evict pods with emptyDir volumes.
    #[serde(default)]
    delete_empty_dir_data: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PortForwardInput {
    /// A pod, service or workload.
    object: Target,
    /// The remote port, by number or name.
    port: String,
    /// The local port (else any free one).
    #[serde(default)]
    local_port: Option<u16>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct StopForwardInput {
    /// The forward's id.
    id: u64,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RollbackInput {
    /// The release's namespace (else the one shown).
    #[serde(default)]
    namespace: Option<String>,
    /// The release.
    release: String,
    /// The revision to go back to.
    revision: u32,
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

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ExecInput {
    /// The pod.
    pod: Target,
    /// The container (else the pod's default).
    #[serde(default)]
    container: Option<String>,
    /// The argv (`["cat", "/etc/resolv.conf"]`).
    command: Vec<String>,
}

/// `key=value` and `key-` as changes.
fn changes(items: Vec<String>) -> Result<BTreeMap<String, Option<String>>, ToolError> {
    let mut out = BTreeMap::new();
    for item in items {
        let item = item.trim();
        if let Some((key, value)) = item.split_once('=') {
            out.insert(key.trim().to_owned(), Some(value.to_owned()));
        } else if let Some(key) = item.strip_suffix('-') {
            out.insert(key.trim().to_owned(), None);
        } else {
            return Err(tool_error(
                "INVALID_ARGUMENTS",
                format!("`{item}`: write key=value, or key- to remove"),
            ));
        }
    }
    if out.is_empty() {
        return Err(tool_error("INVALID_ARGUMENTS", "no changes"));
    }
    Ok(out)
}

/// The release's namespace: the one asked for, else the one shown.
fn release_namespace(env: &ToolEnv, namespace: Option<String>) -> String {
    namespace
        .filter(|n| !n.trim().is_empty())
        .or_else(|| env.env().namespace.clone())
        .unwrap_or_else(|| "default".to_owned())
}

/// Run write tool `name`, or `None` when it is not one.
#[allow(clippy::too_many_lines)] // one arm per write tool
pub async fn call(env: &ToolEnv, name: &str, arguments: Value) -> Option<Result<Value, ToolError>> {
    Some(match name {
        "delete" => {
            run(arguments, |input: DeleteInput| async move {
                perform(
                    env,
                    AppAction::Delete {
                        objects: refs(input.objects)?,
                        propagation: input.propagation,
                        grace_seconds: input.grace_seconds,
                    },
                )
                .await
            })
            .await
        }
        "scale" => {
            run(arguments, |input: ScaleInput| async move {
                perform(
                    env,
                    AppAction::Scale {
                        objects: refs(input.objects)?,
                        replicas: input.replicas,
                    },
                )
                .await
            })
            .await
        }
        "rollout_restart" => {
            run(arguments, |input: ObjectsInput| async move {
                perform(
                    env,
                    AppAction::RolloutRestart {
                        objects: refs(input.objects)?,
                    },
                )
                .await
            })
            .await
        }
        "set_image" => {
            run(arguments, |input: SetImageInput| async move {
                perform(
                    env,
                    AppAction::SetImage {
                        object: input.object.into(),
                        container: input.container,
                        image: input.image,
                    },
                )
                .await
            })
            .await
        }
        "label" | "annotate" => {
            let annotations = name == "annotate";
            run(arguments, |input: MetaInput| async move {
                perform(
                    env,
                    AppAction::Meta {
                        objects: refs(input.objects)?,
                        annotations,
                        changes: changes(input.changes)?,
                    },
                )
                .await
            })
            .await
        }
        "patch" => {
            run(arguments, |input: PatchInput| async move {
                let patch = b9s_yaml::from_str(&input.patch).map_err(|e| {
                    tool_error(
                        "INVALID_ARGUMENTS",
                        format!("the patch is not JSON or YAML: {e}"),
                    )
                })?;
                if !patch.is_object() {
                    return Err(tool_error(
                        "INVALID_ARGUMENTS",
                        "a merge patch is an object",
                    ));
                }
                perform(
                    env,
                    AppAction::Patch {
                        object: input.object.into(),
                        patch,
                    },
                )
                .await
            })
            .await
        }
        "apply" => {
            run(arguments, |input: ApplyInput| async move {
                perform(
                    env,
                    AppAction::Apply {
                        manifest: input.manifest,
                        force: input.force.unwrap_or(false),
                    },
                )
                .await
            })
            .await
        }
        "trigger_cronjob" => {
            run(arguments, |input: OneObjectInput| async move {
                perform(
                    env,
                    AppAction::TriggerCronJob {
                        object: input.object.into(),
                    },
                )
                .await
            })
            .await
        }
        "suspend_cronjob" | "resume_cronjob" => {
            let suspend = name == "suspend_cronjob";
            run(arguments, |input: ObjectsInput| async move {
                if input.objects.is_empty() {
                    return Err(tool_error("INVALID_ARGUMENTS", "name at least one CronJob"));
                }
                perform(
                    env,
                    AppAction::SuspendCronJob {
                        objects: refs(input.objects)?,
                        suspend,
                    },
                )
                .await
            })
            .await
        }
        "cordon" | "uncordon" => {
            let cordon = name == "cordon";
            run(arguments, |input: NodesInput| async move {
                if input.nodes.is_empty() {
                    return Err(tool_error("INVALID_ARGUMENTS", "name at least one node"));
                }
                perform(
                    env,
                    AppAction::Cordon {
                        nodes: input.nodes,
                        cordon,
                    },
                )
                .await
            })
            .await
        }
        "drain" => {
            run(arguments, |input: DrainInput| async move {
                perform(
                    env,
                    AppAction::Drain {
                        node: input.node,
                        force: input.force.unwrap_or(false),
                        delete_empty_dir_data: input.delete_empty_dir_data.unwrap_or(false),
                    },
                )
                .await
            })
            .await
        }
        "evict" => {
            run(arguments, |input: ObjectsInput| async move {
                perform(
                    env,
                    AppAction::Evict {
                        pods: refs(input.objects)?,
                    },
                )
                .await
            })
            .await
        }
        "port_forward" => {
            run(arguments, |input: PortForwardInput| async move {
                perform(
                    env,
                    AppAction::PortForward {
                        object: input.object.into(),
                        port: input.port,
                        local_port: input.local_port,
                    },
                )
                .await
            })
            .await
        }
        "stop_port_forward" => {
            run(arguments, |input: StopForwardInput| async move {
                perform(env, AppAction::StopPortForward { id: input.id }).await
            })
            .await
        }
        "helm_rollback" => {
            run(arguments, |input: RollbackInput| async move {
                perform(
                    env,
                    AppAction::HelmRollback {
                        namespace: release_namespace(env, input.namespace),
                        release: input.release,
                        revision: input.revision,
                    },
                )
                .await
            })
            .await
        }
        "helm_uninstall" => {
            run(arguments, |input: ReleaseInput| async move {
                perform(
                    env,
                    AppAction::HelmUninstall {
                        namespace: release_namespace(env, input.namespace),
                        release: input.release,
                    },
                )
                .await
            })
            .await
        }
        "exec_command" => {
            run(arguments, |input: ExecInput| async move {
                if input.command.is_empty() {
                    return Err(tool_error("INVALID_ARGUMENTS", "the command is empty"));
                }
                perform(
                    env,
                    AppAction::Exec {
                        pod: input.pod.into(),
                        container: input.container,
                        command: input.command,
                    },
                )
                .await
            })
            .await
        }
        _ => return None,
    })
}

/// Preview, then perform through the app's confirmation.
pub(super) async fn perform(env: &ToolEnv, action: AppAction) -> Result<Value, ToolError> {
    let context = env.env();
    let preview =
        env.host(HostQuery::Preview(action.clone()))
            .await
            .map_err(|error| match error.code.as_str() {
                "HOST" => tool_error("NOT_APPLICABLE", error.message),
                _ => error,
            })?;
    let result =
        env.host(HostQuery::Act(action))
            .await
            .map_err(|error| match error.code.as_str() {
                "HOST" => tool_error("DECLINED_OR_FAILED", error.message),
                _ => error,
            })?;
    Ok(json!({
        "context": context.name,
        "protected": context.protected,
        "preview": preview,
        "result": result,
    }))
}

#[cfg(test)]
mod tests {
    use b9s_assistant_models::{AppAction, AssistantEvent, HostQuery, ObjectRef};
    use b9s_config_models::AssistantAccess;

    use super::super::cluster::fake::FakeCluster;
    use super::super::invoke;
    use super::super::tests::{completed, env_with, failed};

    /// An app that answers previews with `preview` and acts with `act`,
    /// recording every query.
    fn app(
        mut rx: tokio::sync::mpsc::UnboundedReceiver<AssistantEvent>,
        preview: Result<&'static str, &'static str>,
        act: Result<&'static str, &'static str>,
    ) -> tokio::task::JoinHandle<Vec<HostQuery>> {
        tokio::spawn(async move {
            let mut seen = Vec::new();
            while let Some(AssistantEvent::Host(request)) = rx.recv().await {
                let answer = match &request.query {
                    HostQuery::Preview(_) => preview,
                    _ => act,
                };
                seen.push(request.query);
                let _ = request.reply.send(
                    answer
                        .map(|text| serde_json::json!(text))
                        .map_err(str::to_owned),
                );
            }
            seen
        })
    }

    #[tokio::test]
    async fn writes_preview_then_act_through_the_app() {
        let (env, rx) = env_with(&FakeCluster::shop(), AssistantAccess::Full);
        let app = app(rx, Ok("Scale deployment/web to 3"), Ok("web: scaled"));
        let out = completed(
            invoke(
                &env,
                "b9s.scale",
                r#"{"objects": [{"kind": "deploy", "namespace": "shop", "name": "web"}], "replicas": 3}"#,
            )
            .await,
        );
        assert_eq!(out["preview"], "Scale deployment/web to 3");
        assert_eq!(out["result"], "web: scaled");
        assert_eq!(out["context"], "dev");
        drop(env);
        let seen = app.await.unwrap();
        let action = AppAction::Scale {
            objects: vec![ObjectRef {
                kind: "deploy".to_owned(),
                namespace: Some("shop".to_owned()),
                name: "web".to_owned(),
            }],
            replicas: 3,
        };
        assert_eq!(
            seen,
            [HostQuery::Preview(action.clone()), HostQuery::Act(action)]
        );
    }

    #[tokio::test]
    async fn refused_previews_never_act_and_declines_are_reported() {
        let (env, rx) = env_with(&FakeCluster::shop(), AssistantAccess::Full);
        let app1 = app(rx, Err("deployment web not found"), Ok("unused"));
        let (code, message) = failed(
            invoke(
                &env,
                "b9s.rollout_restart",
                r#"{"objects": [{"kind": "deploy", "name": "web"}]}"#,
            )
            .await,
        );
        assert_eq!(code, "NOT_APPLICABLE");
        assert!(message.contains("not found"));
        drop(env);
        assert_eq!(app1.await.unwrap().len(), 1, "no Act after a refusal");

        let (env, rx) = env_with(&FakeCluster::shop(), AssistantAccess::Full);
        let app2 = app(rx, Ok("Delete pod/web-1"), Err("the user declined"));
        let (code, message) = failed(
            invoke(
                &env,
                "b9s.delete",
                r#"{"objects": [{"kind": "pod", "name": "web-1"}]}"#,
            )
            .await,
        );
        assert_eq!(code, "DECLINED_OR_FAILED");
        assert_eq!(message, "the user declined");
        drop(env);
        assert_eq!(app2.await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn arguments_are_checked_before_the_app_is_asked() {
        let (env, mut rx) = env_with(&FakeCluster::shop(), AssistantAccess::Full);
        for (tool, args) in [
            (
                "b9s.label",
                r#"{"objects": [{"kind": "pod", "name": "web-1"}], "changes": ["oops"]}"#,
            ),
            (
                "b9s.patch",
                r#"{"object": {"kind": "deploy", "name": "web"}, "patch": "[1]"}"#,
            ),
            (
                "b9s.exec_command",
                r#"{"pod": {"kind": "pod", "name": "web-1"}, "command": []}"#,
            ),
            ("b9s.delete", r#"{"objects": []}"#),
        ] {
            assert_eq!(
                failed(invoke(&env, tool, args).await).0,
                "INVALID_ARGUMENTS",
                "{tool}"
            );
        }
        assert!(rx.try_recv().is_err());
        assert_eq!(
            super::changes(vec!["a=1".to_owned(), "b-".to_owned()])
                .unwrap()
                .into_iter()
                .collect::<Vec<_>>(),
            [
                ("a".to_owned(), Some("1".to_owned())),
                ("b".to_owned(), None)
            ]
        );
    }
}
