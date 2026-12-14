//! The assistant's writes and renders, on the app's side.
//!
//! A write the assistant asks for (`b9s_assistant_models::AppAction`)
//! becomes one of b9s's own [`AppAction`]s here: its kinds resolved with
//! discovery, the objects it needs fetched (a patch's object, a Helm
//! release), off the UI thread. Then:
//!
//! * a **preview** runs [`crate::actions::preview`] and the server's dry
//!   run ([`crate::writes::check`]) and replies with what the confirmation
//!   will say (without the details for Secrets and Helm releases, whose
//!   values never reach the model);
//! * an **act** goes through [`App::request_action`] with the reply: b9s's
//!   own confirmation, answered when the write finishes or the user
//!   declines.

use std::collections::BTreeMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;

use b9s_assistant_models::{AppAction as Asked, ObjectRef, Render, Reply};
use b9s_kube::models::{ApiResource, Object, Timestamp};
use b9s_kube::{Client, DrainOptions, Propagation, TargetKind, TargetPort};
use bmux_tui_runtime::{Command, Update};
use serde_json::{Value, json};

use crate::actions::{AppAction, ExecRun};
use crate::argo_writes::ArgoWrite;
use crate::msg::Msg;
use crate::state::App;
use crate::streams::ForwardPlan;
use crate::writes::{Checked, DeleteChoice, EditPlan, KubeApi, Target, Write, WriteKind};

/// What preparing an action needs from the app, owned (it runs off the UI
/// thread).
#[derive(Clone)]
pub struct Prep {
    api: Option<Arc<dyn KubeApi>>,
    client: Option<Client>,
    resources: Vec<ApiResource>,
    aliases: BTreeMap<String, String>,
    namespace: String,
    now: Timestamp,
}

/// An action the assistant asked for, ready for the app: b9s's action, and
/// the server's dry run when previewing a write.
#[derive(Debug)]
pub struct Prepared {
    /// b9s's action.
    pub action: AppAction,
    /// The dry run (previews of writes only).
    pub checked: Option<Checked>,
}

impl Prep {
    fn resolve(&self, kind: &str) -> Result<ApiResource, String> {
        b9s_kube::discovery::find(&self.resources, kind, &self.aliases)
            .cloned()
            .ok_or_else(|| format!("the cluster serves no kind `{kind}`"))
    }

