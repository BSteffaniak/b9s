//! Argo CD's custom resources, read through the Kubernetes API. No I/O.
//!
//! b9s talks to the API server only, never to Argo CD's own API server, so
//! everything here reads (or writes) the `argoproj.io` objects themselves:
//!
//! * [`AppSummary`]: an `Application`'s sync, health, revision, last sync,
//!   policy and out-of-sync count, from its `status` (types from
//!   `pkg/apis/application/v1alpha1/types.go`).
//! * [`resources`], [`history`], [`OperationState`]: `status.resources`,
//!   `status.history` and `status.operationState`.
//! * Tracking ([`Tracking`], [`TrackingId`], [`tracked_app`]): which
//!   `Application` manages an object, as Argo CD's controller works it out
//!   (`util/argo/resource_tracking.go`): the annotation
//!   `argocd.argoproj.io/tracking-id`
//!   (`<app>:<group>/<kind>:<namespace>/<name>`, honoured only when it names
//!   the object itself), or the instance label when the tracking method is
//!   `label`.
//! * [`ManagedIndex`]: every listed `Application`'s `status.resources`, so
//!   any object can be looked up for its app and sync status.
//! * The payloads b9s writes, each mirroring what the argocd CLI or API
//!   server writes to the CRD: [`refresh_patch`], [`sync_operation`],
//!   [`rollback_operation`], [`sync_policy_patch`] and
//!   [`terminate_patch`].

use std::collections::BTreeMap;
use std::fmt::Write as _;

use serde_json::{Map, Value, json};

use crate::{Object, Timestamp};

/// Argo's API group (Argo CD and Argo Rollouts share it).
pub const GROUP: &str = "argoproj.io";
/// The `Application` kind.
pub const APPLICATION: &str = "Application";
/// The `ApplicationSet` kind.
pub const APPLICATION_SET: &str = "ApplicationSet";
/// The `AppProject` kind.
pub const APP_PROJECT: &str = "AppProject";
/// The annotation the controller tracks managed objects by
/// (`common.AnnotationKeyAppInstance`).
pub const TRACKING_ID: &str = "argocd.argoproj.io/tracking-id";
/// The label the `label` tracking method uses unless `argocd-cm`'s
/// `application.instanceLabelKey` names another
/// (`common.LabelKeyAppInstance`).
pub const INSTANCE_LABEL: &str = "app.kubernetes.io/instance";
/// The annotation that asks the controller to refresh an `Application`
/// (`common.AnnotationKeyRefresh`).
pub const REFRESH: &str = "argocd.argoproj.io/refresh";
/// The `ConfigMap` holding Argo CD's settings.
pub const CONFIG_MAP: &str = "argocd-cm";
/// The namespace Argo CD runs in unless installed elsewhere.
pub const DEFAULT_NAMESPACE: &str = "argocd";
/// `argocd-cm`'s key for the tracking method.
pub const TRACKING_METHOD_KEY: &str = "application.resourceTrackingMethod";
/// `argocd-cm`'s key for the instance label.
pub const INSTANCE_LABEL_KEY: &str = "application.instanceLabelKey";

/// Whether `group`/`kind` is Argo CD's `Application`.
#[must_use]
pub fn is_application(group: &str, kind: &str) -> bool {
    group == GROUP && kind == APPLICATION
}

/// Whether `group`/`kind` is Argo CD's `ApplicationSet`.
#[must_use]
pub fn is_application_set(group: &str, kind: &str) -> bool {
    group == GROUP && kind == APPLICATION_SET
}

/// Whether `object` is an `argoproj.io` object of `kind`.
#[must_use]
pub fn object_is(object: &Object, kind: &str) -> bool {
    object.kind() == Some(kind)
        && object
            .api_version()
            .is_some_and(|v| v.split('/').next() == Some(GROUP))
}

fn text<'a>(value: &'a Value, pointer: &str) -> Option<&'a str> {
    value
        .pointer(pointer)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

fn items<'a>(value: &'a Value, pointer: &str) -> &'a [Value] {
    value
        .pointer(pointer)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

// -- Tracking ------------------------------------------------------------------

/// How Argo CD tracks the objects an `Application` manages
/// (`argocd-cm` `application.resourceTrackingMethod`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TrackingMethod {
    /// The instance label names the app.
    Label,
    /// The tracking-id annotation (the default since Argo CD 3.0:
    /// `util/argo/resource_tracking.go` `GetTrackingMethod` falls back to
    /// `annotation`).
    #[default]
    Annotation,
    /// The annotation tracks; the label is set too, for other tools.
    AnnotationAndLabel,
}

impl TrackingMethod {
    /// From `argocd-cm`'s value (`label`, `annotation`, `annotation+label`;
    /// anything else is the default).
    #[must_use]
    pub fn parse(text: &str) -> Self {
        match text.trim() {
            "label" => Self::Label,
            "annotation+label" => Self::AnnotationAndLabel,
            _ => Self::Annotation,
        }
    }

    /// As `argocd-cm` spells it.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Label => "label",
            Self::Annotation => "annotation",
            Self::AnnotationAndLabel => "annotation+label",
        }
    }
}

/// How this Argo CD tracks objects: the method, the instance label, and the
/// namespace it runs in (apps there are named bare in tracking ids; apps in
/// other namespaces are `<namespace>_<name>`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tracking {
    /// The method.
    pub method: TrackingMethod,
    /// The instance label (`app.kubernetes.io/instance`).
    pub label: String,
    /// Argo CD's own namespace.
    pub namespace: String,
}

impl Default for Tracking {
    fn default() -> Self {
        Self {
            method: TrackingMethod::default(),
            label: INSTANCE_LABEL.to_owned(),
            namespace: DEFAULT_NAMESPACE.to_owned(),
        }
    }
}

impl Tracking {
    /// From `argocd-cm`'s `data` (its namespace is Argo CD's).
    #[must_use]
    pub fn from_config(data: Option<&Value>, namespace: &str) -> Self {
        let get = |key: &str| {
            data.and_then(|d| d.get(key))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        };
        Self {
            method: get(TRACKING_METHOD_KEY)
                .map_or_else(TrackingMethod::default, TrackingMethod::parse),
            label: get(INSTANCE_LABEL_KEY).unwrap_or(INSTANCE_LABEL).to_owned(),
            namespace: namespace.to_owned(),
        }
    }

    /// The app an instance name means: `<ns>_<name>` is an app in another
    /// namespace, a bare name one in Argo CD's (`app.InstanceName` /
    /// `argo.ParseInstanceName`).
    #[must_use]
    pub fn app_of(&self, instance: &str) -> AppRef {
        match instance.split_once('_') {
            Some((namespace, name)) => AppRef {
                namespace: namespace.to_owned(),
                name: name.to_owned(),
            },
            _ => AppRef {
                namespace: self.namespace.clone(),
                name: instance.to_owned(),
            },
        }
    }
}

