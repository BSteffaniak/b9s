//! The cluster side of writes: what they act on, the server's dry run that
//! previews them, carrying them out, and following what they started.
//!
//! Like [`crate::streams`], this is a seam. Every request goes through the
//! [`KubeApi`] trait (implemented by [`Client`]), so tests drive every
//! write with a fake and no network:
//!
//! * [`check`] runs a [`Write`] with `dryRun=All` for each of its targets
//!   and describes what the server answered (`replicas 3 → 5`, the pods a
//!   delete cascades to, a drain's plan, an edit's diff). A refusal is shown
//!   and blocks confirming.
//! * [`execute`] runs it for real, at most [`PARALLEL`] targets at once;
//!   one failing never stops the others, and each reports an [`Outcome`].
//! * [`progress`] reads a workload's rollout (or a Job's run) from the
//!   object a reflector keeps current ([`follow`]).
//! * [`edit_file`] writes an object to a file, hands the terminal to
//!   `$KUBE_EDITOR`/`$EDITOR`/`vi` and reads the file back.

use std::collections::VecDeque;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::task::Poll;

use b9s_kube::models::{ApiResource, Object};
use b9s_kube::{
    Client, DeleteOptions, DrainOptions, DrainPlan, DrainReport, Error, PatchKind, Propagation,
    Reflector, ReflectorParams, builtin,
};
use bmux_tui_runtime::{Subscription, SubscriptionKey};
use serde_json::{Value, json};

use crate::msg::Msg;

/// Targets written (or dry-run) at once.
pub const PARALLEL: usize = 8;

/// A boxed request.
pub type ApiFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, Error>> + Send + 'a>>;

/// The requests writes make: [`Client`]'s, or a test's fake.
pub trait KubeApi: Send + Sync + std::fmt::Debug {
    /// Get one object.
    fn get<'a>(
        &'a self,
        resource: &'a ApiResource,
        namespace: Option<&'a str>,
        name: &'a str,
    ) -> ApiFuture<'a, Object>;
    /// List objects matching a label selector.
    fn list<'a>(
        &'a self,
        resource: &'a ApiResource,
        namespace: Option<&'a str>,
        label_selector: Option<&'a str>,
    ) -> ApiFuture<'a, Vec<Object>>;
    /// Delete an object.
    fn delete<'a>(
        &'a self,
        resource: &'a ApiResource,
        namespace: Option<&'a str>,
        name: &'a str,
        options: &'a DeleteOptions,
        dry_run: bool,
    ) -> ApiFuture<'a, Value>;
    /// Patch an object.
    fn patch<'a>(
        &'a self,
        resource: &'a ApiResource,
        namespace: Option<&'a str>,
        name: &'a str,
        kind: &'a PatchKind,
        body: &'a Value,
        dry_run: bool,
    ) -> ApiFuture<'a, Value>;
    /// Patch a subresource of an object (`status`).
    #[allow(clippy::too_many_arguments)] // the client's own signature
    fn patch_subresource<'a>(
        &'a self,
        resource: &'a ApiResource,
        namespace: Option<&'a str>,
        name: &'a str,
        subresource: &'a str,
        kind: &'a PatchKind,
        body: &'a Value,
        dry_run: bool,
    ) -> ApiFuture<'a, Value>;
    /// Replace an object.
    fn replace<'a>(
        &'a self,
        resource: &'a ApiResource,
        namespace: Option<&'a str>,
        name: &'a str,
        object: &'a Value,
        dry_run: bool,
    ) -> ApiFuture<'a, Value>;
    /// Create an object (a Helm release's revision; access reviews, which
    /// store nothing).
    fn create<'a>(
        &'a self,
        resource: &'a ApiResource,
        namespace: Option<&'a str>,
        object: &'a Value,
        dry_run: bool,
    ) -> ApiFuture<'a, Value>;
    /// Set the replica count.
    fn scale<'a>(
        &'a self,
        resource: &'a ApiResource,
        namespace: Option<&'a str>,
        name: &'a str,
        replicas: u32,
        dry_run: bool,
    ) -> ApiFuture<'a, Value>;
    /// Evict a pod.
    fn evict<'a>(&'a self, namespace: &'a str, pod: &'a str, dry_run: bool)
    -> ApiFuture<'a, Value>;
    /// Cordon or uncordon a node.
    fn cordon<'a>(
        &'a self,
        node: &'a str,
        unschedulable: bool,
        dry_run: bool,
    ) -> ApiFuture<'a, Value>;
    /// `kubectl rollout restart`.
    fn rollout_restart<'a>(
        &'a self,
        resource: &'a ApiResource,
        namespace: Option<&'a str>,
        name: &'a str,
        dry_run: bool,
    ) -> ApiFuture<'a, Value>;
    /// `kubectl set image`.
    #[allow(clippy::too_many_arguments)] // the client's own signature
    fn set_image<'a>(
        &'a self,
        resource: &'a ApiResource,
        namespace: Option<&'a str>,
        name: &'a str,
        container: &'a str,
        image: &'a str,
        dry_run: bool,
    ) -> ApiFuture<'a, Value>;
    /// Run a `CronJob` now.
    fn trigger_cronjob<'a>(
        &'a self,
        namespace: &'a str,
        name: &'a str,
        dry_run: bool,
    ) -> ApiFuture<'a, Value>;
    /// Plan a drain.
    fn drain_plan<'a>(&'a self, node: &'a str) -> ApiFuture<'a, DrainPlan>;
    /// Carry a drain out.
    fn drain<'a>(
        &'a self,
        plan: &'a DrainPlan,
        options: &'a DrainOptions,
    ) -> ApiFuture<'a, DrainReport>;
}

impl KubeApi for Client {
    fn get<'a>(
        &'a self,
        resource: &'a ApiResource,
        namespace: Option<&'a str>,
        name: &'a str,
    ) -> ApiFuture<'a, Object> {
        Box::pin(Self::get(self, resource, namespace, name))
    }

    fn list<'a>(
        &'a self,
        resource: &'a ApiResource,
        namespace: Option<&'a str>,
        label_selector: Option<&'a str>,
    ) -> ApiFuture<'a, Vec<Object>> {
        Box::pin(Self::list(self, resource, namespace, label_selector, None))
    }

    fn delete<'a>(
        &'a self,
        resource: &'a ApiResource,
        namespace: Option<&'a str>,
        name: &'a str,
        options: &'a DeleteOptions,
        dry_run: bool,
    ) -> ApiFuture<'a, Value> {
        Box::pin(Self::delete(
            self, resource, namespace, name, options, dry_run,
        ))
    }

    fn patch<'a>(
        &'a self,
        resource: &'a ApiResource,
        namespace: Option<&'a str>,
        name: &'a str,
        kind: &'a PatchKind,
        body: &'a Value,
        dry_run: bool,
    ) -> ApiFuture<'a, Value> {
        Box::pin(Self::patch(
            self, resource, namespace, name, kind, body, dry_run,
        ))
    }

    fn patch_subresource<'a>(
        &'a self,
        resource: &'a ApiResource,
        namespace: Option<&'a str>,
        name: &'a str,
        subresource: &'a str,
        kind: &'a PatchKind,
        body: &'a Value,
        dry_run: bool,
    ) -> ApiFuture<'a, Value> {
        Box::pin(Self::patch_subresource(
            self,
            resource,
            namespace,
            name,
            subresource,
            kind,
            body,
            dry_run,
        ))
    }

    fn replace<'a>(
        &'a self,
        resource: &'a ApiResource,
        namespace: Option<&'a str>,
        name: &'a str,
        object: &'a Value,
        dry_run: bool,
    ) -> ApiFuture<'a, Value> {
        Box::pin(Self::replace(
            self, resource, namespace, name, object, dry_run,
        ))
    }

    fn create<'a>(
        &'a self,
        resource: &'a ApiResource,
        namespace: Option<&'a str>,
        object: &'a Value,
        dry_run: bool,
    ) -> ApiFuture<'a, Value> {
        Box::pin(Self::create(self, resource, namespace, object, dry_run))
    }

    fn scale<'a>(
        &'a self,
        resource: &'a ApiResource,
        namespace: Option<&'a str>,
        name: &'a str,
        replicas: u32,
        dry_run: bool,
    ) -> ApiFuture<'a, Value> {
        Box::pin(Self::scale(
            self, resource, namespace, name, replicas, dry_run,
        ))
    }

    fn evict<'a>(
        &'a self,
        namespace: &'a str,
        pod: &'a str,
        dry_run: bool,
    ) -> ApiFuture<'a, Value> {
        Box::pin(Self::evict(self, namespace, pod, dry_run))
    }

    fn cordon<'a>(
        &'a self,
        node: &'a str,
        unschedulable: bool,
        dry_run: bool,
    ) -> ApiFuture<'a, Value> {
        Box::pin(Self::cordon(self, node, unschedulable, dry_run))
    }

    fn rollout_restart<'a>(
        &'a self,
        resource: &'a ApiResource,
        namespace: Option<&'a str>,
        name: &'a str,
        dry_run: bool,
    ) -> ApiFuture<'a, Value> {
        Box::pin(Self::rollout_restart(
            self, resource, namespace, name, dry_run,
        ))
    }

    fn set_image<'a>(
        &'a self,
        resource: &'a ApiResource,
        namespace: Option<&'a str>,
        name: &'a str,
        container: &'a str,
        image: &'a str,
        dry_run: bool,
    ) -> ApiFuture<'a, Value> {
        Box::pin(Self::set_image(
            self, resource, namespace, name, container, image, dry_run,
        ))
    }

    fn trigger_cronjob<'a>(
        &'a self,
        namespace: &'a str,
        name: &'a str,
        dry_run: bool,
    ) -> ApiFuture<'a, Value> {
        Box::pin(Self::trigger_cronjob(self, namespace, name, dry_run))
    }

    fn drain_plan<'a>(&'a self, node: &'a str) -> ApiFuture<'a, DrainPlan> {
        Box::pin(Self::drain_plan(self, node))
    }

    fn drain<'a>(
        &'a self,
        plan: &'a DrainPlan,
        options: &'a DrainOptions,
    ) -> ApiFuture<'a, DrainReport> {
        Box::pin(Self::drain(self, plan, options))
    }
}

