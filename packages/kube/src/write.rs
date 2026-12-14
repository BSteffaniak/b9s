//! Writes: delete, patch, replace, create, scale, evict, cordon, and the kubectl helpers
//! built on them (rollout restart, set image, trigger a `CronJob`, drain).
//!
//! Every write takes `dry_run`: `true` sends `dryRun=All`, so the server validates and
//! admits the request and returns the object it would store, without storing it (the
//! app's preview). Every write returns the server's response object.

use b9s_kube_models::{ApiResource, Object, Timestamp};
use serde_json::{Value, json};

use crate::{Client, Error, builtin, client::Call, logs::query_string};

/// The field manager b9s writes as (`fieldManager=b9s`).
pub const FIELD_MANAGER: &str = "b9s";
/// The annotation `kubectl rollout restart` sets on the pod template.
pub const RESTARTED_AT: &str = "kubectl.kubernetes.io/restartedAt";
/// The annotation marking a Job created from a `CronJob` by hand.
pub const INSTANTIATE: &str = "cronjob.kubernetes.io/instantiate";

/// What happens to dependents of a deleted object.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Propagation {
    /// Delete dependents first; the object goes once they are gone.
    Foreground,
    /// Delete the object now and its dependents in the background.
    Background,
    /// Leave dependents, without owner.
    Orphan,
}

impl Propagation {
    /// The `propagationPolicy` value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Foreground => "Foreground",
            Self::Background => "Background",
            Self::Orphan => "Orphan",
        }
    }
}

/// How to delete.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeleteOptions {
    /// The propagation policy (the server's default for the kind when `None`).
    pub propagation: Option<Propagation>,
    /// Seconds before the object is killed (0: at once; `None`: the object's own).
    pub grace_period_seconds: Option<i64>,
    /// Only delete the object with this UID.
    pub precondition_uid: Option<String>,
    /// Only delete the object at this resource version.
    pub precondition_resource_version: Option<String>,
}

impl DeleteOptions {
    /// The `meta/v1` `DeleteOptions` body.
    #[must_use]
    pub fn body(&self, dry_run: bool) -> Value {
        let mut body = json!({"kind": "DeleteOptions", "apiVersion": "v1"});
        if let Some(propagation) = self.propagation {
            body["propagationPolicy"] = json!(propagation.as_str());
        }
        if let Some(grace) = self.grace_period_seconds {
            body["gracePeriodSeconds"] = json!(grace);
        }
        let mut preconditions = serde_json::Map::new();
        if let Some(uid) = &self.precondition_uid {
            preconditions.insert("uid".to_owned(), json!(uid));
        }
        if let Some(version) = &self.precondition_resource_version {
            preconditions.insert("resourceVersion".to_owned(), json!(version));
        }
        if !preconditions.is_empty() {
            body["preconditions"] = Value::Object(preconditions);
        }
        if dry_run {
            body["dryRun"] = json!(["All"]);
        }
        body
    }
}

/// A patch format.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PatchKind {
    /// JSON merge patch (RFC 7386), `application/merge-patch+json`: maps merge, lists are
    /// replaced. Works for every resource, custom ones included.
    Merge,
    /// The same as [`PatchKind::Merge`] (RFC 7386 calls it JSON Merge Patch).
    JsonMerge,
    /// Strategic merge patch, `application/strategic-merge-patch+json`: lists of named
    /// items (containers, ports) merge by key. Built-in kinds only.
    Strategic,
    /// JSON patch (RFC 6902), `application/json-patch+json`: a list of operations.
    Json,
    /// Server-side apply, `application/apply-patch+yaml` (JSON is YAML): the body is the
    /// whole intent of `field_manager`; `force` takes over fields other managers own.
    Apply {
        /// The field manager (`b9s`).
        field_manager: String,
        /// Take conflicting fields over.
        force: bool,
    },
}

impl PatchKind {
    /// Server-side apply as b9s.
    #[must_use]
    pub fn apply(force: bool) -> Self {
        Self::Apply {
            field_manager: FIELD_MANAGER.to_owned(),
            force,
        }
    }