/// An `Application`, by namespace and name.
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AppRef {
    /// Its namespace.
    pub namespace: String,
    /// Its name.
    pub name: String,
}

impl AppRef {
    /// The app `object` is.
    #[must_use]
    pub fn of(object: &Object) -> Self {
        Self {
            namespace: object.namespace().unwrap_or_default().to_owned(),
            name: object.name().to_owned(),
        }
    }

    /// The name as b9s shows it: bare in Argo CD's namespace, else
    /// `<namespace>/<name>`.
    #[must_use]
    pub fn label(&self, home: &str) -> String {
        if self.namespace == home || self.namespace.is_empty() {
            self.name.clone()
        } else {
            format!("{}/{}", self.namespace, self.name)
        }
    }
}

/// A parsed tracking id: `<app>:<group>/<kind>:<namespace>/<name>`
/// (`resourceTracking.ParseAppInstanceValue`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackingId {
    /// The app's instance name (`web`, or `team-a_web` for an app outside
    /// Argo CD's namespace).
    pub app: String,
    /// The object's group (empty: the core group).
    pub group: String,
    /// The object's kind.
    pub kind: String,
    /// The object's namespace (empty: cluster-scoped).
    pub namespace: String,
    /// The object's name.
    pub name: String,
}

impl TrackingId {
    /// Parse an annotation's value (`None`: not in the format), as
    /// `ParseAppInstanceValue` does: three parts split on the first two
    /// `:` (a name may hold more), then each `/`-separated pair.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        let parts: Vec<&str> = value.splitn(3, ':').collect();
        let [app, group_kind, namespaced] = parts.as_slice() else {
            return None;
        };
        let group_kind: Vec<&str> = group_kind.split('/').collect();
        let namespaced: Vec<&str> = namespaced.split('/').collect();
        let ([group, kind], [namespace, name]) = (group_kind.as_slice(), namespaced.as_slice())
        else {
            return None;
        };
        if app.is_empty() || kind.is_empty() || name.is_empty() {
            return None;
        }
        Some(Self {
            app: (*app).to_owned(),
            group: (*group).to_owned(),
            kind: (*kind).to_owned(),
            namespace: (*namespace).to_owned(),
            name: (*name).to_owned(),
        })
    }

    /// Whether it names `object` itself (`controller/state.go`
    /// `isSelfReferencedObj`: the same group, kind and name, and the same
    /// namespace unless the object has none). A tracking id copied onto
    /// another object (a Pod from its template) does not make that object
    /// managed.
    #[must_use]
    pub fn names(&self, object: &Object) -> bool {
        let group = object
            .api_version()
            .and_then(|v| v.rsplit_once('/'))
            .map_or("", |(group, _)| group);
        let namespace = object.namespace().unwrap_or_default();
        self.group == group
            && object.kind() == Some(self.kind.as_str())
            && self.name == object.name()
            && (namespace.is_empty() || self.namespace == namespace)
    }
}

/// The `Application` that manages `object`, by `tracking`: the annotation
/// (when the method uses it and it names the object itself), else the
/// instance label (only with the `label` method).
#[must_use]
pub fn tracked_app(object: &Object, tracking: &Tracking) -> Option<AppRef> {
    let annotations = object.pointer("/metadata/annotations");
    match tracking.method {
        TrackingMethod::Annotation | TrackingMethod::AnnotationAndLabel => {
            let value = annotations?.get(TRACKING_ID)?.as_str()?;
            let id = TrackingId::parse(value)?;
            id.names(object).then(|| tracking.app_of(&id.app))
        }
        TrackingMethod::Label => {
            let value = object
                .pointer("/metadata/labels")?
                .get(&tracking.label)?
                .as_str()
                .filter(|v| !v.is_empty())?;
            Some(tracking.app_of(value))
        }
    }
}

// -- Applications ----------------------------------------------------------------

/// `spec.syncPolicy` as far as b9s reads it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SyncPolicy {
    /// Automated sync is on (`spec.syncPolicy.automated` set, and its
    /// `enabled` not `false`).
    pub automated: bool,
    /// `automated.selfHeal`.
    pub self_heal: bool,
    /// `automated.prune`.
    pub prune: bool,
}

impl SyncPolicy {
    /// An app's policy.
    #[must_use]
    pub fn of(app: &Value) -> Self {
        let automated = app.pointer("/spec/syncPolicy/automated");
        let on = automated.is_some_and(|a| {
            !a.is_null() && a.get("enabled").and_then(Value::as_bool) != Some(false)
        });
        let flag = |key: &str| {
            on && automated
                .and_then(|a| a.get(key))
                .and_then(Value::as_bool)
                .unwrap_or(false)
        };
        Self {
            automated: on,
            self_heal: flag("selfHeal"),
            prune: flag("prune"),
        }
    }

    /// `auto · heal · prune` (`manual` without automated sync).
    #[must_use]
    pub fn markers(self) -> String {
        if !self.automated {
            return "manual".to_owned();
        }
        let mut out = vec!["auto"];
        if self.self_heal {
            out.push("heal");
        }
        if self.prune {
            out.push("prune");
        }
        out.join(" · ")
    }
}

/// One entry of `status.resources` (`ResourceStatus`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResourceStatus {
    /// Its group (empty: core).
    pub group: String,
    /// Its version.
    pub version: String,
    /// Its kind.
    pub kind: String,
    /// Its namespace (empty: cluster-scoped).
    pub namespace: String,
    /// Its name.
    pub name: String,
    /// `Synced`, `OutOfSync`, `Unknown`.
    pub status: String,
    /// Its health (`Healthy`, `Progressing`, `Degraded`, `Suspended`,
    /// `Missing`, `Unknown`; empty when Argo CD does not assess it).
    pub health: String,
    /// The health's message.
    pub health_message: String,
    /// A hook (`hook: true`).
    pub hook: bool,
    /// Pruning removes it: it is no longer in git (`requiresPruning`).
    pub requires_pruning: bool,
    /// Deleting it needs confirming (`requiresDeletionConfirmation`).
    pub requires_deletion_confirmation: bool,
    /// Its sync wave.
    pub sync_wave: i64,
}

impl ResourceStatus {
    /// `Deployment/web`, `shop/Deployment/web`.
    #[must_use]
    pub fn label(&self) -> String {
        if self.namespace.is_empty() {
            format!("{}/{}", self.kind, self.name)
        } else {
            format!("{}/{}/{}", self.namespace, self.kind, self.name)
        }
    }