// -- What writes act on --------------------------------------------------------

/// One object a write acts on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    /// Its kind.
    pub resource: ApiResource,
    /// Its namespace (`None`: cluster-scoped).
    pub namespace: Option<String>,
    /// Its name.
    pub name: String,
    /// The object whole (or its metadata), when the app has it.
    pub object: Option<Object>,
}

impl Target {
    /// `deployment/web`.
    #[must_use]
    pub fn label(&self) -> String {
        format!("{}/{}", self.resource.kind.to_ascii_lowercase(), self.name)
    }

    /// `shop/deployment/web` (`node/node-1` for cluster-scoped objects).
    #[must_use]
    pub fn long_label(&self) -> String {
        self.namespace
            .as_ref()
            .map_or_else(|| self.label(), |ns| format!("{ns}/{}", self.label()))
    }

    fn ns(&self) -> Option<&str> {
        self.namespace.as_deref()
    }

    /// Whether it is `kind` of `group`.
    #[must_use]
    pub fn is(&self, group: &str, kind: &str) -> bool {
        is(&self.resource, group, kind)
    }

    /// The object, when the app has it whole (with a `spec`).
    fn whole(&self) -> Option<&Object> {
        self.object
            .as_ref()
            .filter(|o| o.pointer("/spec").is_some())
    }
}

/// Whether `resource` is `kind` of `group`.
#[must_use]
pub fn is(resource: &ApiResource, group: &str, kind: &str) -> bool {
    resource.group == group && resource.kind == kind
}

/// Whether a verb is allowed (discovery that lists no verbs allows all).
fn verb(resource: &ApiResource, verb: &str) -> bool {
    resource.verbs.is_empty() || resource.supports(verb)
}

/// Whether the kind has a `scale` subresource: the built-in workloads, or a
/// custom kind whose object has `spec.replicas`.
#[must_use]
pub fn scalable(target: &Target) -> bool {
    let r = &target.resource;
    let builtin = matches!(
        (r.group.as_str(), r.kind.as_str()),
        ("apps", "Deployment" | "StatefulSet" | "ReplicaSet") | ("", "ReplicationController")
    );
    let custom = !r.group.is_empty()
        && !r.group.ends_with(".k8s.io")
        && r.group != "apps"
        && r.group != "batch"
        && target
            .object
            .as_ref()
            .and_then(|o| o.pointer("/spec/replicas"))
            .is_some_and(Value::is_u64);
    (builtin || custom) && verb(r, "patch")
}

/// Whether `kubectl rollout restart` applies.
#[must_use]
pub fn restartable(resource: &ApiResource) -> bool {
    resource.group == "apps"
        && matches!(
            resource.kind.as_str(),
            "Deployment" | "StatefulSet" | "DaemonSet"
        )
        && verb(resource, "patch")
}

/// Whether the kind has containers whose image can be set.
#[must_use]
pub fn has_containers(resource: &ApiResource) -> bool {
    matches!(
        (resource.group.as_str(), resource.kind.as_str()),
        ("", "Pod" | "ReplicationController")
            | (
                "apps",
                "Deployment" | "StatefulSet" | "DaemonSet" | "ReplicaSet"
            )
            | ("batch", "Job" | "CronJob")
    ) && verb(resource, "patch")
}

/// Whether the kind can be deleted.
#[must_use]
pub fn deletable(resource: &ApiResource) -> bool {
    verb(resource, "delete")
}

/// Whether the kind can be edited (replaced). Secrets are not: their values
/// would be written to disk.
#[must_use]
pub fn editable(resource: &ApiResource) -> bool {
    verb(resource, "update") && verb(resource, "get") && !is(resource, "", "Secret")
}

/// Whether labels and annotations can be patched.
#[must_use]
pub fn patchable(resource: &ApiResource) -> bool {
    verb(resource, "patch")
}

/// Whether the kind runs pods a delete cascades to.
fn owns_pods(resource: &ApiResource) -> bool {
    matches!(
        (resource.group.as_str(), resource.kind.as_str()),
        ("", "ReplicationController")
            | (
                "apps",
                "Deployment" | "StatefulSet" | "DaemonSet" | "ReplicaSet"
            )
            | ("batch", "Job")
    )
}

/// The containers of a pod or a pod template, with their images (init
/// containers last).
#[must_use]
pub fn containers(object: &Object) -> Vec<(String, String)> {
    let spec = [
        "/spec",
        "/spec/template/spec",
        "/spec/jobTemplate/spec/template/spec",
    ]
    .iter()
    .find_map(|p| object.pointer(p).filter(|s| s.get("containers").is_some()));
    let Some(spec) = spec else {
        return Vec::new();
    };
    ["containers", "initContainers"]
        .iter()
        .filter_map(|list| spec.get(*list).and_then(Value::as_array))
        .flatten()
        .filter_map(|c| {
            Some((
                c.get("name")?.as_str()?.to_owned(),
                c.get("image")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
            ))
        })
        .collect()
}

// -- Writes --------------------------------------------------------------------

/// How to delete.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeleteChoice {
    /// What happens to dependents.
    pub propagation: Propagation,
    /// Seconds before the object is killed (`None`: its own).
    pub grace: Option<i64>,
    /// Kill at once (grace period 0).
    pub force: bool,
}

impl Default for DeleteChoice {
    fn default() -> Self {
        Self {
            propagation: Propagation::Background,
            grace: None,
            force: false,
        }
    }
}

impl DeleteChoice {
    /// Grace periods offered, in order (`None`: the object's own).
    pub const GRACES: [Option<i64>; 5] = [None, Some(1), Some(10), Some(30), Some(120)];

    /// The request's options.
    #[must_use]
    pub const fn options(&self) -> DeleteOptions {
        DeleteOptions {
            propagation: Some(self.propagation),
            grace_period_seconds: if self.force { Some(0) } else { self.grace },
            precondition_uid: None,
            precondition_resource_version: None,
        }
    }

    /// The next propagation policy.
    #[must_use]
    pub const fn next_propagation(self) -> Self {
        Self {
            propagation: match self.propagation {
                Propagation::Background => Propagation::Foreground,
                Propagation::Foreground => Propagation::Orphan,
                Propagation::Orphan => Propagation::Background,
            },
            ..self
        }
    }

    /// The next grace period.
    #[must_use]
    pub fn next_grace(self) -> Self {
        let at = Self::GRACES
            .iter()
            .position(|g| *g == self.grace)
            .unwrap_or(0);
        Self {
            grace: Self::GRACES[(at + 1) % Self::GRACES.len()],
            ..self
        }
    }

    /// `propagation Background · grace: the object's own`.
    #[must_use]
    pub fn describe(&self) -> String {
        let grace = if self.force {
            "0s (force)".to_owned()
        } else {
            self.grace
                .map_or_else(|| "the object's own".to_owned(), |g| format!("{g}s"))
        };
        format!(
            "propagation: {} · grace period: {grace}",
            self.propagation.as_str()
        )
    }
}

/// An edit, made in the editor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditPlan {
    /// The object to store (with the resource version it was read at).
    pub object: Value,
    /// The object as it was opened, as YAML.
    pub before: String,
    /// The object as edited, as YAML.
    pub after: String,
}