    /// The request content type.
    #[must_use]
    pub const fn content_type(&self) -> &'static str {
        match self {
            Self::Merge | Self::JsonMerge => "application/merge-patch+json",
            Self::Strategic => "application/strategic-merge-patch+json",
            Self::Json => "application/json-patch+json",
            Self::Apply { .. } => "application/apply-patch+yaml",
        }
    }
}

/// The write query: `?dryRun=All&fieldManager=..&force=true`, as needed.
fn write_query(dry_run: bool, field_manager: Option<&str>, force: bool) -> String {
    let mut params = Vec::new();
    if dry_run {
        params.push(("dryRun", "All".to_owned()));
    }
    if let Some(manager) = field_manager {
        params.push(("fieldManager", manager.to_owned()));
    }
    if force {
        params.push(("force", "true".to_owned()));
    }
    query_string(&params)
}

/// Five characters as the API server's `generateName` uses (no vowels, no look-alikes).
fn random_suffix() -> String {
    const ALPHABET: &[u8] = b"bcdfghjklmnpqrstvwxz2456789";
    (0..5)
        .map(|_| {
            #[allow(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                clippy::cast_precision_loss
            )] // A unit fraction times 27, floored: 0..27.
            let index = (crate::backoff::random_unit() * ALPHABET.len() as f64) as usize;
            char::from(ALPHABET[index.min(ALPHABET.len() - 1)])
        })
        .collect()
}

/// The pod spec's JSON pointer in an object of `kind`.
fn pod_spec_pointer(kind: &str) -> &'static str {
    match kind {
        "Pod" => "/spec",
        "CronJob" => "/spec/jobTemplate/spec/template/spec",
        _ => "/spec/template/spec",
    }
}

/// `value` nested under the keys of `pointer` (`/spec/template` → `{"spec":{"template":v}}`).
fn nest(pointer: &str, value: Value) -> Value {
    pointer
        .split('/')
        .filter(|k| !k.is_empty())
        .rev()
        .fold(value, |inner, key| json!({ key: inner }))
}

/// The Job `kubectl create job --from=cronjob/<name>` makes: the `CronJob`'s job template,
/// named `<cronjob>-manual-<suffix>`, owned by the `CronJob` and annotated as instantiated by
/// hand.
#[must_use]
pub fn job_from_cronjob(cronjob: &Object, suffix: &str) -> Value {
    let name = cronjob.name();
    // Job names become label values: at most 63 characters.
    let tail = format!("-manual-{suffix}");
    let stem: String = name.chars().take(63 - tail.len().min(63)).collect();
    let template = cronjob
        .pointer("/spec/jobTemplate")
        .cloned()
        .unwrap_or_default();
    let mut annotations = template
        .pointer("/metadata/annotations")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    annotations.insert(INSTANTIATE.to_owned(), json!("manual"));
    let mut metadata = json!({
        "name": format!("{stem}{tail}"),
        "annotations": annotations,
        "ownerReferences": [{
            "apiVersion": cronjob.api_version().unwrap_or("batch/v1"),
            "kind": "CronJob",
            "name": name,
            "uid": cronjob.uid().unwrap_or_default(),
            "controller": true,
            "blockOwnerDeletion": true
        }]
    });
    if let Some(namespace) = cronjob.namespace() {
        metadata["namespace"] = json!(namespace);
    }
    if let Some(labels) = template.pointer("/metadata/labels") {
        metadata["labels"] = labels.clone();
    }
    json!({
        "apiVersion": "batch/v1",
        "kind": "Job",
        "metadata": metadata,
        "spec": template.get("spec").cloned().unwrap_or_else(|| json!({}))
    })
}

impl Client {
    async fn write(
        &self,
        method: &str,
        path: &str,
        content_type: &str,
        body: &Value,
    ) -> Result<Value, Error> {
        let body = body.to_string();
        log::debug!("{method} {path}");
        self.send_json(&Call {
            method,
            content_type: Some(content_type),
            body: Some(body.as_bytes()),
            timeout: Some(self.timeout()),
            ..Call::get(path)
        })
        .await
    }