    fn target(&self, object: &ObjectRef) -> Result<Target, String> {
        let resource = self.resolve(&object.kind)?;
        let namespace = resource.namespaced.then(|| {
            object
                .namespace
                .clone()
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| self.namespace.clone())
        });
        Ok(Target {
            resource,
            namespace,
            name: object.name.clone(),
            object: None,
        })
    }

    /// An Argo object (`kind`: `Application`, `Rollout`), refusing others;
    /// an app's namespace defaults to Argo CD's (`argocd`).
    fn argo_target(&self, object: &ObjectRef, kind: &str) -> Result<Target, String> {
        let mut object = object.clone();
        if object.kind.trim().is_empty() {
            object.kind = format!(
                "{}s.{}",
                kind.to_ascii_lowercase(),
                b9s_kube::models::argo::GROUP
            );
        }
        if kind == "Application" && object.namespace.as_deref().is_none_or(str::is_empty) {
            object.namespace = Some(b9s_kube::models::argo::DEFAULT_NAMESPACE.to_owned());
        }
        let target = self.target(&object)?;
        if !crate::argo::is(&target.resource, kind) {
            return Err(format!("{} is not an Argo {kind}", target.label()));
        }
        Ok(target)
    }

    fn targets(&self, objects: &[ObjectRef]) -> Result<Vec<Target>, String> {
        objects.iter().map(|o| self.target(o)).collect()
    }

    fn api(&self) -> Result<Arc<dyn KubeApi>, String> {
        self.api.clone().ok_or_else(|| "not connected".to_owned())
    }

    const fn write(kind: WriteKind, targets: Vec<Target>) -> AppAction {
        AppAction::Write(Write { kind, targets })
    }

    /// b9s's action for `asked`, fetching what it needs.
    #[allow(clippy::too_many_lines)] // one arm per action
    async fn action(&self, asked: Asked) -> Result<AppAction, String> {
        Ok(match asked {
            Asked::Delete {
                objects,
                propagation,
                grace_seconds,
            } => {
                let propagation = match propagation.as_deref().map(str::to_ascii_lowercase) {
                    None => Propagation::Background,
                    Some(p) if p == "background" => Propagation::Background,
                    Some(p) if p == "foreground" => Propagation::Foreground,
                    Some(p) if p == "orphan" => Propagation::Orphan,
                    Some(p) => return Err(format!("unknown propagation `{p}`")),
                };
                let choice = DeleteChoice {
                    propagation,
                    grace: grace_seconds.filter(|g| *g > 0),
                    force: grace_seconds == Some(0),
                };
                Self::write(WriteKind::Delete(choice), self.targets(&objects)?)
            }
            Asked::Scale { objects, replicas } => {
                Self::write(WriteKind::Scale(replicas), self.targets(&objects)?)
            }
            Asked::RolloutRestart { objects } => {
                Self::write(WriteKind::Restart, self.targets(&objects)?)
            }
            Asked::SetImage {
                object,
                container,
                image,
            } => Self::write(
                WriteKind::SetImage { container, image },
                vec![self.target(&object)?],
            ),
            Asked::Meta {
                objects,
                annotations,
                changes,
            } => Self::write(
                WriteKind::Meta {
                    annotations,
                    changes: changes.into_iter().collect(),
                },
                self.targets(&objects)?,
            ),
            Asked::Patch { object, patch } => {
                let mut target = self.target(&object)?;
                if crate::writes::is(&target.resource, "", "Secret") {
                    return Err(
                        "the assistant does not patch Secrets (their values never reach it); the user can edit it in b9s"
                            .to_owned(),
                    );
                }
                let current = self
                    .api()?
                    .get(&target.resource, target.namespace.as_deref(), &target.name)
                    .await
                    .map_err(|e| e.to_string())?;
                let before = crate::writes::edit_value(&current);
                let mut after = before.clone();
                merge_patch(&mut after, &patch);
                if after == before {
                    return Err("the patch changes nothing".to_owned());
                }
                target.object = Some(current);
                Self::write(
                    WriteKind::Edit(Box::new(EditPlan {
                        before: b9s_yaml::to_string(&before),
                        after: b9s_yaml::to_string(&after),
                        object: after,
                    })),
                    vec![target],
                )
            }
            Asked::Apply { manifest, force } => {
                let source = b9s_kube::apply::Source {
                    path: "assistant".into(),
                    text: manifest,
                };
                let docs = b9s_kube::apply::source_documents("the assistant's manifest", &[source])
                    .map_err(|e| e.to_string())?;
                let planned = b9s_kube::apply::plan(docs, &self.resources, &self.namespace)
                    .map_err(|e| e.to_string())?;
                let targets = planned
                    .into_iter()
                    .map(|p| Target {
                        resource: p.resource,
                        namespace: p.namespace,
                        name: p.name,
                        object: Some(Object(p.body)),
                    })
                    .collect();
                Self::write(
                    WriteKind::Apply {
                        force,
                        source: "the assistant's manifest".to_owned(),
                    },
                    targets,
                )
            }
            Asked::TriggerCronJob { object } => {
                Self::write(WriteKind::Trigger, vec![self.target(&object)?])
            }
            Asked::SuspendCronJob { objects, suspend } => {
                let targets = self.targets(&objects)?;
                if let Some(other) = targets.iter().find(|t| !t.is("batch", "CronJob")) {
                    return Err(format!(
                        "{} is not a CronJob: only CronJobs are suspended and resumed",
                        other.label()
                    ));
                }
                Self::write(WriteKind::Suspend(suspend), targets)
            }
            Asked::Cordon { nodes, cordon } => {
                let objects: Vec<ObjectRef> = nodes
                    .into_iter()
                    .map(|name| ObjectRef {
                        kind: "nodes".to_owned(),
                        namespace: None,
                        name,
                    })
                    .collect();
                Self::write(WriteKind::Cordon(cordon), self.targets(&objects)?)
            }
            Asked::Drain {
                node,
                force,
                delete_empty_dir_data,
            } => Self::write(
                WriteKind::Drain(DrainOptions {
                    force,
                    delete_empty_dir_data,
                    dry_run: false,
                }),
                vec![self.target(&ObjectRef {
                    kind: "nodes".to_owned(),
                    namespace: None,
                    name: node,
                })?],
            ),
            Asked::Evict { pods } => Self::write(WriteKind::Evict, self.targets(&pods)?),
            Asked::PortForward {
                object,
                port,
                local_port,
            } => {
                let resource = self.resolve(&object.kind)?;
                let kind = TargetKind::from_name(&resource.kind).ok_or_else(|| {
                    format!(
                        "b9s forwards to pods, services and workloads, not {}",
                        resource.kind
                    )
                })?;
                AppAction::Forward(ForwardPlan {
                    kind,
                    namespace: object
                        .namespace
                        .filter(|n| !n.is_empty())
                        .unwrap_or_else(|| self.namespace.clone()),
                    name: object.name,
                    remote: TargetPort::from(port.as_str()),
                    local: SocketAddr::from((Ipv4Addr::LOCALHOST, local_port.unwrap_or(0))),
                    local_auto: local_port.is_none(),
                })
            }
            Asked::StopPortForward { id } => AppAction::StopForward {
                id,
                label: format!("port-forward {id}"),
            },
            Asked::ArgoRefresh { app, hard } => Self::write(
                argo_kind(ArgoWrite::Refresh { hard }),
                vec![self.argo_target(&app, "Application")?],
            ),
            Asked::ArgoSync {
                app,
                prune,
                dry_run,
                revision,
                resources,
            } => {
                let resources = resources
                    .iter()
                    .map(|r| parse_resource(r))
                    .collect::<Result<Vec<_>, _>>()?;
                Self::write(
                    argo_kind(ArgoWrite::Sync(b9s_kube::models::argo::SyncOptions {
                        prune,
                        dry_run,
                        revision: revision.filter(|r| !r.trim().is_empty()),
                        resources,
                        ..b9s_kube::models::argo::SyncOptions::default()
                    })),
                    vec![self.argo_target(&app, "Application")?],
                )
            }
            Asked::ArgoRollback {
                app,
                id,
                prune,
                dry_run,
            } => Self::write(
                argo_kind(ArgoWrite::Rollback { id, prune, dry_run }),
                vec![self.argo_target(&app, "Application")?],
            ),
            Asked::ArgoSyncPolicy {
                app,
                setting,
                enabled,
            } => {
                use b9s_kube::models::argo::PolicyChange;
                let change = match setting.as_str() {
                    "automated" | "auto_sync" | "autosync" => PolicyChange::Automated(enabled),
                    "self_heal" | "selfHeal" => PolicyChange::SelfHeal(enabled),
                    "prune" => PolicyChange::Prune(enabled),
                    other => {
                        return Err(format!(
                            "no sync policy setting `{other}`: automated, self_heal or prune"
                        ));
                    }
                };
                Self::write(
                    argo_kind(ArgoWrite::Policy(change)),
                    vec![self.argo_target(&app, "Application")?],
                )
            }
            Asked::Rollout { rollouts, command } => {
                let write = match command.as_str() {
                    "promote" => ArgoWrite::Promote { full: false },
                    "promote_full" => ArgoWrite::Promote { full: true },
                    "abort" => ArgoWrite::Abort,
                    "retry" => ArgoWrite::Retry,
                    "pause" => ArgoWrite::Pause,
                    "resume" => ArgoWrite::Resume,
                    other => {
                        return Err(format!(
                            "no rollout command `{other}`: promote, promote_full, abort, retry, pause or resume"
                        ));
                    }
                };
                if rollouts.is_empty() {
                    return Err("name at least one rollout".to_owned());
                }
                let targets = rollouts
                    .iter()
                    .map(|r| self.argo_target(r, "Rollout"))
                    .collect::<Result<Vec<_>, _>>()?;
                Self::write(argo_kind(write), targets)
            }
            Asked::HelmRollback {
                namespace,
                release,
                revision,
            } => {
                let detail = self.release(&namespace, &release).await?;
                let plan =
                    crate::helm::rollback_plan(&detail, revision, &self.resources, self.now)?;
                Self::write(WriteKind::Rollback(Box::new(plan)), Vec::new())
            }
            Asked::HelmUninstall { namespace, release } => {
                let detail = self.release(&namespace, &release).await?;
                let (targets, notes) = crate::helm::uninstall_targets(&detail, &self.resources);
                Self::write(
                    WriteKind::Uninstall {
                        release: detail.release.label(),
                        notes,
                    },
                    targets,
                )
            }
            Asked::Exec {
                pod,
                container,
                command,
            } => AppAction::Exec(ExecRun {
                namespace: pod
                    .namespace
                    .filter(|n| !n.is_empty())
                    .unwrap_or_else(|| self.namespace.clone()),
                pod: pod.name,
                container,
                command,
            }),
        })
    }

    /// A Helm release, decoded (it stays in memory: only what the
    /// confirmation needs is shown, and nothing of it is sent).
    async fn release(
        &self,
        namespace: &str,
        name: &str,
    ) -> Result<crate::helm::ReleaseDetail, String> {
        let client = self
            .client
            .clone()
            .ok_or_else(|| "not connected".to_owned())?;
        let mut last = String::new();
        for driver in [
            b9s_kube::models::helm::Driver::Secret,
            b9s_kube::models::helm::Driver::ConfigMap,
        ] {
            let plural = match driver {
                b9s_kube::models::helm::Driver::Secret => "secrets",
                b9s_kube::models::helm::Driver::ConfigMap => "configmaps",
            };
            let Some(storage) = self
                .resources
                .iter()
                .find(|r| r.group.is_empty() && r.plural == plural)
            else {
                continue;
            };
            let release = crate::helm::ReleaseRef {
                namespace: namespace.to_owned(),
                name: name.to_owned(),
                driver,
            };
            match crate::helm::load(&client, storage, release).await {
                Ok(detail) => return Ok(detail),
                Err(e) => last = e,
            }
        }
        Err(if last.is_empty() {
            format!("no Helm release {name} in {namespace}")
        } else {
            last
        })
    }
}