/// What a write does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteKind {
    /// Delete.
    Delete(DeleteChoice),
    /// Set the replicas.
    Scale(u32),
    /// `kubectl rollout restart`.
    Restart,
    /// Replace with an edited object (one target).
    Edit(Box<EditPlan>),
    /// Point a container at an image.
    SetImage {
        /// The container.
        container: String,
        /// The image.
        image: String,
    },
    /// Add, change or remove labels (or annotations).
    Meta {
        /// Annotations, not labels.
        annotations: bool,
        /// `key` → value (`None`: remove).
        changes: Vec<(String, Option<String>)>,
    },
    /// Run a `CronJob` now.
    Trigger,
    /// Suspend (`true`) or resume a `CronJob` (a merge patch of
    /// `spec.suspend`).
    Suspend(bool),
    /// Cordon (`true`) or uncordon a node.
    Cordon(bool),
    /// Drain a node.
    Drain(DrainOptions),
    /// Evict a pod.
    Evict,
    /// Server-side apply each target's object (`fieldManager=b9s`), from
    /// manifests read from `source`.
    Apply {
        /// Take conflicting fields from other managers.
        force: bool,
        /// The file or directory (for the title).
        source: String,
    },
    /// Uninstall a Helm release: delete what it manages, then its storage
    /// (the targets, in that order).
    Uninstall {
        /// `shop/web`.
        release: String,
        /// What the confirmation adds (objects kept, kinds not served).
        notes: Vec<String>,
    },
    /// Roll a Helm release back to an earlier revision (no targets: the
    /// plan has them).
    Rollback(Box<crate::helm::RollbackPlan>),
    /// An Argo CD or Argo Rollouts write ([`crate::argo_writes`]).
    Argo(Box<crate::argo_writes::ArgoWrite>),
}

impl WriteKind {
    /// `Delete`, `Scale`, …
    #[must_use]
    pub fn verb(&self) -> &'static str {
        match self {
            Self::Delete(DeleteChoice { force: true, .. }) => "Force-delete",
            Self::Delete(_) => "Delete",
            Self::Scale(_) => "Scale",
            Self::Restart => "Restart",
            Self::Edit(_) => "Apply the edit to",
            Self::SetImage { .. } => "Set the image of",
            Self::Meta {
                annotations: false, ..
            } => "Label",
            Self::Meta {
                annotations: true, ..
            } => "Annotate",
            Self::Trigger => "Run",
            Self::Suspend(true) => "Suspend",
            Self::Suspend(false) => "Resume",
            Self::Cordon(true) => "Cordon",
            Self::Cordon(false) => "Uncordon",
            Self::Drain(_) => "Drain",
            Self::Evict => "Evict",
            Self::Apply { force: true, .. } => "Force-apply",
            Self::Apply { .. } => "Apply",
            Self::Uninstall { .. } => "Uninstall",
            Self::Rollback(_) => "Roll back",
            Self::Argo(write) => write.verb(),
        }
    }

    /// `deleted`, `scaled`, …
    #[must_use]
    pub fn done(&self) -> &'static str {
        match self {
            Self::Delete(_) | Self::Uninstall { .. } => "deleted",
            Self::Scale(_) => "scaled",
            Self::Restart => "restarting",
            Self::Edit(_) => "edited",
            Self::SetImage { .. } => "image set",
            Self::Meta {
                annotations: false, ..
            } => "labelled",
            Self::Meta {
                annotations: true, ..
            } => "annotated",
            Self::Trigger => "started",
            Self::Suspend(true) => "suspended",
            Self::Suspend(false) => "resumed",
            Self::Cordon(true) => "cordoned",
            Self::Cordon(false) => "uncordoned",
            Self::Drain(_) => "drained",
            Self::Evict => "evicted",
            Self::Apply { .. } => "applied",
            Self::Rollback(_) => "rolled back",
            Self::Argo(write) => write.done(),
        }
    }

    /// Whether it destroys something (a warning in the preview).
    #[must_use]
    pub const fn destructive(&self) -> bool {
        matches!(
            self,
            Self::Delete(_) | Self::Drain(_) | Self::Evict | Self::Uninstall { .. }
        )
    }
}

/// A write and the objects it acts on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Write {
    /// What it does.
    pub kind: WriteKind,
    /// To what.
    pub targets: Vec<Target>,
}

impl Write {
    /// `Delete deployment/web`, `Scale 3 objects`.
    #[must_use]
    pub fn title(&self) -> String {
        let what = match self.targets.as_slice() {
            [one] => one.label(),
            many => format!("{} objects", many.len()),
        };
        match &self.kind {
            WriteKind::Scale(n) => format!("Scale {what} to {n}"),
            WriteKind::Trigger => format!("Run {what} now"),
            WriteKind::Apply { source, .. } => {
                format!("{} {source} ({what})", self.kind.verb())
            }
            WriteKind::Uninstall { release, .. } => format!("Uninstall release {release}"),
            WriteKind::Rollback(plan) => plan.title(),
            kind => format!("{} {what}", kind.verb()),
        }
    }
}

// -- Previews ------------------------------------------------------------------

/// How a preview line looks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineTone {
    /// Plain text.
    Text,
    /// Less important.
    Muted,
    /// A section.
    Heading,
    /// Something to be careful about.
    Warning,
    /// A refusal, or the protected marker.
    Error,
    /// A diff's added line.
    Added,
    /// A diff's removed line.
    Removed,
}

/// One line of a preview.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewLine {
    /// How it looks.
    pub tone: LineTone,
    /// Its text.
    pub text: String,
}

impl PreviewLine {
    /// A line.
    #[must_use]
    pub fn new(tone: LineTone, text: impl Into<String>) -> Self {
        Self {
            tone,
            text: text.into(),
        }
    }

    /// Plain text.
    #[must_use]
    pub fn text(text: impl Into<String>) -> Self {
        Self::new(LineTone::Text, text)
    }
}

/// What the dry run found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Checked {
    /// What the server answered, per target.
    pub lines: Vec<PreviewLine>,
    /// Why it cannot be confirmed (`None`: it can).
    pub blocked: Option<String>,
}

/// Run `futures` with at most `limit` at once; results in input order.
pub async fn bounded<T, F>(futures: Vec<F>, limit: usize) -> Vec<T>
where
    F: Future<Output = T>,
{
    let total = futures.len();
    let mut pending: VecDeque<(usize, Pin<Box<F>>)> =
        futures.into_iter().map(Box::pin).enumerate().collect();
    let mut active: Vec<(usize, Pin<Box<F>>)> = Vec::new();
    let mut results: Vec<Option<T>> = (0..total).map(|_| None).collect();
    std::future::poll_fn(|cx| {
        loop {
            while active.len() < limit.max(1) {
                match pending.pop_front() {
                    Some(next) => active.push(next),
                    None => break,
                }
            }
            let mut finished = false;
            let mut i = 0;
            while i < active.len() {
                if let Poll::Ready(value) = active[i].1.as_mut().poll(cx) {
                    let (index, _) = active.swap_remove(i);
                    results[index] = Some(value);
                    finished = true;
                } else {
                    i += 1;
                }
            }
            if active.is_empty() && pending.is_empty() {
                return Poll::Ready(());
            }
            if !finished {
                return Poll::Pending;
            }
        }
    })
    .await;
    results.into_iter().flatten().collect()
}

/// The object whole: the target's, else fetched.
async fn whole(api: &dyn KubeApi, target: &Target) -> Result<Object, String> {
    if let Some(object) = target.whole() {
        return Ok(object.clone());
    }
    api.get(&target.resource, target.ns(), &target.name)
        .await
        .map_err(|e| e.to_string())
}