    /// Delete an object. Returns what the server answers: the object (being deleted, with
    /// finalizers or foreground propagation) or a `Status`.
    ///
    /// # Errors
    ///
    /// * As [`Client::request`]; [`Error::Conflict`] when a precondition fails
    pub async fn delete(
        &self,
        resource: &ApiResource,
        namespace: Option<&str>,
        name: &str,
        options: &DeleteOptions,
        dry_run: bool,
    ) -> Result<Value, Error> {
        let path = format!(
            "{}{}",
            resource.object_path(namespace, name),
            write_query(dry_run, None, false)
        );
        self.write("DELETE", &path, "application/json", &options.body(dry_run))
            .await
    }

    /// Patch an object.
    ///
    /// # Errors
    ///
    /// * As [`Client::request`]; [`Error::Conflict`] for an apply conflict without `force`;
    ///   415 ([`Error::Api`]) for a strategic patch of a custom resource
    pub async fn patch(
        &self,
        resource: &ApiResource,
        namespace: Option<&str>,
        name: &str,
        kind: &PatchKind,
        body: &Value,
        dry_run: bool,
    ) -> Result<Value, Error> {
        self.patch_path(&resource.object_path(namespace, name), kind, body, dry_run)
            .await
    }

    /// Patch a subresource of an object (`status`): Argo Rollouts' promote,
    /// abort and retry write `status` there.
    ///
    /// # Errors
    ///
    /// * As [`Client::patch`]; [`Error::NotFound`] when the kind has no such
    ///   subresource
    #[allow(clippy::too_many_arguments)] // the patch's, and the subresource
    pub async fn patch_subresource(
        &self,
        resource: &ApiResource,
        namespace: Option<&str>,
        name: &str,
        subresource: &str,
        kind: &PatchKind,
        body: &Value,
        dry_run: bool,
    ) -> Result<Value, Error> {
        self.patch_path(
            &format!("{}/{subresource}", resource.object_path(namespace, name)),
            kind,
            body,
            dry_run,
        )
        .await
    }

    async fn patch_path(
        &self,
        object_path: &str,
        kind: &PatchKind,
        body: &Value,
        dry_run: bool,
    ) -> Result<Value, Error> {
        let query = match kind {
            PatchKind::Apply {
                field_manager,
                force,
            } => write_query(dry_run, Some(field_manager), *force),
            _ => write_query(dry_run, Some(FIELD_MANAGER), false),
        };
        self.write(
            "PATCH",
            &format!("{object_path}{query}"),
            kind.content_type(),
            body,
        )
        .await
    }

    /// Replace an object (PUT). Include `metadata.resourceVersion` to refuse the write when
    /// the object changed since it was read.
    ///
    /// # Errors
    ///
    /// * As [`Client::request`]; [`Error::Conflict`] when the resource version is stale
    ///   (re-read, re-apply the edit, retry)
    pub async fn replace(
        &self,
        resource: &ApiResource,
        namespace: Option<&str>,
        name: &str,
        object: &Value,
        dry_run: bool,
    ) -> Result<Value, Error> {
        let path = format!(
            "{}{}",
            resource.object_path(namespace, name),
            write_query(dry_run, Some(FIELD_MANAGER), false)
        );
        self.write("PUT", &path, "application/json", object).await
    }

    /// Create an object in `namespace` (or the cluster, for cluster-scoped resources).
    ///
    /// # Errors
    ///
    /// * As [`Client::request`]; [`Error::Conflict`] when it already exists
    pub async fn create(
        &self,
        resource: &ApiResource,
        namespace: Option<&str>,
        object: &Value,
        dry_run: bool,
    ) -> Result<Value, Error> {
        let path = format!(
            "{}{}",
            resource.collection_path(namespace),
            write_query(dry_run, Some(FIELD_MANAGER), false)
        );
        self.write("POST", &path, "application/json", object).await
    }

    /// Set the replica count through the `scale` subresource. Returns the `Scale`.
    ///
    /// # Errors
    ///
    /// * As [`Client::request`]; [`Error::NotFound`] if the resource has no `scale`
    pub async fn scale(
        &self,
        resource: &ApiResource,
        namespace: Option<&str>,
        name: &str,
        replicas: u32,
        dry_run: bool,
    ) -> Result<Value, Error> {
        self.patch_path(
            &format!("{}/scale", resource.object_path(namespace, name)),
            &PatchKind::Merge,
            &json!({"spec": {"replicas": replicas}}),
            dry_run,
        )
        .await
    }