/// An Argo write's kind.
fn argo_kind(write: ArgoWrite) -> WriteKind {
    WriteKind::Argo(Box::new(write))
}

/// `group/kind/namespace/name` (`/Service/shop/web` for the core group;
/// the namespace empty for cluster-scoped objects).
fn parse_resource(text: &str) -> Result<b9s_kube::models::argo::ObjectKey, String> {
    let parts: Vec<&str> = text.split('/').collect();
    let [group, kind, namespace, name] = parts.as_slice() else {
        return Err(format!(
            "`{text}`: write a resource as group/kind/namespace/name (`apps/Deployment/shop/web`, `/Service/shop/web`)"
        ));
    };
    Ok(b9s_kube::models::argo::ObjectKey {
        group: (*group).to_owned(),
        kind: (*kind).to_owned(),
        namespace: (*namespace).to_owned(),
        name: (*name).to_owned(),
    })
}

/// Prepare `asked` off the UI thread: b9s's action, and (previewing a
/// write) its dry run.
pub async fn prepare(prep: Prep, asked: Asked, act: bool, reply: Reply) -> Msg {
    let prepared = async {
        let mut action = prep.action(asked).await?;
        // The objects, so a write to what Argo CD manages warns (and
        // toggles read their state).
        if let (AppAction::Write(write), Some(api)) = (&mut action, &prep.api)
            && write.targets.len() <= 32
        {
            for target in write.targets.iter_mut().filter(|t| t.object.is_none()) {
                target.object = api
                    .get(&target.resource, target.namespace.as_deref(), &target.name)
                    .await
                    .ok();
            }
        }
        let checked = match (&action, act, &prep.api) {
            (AppAction::Write(write), false, Some(api)) => {
                Some(crate::writes::check(api.as_ref(), write).await)
            }
            _ => None,
        };
        Ok(Box::new(Prepared { action, checked }))
    }
    .await;
    Msg::AssistantPrepared {
        act,
        prepared,
        reply,
    }
}