/// A count with its noun (`1 pod`, `3 pods`).
fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// One target's dry run: lines, and why it cannot go ahead (a drain's
/// blockers).
#[allow(clippy::too_many_lines)] // one arm per kind of write keeps each visible
async fn check_one(
    api: &dyn KubeApi,
    kind: &WriteKind,
    target: &Target,
) -> Result<(Vec<PreviewLine>, Option<String>), String> {
    let e = |e: Error| e.to_string();
    let (r, ns, name) = (&target.resource, target.ns(), target.name.as_str());
    let mut lines = Vec::new();
    match kind {
        WriteKind::Delete(choice) => {
            api.delete(r, ns, name, &choice.options(), true)
                .await
                .map_err(e)?;
            if owns_pods(r) {
                let object = whole(api, target).await?;
                if let Some(selector) =
                    crate::streams::pod_selector(&object).filter(|s| !s.is_empty())
                {
                    let pods = api
                        .list(&builtin::pods(), ns, Some(&selector))
                        .await
                        .map_err(e)?;
                    let pods = plural(pods.len(), "pod", "pods");
                    lines.push(PreviewLine::new(
                        LineTone::Warning,
                        match choice.propagation {
                            Propagation::Background => {
                                format!("{pods} owned: deleted with it (in the background)")
                            }
                            Propagation::Foreground => {
                                format!("{pods} owned: deleted first, then it")
                            }
                            Propagation::Orphan => format!("{pods} owned: kept, without an owner"),
                        },
                    ));
                }
            }
            if is(r, "", "Namespace") {
                lines.push(PreviewLine::new(
                    LineTone::Warning,
                    "everything in the namespace is deleted with it",
                ));
            }
        }
        WriteKind::Scale(replicas) => {
            let object = whole(api, target).await?;
            let before = object
                .pointer("/spec/replicas")
                .and_then(Value::as_u64)
                .map_or_else(|| "?".to_owned(), |n| n.to_string());
            let scale = api.scale(r, ns, name, *replicas, true).await.map_err(e)?;
            let after = scale
                .pointer("/spec/replicas")
                .and_then(Value::as_u64)
                .unwrap_or_else(|| u64::from(*replicas));
            lines.push(PreviewLine::text(format!("replicas {before} → {after}")));
        }
        WriteKind::Restart => {
            let object = api.rollout_restart(r, ns, name, true).await.map_err(e)?;
            let object = Object(object);
            let strategy = object
                .str_at("/spec/strategy/type")
                .or_else(|| object.str_at("/spec/updateStrategy/type"))
                .unwrap_or("RollingUpdate");
            let replicas = object
                .pointer("/spec/replicas")
                .and_then(Value::as_u64)
                .map_or_else(String::new, |n| format!(", {n} replicas"));
            lines.push(PreviewLine::text(format!(
                "every pod is replaced ({strategy}{replicas})"
            )));
        }
        WriteKind::Edit(plan) => {
            api.replace(r, ns, name, &plan.object, true)
                .await
                .map_err(e)?;
            lines.extend(unified_diff(&plan.before, &plan.after, 3));
        }
        WriteKind::SetImage { container, image } => {
            let object = whole(api, target).await?;
            let before = containers(&object)
                .into_iter()
                .find(|(c, _)| c == container)
                .map(|(_, image)| image)
                .ok_or_else(|| format!("no container named {container}"))?;
            let after = Object(
                api.set_image(r, ns, name, container, image, true)
                    .await
                    .map_err(e)?,
            );
            let stored = containers(&after)
                .into_iter()
                .find(|(c, _)| c == container)
                .map_or_else(|| image.clone(), |(_, image)| image);
            lines.push(PreviewLine::text(format!(
                "{container}: {before} → {stored}"
            )));
        }
        WriteKind::Meta {
            annotations,
            changes,
        } => {
            let body = meta_patch(*annotations, changes);
            api.patch(r, ns, name, &PatchKind::Merge, &body, true)
                .await
                .map_err(e)?;
            let current = target.object.as_ref().map(|o| {
                if *annotations {
                    o.annotations()
                } else {
                    o.labels()
                }
            });
            for (key, value) in changes {
                let was = current.as_ref().and_then(|m| m.get(key));
                lines.push(match (value, was) {
                    (Some(v), Some(old)) => {
                        PreviewLine::new(LineTone::Added, format!("~ {key}={v} (was {old})"))
                    }
                    (Some(v), None) => PreviewLine::new(LineTone::Added, format!("+ {key}={v}")),
                    (None, Some(old)) => {
                        PreviewLine::new(LineTone::Removed, format!("- {key} (was {old})"))
                    }
                    (None, None) => PreviewLine::new(LineTone::Muted, format!("- {key} (not set)")),
                });
            }
        }
        WriteKind::Trigger => {
            let job = api
                .trigger_cronjob(ns.unwrap_or_default(), name, true)
                .await
                .map_err(e)?;
            let job = Object(job);
            lines.push(PreviewLine::text(format!(
                "creates Job {} (its suffix is drawn again when it runs)",
                job.name()
            )));
        }
        WriteKind::Suspend(on) => {
            let before = whole(api, target)
                .await
                .ok()
                .and_then(|o| o.pointer("/spec/suspend").and_then(Value::as_bool))
                .unwrap_or(false);
            let after = Object(
                api.patch(r, ns, name, &PatchKind::Merge, &suspend_patch(*on), true)
                    .await
                    .map_err(e)?,
            );
            let stored = after
                .pointer("/spec/suspend")
                .and_then(Value::as_bool)
                .unwrap_or(*on);
            lines.push(PreviewLine::text(format!(
                "spec.suspend: {before} → {stored}"
            )));
            lines.push(PreviewLine::new(
                LineTone::Muted,
                if *on {
                    "no new Jobs start until it is resumed; running Jobs keep running"
                } else {
                    "Jobs start again on its schedule"
                },
            ));
        }
        WriteKind::Cordon(on) => {
            let before = whole(api, target)
                .await
                .ok()
                .and_then(|o| o.pointer("/spec/unschedulable").and_then(Value::as_bool))
                .unwrap_or(false);
            api.cordon(name, *on, true).await.map_err(e)?;
            let state = |u: bool| if u { "unschedulable" } else { "schedulable" };
            lines.push(PreviewLine::text(format!(
                "{} → {}",
                state(before),
                state(*on)
            )));
        }
        WriteKind::Drain(options) => {
            let plan = api.drain_plan(name).await.map_err(e)?;
            api.cordon(name, true, true).await.map_err(e)?;
            return Ok(drain_lines(&plan, options));
        }
        WriteKind::Evict => {
            api.evict(ns.unwrap_or_default(), name, true)
                .await
                .map_err(e)?;
            lines.push(PreviewLine::text(
                "its disruption budgets allow it now; its controller (if any) replaces it",
            ));
        }
        WriteKind::Apply { force, .. } => return apply_preview(api, target, *force).await,
        WriteKind::Uninstall { .. } => {
            api.delete(r, ns, name, &DeleteChoice::default().options(), true)
                .await
                .map_err(e)?;
        }
        // Checked as a whole (`check`).
        WriteKind::Rollback(_) => {}
        WriteKind::Argo(write) => return crate::argo_writes::check(api, write, target).await,
    }
    Ok((lines, None))
}

/// The body a server-side apply sends: the object without what the server
/// keeps for itself (a live object's `managedFields`, `resourceVersion`,
/// `status`).
fn apply_body(target: &Target) -> Result<Value, String> {
    let object = target
        .object
        .as_ref()
        .ok_or_else(|| format!("{}: nothing to apply", target.label()))?;
    Ok(b9s_kube::apply::comparable(object.value()))
}

/// Dry-run a server-side apply of `target`'s object as b9s and describe
/// it: `create`, `configure` with the diff against the live object, or
/// `unchanged`. A conflict with other field managers is listed and blocks
/// confirming (unless `force` takes the fields).
///
/// # Errors
///
/// The server's refusal (other than a conflict).
pub(crate) async fn apply_preview(
    api: &dyn KubeApi,
    target: &Target,
    force: bool,
) -> Result<(Vec<PreviewLine>, Option<String>), String> {
    let (r, ns, name) = (&target.resource, target.ns(), target.name.as_str());
    let body = apply_body(target)?;
    let live = match api.get(r, ns, name).await {
        Ok(object) => Some(object.into_value()),
        Err(error) if error.is_not_found() => None,
        Err(error) => return Err(error.to_string()),
    };
    let applied = match api
        .patch(r, ns, name, &PatchKind::apply(force), &body, true)
        .await
    {
        Ok(applied) => applied,
        Err(error) if error.is_conflict() => {
            let conflicts = b9s_kube::apply::conflicts(&error);
            let mut lines = vec![PreviewLine::new(
                LineTone::Error,
                format!("✗ {}: conflicts with other field managers", target.label()),
            )];
            if conflicts.is_empty() {
                lines.push(PreviewLine::new(LineTone::Error, format!("  {error}")));
            }
            for conflict in &conflicts {
                lines.push(PreviewLine::new(
                    LineTone::Error,
                    format!("  {} is managed by {}", conflict.field, conflict.manager),
                ));
            }
            let managers: std::collections::BTreeSet<&str> =
                conflicts.iter().map(|c| c.manager.as_str()).collect();
            let managers: Vec<&str> = managers.into_iter().collect();
            return Ok((
                lines,
                Some(format!(
                    "{} conflicts with {}",
                    target.label(),
                    if managers.is_empty() {
                        "another manager".to_owned()
                    } else {
                        managers.join(", ")
                    }
                )),
            ));
        }
        Err(error) => return Err(error.to_string()),
    };
    let change = b9s_kube::apply::classify(live.as_ref(), &applied);
    let head = format!("{} {}", change.word(), target.long_label());
    let mut lines = vec![match change {
        b9s_kube::apply::Change::Create => PreviewLine::new(LineTone::Added, format!("+ {head}")),
        b9s_kube::apply::Change::Configure => {
            PreviewLine::new(LineTone::Warning, format!("~ {head}"))
        }
        b9s_kube::apply::Change::Unchanged => {
            PreviewLine::new(LineTone::Muted, format!("= {head}"))
        }
    }];
    if let (b9s_kube::apply::Change::Configure, Some(live)) = (change, &live) {
        let before = b9s_yaml::to_string(&b9s_kube::apply::comparable(live));
        let after = b9s_yaml::to_string(&b9s_kube::apply::comparable(&applied));
        lines.extend(unified_diff(&before, &after, 2).into_iter().map(|mut l| {
            l.text.insert_str(0, "  ");
            l
        }));
    }
    Ok((lines, None))
}

