//! The cluster side of Argo writes: each one's dry run and execution
//! through [`KubeApi`].
//!
//! They mirror what Argo CD's API server and `kubectl argo rollouts` write
//! to the CRDs (the payloads are `b9s_kube_models::argo` and `::rollouts`).
//!
//! * Argo CD: refresh (a merge patch of the refresh annotation), sync and
//!   rollback (`operation` set and `status.operationState` cleared by an
//!   Update at the version read, as `argo.SetAppOperation` does; refused
//!   while an operation is in progress), the sync policy (a merge patch of
//!   `spec.syncPolicy`), terminate (a JSON patch of the phase, as
//!   `TerminateOperation` sets it; the Application CRD has no status
//!   subresource).
//! * Argo Rollouts: promote, abort and retry patch `status` through the
//!   status subresource, falling back to the object itself where the CRD
//!   has none (a 404, as the plugin does); pause, resume and restart are
//!   merge patches of `spec`; set image and undo store the template (an
//!   Update, a JSON patch), on the referenced workload with `workloadRef`.
//!
//! Every one is dry-run first (`dryRun=All`, which the API server honours
//! on subresources too); the preview says what the server answered.

use b9s_kube::models::argo::{self, PolicyChange, SyncOptions};
use b9s_kube::models::rollouts::{self, Patches};
use b9s_kube::models::{ApiResource, Object, Timestamp};
use b9s_kube::{Error, PatchKind, builtin};
use serde_json::Value;

use crate::writes::{FollowSpec, KubeApi, LineTone, PreviewLine, Target, unified_diff};

/// How many times a sync or rollback reads the app again after a
/// conflict (Argo CD retries on conflict too).
const CONFLICT_RETRIES: usize = 3;

/// An Argo write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArgoWrite {
    /// Refresh an app (`hard`: the manifests generated again).
    Refresh {
        /// A hard refresh.
        hard: bool,
    },
    /// Sync an app.
    Sync(SyncOptions),
    /// Roll an app back to a history entry.
    Rollback {
        /// The entry's id.
        id: i64,
        /// Prune.
        prune: bool,
        /// Argo CD's dry run.
        dry_run: bool,
    },
    /// Change an app's sync policy.
    Policy(PolicyChange),
    /// Terminate an app's running operation.
    Terminate,
    /// Promote a rollout (a step, or `full`).
    Promote {
        /// `--full`.
        full: bool,
    },
    /// Abort a rollout's update.
    Abort,
    /// Retry an aborted rollout.
    Retry,
    /// Pause a rollout.
    Pause,
    /// Resume a rollout paused by hand.
    Resume,
    /// Restart a rollout's pods.
    Restart,
    /// Set a rollout's container image.
    SetImage {
        /// The container (`*`: every one).
        container: String,
        /// The image.
        image: String,
    },
    /// Undo a rollout to a revision (0: the previous).
    Undo {
        /// The revision.
        revision: i64,
    },
}