    /// Evict a pod (`policy/v1` Eviction), honouring its `PodDisruptionBudgets`.
    ///
    /// # Errors
    ///
    /// * [`Error::DisruptionBudget`] (429) when a budget does not allow it now
    /// * As [`Client::request`] otherwise
    pub async fn evict(&self, namespace: &str, pod: &str, dry_run: bool) -> Result<Value, Error> {
        let path = format!(
            "{}/eviction{}",
            builtin::pods().object_path(Some(namespace), pod),
            write_query(dry_run, None, false)
        );
        let mut body = json!({
            "apiVersion": "policy/v1",
            "kind": "Eviction",
            "metadata": {"name": pod, "namespace": namespace}
        });
        if dry_run {
            body["deleteOptions"] = json!({"dryRun": ["All"]});
        }
        match self.write("POST", &path, "application/json", &body).await {
            Err(Error::TooManyRequests(api)) => Err(Error::DisruptionBudget(api)),
            result => result,
        }
    }

    /// Mark a node unschedulable (`true`, `kubectl cordon`) or schedulable again.
    ///
    /// # Errors
    ///
    /// * As [`Client::request`]
    pub async fn cordon(
        &self,
        node: &str,
        unschedulable: bool,
        dry_run: bool,
    ) -> Result<Value, Error> {
        self.patch(
            &builtin::nodes(),
            None,
            node,
            &PatchKind::Merge,
            &json!({"spec": {"unschedulable": unschedulable}}),
            dry_run,
        )
        .await
    }

    /// `kubectl rollout restart`: stamp the pod template with
    /// `kubectl.kubernetes.io/restartedAt` = now, so the controller rolls every pod.
    ///
    /// # Errors
    ///
    /// * As [`Client::patch`]
    pub async fn rollout_restart(
        &self,
        resource: &ApiResource,
        namespace: Option<&str>,
        name: &str,
        dry_run: bool,
    ) -> Result<Value, Error> {
        let body = nest(
            "/spec/template/metadata/annotations",
            json!({ RESTARTED_AT: Timestamp::now().to_rfc3339() }),
        );
        self.patch(resource, namespace, name, &PatchKind::Merge, &body, dry_run)
            .await
    }

    /// `kubectl set image`: point one container (or init container) of a pod, a workload's
    /// pod template or a `CronJob`'s job template at `image`. The object is read first so a
    /// misspelt container is refused instead of added.
    ///
    /// # Errors
    ///
    /// * [`Error::Invalid`] if no container is named `container`
    /// * As [`Client::get`] and [`Client::patch`]
    pub async fn set_image(
        &self,
        resource: &ApiResource,
        namespace: Option<&str>,
        name: &str,
        container: &str,
        image: &str,
        dry_run: bool,
    ) -> Result<Value, Error> {
        let object = self.get(resource, namespace, name).await?;
        let pointer = pod_spec_pointer(&resource.kind);
        let has = |list: &str| {
            object
                .pointer(&format!("{pointer}/{list}"))
                .and_then(Value::as_array)
                .is_some_and(|items| {
                    items
                        .iter()
                        .any(|c| c.get("name").and_then(Value::as_str) == Some(container))
                })
        };
        let list = if has("containers") {
            "containers"
        } else if has("initContainers") {
            "initContainers"
        } else {
            return Err(Error::Invalid(format!(
                "{} {name} has no container named {container}",
                resource.kind
            )));
        };
        let body = nest(
            &format!("{pointer}/{list}"),
            json!([{"name": container, "image": image}]),
        );
        self.patch(
            resource,
            namespace,
            name,
            &PatchKind::Strategic,
            &body,
            dry_run,
        )
        .await
    }