/// A drain's plan as preview lines, and what blocks it.
#[must_use]
pub fn drain_lines(plan: &DrainPlan, options: &DrainOptions) -> (Vec<PreviewLine>, Option<String>) {
    let mut lines = vec![PreviewLine::text("cordon the node, then evict:")];
    let evict = plan.to_evict(options);
    if evict.is_empty() {
        lines.push(PreviewLine::new(LineTone::Muted, "  (no pods to evict)"));
    }
    for pod in &evict {
        let mut note = String::new();
        if pod.unmanaged {
            note.push_str("  (no controller: gone for good)");
        } else if pod.empty_dir {
            note.push_str("  (emptyDir data is lost)");
        }
        lines.push(PreviewLine::text(format!(
            "  evict {}/{}{note}",
            pod.namespace, pod.name
        )));
    }
    let skipped: Vec<_> = plan.skipped().collect();
    if !skipped.is_empty() {
        lines.push(PreviewLine::new(LineTone::Muted, "left alone:"));
        for pod in skipped {
            let why = match pod.skip {
                Some(b9s_kube::DrainSkip::Mirror) => "mirror pod",
                _ => "DaemonSet",
            };
            lines.push(PreviewLine::new(
                LineTone::Muted,
                format!("  {}/{}  ({why})", pod.namespace, pod.name),
            ));
        }
    }
    let blockers = plan.blockers(options);
    let blocked = (!blockers.is_empty()).then(|| {
        lines.push(PreviewLine::new(LineTone::Error, "blocking the drain:"));
        for pod in &blockers {
            lines.push(PreviewLine::new(
                LineTone::Error,
                format!(
                    "  {}/{}: {}",
                    pod.namespace,
                    pod.name,
                    pod.blocker(options).unwrap_or_default()
                ),
            ));
        }
        format!(
            "{} block the drain on {}",
            plural(blockers.len(), "pod", "pods"),
            plan.node
        )
    });
    (lines, blocked)
}

/// The merge patch that suspends (or resumes) a `CronJob`.
#[must_use]
pub fn suspend_patch(on: bool) -> Value {
    json!({"spec": {"suspend": on}})
}

/// The merge patch for label or annotation changes.
#[must_use]
pub fn meta_patch(annotations: bool, changes: &[(String, Option<String>)]) -> Value {
    let map: serde_json::Map<String, Value> = changes
        .iter()
        .map(|(k, v)| (k.clone(), v.as_ref().map_or(Value::Null, |v| json!(v))))
        .collect();
    let field = if annotations { "annotations" } else { "labels" };
    json!({"metadata": {field: map}})
}

/// Parse `key=value key- other=x` (spaces or commas between).
///
/// # Errors
///
/// What is wrong with a change.
pub fn parse_changes(text: &str) -> Result<Vec<(String, Option<String>)>, String> {
    let mut out = Vec::new();
    for word in text
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|w| !w.is_empty())
    {
        let (key, value) = if let Some((k, v)) = word.split_once('=') {
            (k, Some(v.to_owned()))
        } else if let Some(k) = word.strip_suffix('-') {
            (k, None)
        } else {
            return Err(format!("`{word}`: write key=value, or key- to remove it"));
        };
        let valid = !key.is_empty()
            && key.len() <= 316
            && key
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/'));
        if !valid {
            return Err(format!("`{key}` is not a valid key"));
        }
        out.push((key.to_owned(), value));
    }
    if out.is_empty() {
        return Err("nothing to change: write key=value, or key- to remove it".to_owned());
    }
    Ok(out)
}

/// Dry-run `write` for each target and describe what the server answered.
pub async fn check(api: &dyn KubeApi, write: &Write) -> Checked {
    if let WriteKind::Rollback(plan) = &write.kind {
        return crate::helm::check_rollback(api, plan).await;
    }
    let several = write.targets.len() > 1 && !matches!(write.kind, WriteKind::Apply { .. });
    let results = bounded(
        write
            .targets
            .iter()
            .map(|t| check_one(api, &write.kind, t))
            .collect(),
        PARALLEL,
    )
    .await;
    let mut checked = Checked::default();
    let mut refused = 0;
    let mut blockers = Vec::new();
    for (target, result) in write.targets.iter().zip(results) {
        match result {
            Ok((lines, blocked)) => {
                if several || matches!(write.kind, WriteKind::Drain(_)) {
                    checked
                        .lines
                        .push(PreviewLine::new(LineTone::Heading, target.long_label()));
                }
                let indent = if several { "  " } else { "" };
                checked.lines.extend(lines.into_iter().map(|mut l| {
                    l.text.insert_str(0, indent);
                    l
                }));
                blockers.extend(blocked);
            }
            Err(error) => {
                refused += 1;
                checked.lines.push(PreviewLine::new(
                    LineTone::Error,
                    format!("✗ {}: {error}", target.long_label()),
                ));
            }
        }
    }
    checked.blocked = if refused > 0 {
        Some(if several {
            format!(
                "the server refused {refused} of {} in the dry run",
                write.targets.len()
            )
        } else {
            "the server refused it in the dry run".to_owned()
        })
    } else if blockers.is_empty() {
        None
    } else {
        Some(blockers.join("; "))
    };
    checked
}

// -- Executing -----------------------------------------------------------------

/// What to follow after a write: a workload's rollout, or a Job's run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FollowSpec {
    /// Its kind.
    pub resource: ApiResource,
    /// Its namespace.
    pub namespace: Option<String>,
    /// Its name.
    pub name: String,
    /// A Job (else a workload's rollout).
    pub job: bool,
}

impl FollowSpec {
    /// `deployment/web`.
    #[must_use]
    pub fn label(&self) -> String {
        format!("{}/{}", self.resource.kind.to_ascii_lowercase(), self.name)
    }
}

/// How one target's write went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    /// The target (`shop/deployment/web`).
    pub label: String,
    /// What happened, or why it failed.
    pub result: Result<String, String>,
    /// It failed because the object changed since it was read (409).
    pub conflict: bool,
    /// What to follow now.
    pub follow: Option<FollowSpec>,
}

/// Whether a workload's rollout can be followed.
fn rolls_out(resource: &ApiResource) -> bool {
    (resource.group == "apps"
        && matches!(
            resource.kind.as_str(),
            "Deployment" | "StatefulSet" | "DaemonSet" | "ReplicaSet"
        ))
        || b9s_kube::models::rollouts::is_rollout(&resource.group, &resource.kind)
}

/// One target's write.
#[allow(clippy::too_many_lines)] // one arm per kind of write keeps each visible
pub(crate) async fn execute_one(api: &dyn KubeApi, kind: &WriteKind, target: &Target) -> Outcome {
    let (r, ns, name) = (&target.resource, target.ns(), target.name.as_str());
    let rollout = rolls_out(r).then(|| FollowSpec {
        resource: r.clone(),
        namespace: target.namespace.clone(),
        name: target.name.clone(),
        job: false,
    });
    let done = |text: String| Ok::<String, Error>(text);
    let mut follow = None;
    let result: Result<String, Error> = async {
        match kind {
            WriteKind::Delete(choice) => {
                api.delete(r, ns, name, &choice.options(), false).await?;
                done("deleted".to_owned())
            }
            WriteKind::Scale(n) => {
                api.scale(r, ns, name, *n, false).await?;
                follow.clone_from(&rollout);
                done(format!("scaled to {n}"))
            }
            WriteKind::Restart => {
                api.rollout_restart(r, ns, name, false).await?;
                follow.clone_from(&rollout);
                done("restarting".to_owned())
            }
            WriteKind::Edit(plan) => {
                api.replace(r, ns, name, &plan.object, false).await?;
                follow.clone_from(&rollout);
                done("edited".to_owned())
            }
            WriteKind::SetImage { container, image } => {
                api.set_image(r, ns, name, container, image, false).await?;
                follow.clone_from(&rollout);
                done(format!("{container} → {image}"))
            }
            WriteKind::Meta {
                annotations,
                changes,
            } => {
                let body = meta_patch(*annotations, changes);
                api.patch(r, ns, name, &PatchKind::Merge, &body, false)
                    .await?;
                done(kind.done().to_owned())
            }
            WriteKind::Trigger => {
                let job = Object(
                    api.trigger_cronjob(ns.unwrap_or_default(), name, false)
                        .await?,
                );
                follow = Some(FollowSpec {
                    resource: builtin::jobs(),
                    namespace: target.namespace.clone(),
                    name: job.name().to_owned(),
                    job: true,
                });
                done(format!("started job/{}", job.name()))
            }
            WriteKind::Cordon(on) => {
                api.cordon(name, *on, false).await?;
                done(kind.done().to_owned())
            }
            WriteKind::Suspend(on) => {
                api.patch(r, ns, name, &PatchKind::Merge, &suspend_patch(*on), false)
                    .await?;
                done(kind.done().to_owned())
            }
            WriteKind::Drain(options) => {
                let plan = api.drain_plan(name).await?;
                let report = api.drain(&plan, options).await?;
                if report.failed.is_empty() {
                    done(format!(
                        "cordoned, {} evicted",
                        plural(report.evicted.len(), "pod", "pods")
                    ))
                } else {
                    Err(Error::Invalid(format!(
                        "{} evicted; {} failed: {}",
                        report.evicted.len(),
                        report.failed.len(),
                        report
                            .failed
                            .iter()
                            .map(|(pod, e)| format!("{}/{} ({e})", pod.namespace, pod.name))
                            .collect::<Vec<_>>()
                            .join(", ")
                    )))
                }
            }
            WriteKind::Evict => {
                api.evict(ns.unwrap_or_default(), name, false).await?;
                done("evicted".to_owned())
            }
            WriteKind::Apply { force, .. } => {
                let body = apply_body(target).map_err(Error::Invalid)?;
                let existed = api.get(r, ns, name).await.is_ok();
                api.patch(r, ns, name, &PatchKind::apply(*force), &body, false)
                    .await?;
                follow.clone_from(&rollout);
                done(if existed { "configured" } else { "created" }.to_owned())
            }
            WriteKind::Uninstall { .. } => {
                match api
                    .delete(r, ns, name, &DeleteChoice::default().options(), false)
                    .await
                {
                    Ok(_) => done("deleted".to_owned()),
                    // Already gone is what was wanted.
                    Err(e) if e.is_not_found() => done("already gone".to_owned()),
                    Err(e) => Err(e),
                }
            }
            WriteKind::Rollback(_) => done(String::new()),
            WriteKind::Argo(write) => {
                let (text, next) = crate::argo_writes::execute(api, write, target).await?;
                follow = next;
                done(text)
            }
        }
    }
    .await;
    match result {
        Ok(text) => Outcome {
            label: target.long_label(),
            result: Ok(text),
            conflict: false,
            follow,
        },
        Err(error) => Outcome {
            label: target.long_label(),
            conflict: error.is_conflict(),
            result: Err(error.to_string()),
            follow: None,
        },
    }
}