impl ArgoWrite {
    /// `Sync`, `Promote`, …
    #[must_use]
    pub const fn verb(&self) -> &'static str {
        match self {
            Self::Refresh { hard: true } => "Hard-refresh",
            Self::Refresh { .. } => "Refresh",
            Self::Sync(_) => "Sync",
            Self::Rollback { .. } => "Roll back",
            Self::Policy(PolicyChange::Automated(true)) => "Turn auto-sync on for",
            Self::Policy(PolicyChange::Automated(false)) => "Turn auto-sync off for",
            Self::Policy(PolicyChange::SelfHeal(true)) => "Turn self-heal on for",
            Self::Policy(PolicyChange::SelfHeal(false)) => "Turn self-heal off for",
            Self::Policy(PolicyChange::Prune(true)) => "Turn auto-prune on for",
            Self::Policy(PolicyChange::Prune(false)) => "Turn auto-prune off for",
            Self::Terminate => "Terminate the sync of",
            Self::Promote { full: true } => "Promote fully",
            Self::Promote { .. } => "Promote",
            Self::Abort => "Abort",
            Self::Retry => "Retry",
            Self::Pause => "Pause",
            Self::Resume => "Resume",
            Self::Restart => "Restart",
            Self::SetImage { .. } => "Set the image of",
            Self::Undo { .. } => "Undo",
        }
    }

    /// `synced`, `promoted`, …
    #[must_use]
    pub const fn done(&self) -> &'static str {
        match self {
            Self::Refresh { .. } => "refresh asked for",
            Self::Sync(_) => "sync started",
            Self::Rollback { .. } => "rollback started",
            Self::Policy(_) => "sync policy changed",
            Self::Terminate => "terminating",
            Self::Promote { .. } => "promoted",
            Self::Abort => "aborted",
            Self::Retry => "retrying",
            Self::Pause => "paused",
            Self::Resume => "resumed",
            Self::Restart => "restarting",
            Self::SetImage { .. } => "image set",
            Self::Undo { .. } => "undone",
        }
    }

    /// Whether it changes what Argo CD compares with git (so a managed
    /// object's write warning applies): not an app's own operations.
    #[must_use]
    pub const fn drifts(&self) -> bool {
        !matches!(
            self,
            Self::Refresh { .. } | Self::Sync(_) | Self::Rollback { .. } | Self::Terminate
        )
    }

    /// Whether it acts on a `Rollout` (else an `Application`).
    #[must_use]
    pub const fn on_rollout(&self) -> bool {
        !matches!(
            self,
            Self::Refresh { .. }
                | Self::Sync(_)
                | Self::Rollback { .. }
                | Self::Policy(_)
                | Self::Terminate
        )
    }

    /// The confirmation's first lines: its options, and what keys change
    /// them.
    #[must_use]
    pub fn describe(&self) -> Vec<PreviewLine> {
        let on = |b: bool| if b { "on" } else { "off" };
        match self {
            Self::Sync(options) => {
                let text = options.describe();
                // The flags, then the revision and resources.
                let (flags, rest) = text
                    .split_once(" · revision: ")
                    .map_or((text.as_str(), ""), |(a, b)| (a, b));
                let mut lines = vec![PreviewLine::text(flags)];
                if !rest.is_empty() {
                    lines.push(PreviewLine::text(format!("revision: {rest}")));
                }
                lines
            }
            Self::Rollback { prune, dry_run, .. } => vec![PreviewLine::text(format!(
                "prune: {} · dry run: {}",
                on(*prune),
                on(*dry_run)
            ))],
            Self::Refresh { hard } => vec![PreviewLine::text(format!("hard: {}", on(*hard)))],
            Self::Promote { full: true } => vec![PreviewLine::new(
                LineTone::Warning,
                "skips the remaining steps and analysis: the new revision becomes stable",
            )],
            Self::Abort => vec![PreviewLine::new(
                LineTone::Warning,
                "traffic goes back to the stable revision and the canary is scaled down",
            )],
            _ => Vec::new(),
        }
    }
}

#[allow(clippy::needless_pass_by_value)] // used as `map_err(e)`
fn e(error: Error) -> String {
    error.to_string()
}

/// The object as the server has it now.
async fn fresh(api: &dyn KubeApi, target: &Target) -> Result<Object, String> {
    api.get(&target.resource, target.namespace.as_deref(), &target.name)
        .await
        .map_err(e)
}

/// A rollout's `workloadRef` target (the Deployment it takes its template
/// from), as `set image` and `undo` write there instead.
fn workload_ref(rollout: &Object) -> Option<(ApiResource, String)> {
    let kind = rollout.str_at("/spec/workloadRef/kind")?;
    let name = rollout.str_at("/spec/workloadRef/name")?.to_owned();
    match kind {
        "Deployment" => Some((builtin::deployments(), name)),
        "ReplicaSet" => Some((builtin::replica_sets(), name)),
        _ => None,
    }
}