    /// Whether it is out of sync.
    #[must_use]
    pub fn out_of_sync(&self) -> bool {
        self.status == "OutOfSync"
    }

    /// The key [`ManagedIndex`] finds it by.
    #[must_use]
    pub fn key(&self) -> ObjectKey {
        ObjectKey {
            group: self.group.clone(),
            kind: self.kind.clone(),
            namespace: self.namespace.clone(),
            name: self.name.clone(),
        }
    }
}

/// An app's `status.resources`, in order.
#[must_use]
pub fn resources(app: &Value) -> Vec<ResourceStatus> {
    items(app, "/status/resources")
        .iter()
        .map(|r| {
            let s = |key: &str| {
                r.get(key)
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned()
            };
            ResourceStatus {
                group: s("group"),
                version: s("version"),
                kind: s("kind"),
                namespace: s("namespace"),
                name: s("name"),
                status: s("status"),
                health: text(r, "/health/status").unwrap_or_default().to_owned(),
                health_message: text(r, "/health/message").unwrap_or_default().to_owned(),
                hook: r.get("hook").and_then(Value::as_bool).unwrap_or(false),
                requires_pruning: r
                    .get("requiresPruning")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                requires_deletion_confirmation: r
                    .get("requiresDeletionConfirmation")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                sync_wave: r.get("syncWave").and_then(Value::as_i64).unwrap_or(0),
            }
        })
        .collect()
}

/// One entry of `status.history` (`RevisionHistory`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HistoryEntry {
    /// Its id (what a rollback names).
    pub id: i64,
    /// The revision deployed (the first source's, for several sources).
    pub revision: String,
    /// Every source's revision (several sources).
    pub revisions: Vec<String>,
    /// When the sync finished.
    pub deployed_at: Option<Timestamp>,
    /// When it started.
    pub started_at: Option<Timestamp>,
    /// Who started it (`admin`; `automated` for auto-sync).
    pub initiated_by: String,
    /// Its source (`source`), as written.
    pub source: Option<Value>,
    /// Its sources (`sources`), as written.
    pub sources: Vec<Value>,
}

/// `initiatedBy` as one word: the username, else `automated`.
fn initiated_by(value: Option<&Value>) -> String {
    let Some(value) = value else {
        return String::new();
    };
    if let Some(user) = value
        .get("username")
        .and_then(Value::as_str)
        .filter(|u| !u.is_empty())
    {
        return user.to_owned();
    }
    if value.get("automated").and_then(Value::as_bool) == Some(true) {
        return "automated".to_owned();
    }
    String::new()
}

fn time(value: &Value, pointer: &str) -> Option<Timestamp> {
    text(value, pointer).and_then(|t| Timestamp::parse(t).ok())
}

/// An app's `status.history`, newest first.
#[must_use]
pub fn history(app: &Value) -> Vec<HistoryEntry> {
    let mut out: Vec<HistoryEntry> = items(app, "/status/history")
        .iter()
        .map(|h| {
            let revisions: Vec<String> = items(h, "/revisions")
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect();
            HistoryEntry {
                id: h.get("id").and_then(Value::as_i64).unwrap_or(0),
                revision: text(h, "/revision")
                    .map(str::to_owned)
                    .or_else(|| revisions.first().cloned())
                    .unwrap_or_default(),
                revisions,
                deployed_at: time(h, "/deployedAt"),
                started_at: time(h, "/deployStartedAt"),
                initiated_by: initiated_by(h.get("initiatedBy")),
                source: h.get("source").filter(|s| !s.is_null()).cloned(),
                sources: items(h, "/sources").to_vec(),
            }
        })
        .collect();
    out.sort_by_key(|h| std::cmp::Reverse(h.id));
    out
}

/// `status.operationState`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OperationState {
    /// `Running`, `Terminating`, `Failed`, `Error`, `Succeeded`.
    pub phase: String,
    /// What it says.
    pub message: String,
    /// When it started.
    pub started_at: Option<Timestamp>,
    /// When it finished.
    pub finished_at: Option<Timestamp>,
    /// Who started it.
    pub initiated_by: String,
    /// The revision it synced to (`syncResult.revision`, else the
    /// operation's).
    pub revision: String,
    /// Retries so far.
    pub retry_count: i64,
    /// Each object's result (`syncResult.resources`):
    /// `(label, status, message, hook phase)`.
    pub results: Vec<SyncResult>,
}

/// One object's result in the last sync (`ResourceResult`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncResult {
    /// `shop/Deployment/web`.
    pub label: String,
    /// `Synced`, `SyncFailed`, `Pruned`, `PruneSkipped`.
    pub status: String,
    /// What it says.
    pub message: String,
    /// A hook's phase (`Running`, `Succeeded`, …). Argo CD records one for
    /// plain resources too, so it means something only with a `hook_type`.
    pub hook_phase: String,
    /// The hook's type (`PreSync`, `PostSync`, …; empty: not a hook).
    pub hook_type: String,
    /// `PreSync`, `Sync`, `PostSync`, `SyncFail`.
    pub sync_phase: String,
}

impl OperationState {
    /// An app's, when it has one.
    #[must_use]
    pub fn of(app: &Value) -> Option<Self> {
        let state = app.pointer("/status/operationState")?;
        if state.is_null() {
            return None;
        }
        let results = items(state, "/syncResult/resources")
            .iter()
            .map(|r| {
                let s = |key: &str| r.get(key).and_then(Value::as_str).unwrap_or_default();
                let namespace = s("namespace");
                SyncResult {
                    label: if namespace.is_empty() {
                        format!("{}/{}", s("kind"), s("name"))
                    } else {
                        format!("{namespace}/{}/{}", s("kind"), s("name"))
                    },
                    status: s("status").to_owned(),
                    message: s("message").to_owned(),
                    hook_phase: s("hookPhase").to_owned(),
                    hook_type: s("hookType").to_owned(),
                    sync_phase: s("syncPhase").to_owned(),
                }
            })
            .collect();
        Some(Self {
            phase: text(state, "/phase").unwrap_or_default().to_owned(),
            message: text(state, "/message").unwrap_or_default().to_owned(),
            started_at: time(state, "/startedAt"),
            finished_at: time(state, "/finishedAt"),
            initiated_by: initiated_by(state.pointer("/operation/initiatedBy")),
            revision: text(state, "/syncResult/revision")
                .or_else(|| text(state, "/operation/sync/revision"))
                .unwrap_or_default()
                .to_owned(),
            retry_count: state.get("retryCount").and_then(Value::as_i64).unwrap_or(0),
            results,
        })
    }

    /// Whether it is still going (`Running` or `Terminating`):
    /// `OperationPhase.Completed` is false.
    #[must_use]
    pub fn running(&self) -> bool {
        matches!(self.phase.as_str(), "Running" | "Terminating")
    }