/// Carry `write` out: every target, at most [`PARALLEL`] at once; one
/// failing never stops the others.
pub async fn execute(api: &dyn KubeApi, write: &Write) -> Vec<Outcome> {
    match &write.kind {
        WriteKind::Rollback(plan) => return crate::helm::execute_rollback(api, plan).await,
        WriteKind::Uninstall { .. } => return uninstall(api, write).await,
        _ => {}
    }
    bounded(
        write
            .targets
            .iter()
            .map(|t| execute_one(api, &write.kind, t))
            .collect(),
        PARALLEL,
    )
    .await
}

/// The objects of the manifests at `path`, planned.
///
/// `path` is a file, or a directory's `.yaml`, `.yml` and `.json` files;
/// each object gets its resource from
/// discovery; namespaced objects without a namespace go to
/// `default_namespace`. Reads files: run it off the UI thread.
///
/// # Errors
///
/// Why they cannot be read or planned (a bad document says where).
pub fn apply_targets(
    path: &Path,
    resources: &[ApiResource],
    default_namespace: &str,
) -> Result<Vec<Target>, String> {
    let sources = b9s_kube::apply::read_manifests(path).map_err(|e| e.to_string())?;
    let docs = b9s_kube::apply::source_documents(&path.display().to_string(), &sources)
        .map_err(|e| e.to_string())?;
    let planned =
        b9s_kube::apply::plan(docs, resources, default_namespace).map_err(|e| e.to_string())?;
    Ok(planned
        .into_iter()
        .map(|p| Target {
            resource: p.resource,
            namespace: p.namespace,
            name: p.name,
            object: Some(Object(p.body)),
        })
        .collect())
}

/// Uninstall a release as Helm does: what it manages first, and its
/// storage (the Secrets or `ConfigMaps` named `sh.helm.release.v1.…`) only
/// once all of that is gone, so a failure leaves the release to retry.
async fn uninstall(api: &dyn KubeApi, write: &Write) -> Vec<Outcome> {
    let storage = |t: &Target| t.name.starts_with(b9s_kube::models::helm::STORAGE_PREFIX);
    let (records, managed): (Vec<Target>, Vec<Target>) =
        write.targets.iter().cloned().partition(storage);
    let mut outcomes = bounded(
        managed
            .iter()
            .map(|t| execute_one(api, &write.kind, t))
            .collect(),
        PARALLEL,
    )
    .await;
    if outcomes.iter().any(|o| o.result.is_err()) {
        outcomes.extend(records.iter().map(|t| Outcome {
            label: t.long_label(),
            result: Err("kept: deleting what the release manages failed".to_owned()),
            conflict: false,
            follow: None,
        }));
        return outcomes;
    }
    outcomes.extend(
        bounded(
            records
                .iter()
                .map(|t| execute_one(api, &write.kind, t))
                .collect(),
            PARALLEL,
        )
        .await,
    );
    outcomes
}

// -- Following -----------------------------------------------------------------

/// Where a rollout or a Job is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Progress {
    /// Still going (what it waits for).
    Waiting(String),
    /// Done.
    Done(String),
    /// Stuck or failed (why).
    Failed(String),
}

fn int(object: &Object, pointer: &str) -> Option<i64> {
    object.pointer(pointer).and_then(Value::as_i64)
}

/// The status of condition `kind`, with its reason and message.
fn condition<'a>(object: &'a Object, kind: &str) -> Option<(&'a str, &'a str, &'a str)> {
    object
        .pointer("/status/conditions")?
        .as_array()?
        .iter()
        .find(|c| c.get("type").and_then(Value::as_str) == Some(kind))
        .map(|c| {
            let s = |k: &str| c.get(k).and_then(Value::as_str).unwrap_or_default();
            (s("status"), s("reason"), s("message"))
        })
}

/// Where a workload's rollout (or a Job, when `job`) is, as `kubectl rollout
/// status` reads it.
#[must_use]
pub fn progress(object: &Object, job: bool) -> Progress {
    if job {
        if let Some(("True", reason, message)) = condition(object, "Failed") {
            return Progress::Failed(format!("{reason}: {message}"));
        }
        if let Some(("True", _, _)) = condition(object, "Complete") {
            return Progress::Done("completed".to_owned());
        }
        let succeeded = int(object, "/status/succeeded").unwrap_or(0);
        let active = int(object, "/status/active").unwrap_or(0);
        return Progress::Waiting(format!("{active} running, {succeeded} succeeded"));
    }
    // Argo's kinds say where they are themselves (a Rollout's
    // `observedGeneration` is a string).
    let argo = object
        .api_version()
        .is_some_and(|v| v.split('/').next() == Some(b9s_kube::models::argo::GROUP));
    match object.kind().unwrap_or_default() {
        b9s_kube::models::rollouts::ROLLOUT if argo => return rollout_progress(object),
        b9s_kube::models::argo::APPLICATION if argo => return app_progress(object),
        _ => {}
    }
    let generation = int(object, "/metadata/generation").unwrap_or(0);
    let observed = int(object, "/status/observedGeneration").unwrap_or(0);
    if observed < generation {
        return Progress::Waiting("waiting for the controller to see the change".to_owned());
    }
    match object.kind().unwrap_or_default() {
        "DaemonSet" => {
            let desired = int(object, "/status/desiredNumberScheduled").unwrap_or(0);
            let updated = int(object, "/status/updatedNumberScheduled").unwrap_or(0);
            let available = int(object, "/status/numberAvailable").unwrap_or(0);
            if updated < desired {
                Progress::Waiting(format!("{updated} of {desired} updated"))
            } else if available < desired {
                Progress::Waiting(format!("{available} of {desired} available"))
            } else {
                Progress::Done(format!("{desired} available"))
            }
        }
        "StatefulSet" => {
            if object.str_at("/spec/updateStrategy/type") == Some("OnDelete") {
                return Progress::Done("updates when its pods are deleted (OnDelete)".to_owned());
            }
            let replicas = int(object, "/spec/replicas").unwrap_or(1);
            let ready = int(object, "/status/readyReplicas").unwrap_or(0);
            let updated = int(object, "/status/updatedReplicas").unwrap_or(0);
            if updated < replicas {
                Progress::Waiting(format!("{updated} of {replicas} updated"))
            } else if ready < replicas {
                Progress::Waiting(format!("{ready} of {replicas} ready"))
            } else if object.str_at("/status/currentRevision")
                != object.str_at("/status/updateRevision")
            {
                Progress::Waiting("finishing the update".to_owned())
            } else {
                Progress::Done(format!("{replicas} ready"))
            }
        }
        "ReplicaSet" => {
            let replicas = int(object, "/spec/replicas").unwrap_or(1);
            let ready = int(object, "/status/readyReplicas").unwrap_or(0);
            if ready == replicas && int(object, "/status/replicas").unwrap_or(0) == replicas {
                Progress::Done(format!("{replicas} ready"))
            } else {
                Progress::Waiting(format!("{ready} of {replicas} ready"))
            }
        }
        _ => {
            if let Some((_, "ProgressDeadlineExceeded", message)) = condition(object, "Progressing")
            {
                return Progress::Failed(format!("ProgressDeadlineExceeded: {message}"));
            }
            let replicas = int(object, "/spec/replicas").unwrap_or(1);
            let updated = int(object, "/status/updatedReplicas").unwrap_or(0);
            let total = int(object, "/status/replicas").unwrap_or(0);
            let available = int(object, "/status/availableReplicas").unwrap_or(0);
            if updated < replicas {
                Progress::Waiting(format!("{updated} of {replicas} updated"))
            } else if total > updated {
                Progress::Waiting(format!("{} old pods terminating", total - updated))
            } else if available < updated {
                Progress::Waiting(format!("{available} of {updated} available"))
            } else {
                Progress::Done(format!("{replicas} available"))
            }
        }
    }
}