/// Patch a rollout as the plugin does: `status` to the status subresource
/// (on a 404, `unified` to the object), then `spec` to the object. Returns
/// what was sent where.
async fn send_patches(
    api: &dyn KubeApi,
    target: &Target,
    patches: &Patches,
    dry_run: bool,
) -> Result<Vec<String>, Error> {
    let (r, ns, name) = (
        &target.resource,
        target.namespace.as_deref(),
        target.name.as_str(),
    );
    let mut sent = Vec::new();
    let mut spec = patches.spec.clone();
    if let Some(status) = &patches.status {
        match api
            .patch_subresource(r, ns, name, "status", &PatchKind::Merge, status, dry_run)
            .await
        {
            Ok(_) => sent.push(format!("status subresource: {status}")),
            Err(error) if error.is_not_found() => {
                sent.push(
                    "no status subresource (an older CRD): status and spec together".to_owned(),
                );
                spec.clone_from(&patches.unified);
            }
            Err(error) => return Err(error),
        }
    }
    if let Some(spec) = &spec {
        api.patch(r, ns, name, &PatchKind::Merge, spec, dry_run)
            .await?;
        sent.push(format!("object: {spec}"));
    }
    Ok(sent)
}

/// The patches a rollout write sends (`None`: not a patch write), or why
/// it cannot go ahead.
fn rollout_patches(
    write: &ArgoWrite,
    rollout: &Object,
    now: &str,
) -> Result<Option<Patches>, String> {
    let value = rollout.value();
    Ok(Some(match write {
        ArgoWrite::Promote { full } => rollouts::promote(value, *full),
        ArgoWrite::Abort => rollouts::abort(),
        ArgoWrite::Retry => rollouts::retry(),
        ArgoWrite::Pause => rollouts::pause(),
        ArgoWrite::Resume => {
            if value.pointer("/spec/paused").and_then(Value::as_bool) != Some(true) {
                return Err(
                    "not paused by hand (spec.paused is not set): promote moves a paused step on"
                        .to_owned(),
                );
            }
            rollouts::resume()
        }
        ArgoWrite::Restart => rollouts::restart(now),
        _ => return Ok(None),
    }))
}

/// What the preview says a rollout write does, beyond its patches.
fn rollout_lines(write: &ArgoWrite, rollout: &Object) -> Vec<PreviewLine> {
    let summary = rollouts::RolloutSummary::of(rollout);
    let mut lines = vec![PreviewLine::new(
        LineTone::Muted,
        format!(
            "now: {}{} · step {}",
            summary.phase,
            if summary.message.is_empty() {
                String::new()
            } else {
                format!(" ({})", summary.message)
            },
            summary.step_text()
        ),
    )];
    match write {
        ArgoWrite::Promote { full: false } => {
            if let Some((at, total)) = summary.step {
                let next = rollouts::steps(rollout.value())
                    .get(at + 1)
                    .map_or_else(|| "the end: the new revision becomes stable".to_owned(), |s| s.text.clone());
                lines.push(PreviewLine::text(format!(
                    "step {}/{total} → next: {next}",
                    at.min(total)
                )));
            }
            if !summary.waiting() {
                lines.push(PreviewLine::new(
                    LineTone::Warning,
                    "it is not paused: promoting skips the current step",
                ));
            }
        }
        ArgoWrite::Retry if !summary.aborted => lines.push(PreviewLine::new(
            LineTone::Warning,
            "it is not aborted: retry changes nothing",
        )),
        ArgoWrite::Pause if summary.paused => lines.push(PreviewLine::new(
            LineTone::Muted,
            "already paused",
        )),
        ArgoWrite::Restart => lines.push(PreviewLine::text(
            "every pod is replaced (spec.restartAt), within the strategy's surge and unavailability",
        )),
        _ => {}
    }
    lines
}

fn now_rfc3339() -> String {
    Timestamp::now().to_rfc3339()
}

fn yaml_of(value: Option<&Value>) -> String {
    value.map_or_else(String::new, b9s_yaml::to_string)
}