    /// Whether it failed (`Failed` or `Error`).
    #[must_use]
    pub fn failed(&self) -> bool {
        matches!(self.phase.as_str(), "Failed" | "Error")
    }
}

/// Whether an operation is running or asked for.
///
/// `operation` is set (the
/// controller has not taken it yet) or `status.operationState` is
/// `Running`/`Terminating`. Argo CD refuses another then
/// (`argo.SetAppOperation`: "another operation is already in progress").
#[must_use]
pub fn operation_in_progress(app: &Value) -> bool {
    app.get("operation").is_some_and(|o| !o.is_null())
        || OperationState::of(app).is_some_and(|s| s.running())
}

/// A revision as a table shows it: a git sha cut to 7, a chart version or
/// branch as written.
#[must_use]
pub fn short_revision(revision: &str) -> String {
    let hex = revision.len() >= 12 && revision.chars().all(|c| c.is_ascii_hexdigit());
    if hex {
        revision[..7].to_owned()
    } else {
        revision.to_owned()
    }
}

/// An `Application` at a glance.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppSummary {
    /// The app.
    pub app: AppRef,
    /// `spec.project`.
    pub project: String,
    /// `status.sync.status`: `Synced`, `OutOfSync`, `Unknown`.
    pub sync: String,
    /// `status.health.status`.
    pub health: String,
    /// `status.health.message` (older Argo CD).
    pub health_message: String,
    /// The synced revision (`status.sync.revision`, else the first of
    /// `revisions`), short.
    pub revision: String,
    /// The chart, for a Helm source (`chart`): the revision is its version.
    pub chart: Option<String>,
    /// When it last synced (the newest history entry, else the operation's
    /// finish).
    pub last_sync: Option<Timestamp>,
    /// Its sync policy.
    pub policy: SyncPolicy,
    /// `spec.destination.namespace`.
    pub destination_namespace: String,
    /// `spec.destination.server`, else `name`.
    pub destination: String,
    /// Managed objects out of sync.
    pub out_of_sync: usize,
    /// Managed objects in all.
    pub resources: usize,
    /// The operation, when there is one.
    pub operation: Option<OperationState>,
    /// `operation` is set: a sync asked for, not yet taken.
    pub requested: bool,
    /// Conditions: `(type, message)`.
    pub conditions: Vec<(String, String)>,
    /// `status.reconciledAt`.
    pub reconciled_at: Option<Timestamp>,
}

impl AppSummary {
    /// An app's summary.
    #[must_use]
    pub fn of(object: &Object) -> Self {
        let app = object.value();
        let resources = resources(app);
        let revisions: Vec<&str> = items(app, "/status/sync/revisions")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        let revision = text(app, "/status/sync/revision")
            .or_else(|| revisions.first().copied())
            .unwrap_or_default();
        let chart = text(app, "/spec/source/chart")
            .or_else(|| {
                items(app, "/spec/sources")
                    .first()
                    .and_then(|s| text(s, "/chart"))
            })
            .map(str::to_owned);
        let operation = OperationState::of(app);
        let last_sync = history(app)
            .first()
            .and_then(|h| h.deployed_at)
            .or_else(|| operation.as_ref().and_then(|o| o.finished_at));
        Self {
            app: AppRef::of(object),
            project: text(app, "/spec/project").unwrap_or("default").to_owned(),
            sync: text(app, "/status/sync/status")
                .unwrap_or("Unknown")
                .to_owned(),
            health: text(app, "/status/health/status")
                .unwrap_or("Unknown")
                .to_owned(),
            health_message: text(app, "/status/health/message")
                .unwrap_or_default()
                .to_owned(),
            revision: short_revision(revision),
            chart,
            last_sync,
            policy: SyncPolicy::of(app),
            destination_namespace: text(app, "/spec/destination/namespace")
                .unwrap_or_default()
                .to_owned(),
            destination: text(app, "/spec/destination/server")
                .or_else(|| text(app, "/spec/destination/name"))
                .unwrap_or_default()
                .to_owned(),
            out_of_sync: resources.iter().filter(|r| r.out_of_sync()).count(),
            resources: resources.len(),
            operation,
            requested: app.get("operation").is_some_and(|o| !o.is_null()),
            conditions: items(app, "/status/conditions")
                .iter()
                .map(|c| {
                    (
                        text(c, "/type").unwrap_or_default().to_owned(),
                        text(c, "/message").unwrap_or_default().replace('\n', " "),
                    )
                })
                .collect(),
            reconciled_at: time(app, "/status/reconciledAt"),
        }
    }

    /// Whether its condition list holds an error (`*Error`, or `*Warning`
    /// when `warnings`).
    #[must_use]
    pub fn condition_errors(&self) -> Vec<&(String, String)> {
        self.conditions
            .iter()
            .filter(|(t, _)| t.ends_with("Error"))
            .collect()
    }
}

/// The sources an app (or a history entry) names, one line each:
/// `repo · path @ revision`, `repo · chart @ version`.
#[must_use]
pub fn source_lines(app: &Value) -> Vec<String> {
    let mut sources: Vec<&Value> = items(app, "/spec/sources").iter().collect();
    if sources.is_empty()
        && let Some(source) = app.pointer("/spec/source").filter(|s| !s.is_null())
    {
        sources.push(source);
    }
    sources.into_iter().map(source_line).collect()
}

/// One source as a line.
#[must_use]
pub fn source_line(source: &Value) -> String {
    let repo = text(source, "/repoURL").unwrap_or("?");
    let what = text(source, "/chart")
        .map(|c| format!("chart {c}"))
        .or_else(|| text(source, "/path").map(str::to_owned))
        .unwrap_or_else(|| ".".to_owned());
    let at = text(source, "/targetRevision").unwrap_or("HEAD");
    let mut line = format!("{repo} · {what} @ {at}");
    if let Some(reference) = text(source, "/ref") {
        let _ = write!(line, " (ref {reference})");
    }
    line
}

// -- Managed objects -------------------------------------------------------------

/// What identifies an object in `status.resources`.
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ObjectKey {
    /// Its group (empty: core).
    pub group: String,
    /// Its kind.
    pub kind: String,
    /// Its namespace (empty: cluster-scoped).
    pub namespace: String,
    /// Its name.
    pub name: String,
}

impl ObjectKey {
    /// An object's key.
    #[must_use]
    pub fn of(object: &Object) -> Self {
        let group = object
            .api_version()
            .and_then(|v| v.rsplit_once('/'))
            .map_or("", |(group, _)| group);
        Self {
            group: group.to_owned(),
            kind: object.kind().unwrap_or_default().to_owned(),
            namespace: object.namespace().unwrap_or_default().to_owned(),
            name: object.name().to_owned(),
        }
    }
}