/// Where a `Rollout` is: done when `Healthy`, failed when `Degraded` or
/// aborted (`GetRolloutPhase`), else waiting with its phase and message.
fn rollout_progress(object: &Object) -> Progress {
    let summary = b9s_kube::models::rollouts::RolloutSummary::of(object);
    let message = if summary.message.is_empty() {
        summary.phase.clone()
    } else {
        format!("{}: {}", summary.phase, summary.message)
    };
    match summary.phase.as_str() {
        "Healthy" => Progress::Done("Healthy".to_owned()),
        "Degraded" | "Aborted" => Progress::Failed(message),
        _ => Progress::Waiting(format!("{message} · step {}", summary.step_text())),
    }
}

/// Where an `Application`'s operation is: asked for, running, or how it
/// ended.
fn app_progress(object: &Object) -> Progress {
    use b9s_kube::models::argo::OperationState;
    let requested = object.pointer("/operation").is_some_and(|o| !o.is_null());
    match OperationState::of(object.value()) {
        Some(state) if state.running() => Progress::Waiting(format!(
            "{}{}",
            state.phase,
            if state.message.is_empty() {
                String::new()
            } else {
                format!(": {}", state.message)
            }
        )),
        _ if requested => {
            Progress::Waiting("waiting for the controller to take the sync".to_owned())
        }
        Some(state) if state.failed() => {
            Progress::Failed(format!("{}: {}", state.phase, state.message))
        }
        Some(state) => Progress::Done(if state.message.is_empty() {
            state.phase
        } else {
            state.message
        }),
        None => Progress::Waiting("waiting for the controller to take the sync".to_owned()),
    }
}

/// A follow's subscription key.
#[must_use]
pub fn follow_key(id: u64) -> SubscriptionKey {
    SubscriptionKey::new(format!("follow-{id}"))
}

/// Keep [`Msg::Followed`] coming with the followed object as a reflector
/// sees it (`None` once it is gone), until the subscription is cancelled.
#[must_use]
pub fn follow(id: u64, client: Client, spec: FollowSpec) -> Subscription<Msg> {
    Subscription::new(follow_key(id), move |sender| async move {
        let mut params = ReflectorParams::new(spec.resource.clone());
        params.namespace.clone_from(&spec.namespace);
        params.field_selector = Some(format!("metadata.name={}", spec.name));
        params.as_table = false;
        let mut handle = Reflector::spawn(client, params);
        while let Some(update) = handle.recv().await {
            if !update.synced {
                continue;
            }
            let object = update.rows.first().and_then(|row| row.object.clone());
            if sender
                .send(Msg::Followed {
                    id,
                    object: object.map(Box::new),
                })
                .await
                .is_err()
            {
                return;
            }
        }
    })
}

// -- Editing -------------------------------------------------------------------

/// The comment lines b9s puts at the top of a file it reopens.
const ERROR_PREFIX: &str = "# b9s: ";

/// What the editor opens: the object without `managedFields` and `status`.
#[must_use]
pub fn edit_value(object: &Object) -> Value {
    let mut value = object.value().clone();
    if let Some(map) = value.as_object_mut() {
        map.remove("status");
    }
    if let Some(meta) = value.get_mut("metadata").and_then(Value::as_object_mut) {
        meta.remove("managedFields");
    }
    value
}

/// `text` with `error` as comments at the top (replacing earlier ones).
#[must_use]
pub fn with_error(text: &str, error: &str) -> String {
    let body: Vec<&str> = text
        .lines()
        .skip_while(|l| l.starts_with(ERROR_PREFIX))
        .collect();
    let mut out = String::new();
    for line in error.lines() {
        out.push_str(ERROR_PREFIX);
        out.push_str(line);
        out.push('\n');
    }
    out.push_str(ERROR_PREFIX);
    out.push_str("fix it and save, or save it unchanged to cancel\n");
    out.push_str(&body.join("\n"));
    out.push('\n');
    out
}

/// Read an edited file: a YAML mapping, with the original's identity.
///
/// # Errors
///
/// What is wrong with it (to show at the top of the file).
pub fn parse_edit(text: &str, original: &Value) -> Result<Value, String> {
    let mut value = b9s_yaml::from_str(text)
        .map_err(|e| format!("line {}, column {}: {}", e.line, e.column, e.message))?;
    if !value.is_object() {
        return Err("the file must hold one object (a YAML mapping)".to_owned());
    }
    let same = |pointer: &str| value.pointer(pointer) == original.pointer(pointer);
    for (pointer, what) in [
        ("/kind", "kind"),
        ("/metadata/name", "metadata.name"),
        ("/metadata/namespace", "metadata.namespace"),
    ] {
        if !same(pointer) {
            return Err(format!("{what} cannot change"));
        }
    }
    // The version it was read at, so a change on the server since is refused.
    if let (Some(meta), Some(version)) = (
        value.get_mut("metadata").and_then(Value::as_object_mut),
        original.pointer("/metadata/resourceVersion"),
    ) {
        meta.insert("resourceVersion".to_owned(), version.clone());
    }
    Ok(value)
}

/// Where edits are written (`$XDG_STATE_HOME/b9s/edit`).
#[must_use]
pub fn edit_dir() -> PathBuf {
    b9s_config::state_dir().map_or_else(
        || std::env::temp_dir().join("b9s-edit"),
        |dir| dir.join("edit"),
    )
}

/// The file an object is edited in, in `dir` ([`edit_dir`]).
#[must_use]
pub fn edit_path(dir: &Path, target: &Target) -> PathBuf {
    let clean = |s: &str| -> String {
        s.chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '-' | '.') {
                    c
                } else {
                    '_'
                }
            })
            .collect()
    };
    dir.join(format!(
        "{}{}-{}-{}.yaml",
        target
            .namespace
            .as_deref()
            .map_or_else(String::new, |ns| format!("{}-", clean(ns))),
        clean(&target.resource.kind.to_ascii_lowercase()),
        clean(&target.name),
        std::process::id()
    ))
}

/// The editor: `$KUBE_EDITOR`, else `$EDITOR`, else `vi`.
#[must_use]
pub fn editor_command() -> String {
    ["KUBE_EDITOR", "EDITOR"]
        .iter()
        .find_map(|var| std::env::var(var).ok().filter(|v| !v.trim().is_empty()))
        .unwrap_or_else(|| "vi".to_owned())
}

/// Write `text` to `path` (readable by its owner only).
fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    std::io::Write::write_all(&mut options.open(path)?, text.as_bytes())
}

/// Run `command` on `path` with the terminal, as a shell would (`$EDITOR`
/// may hold arguments).
fn run_editor(command: &str, path: &Path) -> Result<(), String> {
    #[cfg(unix)]
    let status = std::process::Command::new("sh")
        .arg("-c")
        .arg(format!("{command} \"$1\""))
        .arg("b9s-edit")
        .arg(path)
        .status();
    #[cfg(not(unix))]
    let status = std::process::Command::new("cmd")
        .arg("/C")
        .arg(format!("{command} \"{}\"", path.display()))
        .status();
    match status {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => Err(format!("{command} exited with {status}")),
        Err(e) => Err(format!("{command}: {e}")),
    }
}