/// One target's dry run.
///
/// # Errors
///
/// When the target cannot be read or the server refuses the dry run.
#[allow(clippy::too_many_lines)] // one arm per write
pub async fn check(
    api: &dyn KubeApi,
    write: &ArgoWrite,
    target: &Target,
) -> Result<(Vec<PreviewLine>, Option<String>), String> {
    let (r, ns, name) = (
        &target.resource,
        target.namespace.as_deref(),
        target.name.as_str(),
    );
    let mut lines = Vec::new();
    let blocked = |lines: &mut Vec<PreviewLine>, why: String| {
        lines.push(PreviewLine::new(LineTone::Error, format!("✗ {why}")));
        Ok((std::mem::take(lines), Some(why)))
    };
    match write {
        ArgoWrite::Refresh { hard } => {
            let patch = argo::refresh_patch(*hard, &Timestamp::now().to_rfc3339_nanos());
            api.patch(r, ns, name, &PatchKind::Merge, &patch, true)
                .await
                .map_err(e)?;
            lines.push(PreviewLine::text(format!(
                "annotation {}={}: the controller compares the app with git again, then removes it",
                argo::REFRESH,
                if *hard { "hard" } else { "normal" }
            )));
            if *hard {
                lines.push(PreviewLine::new(
                    LineTone::Muted,
                    "hard: the repo server generates the manifests again (no cache)",
                ));
            }
        }
        ArgoWrite::Sync(options) => {
            let app = fresh(api, target).await?;
            let stored = match argo::sync_request(app.value(), options, argo::INITIATED_BY) {
                Ok(stored) => stored,
                Err(why) => return blocked(&mut lines, why),
            };
            api.replace(r, ns, name, &stored, true).await.map_err(e)?;
            lines.extend(sync_plan(&app, options));
        }
        ArgoWrite::Rollback { id, prune, dry_run } => {
            let app = fresh(api, target).await?;
            let entry = match argo::rollback_entry(app.value(), *id) {
                Ok(entry) => entry,
                Err(why) => return blocked(&mut lines, why),
            };
            let stored =
                argo::rollback_request(app.value(), *id, *prune, *dry_run, argo::INITIATED_BY)?;
            api.replace(r, ns, name, &stored, true).await.map_err(e)?;
            let now = Timestamp::now();
            lines.push(PreviewLine::text(format!(
                "back to deployment {}: revision {} (deployed {} by {})",
                entry.id,
                argo::short_revision(&entry.revision),
                entry
                    .deployed_at
                    .map_or_else(|| "?".to_owned(), |t| format!("{} ago", t.age_at(now))),
                if entry.initiated_by.is_empty() {
                    "?"
                } else {
                    &entry.initiated_by
                }
            )));
            for source in entry.source.iter().chain(&entry.sources) {
                lines.push(PreviewLine::new(
                    LineTone::Muted,
                    format!("  {}", argo::source_line(source)),
                ));
            }
            lines.push(PreviewLine::new(
                LineTone::Muted,
                "the app stays OutOfSync with git until it is synced again",
            ));
        }
        ArgoWrite::Policy(change) => {
            let app = fresh(api, target).await?;
            let patch = argo::sync_policy_patch(app.value(), *change);
            let after = api
                .patch(r, ns, name, &PatchKind::Merge, &patch, true)
                .await
                .map_err(e)?;
            lines.push(PreviewLine::text(format!(
                "spec.syncPolicy: {}",
                change.describe()
            )));
            let before = yaml_of(app.pointer("/spec/syncPolicy"));
            let after = yaml_of(after.pointer("/spec/syncPolicy"));
            lines.extend(unified_diff(&before, &after, 3));
            if matches!(
                change,
                PolicyChange::SelfHeal(true) | PolicyChange::Prune(true)
            ) && !argo::SyncPolicy::of(app.value()).automated
            {
                lines.push(PreviewLine::new(
                    LineTone::Muted,
                    "automated sync stays off (enabled: false), as argocd app set leaves it",
                ));
            }
        }
        ArgoWrite::Terminate => {
            let app = fresh(api, target).await?;
            let patch = match argo::terminate_patch(app.value()) {
                Ok(patch) => patch,
                Err(why) => return blocked(&mut lines, why),
            };
            api.patch(r, ns, name, &PatchKind::Json, &patch, true)
                .await
                .map_err(e)?;
            lines.push(PreviewLine::text(
                "status.operationState.phase: Running → Terminating (the controller stops the sync)",
            ));
        }
        ArgoWrite::SetImage { container, image } => {
            let rollout = fresh(api, target).await?;
            let (resource, owner, object) = match workload_ref(&rollout) {
                Some((resource, workload)) => {
                    let object = api.get(&resource, ns, &workload).await.map_err(e)?;
                    lines.push(PreviewLine::new(
                        LineTone::Muted,
                        format!(
                            "workloadRef: the image is set on {}/{workload}",
                            resource.kind.to_ascii_lowercase()
                        ),
                    ));
                    (resource, workload, object)
                }
                None => (r.clone(), name.to_owned(), rollout),
            };
            let (stored, changed) = rollouts::set_image(object.value(), container, image)?;
            api.replace(&resource, ns, &owner, &stored, true)
                .await
                .map_err(e)?;
            for (container, before) in changed {
                lines.push(PreviewLine::text(format!(
                    "{container}: {before} → {image}"
                )));
            }
        }
        ArgoWrite::Undo { revision } => {
            let rollout = fresh(api, target).await?;
            let (undo, resource, owner) = undo_plan(api, &rollout, target, *revision).await?;
            match undo {
                rollouts::Undo::Unchanged(n) => {
                    return blocked(
                        &mut lines,
                        format!("skipped rollback (current template already matches revision {n})"),
                    );
                }
                rollouts::Undo::Patch { revision, patch } => {
                    api.patch(&resource, ns, &owner, &PatchKind::Json, &patch, true)
                        .await
                        .map_err(e)?;
                    lines.push(PreviewLine::text(format!(
                        "the pod template of revision {revision} goes back in"
                    )));
                    let before = crate::writes::containers(&rollout);
                    let after = crate::writes::containers(&Object(serde_json::json!({
                        "spec": {"template": patch[0]["value"].clone()}
                    })));
                    for (container, image) in &after {
                        let was = before
                            .iter()
                            .find(|(c, _)| c == container)
                            .map(|(_, i)| i.clone());
                        if was.as_deref() != Some(image.as_str()) {
                            lines.push(PreviewLine::text(format!(
                                "{container}: {} → {image}",
                                was.unwrap_or_else(|| "(none)".to_owned())
                            )));
                        }
                    }
                }
            }
        }
        _ => {
            let rollout = fresh(api, target).await?;
            let patches = match rollout_patches(write, &rollout, &now_rfc3339()) {
                Ok(Some(patches)) => patches,
                Ok(None) => return Ok((lines, None)),
                Err(why) => return blocked(&mut lines, why),
            };
            lines.extend(rollout_lines(write, &rollout));
            for sent in send_patches(api, target, &patches, true).await.map_err(e)? {
                lines.push(PreviewLine::new(LineTone::Muted, sent));
            }
        }
    }
    Ok((lines, None))
}