    /// Run a `CronJob` now (`kubectl create job --from=cronjob/<name>`): create a Job from its
    /// job template (see [`job_from_cronjob`]). Returns the created Job.
    ///
    /// # Errors
    ///
    /// * As [`Client::get`] and [`Client::create`]
    pub async fn trigger_cronjob(
        &self,
        namespace: &str,
        name: &str,
        dry_run: bool,
    ) -> Result<Value, Error> {
        let cronjob = self
            .get(&builtin::cron_jobs(), Some(namespace), name)
            .await?;
        let job = job_from_cronjob(&cronjob, &random_suffix());
        self.create(&builtin::jobs(), Some(namespace), &job, dry_run)
            .await
    }

    /// Plan a drain of `node`: list the pods on it and classify each as kubectl does.
    ///
    /// # Errors
    ///
    /// * As [`Client::list`]
    pub async fn drain_plan(&self, node: &str) -> Result<DrainPlan, Error> {
        let selector = format!("spec.nodeName={node}");
        let pods = self
            .list(&builtin::pods(), None, None, Some(&selector))
            .await?;
        Ok(DrainPlan::new(node, &pods))
    }

    /// Carry out a plan: cordon the node, then evict its pods one at a time. Stops before
    /// anything when the plan has pods `options` does not allow (see
    /// [`DrainPlan::blockers`]); a failed eviction (a disruption budget, most often) is
    /// recorded and the rest continue.
    ///
    /// # Errors
    ///
    /// * [`Error::Invalid`] listing the blocking pods
    /// * As [`Client::cordon`]
    pub async fn drain(
        &self,
        plan: &DrainPlan,
        options: &DrainOptions,
    ) -> Result<DrainReport, Error> {
        let blockers = plan.blockers(options);
        if !blockers.is_empty() {
            return Err(Error::Invalid(format!(
                "cannot drain {}: {}",
                plan.node,
                blockers
                    .iter()
                    .map(|p| format!(
                        "{}/{} ({})",
                        p.namespace,
                        p.name,
                        p.blocker(options).unwrap_or_default()
                    ))
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        }
        self.cordon(&plan.node, true, options.dry_run).await?;
        let mut report = DrainReport::default();
        for pod in plan.to_evict(options) {
            match self.evict(&pod.namespace, &pod.name, options.dry_run).await {
                Ok(_) => report.evicted.push(pod.clone()),
                // Already gone: nothing left to do.
                Err(e) if e.is_not_found() => report.evicted.push(pod.clone()),
                Err(e) => report.failed.push((pod.clone(), e)),
            }
        }
        Ok(report)
    }
}

/// Why a drain leaves a pod alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrainSkip {
    /// A `DaemonSet`'s pod: the `DaemonSet` would recreate it (and tolerates unschedulable).
    DaemonSet,
    /// A static pod's mirror: only the kubelet's manifest can remove it.
    Mirror,
}

/// One pod on a node being drained.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DrainPod {
    /// The namespace.
    pub namespace: String,
    /// The name.
    pub name: String,
    /// Left alone, and why.
    pub skip: Option<DrainSkip>,
    /// No controller would recreate it (needs `force`).
    pub unmanaged: bool,
    /// Has `emptyDir` volumes whose data is lost (needs `delete_empty_dir_data`).
    pub empty_dir: bool,
    /// Succeeded or Failed: removed without `force` or `delete_empty_dir_data`.
    pub finished: bool,
}

impl DrainPod {
    /// Classify a pod.
    #[must_use]
    pub fn classify(pod: &Object) -> Self {
        let controller = pod.controller();
        let skip = if pod
            .annotations()
            .contains_key("kubernetes.io/config.mirror")
        {
            Some(DrainSkip::Mirror)
        } else if controller.as_ref().is_some_and(|c| c.kind == "DaemonSet") {
            Some(DrainSkip::DaemonSet)
        } else {
            None
        };
        let empty_dir = pod
            .pointer("/spec/volumes")
            .and_then(Value::as_array)
            .is_some_and(|volumes| volumes.iter().any(|v| v.get("emptyDir").is_some()));
        Self {
            namespace: pod.namespace().unwrap_or_default().to_owned(),
            name: pod.name().to_owned(),
            skip,
            unmanaged: controller.is_none(),
            empty_dir,
            finished: matches!(pod.str_at("/status/phase"), Some("Succeeded" | "Failed")),
        }
    }