/// What b9s knows of one `Application` for the objects it manages.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppInfo {
    /// Its policy.
    pub policy: SyncPolicy,
    /// Its sync status.
    pub sync: String,
}

/// An object's management by an app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Managed {
    /// The app.
    pub app: AppRef,
    /// Its `status.resources` entry, when it has one.
    pub entry: Option<ResourceStatus>,
    /// The app's policy (`None`: the app is not listed).
    pub policy: Option<SyncPolicy>,
}

impl Managed {
    /// `web · Synced` (`web · ?` without an entry).
    #[must_use]
    pub fn cell(&self, home: &str) -> String {
        let status = self.entry.as_ref().map_or("?", |e| {
            if e.status.is_empty() {
                "?"
            } else {
                e.status.as_str()
            }
        });
        format!("{} · {status}", self.app.label(home))
    }
}

/// Every listed `Application`'s managed objects, and how each app tracks
/// them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ManagedIndex {
    /// How objects are tracked.
    pub tracking: Tracking,
    /// Apps by reference.
    pub apps: BTreeMap<AppRef, AppInfo>,
    /// `status.resources` entries by object, with their app.
    pub entries: BTreeMap<ObjectKey, Vec<(AppRef, ResourceStatus)>>,
}

impl ManagedIndex {
    /// The index of `apps` (Application objects) under `tracking`.
    #[must_use]
    pub fn new(apps: &[Object], tracking: Tracking) -> Self {
        let mut index = Self {
            tracking,
            ..Self::default()
        };
        for app in apps {
            let reference = AppRef::of(app);
            index.apps.insert(
                reference.clone(),
                AppInfo {
                    policy: SyncPolicy::of(app.value()),
                    sync: text(app.value(), "/status/sync/status")
                        .unwrap_or("Unknown")
                        .to_owned(),
                },
            );
            for entry in resources(app.value()) {
                index
                    .entries
                    .entry(entry.key())
                    .or_default()
                    .push((reference.clone(), entry));
            }
        }
        index
    }

    /// Whether it knows no app.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.apps.is_empty()
    }

    /// The app managing `object` (by tracking), with its entry.
    #[must_use]
    pub fn managed(&self, object: &Object) -> Option<Managed> {
        let app = tracked_app(object, &self.tracking)?;
        let key = ObjectKey::of(object);
        // With the label method a copied label (a Pod's, from its template)
        // names an app too: only objects the app lists count.
        let entry = self
            .entries
            .get(&key)
            .and_then(|e| e.iter().find(|(a, _)| *a == app))
            .map(|(_, e)| e.clone());
        if self.tracking.method == TrackingMethod::Label && entry.is_none() {
            return None;
        }
        Some(Managed {
            policy: self.apps.get(&app).map(|i| i.policy),
            app,
            entry,
        })
    }
}

/// What a write to a managed object should warn.
///
/// Automated sync with self-heal reverts it; otherwise the app shows `OutOfSync` until git
/// matches; a delete without automated prune is recreated by the next sync.
#[must_use]
pub fn write_warning(app: &str, policy: Option<SyncPolicy>, delete: bool) -> String {
    let policy = policy.unwrap_or_default();
    if policy.automated && policy.self_heal {
        return format!(
            "Managed by Argo CD app `{app}`: automated sync with selfHeal will revert this"
        );
    }
    if delete && !(policy.automated && policy.prune) {
        let when = if policy.automated {
            "on its next automated sync"
        } else {
            "on the next sync"
        };
        return format!("Managed by Argo CD app `{app}`: Argo CD will recreate it {when}");
    }
    format!("Managed by Argo CD app `{app}`: the app will show OutOfSync until git matches")
}

// -- Writes ----------------------------------------------------------------------

/// The merge patch `argo.RefreshApp` sends (`util/argo/argo.go`): the
/// refresh annotation and its timestamp (RFC 3339 with nanoseconds).
#[must_use]
pub fn refresh_patch(hard: bool, now: &str) -> Value {
    json!({"metadata": {"annotations": {
        REFRESH: if hard { "hard" } else { "normal" },
        REFRESH_TIMESTAMP: now,
    }}})
}

/// The annotation stamping when a refresh was asked for.
pub const REFRESH_TIMESTAMP: &str = "argocd.argoproj.io/refresh-timestamp";

/// A sync's options, as `argocd app sync` takes them.
#[allow(clippy::struct_excessive_bools)] // the CLI's flags, one each
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncOptions {
    /// `--prune`.
    pub prune: bool,
    /// `--dry-run` (Argo CD's own: nothing is applied).
    pub dry_run: bool,
    /// `--revision` (`None`: the app's target revision, which the
    /// controller resolves).
    pub revision: Option<String>,
    /// `--strategy apply`: apply only, without running hooks.
    pub apply_only: bool,
    /// `--force`: replace what cannot be patched.
    pub force: bool,
    /// `--resource`: only these.
    pub resources: Vec<ObjectKey>,
}

impl SyncOptions {
    /// `prune · dry run · apply only · force · revision x · 2 resources`.
    #[must_use]
    pub fn describe(&self) -> String {
        let on = |b: bool| if b { "on" } else { "off" };
        let mut out = format!(
            "prune: {} · dry run: {} · apply only: {} · force: {}",
            on(self.prune),
            on(self.dry_run),
            on(self.apply_only),
            on(self.force)
        );
        let _ = write!(
            out,
            " · revision: {}",
            self.revision.as_deref().unwrap_or("the target revision")
        );
        if !self.resources.is_empty() {
            let n = self.resources.len();
            let _ = write!(
                out,
                " · {n} selected resource{}",
                if n == 1 { "" } else { "s" }
            );
        }
        out
    }
}

/// Who b9s says started an operation (`initiatedBy.username`).
pub const INITIATED_BY: &str = "b9s";

/// Why an operation cannot be asked of `app` (`argo.SetAppOperation`
/// refuses while `operation` is set; the API server refuses a deleting
/// app).
fn operation_refusal(app: &Value) -> Option<&'static str> {
    if app
        .pointer("/metadata/deletionTimestamp")
        .is_some_and(|t| !t.is_null())
    {
        return Some("application is deleting");
    }
    operation_in_progress(app).then_some("another operation is already in progress")
}

/// `app` with `operation` set and `status.operationState` cleared, as
/// `argo.SetAppOperation` updates it (an Update at the version read, so a
/// change since is refused).
fn with_operation(app: &Value, operation: Value) -> Value {
    let mut out = app.clone();
    if let Some(map) = out.as_object_mut() {
        map.insert("operation".to_owned(), operation);
        if let Some(status) = map.get_mut("status").and_then(Value::as_object_mut) {
            status.insert("operationState".to_owned(), Value::Null);
        }
    }
    if let Some(meta) = out.get_mut("metadata").and_then(Value::as_object_mut) {
        meta.remove("managedFields");
    }
    out
}