/// What a sync will do, from the app's `status.resources`: the objects out
/// of sync (the marked ones only, when some are) and those pruning removes.
fn sync_plan(app: &Object, options: &SyncOptions) -> Vec<PreviewLine> {
    let mut lines = Vec::new();
    let summary = argo::AppSummary::of(app);
    let target = app.str_at("/spec/source/targetRevision").unwrap_or("HEAD");
    lines.push(PreviewLine::text(match &options.revision {
        Some(revision) => format!("to revision {revision} (target {target})"),
        None => format!(
            "to the target revision {target} (synced now: {})",
            if summary.revision.is_empty() {
                "-"
            } else {
                &summary.revision
            }
        ),
    }));
    let selected = |r: &argo::ResourceStatus| {
        options.resources.is_empty() || options.resources.contains(&r.key())
    };
    let rows = argo::resources(app.value());
    let out: Vec<&argo::ResourceStatus> = rows
        .iter()
        .filter(|r| selected(r) && r.out_of_sync() && !r.requires_pruning)
        .collect();
    let prune: Vec<&argo::ResourceStatus> = rows
        .iter()
        .filter(|r| selected(r) && r.requires_pruning)
        .collect();
    if !options.resources.is_empty() {
        lines.push(PreviewLine::new(
            LineTone::Heading,
            format!(
                "only the {} marked:",
                crate::ui::plural(options.resources.len(), "resource", "resources")
            ),
        ));
        for key in &options.resources {
            lines.push(PreviewLine::text(format!("  {}/{}", key.kind, key.name)));
        }
    }
    if out.is_empty() && prune.is_empty() {
        lines.push(PreviewLine::new(
            LineTone::Muted,
            "nothing is out of sync: the manifests are applied again",
        ));
    }
    if !out.is_empty() {
        lines.push(PreviewLine::new(
            LineTone::Heading,
            "out of sync (applied):",
        ));
        for r in out {
            lines.push(PreviewLine::new(
                LineTone::Added,
                format!("  ~ {}", r.label()),
            ));
        }
    }
    if !prune.is_empty() {
        let head = if options.prune {
            "no longer in git (pruned: deleted):"
        } else {
            "no longer in git (kept: prune is off):"
        };
        lines.push(PreviewLine::new(LineTone::Heading, head));
        for r in prune {
            lines.push(PreviewLine::new(
                if options.prune {
                    LineTone::Removed
                } else {
                    LineTone::Muted
                },
                format!("  - {}", r.label()),
            ));
        }
    }
    if options.dry_run {
        lines.push(PreviewLine::new(
            LineTone::Muted,
            "Argo CD's dry run: the sync runs, nothing is applied",
        ));
    }
    lines
}