/// RFC 7386: apply a JSON merge patch to `target`.
pub fn merge_patch(target: &mut Value, patch: &Value) {
    let Value::Object(patch) = patch else {
        *target = patch.clone();
        return;
    };
    if !target.is_object() {
        *target = json!({});
    }
    let Value::Object(map) = target else {
        return;
    };
    for (key, value) in patch {
        if value.is_null() {
            map.remove(key);
        } else {
            merge_patch(map.entry(key.clone()).or_insert(Value::Null), value);
        }
    }
}

/// Whether a preview of `action` may only say what it is: Secrets and Helm
/// releases (their dry runs and diffs would show values).
fn withholds(action: &AppAction) -> bool {
    let AppAction::Write(write) = action else {
        return false;
    };
    matches!(
        write.kind,
        WriteKind::Uninstall { .. } | WriteKind::Rollback(_)
    ) || write.targets.iter().any(|t| {
        crate::writes::is(&t.resource, "", "Secret")
            || t.object
                .as_ref()
                .is_some_and(|o| b9s_assistant::tools::redact::holds_secret(o.value()))
    })
}

impl App {
    /// What preparing the assistant's actions needs, owned.
    pub(crate) fn prep(&self) -> Prep {
        Prep {
            api: self.write_api(),
            client: self.cluster.client.clone(),
            resources: self.cluster.resources.clone(),
            aliases: self.config.aliases.clone(),
            namespace: self
                .namespace
                .clone()
                .or_else(|| {
                    self.cluster
                        .client
                        .as_ref()
                        .map(|c| c.default_namespace().to_owned())
                })
                .unwrap_or_else(|| "default".to_owned()),
            now: self.now(),
        }
    }