/// The `operation` `Sync` builds (`server/application/application.go`).
///
/// The app's source(s), the revision asked for, prune, dry run, the
/// strategy (only when apply-only or force is asked, as the CLI sends it),
/// the resources, the app's sync options and retry.
#[must_use]
pub fn sync_operation(app: &Value, options: &SyncOptions, username: &str) -> Value {
    let mut sync = Map::new();
    let sources = items(app, "/spec/sources");
    if sources.is_empty() {
        if let Some(source) = app.pointer("/spec/source").filter(|s| !s.is_null()) {
            sync.insert("source".to_owned(), source.clone());
        }
    } else {
        sync.insert("sources".to_owned(), Value::Array(sources.to_vec()));
    }
    if let Some(revision) = options.revision.as_ref().filter(|r| !r.is_empty()) {
        sync.insert("revision".to_owned(), json!(revision));
    }
    if options.prune {
        sync.insert("prune".to_owned(), json!(true));
    }
    if options.dry_run {
        sync.insert("dryRun".to_owned(), json!(true));
    }
    if options.apply_only || options.force {
        let which = if options.apply_only { "apply" } else { "hook" };
        sync.insert(
            "syncStrategy".to_owned(),
            json!({ which: {"force": options.force} }),
        );
    }
    if !options.resources.is_empty() {
        sync.insert(
            "resources".to_owned(),
            Value::Array(
                options
                    .resources
                    .iter()
                    .map(|r| {
                        let mut entry = json!({"group": r.group, "kind": r.kind, "name": r.name});
                        if !r.namespace.is_empty() {
                            entry["namespace"] = json!(r.namespace);
                        }
                        entry
                    })
                    .collect(),
            ),
        );
    }
    let sync_options = items(app, "/spec/syncPolicy/syncOptions");
    if !sync_options.is_empty() {
        sync.insert(
            "syncOptions".to_owned(),
            Value::Array(sync_options.to_vec()),
        );
    }
    let mut operation = json!({
        "sync": Value::Object(sync),
        "initiatedBy": {"username": username},
    });
    if let Some(retry) = app
        .pointer("/spec/syncPolicy/retry")
        .filter(|r| !r.is_null())
    {
        operation["retry"] = retry.clone();
    }
    operation
}

/// The app to store for a sync (an Update at the version read).
///
/// # Errors
///
/// Why Argo CD would refuse it: deleting, another operation in progress,
/// or a revision other than the target while automated sync is on
/// ("Cannot sync to …: auto-sync currently set to …").
pub fn sync_request(app: &Value, options: &SyncOptions, username: &str) -> Result<Value, String> {
    if let Some(why) = operation_refusal(app) {
        return Err(why.to_owned());
    }
    let target = text(app, "/spec/source/targetRevision").unwrap_or("HEAD");
    if let Some(revision) = options.revision.as_deref().filter(|r| !r.is_empty())
        && SyncPolicy::of(app).automated
        && !options.dry_run
        && revision != target
    {
        return Err(format!(
            "Cannot sync to {revision}: auto-sync currently set to {target}"
        ));
    }
    Ok(with_operation(app, sync_operation(app, options, username)))
}

/// The history entry a rollback to `id` goes back to.
///
/// # Errors
///
/// Why Argo CD refuses (`Rollback`): automated sync is on ("rollback
/// cannot be initiated when auto-sync is enabled"), the app is deleting
/// or has an operation, no entry has the id, or the entry names no source.
pub fn rollback_entry(app: &Value, id: i64) -> Result<HistoryEntry, String> {
    if SyncPolicy::of(app).automated {
        return Err("rollback cannot be initiated when auto-sync is enabled".to_owned());
    }
    if let Some(why) = operation_refusal(app) {
        return Err(why.to_owned());
    }
    let name = text(app, "/metadata/name").unwrap_or_default();
    let entry = history(app)
        .into_iter()
        .find(|h| h.id == id)
        .ok_or_else(|| format!("application {name} does not have deployment with id {id}"))?;
    if entry.source.is_none() && entry.sources.is_empty() {
        return Err(
            "cannot rollback to revision deployed with Argo CD v0.11 or lower. sync to revision instead."
                .to_owned(),
        );
    }
    Ok(entry)
}

/// The `operation` `Rollback` builds: a sync to the entry's revision(s)
/// and source(s), with the app's sync options and the apply strategy.
#[must_use]
pub fn rollback_operation(
    app: &Value,
    entry: &HistoryEntry,
    prune: bool,
    dry_run: bool,
    username: &str,
) -> Value {
    let mut sync = Map::new();
    if !entry.revision.is_empty() {
        sync.insert("revision".to_owned(), json!(entry.revision));
    }
    if !entry.revisions.is_empty() {
        sync.insert("revisions".to_owned(), json!(entry.revisions));
    }
    if let Some(source) = &entry.source {
        sync.insert("source".to_owned(), source.clone());
    }
    if !entry.sources.is_empty() {
        sync.insert("sources".to_owned(), Value::Array(entry.sources.clone()));
    }
    if prune {
        sync.insert("prune".to_owned(), json!(true));
    }
    if dry_run {
        sync.insert("dryRun".to_owned(), json!(true));
    }
    let sync_options = items(app, "/spec/syncPolicy/syncOptions");
    if !sync_options.is_empty() {
        sync.insert(
            "syncOptions".to_owned(),
            Value::Array(sync_options.to_vec()),
        );
    }
    sync.insert("syncStrategy".to_owned(), json!({"apply": {}}));
    json!({
        "sync": Value::Object(sync),
        "initiatedBy": {"username": username},
    })
}

/// The app to store for a rollback to `id`.
///
/// # Errors
///
/// As [`rollback_entry`].
pub fn rollback_request(
    app: &Value,
    id: i64,
    prune: bool,
    dry_run: bool,
    username: &str,
) -> Result<Value, String> {
    let entry = rollback_entry(app, id)?;
    Ok(with_operation(
        app,
        rollback_operation(app, &entry, prune, dry_run, username),
    ))
}

/// A change to `spec.syncPolicy`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolicyChange {
    /// Automated sync on or off.
    Automated(bool),
    /// Self-heal on or off.
    SelfHeal(bool),
    /// Automated prune on or off.
    Prune(bool),
}

impl PolicyChange {
    /// `auto-sync on`, `self-heal off`.
    #[must_use]
    pub fn describe(self) -> String {
        let (what, on) = match self {
            Self::Automated(on) => ("auto-sync", on),
            Self::SelfHeal(on) => ("self-heal", on),
            Self::Prune(on) => ("auto-prune", on),
        };
        format!("{what} {}", if on { "on" } else { "off" })
    }
}