/// What undo puts back, and where (the rollout, or its `workloadRef`).
async fn undo_plan(
    api: &dyn KubeApi,
    rollout: &Object,
    target: &Target,
    revision: i64,
) -> Result<(rollouts::Undo, ApiResource, String), String> {
    let selector = crate::streams::pod_selector(rollout).unwrap_or_default();
    let sets = api
        .list(
            &builtin::replica_sets(),
            target.namespace.as_deref(),
            Some(&selector),
        )
        .await
        .map_err(e)?;
    let undo = rollouts::undo(rollout, &sets, revision)?;
    let (resource, owner) =
        workload_ref(rollout).unwrap_or_else(|| (target.resource.clone(), target.name.clone()));
    Ok((undo, resource, owner))
}

/// An operation's Update, read again and retried on a conflict.
async fn store_operation(
    api: &dyn KubeApi,
    target: &Target,
    build: impl Fn(&Value) -> Result<Value, String>,
) -> Result<(), Error> {
    let (r, ns, name) = (
        &target.resource,
        target.namespace.as_deref(),
        target.name.as_str(),
    );
    let mut last = None;
    for _ in 0..CONFLICT_RETRIES {
        let app = api.get(r, ns, name).await?;
        let stored = build(app.value()).map_err(Error::Invalid)?;
        match api.replace(r, ns, name, &stored, false).await {
            Ok(_) => return Ok(()),
            Err(error) if error.is_conflict() => last = Some(error),
            Err(error) => return Err(error),
        }
    }
    Err(last.unwrap_or_else(|| Error::Invalid("too many conflicts".to_owned())))
}