/// Write `text` to `path`, give the terminal to the editor (suspending the
/// TUI through `terminal`, when it runs in one), and read the file back.
///
/// # Errors
///
/// Why the file could not be written or read, or the editor failed.
pub async fn edit_file(
    terminal: Option<Arc<crate::program::TerminalControl>>,
    command: String,
    path: PathBuf,
    text: String,
) -> Result<String, String> {
    let file = path.clone();
    switchy_async::task::spawn_blocking(move || write_private(&file, &text))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let suspended = match &terminal {
        Some(terminal) => terminal.suspend().await.map_err(|e| e.to_string()),
        None => Ok(()),
    };
    let ran = match suspended {
        Ok(()) => {
            let file = path.clone();
            switchy_async::task::spawn_blocking(move || run_editor(&command, &file))
                .await
                .map_err(|e| e.to_string())
                .and_then(|r| r)
        }
        Err(e) => Err(e),
    };
    // Always take the terminal back, even when leaving it failed halfway.
    if let Some(terminal) = &terminal {
        terminal.resume().map_err(|e| e.to_string())?;
    }
    ran?;
    let file = path.clone();
    switchy_async::task::spawn_blocking(move || std::fs::read_to_string(&file))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// Run `command` on `path` with the terminal lent to it (a pager), the
/// TUI suspended meanwhile.
///
/// # Errors
///
/// Why the terminal could not be lent, or the command failed.
pub async fn run_foreground(
    terminal: Option<Arc<crate::program::TerminalControl>>,
    command: String,
    path: PathBuf,
) -> Result<(), String> {
    let suspended = match &terminal {
        Some(terminal) => terminal.suspend().await.map_err(|e| e.to_string()),
        None => Ok(()),
    };
    let ran = match suspended {
        Ok(()) => switchy_async::task::spawn_blocking(move || run_editor(&command, &path))
            .await
            .map_err(|e| e.to_string())
            .and_then(|r| r),
        Err(e) => Err(e),
    };
    if let Some(terminal) = &terminal {
        terminal.resume().map_err(|e| e.to_string())?;
    }
    ran
}

/// Remove an edit's file (it may hold the object; nothing else needs it).
pub fn remove_edit_file(path: &Path) {
    let _ = std::fs::remove_file(path);
}

// -- Diffs ---------------------------------------------------------------------

/// Whether two lines are the same (a function, so clippy does not read the
/// different indices as a typo).
fn lines_equal(old: &str, new: &str) -> bool {
    old == new
}

/// A unified diff of two texts, with `context` lines around each change
/// (`@@` hunk headers, `-`/`+` lines).
#[must_use]
pub fn unified_diff(before: &str, after: &str, context: usize) -> Vec<PreviewLine> {
    let old: Vec<&str> = before.lines().collect();
    let new: Vec<&str> = after.lines().collect();
    if old.len().saturating_mul(new.len()) > 16_000_000 {
        return vec![PreviewLine::new(
            LineTone::Muted,
            "(too large to show a diff)",
        )];
    }
    // Longest common subsequence, from the end.
    let (olen, nlen) = (old.len(), new.len());
    let mut lcs = vec![0u32; (olen + 1) * (nlen + 1)];
    let at = |o: usize, n: usize| o * (nlen + 1) + n;
    for o in (0..olen).rev() {
        for n in (0..nlen).rev() {
            lcs[at(o, n)] = if old[o] == new[n] {
                lcs[at(o + 1, n + 1)] + 1
            } else {
                lcs[at(o + 1, n)].max(lcs[at(o, n + 1)])
            };
        }
    }
    // The edit script: (' ' | '-' | '+', line, old index, new index).
    let mut script: Vec<(char, &str, usize, usize)> = Vec::new();
    let (mut o, mut n) = (0, 0);
    while o < olen || n < nlen {
        let same = o < olen && n < nlen && lines_equal(old[o], new[n]);
        if same {
            script.push((' ', old[o], o, n));
            o += 1;
            n += 1;
        } else if o < olen && (n == nlen || lcs[at(o + 1, n)] >= lcs[at(o, n + 1)]) {
            script.push(('-', old[o], o, n));
            o += 1;
        } else {
            script.push(('+', new[n], o, n));
            n += 1;
        }
    }
    let changed: Vec<usize> = script
        .iter()
        .enumerate()
        .filter(|(_, s)| s.0 != ' ')
        .map(|(k, _)| k)
        .collect();
    if changed.is_empty() {
        return vec![PreviewLine::new(LineTone::Muted, "(no changes)")];
    }
    // Group changes whose context overlaps into hunks.
    let mut hunks: Vec<(usize, usize)> = Vec::new();
    for &k in &changed {
        let start = k.saturating_sub(context);
        let end = (k + context + 1).min(script.len());
        match hunks.last_mut() {
            Some(last) if start <= last.1 => last.1 = end,
            _ => hunks.push((start, end)),
        }
    }
    let mut out = Vec::new();
    for (start, end) in hunks {
        let slice = &script[start..end];
        let old_start = slice[0].2 + 1;
        let new_start = slice[0].3 + 1;
        let old_len = slice.iter().filter(|s| s.0 != '+').count();
        let new_len = slice.iter().filter(|s| s.0 != '-').count();
        out.push(PreviewLine::new(
            LineTone::Heading,
            format!("@@ -{old_start},{old_len} +{new_start},{new_len} @@"),
        ));
        for (kind, line, _, _) in slice {
            let tone = match kind {
                '+' => LineTone::Added,
                '-' => LineTone::Removed,
                _ => LineTone::Muted,
            };
            out.push(PreviewLine::new(tone, format!("{kind}{line}")));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diffs_are_unified_with_context() {
        let before = "a\nb\nc\nd\ne\nf\ng\nh\n";
        let after = "a\nb\nc\nD\ne\nf\ng\nh\ni\n";
        let lines: Vec<String> = unified_diff(before, after, 1)
            .into_iter()
            .map(|l| l.text)
            .collect();
        assert_eq!(
            lines,
            vec![
                "@@ -3,3 +3,3 @@",
                " c",
                "-d",
                "+D",
                " e",
                "@@ -8,1 +8,2 @@",
                " h",
                "+i"
            ]
        );
        assert_eq!(unified_diff("x", "x", 3)[0].text, "(no changes)");
    }

    #[test]
    fn changes_parse_and_patch() {
        let changes = parse_changes("team=web, tier- app.kubernetes.io/name=shop").unwrap();
        assert_eq!(
            changes,
            vec![
                ("team".to_owned(), Some("web".to_owned())),
                ("tier".to_owned(), None),
                ("app.kubernetes.io/name".to_owned(), Some("shop".to_owned())),
            ]
        );
        assert_eq!(
            meta_patch(false, &changes),
            json!({"metadata": {"labels": {"team": "web", "tier": null, "app.kubernetes.io/name": "shop"}}})
        );
        assert!(parse_changes("oops").is_err());
        assert!(parse_changes("bad key=x").is_err());
        assert!(parse_changes("  ").is_err());
    }

    #[test]
    fn delete_choices_cycle() {
        let choice = DeleteChoice::default();
        assert_eq!(choice.options().propagation, Some(Propagation::Background));
        assert_eq!(
            choice.next_propagation().propagation,
            Propagation::Foreground
        );
        assert_eq!(choice.next_grace().grace, Some(1));
        let forced = DeleteChoice {
            force: true,
            grace: Some(30),
            ..choice
        };
        assert_eq!(forced.options().grace_period_seconds, Some(0));
        assert!(forced.describe().contains("0s (force)"));
    }

    #[test]
    fn edits_keep_their_identity_and_errors_go_on_top() {
        let original = json!({"kind": "Deployment", "metadata": {"name": "web", "namespace": "shop", "resourceVersion": "7"}});
        let edited =
            "kind: Deployment\nmetadata:\n  name: web\n  namespace: shop\nspec:\n  replicas: 2\n";
        let value = parse_edit(edited, &original).unwrap();
        assert_eq!(
            value.pointer("/metadata/resourceVersion"),
            Some(&json!("7"))
        );
        assert!(
            parse_edit(&edited.replace("name: web", "name: api"), &original)
                .unwrap_err()
                .contains("metadata.name")
        );
        let text = with_error(edited, "line 2: bad");
        assert!(text.starts_with("# b9s: line 2: bad\n# b9s: fix it"));
        let again = with_error(&text, "other");
        assert!(again.starts_with("# b9s: other\n"));
        assert_eq!(again.matches("# b9s:").count(), 2);
        // The comments parse away.
        assert!(parse_edit(&again, &original).is_ok());
    }

    #[test]
    fn rollouts_read_like_kubectl() {
        let deploy = |status: Value| {
            Object(json!({"kind": "Deployment", "metadata": {"generation": 2},
                "spec": {"replicas": 3}, "status": status}))
        };
        assert!(matches!(
            progress(&deploy(json!({"observedGeneration": 1})), false),
            Progress::Waiting(_)
        ));
        assert_eq!(
            progress(
                &deploy(json!({"observedGeneration": 2, "updatedReplicas": 1, "replicas": 3})),
                false
            ),
            Progress::Waiting("1 of 3 updated".to_owned())
        );
        assert_eq!(
            progress(
                &deploy(
                    json!({"observedGeneration": 2, "updatedReplicas": 3, "replicas": 3, "availableReplicas": 3})
                ),
                false
            ),
            Progress::Done("3 available".to_owned())
        );
        assert!(matches!(
            progress(
                &deploy(json!({"observedGeneration": 2, "conditions": [
                    {"type": "Progressing", "status": "False", "reason": "ProgressDeadlineExceeded", "message": "too slow"}
                ]})),
                false
            ),
            Progress::Failed(m) if m.contains("ProgressDeadlineExceeded")
        ));
        let job = Object(
            json!({"kind": "Job", "status": {"conditions": [{"type": "Complete", "status": "True"}]}}),
        );
        assert_eq!(progress(&job, true), Progress::Done("completed".to_owned()));
    }

    #[test]
    fn bounded_keeps_order_and_limits() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let running = Arc::new(AtomicUsize::new(0));
        let most = Arc::new(AtomicUsize::new(0));
        let futures: Vec<_> = (0..20)
            .map(|i| {
                let running = Arc::clone(&running);
                let most = Arc::clone(&most);
                async move {
                    let now = running.fetch_add(1, Ordering::SeqCst) + 1;
                    most.fetch_max(now, Ordering::SeqCst);
                    switchy_async::time::sleep(std::time::Duration::from_millis(2)).await;
                    running.fetch_sub(1, Ordering::SeqCst);
                    i
                }
            })
            .collect();
        let out = switchy_async::Builder::new()
            .build()
            .unwrap()
            .block_on(bounded(futures, 8));
        assert_eq!(out, (0..20).collect::<Vec<_>>());
        assert!(most.load(Ordering::SeqCst) <= 8);
        assert!(most.load(Ordering::SeqCst) > 1, "ran concurrently");
    }
}