    /// What stops it being evicted under `options`, if anything.
    #[must_use]
    pub const fn blocker(&self, options: &DrainOptions) -> Option<&'static str> {
        if self.skip.is_some() || self.finished {
            return None;
        }
        if self.unmanaged && !options.force {
            return Some("not managed by a controller; needs force");
        }
        if self.empty_dir && !options.delete_empty_dir_data {
            return Some("uses emptyDir; needs delete-emptydir-data");
        }
        None
    }
}

/// How to drain (`kubectl drain` flags).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DrainOptions {
    /// Evict pods no controller manages (`--force`).
    pub force: bool,
    /// Evict pods with `emptyDir` volumes (`--delete-emptydir-data`).
    pub delete_empty_dir_data: bool,
    /// Cordon and evict with `dryRun=All`.
    pub dry_run: bool,
}

/// The pods on a node and what a drain does with each.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DrainPlan {
    /// The node.
    pub node: String,
    /// Every pod on it, sorted by namespace and name.
    pub pods: Vec<DrainPod>,
}

impl DrainPlan {
    /// Classify `pods` (those on `node`).
    #[must_use]
    pub fn new(node: &str, pods: &[Object]) -> Self {
        let mut pods: Vec<DrainPod> = pods.iter().map(DrainPod::classify).collect();
        pods.sort_by(|a, b| (&a.namespace, &a.name).cmp(&(&b.namespace, &b.name)));
        Self {
            node: node.to_owned(),
            pods,
        }
    }

    /// Pods left alone (`DaemonSet` pods, mirror pods).
    pub fn skipped(&self) -> impl Iterator<Item = &DrainPod> {
        self.pods.iter().filter(|p| p.skip.is_some())
    }

    /// Pods `options` does not allow evicting; the drain refuses while there are any.
    #[must_use]
    pub fn blockers(&self, options: &DrainOptions) -> Vec<&DrainPod> {
        self.pods
            .iter()
            .filter(|p| p.blocker(options).is_some())
            .collect()
    }

    /// The pods a drain evicts under `options`, in order.
    #[must_use]
    pub fn to_evict(&self, options: &DrainOptions) -> Vec<&DrainPod> {
        self.pods
            .iter()
            .filter(|p| p.skip.is_none() && p.blocker(options).is_none())
            .collect()
    }
}

/// What a drain did.
#[derive(Debug, Default)]
pub struct DrainReport {
    /// Pods evicted (or already gone).
    pub evicted: Vec<DrainPod>,
    /// Pods whose eviction failed, with why.
    pub failed: Vec<(DrainPod, Error)>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queries_and_bodies() {
        assert_eq!(write_query(false, None, false), "");
        assert_eq!(
            write_query(true, Some("b9s"), true),
            "?dryRun=All&fieldManager=b9s&force=true"
        );
        let options = DeleteOptions {
            propagation: Some(Propagation::Foreground),
            grace_period_seconds: Some(0),
            precondition_uid: Some("u1".into()),
            precondition_resource_version: Some("42".into()),
        };
        assert_eq!(
            options.body(true),
            json!({"kind": "DeleteOptions", "apiVersion": "v1",
                   "propagationPolicy": "Foreground", "gracePeriodSeconds": 0,
                   "preconditions": {"uid": "u1", "resourceVersion": "42"},
                   "dryRun": ["All"]})
        );
        assert_eq!(
            nest("/spec/template/metadata", json!(1)),
            json!({"spec": {"template": {"metadata": 1}}})
        );
        let suffix = random_suffix();
        assert_eq!(suffix.len(), 5);
        assert!(
            suffix
                .bytes()
                .all(|b| b"bcdfghjklmnpqrstvwxz2456789".contains(&b))
        );
    }

    #[test]
    fn long_cronjob_names_are_cut() {
        let cronjob = Object(json!({"metadata": {"name": "a".repeat(60), "namespace": "shop"}}));
        let job = job_from_cronjob(&cronjob, "xxxxx");
        let name = job
            .pointer("/metadata/name")
            .and_then(Value::as_str)
            .unwrap();
        assert_eq!(name.len(), 63);
        assert!(name.ends_with("-manual-xxxxx"));
    }
}