    /// Preview an assistant's write: prepare it (and dry-run it) off the UI
    /// thread, then describe it ([`App::on_assistant_prepared`]).
    pub(crate) fn assistant_preview(&self, asked: Asked, reply: Reply) -> Update<Msg> {
        self.prepare_for_assistant(asked, reply, false)
    }

    /// Perform an assistant's write through b9s's confirmation.
    pub(crate) fn assistant_act(&self, asked: Asked, reply: Reply) -> Update<Msg> {
        self.prepare_for_assistant(asked, reply, true)
    }

    fn prepare_for_assistant(&self, asked: Asked, reply: Reply, act: bool) -> Update<Msg> {
        let prep = self.prep();
        Update::none().with_command(Command::concurrent(async move {
            Some(prepare(prep, asked, act, reply).await)
        }))
    }

    /// An assistant's action is prepared: reply with its preview, or ask
    /// the user to confirm it.
    pub fn on_assistant_prepared(
        &mut self,
        act: bool,
        prepared: Result<Box<Prepared>, String>,
        reply: Reply,
    ) -> Update<Msg> {
        let prepared = match prepared {
            Ok(prepared) => *prepared,
            Err(why) => {
                let _ = reply.send(Err(why));
                return Update::none();
            }
        };
        let action = match prepared.action {
            // The forward's name, as the port-forwards screen shows it.
            AppAction::StopForward { id, .. } => {
                let Some(forward) = self.forwards.items.iter().find(|f| f.id == id) else {
                    let _ = reply.send(Err(format!(
                        "b9s has no port-forward {id} (b9s.port_forwards lists them)"
                    )));
                    return Update::none();
                };
                AppAction::StopForward {
                    id,
                    label: forward.label.clone(),
                }
            }
            action => action,
        };
        if act {
            return self.request_action(action, Some(reply));
        }
        match crate::actions::preview(self, &action) {
            Ok(preview) => {
                let withheld = withholds(&action);
                let lines = |lines: &[crate::writes::PreviewLine]| -> Vec<String> {
                    lines.iter().map(|l| l.text.clone()).collect()
                };
                let mut out = json!({
                    "title": preview.title,
                    "details": if withheld {
                        vec![preview.lines.first().map_or_else(String::new, |l| l.text.clone())]
                    } else {
                        lines(&preview.lines)
                    },
                    "confirmation": match action.confirmation(self.context.protected) {
                        crate::actions::Confirmation::Typed => "the user types the context's name",
                        _ => "the user confirms yes or no",
                    },
                });
                if let Some(checked) = prepared.checked {
                    out["dry_run"] = if withheld {
                        json!([
                            "(the dry run's details are withheld: they would show Secret or Helm release contents)"
                        ])
                    } else {
                        json!(lines(&checked.lines))
                    };
                    if let Some(blocked) = checked.blocked {
                        out["blocked"] = json!(blocked);
                    }
                }
                let _ = reply.send(Ok(out));
            }
            Err(why) => {
                let _ = reply.send(Err(why));
            }
        }
        Update::none()
    }