/// The merge patch of `spec.syncPolicy` that has the effect `argocd app
/// set` has (`cmd/util/app.go`).
///
/// `--sync-policy none` removes `automated`;
/// `--sync-policy automated` sets it to `{}` (its flags reset);
/// `--self-heal`/`--auto-prune` set the flag, creating `automated` with
/// `enabled: false` when there is none (so they never turn sync on by
/// themselves).
#[must_use]
pub fn sync_policy_patch(app: &Value, change: PolicyChange) -> Value {
    let present = app
        .pointer("/spec/syncPolicy/automated")
        .is_some_and(|a| !a.is_null());
    let flag = |key: &str, on: bool| {
        if present {
            json!({"spec": {"syncPolicy": {"automated": { key: on }}}})
        } else {
            json!({"spec": {"syncPolicy": {"automated": {"enabled": false, key: on}}}})
        }
    };
    match change {
        PolicyChange::Automated(false) => json!({"spec": {"syncPolicy": {"automated": null}}}),
        PolicyChange::Automated(true) => json!({"spec": {"syncPolicy": {"automated":
            {"enabled": null, "prune": null, "selfHeal": null, "allowEmpty": null}}}}),
        PolicyChange::SelfHeal(on) => flag("selfHeal", on),
        PolicyChange::Prune(on) => flag("prune", on),
    }
}