/// Carry one target's write out: what happened, and what to follow.
///
/// # Errors
///
/// When the server refuses the write.
pub async fn execute(
    api: &dyn KubeApi,
    write: &ArgoWrite,
    target: &Target,
) -> Result<(String, Option<FollowSpec>), Error> {
    let (r, ns, name) = (
        &target.resource,
        target.namespace.as_deref(),
        target.name.as_str(),
    );
    let follow = FollowSpec {
        resource: r.clone(),
        namespace: target.namespace.clone(),
        name: target.name.clone(),
        job: false,
    };
    let text = match write {
        ArgoWrite::Refresh { hard } => {
            let patch = argo::refresh_patch(*hard, &Timestamp::now().to_rfc3339_nanos());
            api.patch(r, ns, name, &PatchKind::Merge, &patch, false)
                .await?;
            return Ok((write.done().to_owned(), None));
        }
        ArgoWrite::Sync(options) => {
            store_operation(api, target, |app| {
                argo::sync_request(app, options, argo::INITIATED_BY)
            })
            .await?;
            write.done().to_owned()
        }
        ArgoWrite::Rollback { id, prune, dry_run } => {
            store_operation(api, target, |app| {
                argo::rollback_request(app, *id, *prune, *dry_run, argo::INITIATED_BY)
            })
            .await?;
            format!("rolling back to deployment {id}")
        }
        ArgoWrite::Policy(change) => {
            let app = api.get(r, ns, name).await?;
            let patch = argo::sync_policy_patch(app.value(), *change);
            api.patch(r, ns, name, &PatchKind::Merge, &patch, false)
                .await?;
            return Ok((change.describe(), None));
        }
        ArgoWrite::Terminate => {
            let app = api.get(r, ns, name).await?;
            let patch = argo::terminate_patch(app.value()).map_err(Error::Invalid)?;
            api.patch(r, ns, name, &PatchKind::Json, &patch, false)
                .await?;
            write.done().to_owned()
        }
        ArgoWrite::SetImage { container, image } => {
            let rollout = api.get(r, ns, name).await?;
            let (resource, owner, object) = match workload_ref(&rollout) {
                Some((resource, workload)) => {
                    let object = api.get(&resource, ns, &workload).await?;
                    (resource, workload, object)
                }
                None => (r.clone(), name.to_owned(), rollout),
            };
            let (stored, _) =
                rollouts::set_image(object.value(), container, image).map_err(Error::Invalid)?;
            api.replace(&resource, ns, &owner, &stored, false).await?;
            format!("{container} → {image}")
        }
        ArgoWrite::Undo { revision } => {
            let rollout = api.get(r, ns, name).await?;
            let (undo, resource, owner) = undo_plan(api, &rollout, target, *revision)
                .await
                .map_err(Error::Invalid)?;
            match undo {
                rollouts::Undo::Unchanged(n) => {
                    return Ok((
                        format!("skipped rollback (current template already matches revision {n})"),
                        None,
                    ));
                }
                rollouts::Undo::Patch { revision, patch } => {
                    api.patch(&resource, ns, &owner, &PatchKind::Json, &patch, false)
                        .await?;
                    format!("back to revision {revision}")
                }
            }
        }
        _ => {
            let rollout = api.get(r, ns, name).await?;
            let patches = rollout_patches(write, &rollout, &now_rfc3339())
                .map_err(Error::Invalid)?
                .unwrap_or_default();
            send_patches(api, target, &patches, false).await?;
            write.done().to_owned()
        }
    };
    // A sync or rollback is followed to the operation's end, a rollout
    // command to Healthy, Degraded or Aborted; a refresh or a policy
    // change starts nothing to follow (the last operation's state would
    // read as this one's).
    let follows = !matches!(
        write,
        ArgoWrite::Abort
            | ArgoWrite::Pause
            | ArgoWrite::Terminate
            | ArgoWrite::Refresh { .. }
            | ArgoWrite::Policy(_)
    );
    Ok((text, follows.then_some(follow)))
}

/// A confirmation's option key on an Argo write: prune, dry run, apply
/// only (a sync), hard (a refresh). Whether it changed anything.
pub fn toggle(kind: &mut crate::writes::WriteKind, action: crate::keymap::Action) -> bool {
    use crate::keymap::Action as A;
    let crate::writes::WriteKind::Argo(write) = kind else {
        return false;
    };
    match (write.as_mut(), action) {
        (ArgoWrite::Sync(o), A::ConfirmPrune) => o.prune = !o.prune,
        (ArgoWrite::Sync(o), A::ConfirmDryRun) => o.dry_run = !o.dry_run,
        (ArgoWrite::Sync(o), A::ConfirmApplyOnly) => o.apply_only = !o.apply_only,
        (ArgoWrite::Rollback { prune, .. }, A::ConfirmPrune) => *prune = !*prune,
        (ArgoWrite::Rollback { dry_run, .. }, A::ConfirmDryRun) => *dry_run = !*dry_run,
        (ArgoWrite::Refresh { hard }, A::ConfirmHard) => *hard = !*hard,
        _ => return false,
    }
    true
}

/// A sync's force (`alt+f`).
pub const fn toggle_force(write: &mut ArgoWrite) -> bool {
    match write {
        ArgoWrite::Sync(o) => {
            o.force = !o.force;
            true
        }
        _ => false,
    }
}