    /// Render something for the assistant: a describe, the overview's
    /// summary.
    pub(crate) fn render_for_assistant(&self, render: Render, reply: Reply) -> Update<Msg> {
        match render {
            Render::Describe(object) => {
                let mut value = *object;
                b9s_assistant::tools::redact::redact(&mut value);
                let lines = crate::describe::describe_with(&Object(value), self.now(), false);
                let _ = reply.send(Ok(json!({ "text": crate::describe::to_text(&lines) })));
                Update::none()
            }
            Render::Problems { namespace } => {
                let Some(api) = self.write_api() else {
                    let _ = reply.send(Err("not connected".to_owned()));
                    return Update::none();
                };
                let kinds: Vec<ApiResource> = self
                    .overview_kinds()
                    .into_iter()
                    .map(|k| k.resource)
                    .collect();
                Update::none().with_command(Command::concurrent(async move {
                    let _ = reply.send(problems(api.as_ref(), &kinds, namespace.as_deref()).await);
                    None
                }))
            }
        }
    }
}

/// The overview's summary of `namespace`, as JSON for the assistant.
///
/// # Errors
///
/// * Never today (kinds that cannot be listed are left out); the reply's
///   type
pub async fn problems(
    api: &dyn KubeApi,
    kinds: &[ApiResource],
    namespace: Option<&str>,
) -> Result<Value, String> {
    let mut listed = Vec::new();
    for resource in kinds {
        let ns = if resource.namespaced { namespace } else { None };
        match api.list(resource, ns, None).await {
            Ok(mut objects) => {
                if resource.plural == "events" {
                    objects.retain(|e| e.str_at("/type") == Some("Warning"));
                }
                listed.push((resource.clone(), objects));
            }
            Err(e) => log::debug!("assistant problems: {}: {e}", resource.plural),
        }
    }
    let summary = crate::overview::summarize(&listed, Vec::new());
    let problems: Vec<Value> = summary
        .problems
        .iter()
        .map(|p| {
            json!({
                "severity": format!("{:?}", p.severity).to_ascii_lowercase(),
                "object": p.label(),
                "namespace": p.namespace,
                "reason": p.reason,
                "restarts": p.restarts,
            })
        })
        .collect();
    let warnings: Vec<Value> = summary
        .warnings
        .iter()
        .take(30)
        .map(|w| {
            json!({
                "object": w.object,
                "namespace": w.namespace,
                "reason": w.reason,
                "message": w.message,
                "count": w.count,
                "at": w.at.map(Timestamp::to_rfc3339),
            })
        })
        .collect();
    let nodes: Vec<Value> = summary
        .nodes
        .iter()
        .map(|n| {
            json!({
                "name": n.name,
                "ready": n.ready,
                "cordoned": n.cordoned,
                "roles": n.roles,
                "pods": n.pods,
            })
        })
        .collect();
    let pods = &summary.pods;
    Ok(json!({
        "namespace": namespace.unwrap_or("(every namespace)"),
        "nodes": nodes,
        "pods": {
            "running": pods.running,
            "pending": pods.pending,
            "succeeded": pods.succeeded,
            "failed": pods.failed,
            "unknown": pods.unknown,
        },
        "workloads": summary.workloads,
        "problems": problems,
        "warnings": warnings,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_patches_follow_rfc_7386() {
        let mut doc = json!({"a": 1, "b": {"c": 2, "d": 3}, "e": [1]});
        merge_patch(
            &mut doc,
            &json!({"a": null, "b": {"c": 5}, "e": [2], "f": "x"}),
        );
        assert_eq!(doc, json!({"b": {"c": 5, "d": 3}, "e": [2], "f": "x"}));
    }
}