/// The JSON patch that terminates the running operation.
///
/// As `TerminateOperation` does with an Update (`status.operationState.phase`
/// set to `Terminating`; the CRD has no status subresource, so the object
/// itself carries it). The `test` refuses it if the phase moved on.
///
/// # Errors
///
/// "Unable to terminate operation. No operation is in progress" when
/// there is none.
pub fn terminate_patch(app: &Value) -> Result<Value, String> {
    let state = OperationState::of(app);
    let requested = app.get("operation").is_some_and(|o| !o.is_null());
    match state {
        Some(state) if requested && state.phase == "Running" => Ok(json!([
            {"op": "test", "path": "/status/operationState/phase", "value": "Running"},
            {"op": "replace", "path": "/status/operationState/phase", "value": "Terminating"},
        ])),
        _ => Err("Unable to terminate operation. No operation is in progress".to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(value: Value) -> Object {
        Object(value)
    }

    #[test]
    fn tracking_ids_parse_and_must_name_the_object() {
        let id = TrackingId::parse("web:apps/Deployment:shop/web").unwrap();
        assert_eq!(id.app, "web");
        assert_eq!(
            (id.group.as_str(), id.kind.as_str()),
            ("apps", "Deployment")
        );
        assert_eq!((id.namespace.as_str(), id.name.as_str()), ("shop", "web"));
        let core = TrackingId::parse("team_web:/ConfigMap:shop/web-config").unwrap();
        assert_eq!(core.group, "");
        let cluster = TrackingId::parse("web:rbac.authorization.k8s.io/ClusterRole:/web").unwrap();
        assert_eq!(cluster.namespace, "");
        for bad in [
            "web",
            "web:apps/Deployment",
            "web:Deployment:shop/web",
            ":apps/D:ns/n",
        ] {
            assert!(TrackingId::parse(bad).is_none(), "{bad}");
        }
        let deploy = Object(json!({"apiVersion": "apps/v1", "kind": "Deployment",
            "metadata": {"name": "web", "namespace": "shop",
                "annotations": {TRACKING_ID: "web:apps/Deployment:shop/web"}}}));
        let tracking = Tracking::default();
        assert_eq!(
            tracked_app(&deploy, &tracking),
            Some(AppRef {
                namespace: "argocd".to_owned(),
                name: "web".to_owned()
            })
        );
        // Copied onto a pod from the template: not the pod's own.
        let pod = Object(json!({"apiVersion": "v1", "kind": "Pod",
            "metadata": {"name": "web-1", "namespace": "shop",
                "annotations": {TRACKING_ID: "web:apps/Deployment:shop/web"}}}));
        assert_eq!(tracked_app(&pod, &tracking), None);
        // An app in another namespace.
        let other = Tracking::default().app_of("team-a_web");
        assert_eq!(
            other,
            AppRef {
                namespace: "team-a".to_owned(),
                name: "web".to_owned()
            }
        );
        assert_eq!(other.label("argocd"), "team-a/web");
    }

    #[test]
    fn the_label_method_reads_the_instance_label() {
        let data =
            json!({TRACKING_METHOD_KEY: "label", INSTANCE_LABEL_KEY: "argocd.example.com/app"});
        let tracking = Tracking::from_config(Some(&data), "argocd");
        assert_eq!(tracking.method, TrackingMethod::Label);
        let deploy = Object(json!({"apiVersion": "apps/v1", "kind": "Deployment",
            "metadata": {"name": "web", "namespace": "shop",
                "labels": {"argocd.example.com/app": "web"}}}));
        assert_eq!(tracked_app(&deploy, &tracking).unwrap().name, "web");
        assert_eq!(
            Tracking::from_config(None, "argocd").method,
            TrackingMethod::Annotation
        );
    }

    fn shop_app() -> Object {
        app(json!({
            "apiVersion": "argoproj.io/v1alpha1", "kind": "Application",
            "metadata": {"name": "web", "namespace": "argocd"},
            "spec": {"project": "shop", "destination": {"server": "https://kubernetes.default.svc", "namespace": "shop"},
                "source": {"repoURL": "https://git.example.com/shop.git", "path": "web", "targetRevision": "main"},
                "syncPolicy": {"automated": {"prune": false, "selfHeal": true}}},
            "status": {
                "sync": {"status": "OutOfSync", "revision": "0123456789abcdef0123456789abcdef01234567"},
                "health": {"status": "Healthy"},
                "resources": [
                    {"group": "apps", "version": "v1", "kind": "Deployment", "namespace": "shop", "name": "web", "status": "OutOfSync", "health": {"status": "Healthy"}},
                    {"version": "v1", "kind": "Service", "namespace": "shop", "name": "web", "status": "Synced", "health": {"status": "Healthy"}},
                    {"version": "v1", "kind": "ConfigMap", "namespace": "shop", "name": "old", "status": "OutOfSync", "requiresPruning": true}
                ],
                "history": [
                    {"id": 1, "revision": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "deployedAt": "2026-12-01T10:00:00Z", "initiatedBy": {"automated": true}, "source": {"repoURL": "https://git.example.com/shop.git", "path": "web", "targetRevision": "main"}},
                    {"id": 2, "revision": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb", "deployedAt": "2026-12-02T10:00:00Z", "initiatedBy": {"username": "admin"}, "source": {"repoURL": "https://git.example.com/shop.git", "path": "web", "targetRevision": "main"}}
                ],
                "operationState": {"phase": "Succeeded", "message": "successfully synced (all tasks run)",
                    "startedAt": "2026-12-02T09:59:50Z", "finishedAt": "2026-12-02T10:00:00Z",
                    "operation": {"sync": {"revision": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"}, "initiatedBy": {"username": "admin"}},
                    "syncResult": {"revision": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb", "resources": [
                        {"group": "apps", "kind": "Deployment", "namespace": "shop", "name": "web", "status": "Synced", "message": "deployment.apps/web configured", "syncPhase": "Sync"}
                    ]}}
            }
        }))
    }

    #[test]
    fn applications_summarise() {
        let summary = AppSummary::of(&shop_app());
        assert_eq!(summary.sync, "OutOfSync");
        assert_eq!(summary.health, "Healthy");
        assert_eq!(summary.revision, "0123456");
        assert_eq!(summary.out_of_sync, 2);
        assert_eq!(summary.resources, 3);
        assert!(summary.policy.automated && summary.policy.self_heal && !summary.policy.prune);
        assert_eq!(summary.policy.markers(), "auto · heal");
        assert_eq!(summary.destination_namespace, "shop");
        assert_eq!(
            summary.last_sync,
            Some(Timestamp::parse("2026-12-02T10:00:00Z").unwrap())
        );
        let history = history(shop_app().value());
        assert_eq!(history.iter().map(|h| h.id).collect::<Vec<_>>(), [2, 1]);
        assert_eq!(history[1].initiated_by, "automated");
        let state = summary.operation.unwrap();
        assert!(!state.running());
        assert_eq!(state.results.len(), 1);
        assert_eq!(
            source_lines(shop_app().value()),
            ["https://git.example.com/shop.git · web @ main"]
        );
    }

    #[test]
    fn the_index_finds_managed_objects_and_their_status() {
        let index = ManagedIndex::new(&[shop_app()], Tracking::default());
        let deploy = Object(json!({"apiVersion": "apps/v1", "kind": "Deployment",
            "metadata": {"name": "web", "namespace": "shop",
                "annotations": {TRACKING_ID: "web:apps/Deployment:shop/web"}}}));
        let managed = index.managed(&deploy).unwrap();
        assert_eq!(managed.cell("argocd"), "web · OutOfSync");
        assert_eq!(managed.policy.map(|p| p.self_heal), Some(true));
        let plain = Object(json!({"apiVersion": "apps/v1", "kind": "Deployment",
            "metadata": {"name": "api", "namespace": "shop"}}));
        assert!(index.managed(&plain).is_none());
    }

    #[test]
    fn warnings_follow_the_policy() {
        let heal = SyncPolicy {
            automated: true,
            self_heal: true,
            prune: false,
        };
        assert!(write_warning("web", Some(heal), false).contains("selfHeal will revert this"));
        let manual = SyncPolicy::default();
        assert!(write_warning("web", Some(manual), false).contains("OutOfSync until git matches"));
        assert!(write_warning("web", Some(manual), true).contains("recreate it on the next sync"));
        let prune = SyncPolicy {
            automated: true,
            self_heal: false,
            prune: true,
        };
        assert!(write_warning("web", Some(prune), true).contains("OutOfSync"));
    }

    #[test]
    fn payloads_match_argo_cds() {
        assert_eq!(
            refresh_patch(true, "2026-12-14T10:00:00.5Z"),
            json!({"metadata": {"annotations": {"argocd.argoproj.io/refresh": "hard",
                "argocd.argoproj.io/refresh-timestamp": "2026-12-14T10:00:00.5Z"}}})
        );
        let options = SyncOptions {
            prune: true,
            revision: Some("main".to_owned()),
            resources: vec![ObjectKey {
                group: "apps".to_owned(),
                kind: "Deployment".to_owned(),
                namespace: "shop".to_owned(),
                name: "web".to_owned(),
            }],
            ..SyncOptions::default()
        };
        let app = shop_app();
        assert_eq!(
            sync_operation(app.value(), &options, "b9s"),
            json!({"sync": {"source": {"repoURL": "https://git.example.com/shop.git", "path": "web", "targetRevision": "main"},
                "revision": "main", "prune": true,
                "resources": [{"group": "apps", "kind": "Deployment", "name": "web", "namespace": "shop"}]},
                "initiatedBy": {"username": "b9s"}})
        );
        let stored = sync_request(app.value(), &options, "b9s").unwrap();
        assert!(stored["status"]["operationState"].is_null());
        assert_eq!(stored["operation"]["sync"]["prune"], json!(true));
        let other = SyncOptions {
            revision: Some("v2".to_owned()),
            ..SyncOptions::default()
        };
        assert_eq!(
            sync_request(app.value(), &other, "b9s").unwrap_err(),
            "Cannot sync to v2: auto-sync currently set to main"
        );
        let mut busy = app.value().clone();
        busy["operation"] = json!({"sync": {}});
        assert_eq!(
            sync_request(&busy, &SyncOptions::default(), "b9s").unwrap_err(),
            "another operation is already in progress"
        );
        busy["status"]["operationState"]["phase"] = json!("Running");
        assert_eq!(
            terminate_patch(&busy).unwrap()[1]["value"],
            json!("Terminating")
        );
        assert!(terminate_patch(app.value()).is_err());
        assert_eq!(
            rollback_entry(app.value(), 1).unwrap_err(),
            "rollback cannot be initiated when auto-sync is enabled"
        );
        assert_eq!(
            sync_policy_patch(app.value(), PolicyChange::Automated(false)),
            json!({"spec": {"syncPolicy": {"automated": null}}})
        );
        assert_eq!(
            sync_policy_patch(app.value(), PolicyChange::Prune(true)),
            json!({"spec": {"syncPolicy": {"automated": {"prune": true}}}})
        );
        let mut manual = app.value().clone();
        manual["spec"]["syncPolicy"] = json!(null);
        assert_eq!(
            sync_policy_patch(&manual, PolicyChange::SelfHeal(true)),
            json!({"spec": {"syncPolicy": {"automated": {"enabled": false, "selfHeal": true}}}})
        );
        let entry = rollback_entry(&manual, 1).unwrap();
        let op = rollback_operation(&manual, &entry, false, false, "b9s");
        assert_eq!(
            op["sync"]["revision"],
            json!("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
        );
        assert_eq!(op["sync"]["syncStrategy"], json!({"apply": {}}));
        assert_eq!(
            rollback_entry(&manual, 9).unwrap_err(),
            "application web does not have deployment with id 9"
        );
    }
}
