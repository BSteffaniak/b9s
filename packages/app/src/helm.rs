//! Helm releases: the `:helm` table, a release's detail, uninstall and
//! rollback.
//!
//! The table is a synthetic kind ([`crate::synthetic`]): a reflector on
//! Helm's storage Secrets (and `ConfigMaps`) by label (`owner=helm`), as
//! metadata only, grouped by release ([`helm::summaries`]). Listing never
//! reads a release's contents, so the Chart and App Version columns fill in
//! for releases whose detail was opened this session (those two fields are
//! kept; nothing else is).
//!
//! A release's detail decodes every revision it has
//! ([`helm::decode_storage`]) when it is opened, into memory only: values
//! and manifests can hold secrets, so they are never written to disk or the
//! session, never logged ([`ReleaseDetail`]'s `Debug` names the release and
//! nothing else), and dropped when the selection moves. Its tabs: Summary
//! (status, chart, notes), History (every revision), Values (the user's;
//! `alt+v` the computed ones), Manifest, and Diff between two revisions'
//! manifests or values.
//!
//! Writes go through [`crate::actions`] like every other:
//!
//! * Uninstall deletes the objects the latest revision's manifest lists
//!   (except those annotated `helm.sh/resource-policy: keep`), then the
//!   release's storage objects, as `helm uninstall` does. Every delete is
//!   dry-run first and listed.
//! * Rollback follows Helm's own bookkeeping (`action/rollback.go`): it
//!   records revision `latest + 1` as a copy of the chosen revision
//!   (`pending-rollback`, `Rollback to N`), applies that revision's
//!   manifest by server-side apply (as `b9s`, taking fields other managers
//!   hold, as Helm's update does), deletes what the current revision has
//!   and the chosen one does not, then marks every deployed revision
//!   `superseded` and the new one `deployed` (on failure: the current one
//!   `superseded`, the new one `failed`). The dry run shows each object's
//!   diff. Hooks are not run (as `helm rollback --no-hooks`).

use std::collections::BTreeSet;

use b9s_kube::Client;
use b9s_kube::apply::{Planned, documents};
use b9s_kube::models::helm::{self, Driver, Release};
use b9s_kube::models::{ApiResource, Object, Table, TableColumn, TableRow, Timestamp};
use b9s_theme::Tone;
use bmux_tui_components::uniform_list::UniformListState;
use bmux_tui_runtime::{Command, CommandKey, Update};
use serde_json::{Value, json};

use crate::actions::{AppAction, refusal};
use crate::describe::Line as DLine;
use crate::keymap::Action;
use crate::msg::Msg;
use crate::source::GraphKind;
use crate::state::{App, DetailTab, Loadable, Modal};
use crate::writes::{
    self, Checked, KubeApi, LineTone, Outcome, PARALLEL, PreviewLine, Target, Write, WriteKind,
};

/// The release fetch's command key.
const RELEASE_FETCH: &str = "helm-release";

/// The table's columns.
pub const COLUMNS: [&str; 6] = [
    "Name",
    "Revision",
    "Status",
    "Chart",
    "App Version",
    "Updated",
];

/// The kinds the `:helm` table lists: Secrets and `ConfigMaps` labelled
/// `owner=helm`, as metadata only.
#[must_use]
pub fn feed_kinds(resources: &[ApiResource]) -> Vec<GraphKind> {
    ["secrets", "configmaps"]
        .iter()
        .filter_map(|plural| {
            resources.iter().find(|r| {
                r.group.is_empty()
                    && r.plural == *plural
                    && r.supports("list")
                    && r.supports("watch")
            })
        })
        .map(|resource| GraphKind {
            resource: resource.clone(),
            metadata_only: true,
            field_selector: None,
            label_selector: Some(helm::SELECTOR.to_owned()),
            all_namespaces: false,
        })
        .collect()
}

/// The `:helm` table of the storage objects listed: one row per release,
/// its latest revision.
#[must_use]
pub fn table(objects: &[Object], now: Timestamp) -> Table {
    let column = |name: &str| TableColumn {
        name: name.to_owned(),
        type_: "string".to_owned(),
        format: if name == "Name" { "name" } else { "" }.to_owned(),
        description: String::new(),
        priority: 0,
    };
    let rows = helm::summaries(objects)
        .iter()
        .map(|summary| {
            let latest = summary.latest();
            TableRow {
                cells: vec![
                    json!(summary.name),
                    json!(latest.revision),
                    json!(latest.status),
                    json!(""),
                    json!(""),
                    json!(latest.updated.map_or_else(String::new, |t| t.age_at(now))),
                ],
                object: Some(summary.object()),
            }
        })
        .collect();
    Table {
        column_definitions: COLUMNS.iter().map(|c| column(c)).collect(),
        rows,
        metadata: Value::Null,
    }
}

/// A release, as the app addresses it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseRef {
    /// Its namespace.
    pub namespace: String,
    /// Its name.
    pub name: String,
    /// Where its revisions are stored.
    pub driver: Driver,
}

impl ReleaseRef {
    /// The release a synthetic Release object stands for.
    #[must_use]
    pub fn of(object: &Object) -> Option<Self> {
        if object.kind() != Some(helm::KIND) {
            return None;
        }
        Some(Self {
            namespace: object.namespace()?.to_owned(),
            name: object.name().to_owned(),
            driver: if object.str_at("/status/driver") == Some("ConfigMap") {
                Driver::ConfigMap
            } else {
                Driver::Secret
            },
        })
    }

    /// `shop/web`.
    #[must_use]
    pub fn label(&self) -> String {
        format!("{}/{}", self.namespace, self.name)
    }
}

/// One revision's storage object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stored {
    /// The revision.
    pub revision: u32,
    /// The storage object's name.
    pub name: String,
}

/// What diffing compares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiffChoice {
    /// The older revision.
    pub from: u32,
    /// The newer revision.
    pub to: u32,
    /// Values, not manifests.
    pub values: bool,
}

/// A release's revisions, decoded (memory only), and what its tabs show.
#[derive(Clone, PartialEq, Eq)]
pub struct ReleaseDetail {
    /// The release.
    pub release: ReleaseRef,
    /// Every revision, oldest first (at least one).
    pub revisions: Vec<Release>,
    /// Their storage objects.
    pub stored: Vec<Stored>,
    /// The Values tab shows the computed values.
    pub computed: bool,
    /// The Values tab's YAML lines (the latest revision's).
    pub values: Vec<String>,
    /// The Manifest tab's lines (the latest revision's).
    pub manifest: Vec<String>,
    /// What the Diff tab compares.
    pub diff: DiffChoice,
    /// The Diff tab's lines.
    pub diff_lines: Vec<PreviewLine>,
}

impl std::fmt::Debug for ReleaseDetail {
    /// The release and its revisions, never their values or manifests.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "ReleaseDetail({}, {} revisions)",
            self.release.label(),
            self.revisions.len()
        )
    }
}

/// `value` as YAML lines (`{}` for an empty map).
fn yaml_lines(value: &Value) -> Vec<String> {
    if value.as_object().is_some_and(serde_json::Map::is_empty) {
        return vec!["{}".to_owned()];
    }
    b9s_yaml::to_string(value)
        .lines()
        .map(str::to_owned)
        .collect()
}

impl ReleaseDetail {
    /// The detail of `revisions` (oldest first, at least one).
    #[must_use]
    pub fn new(release: ReleaseRef, mut revisions: Vec<Release>, stored: Vec<Stored>) -> Self {
        revisions.sort_by_key(Release::revision);
        let to = revisions.last().map_or(0, Release::revision);
        let from = revisions.iter().rev().nth(1).map_or(to, Release::revision);
        let mut detail = Self {
            release,
            revisions,
            stored,
            computed: false,
            values: Vec::new(),
            manifest: Vec::new(),
            diff: DiffChoice {
                from,
                to,
                values: false,
            },
            diff_lines: Vec::new(),
        };
        detail.manifest = detail
            .latest()
            .manifest()
            .lines()
            .map(str::to_owned)
            .collect();
        detail.refresh();
        detail
    }

    /// The latest revision.
    ///
    /// # Panics
    ///
    /// Never: a detail has a revision.
    #[must_use]
    pub fn latest(&self) -> &Release {
        self.revisions.last().expect("a release has a revision")
    }

    /// Revision `n`.
    #[must_use]
    pub fn revision(&self, n: u32) -> Option<&Release> {
        self.revisions.iter().find(|r| r.revision() == n)
    }

    fn values_of(&self, release: &Release) -> Value {
        if self.computed {
            release.computed_values()
        } else {
            release.user_values()
        }
    }

    /// Rebuild the Values and Diff tabs' lines.
    pub fn refresh(&mut self) {
        self.values = yaml_lines(&self.values_of(self.latest()));
        let text = |n: u32| {
            self.revision(n).map_or_else(String::new, |r| {
                if self.diff.values {
                    b9s_yaml::to_string(&self.values_of(r))
                } else {
                    r.manifest().to_owned()
                }
            })
        };
        self.diff_lines = if self.diff.from == self.diff.to {
            vec![PreviewLine::new(
                LineTone::Muted,
                "(one revision: nothing to compare)",
            )]
        } else {
            writes::unified_diff(&text(self.diff.from), &text(self.diff.to), 3)
        };
    }

    /// The Summary tab.
    #[must_use]
    pub fn summary(&self, now: Timestamp) -> Vec<DLine> {
        let latest = self.latest();
        let field = |key: &str, value: String, tone: Option<Tone>| DLine::Field {
            indent: 0,
            key: key.to_owned(),
            value,
            tone,
        };
        let when = |t: Option<Timestamp>| {
            t.map_or_else(
                || "?".to_owned(),
                |t| format!("{} ({} ago)", t.to_rfc3339(), t.age_at(now)),
            )
        };
        let mut lines = vec![
            DLine::Section("Release".to_owned()),
            field("Name", latest.name().to_owned(), None),
            field("Namespace", latest.namespace().to_owned(), None),
            field("Revision", latest.revision().to_string(), None),
            field(
                "Status",
                latest.status().to_owned(),
                Some(status_tone(latest.status())),
            ),
            field("Chart", latest.chart(), None),
            field("App version", latest.app_version().to_owned(), None),
            field("First deployed", when(latest.first_deployed()), None),
            field("Last deployed", when(latest.last_deployed()), None),
            field("Description", latest.description().to_owned(), None),
            field(
                "Storage",
                format!(
                    "{} ({} revisions kept)",
                    self.release.driver.kind(),
                    self.revisions.len()
                ),
                None,
            ),
        ];
        if !latest.notes().trim().is_empty() {
            lines.push(DLine::Section("Notes".to_owned()));
            lines.extend(latest.notes().lines().map(|l| DLine::Item {
                indent: 0,
                text: l.to_owned(),
                tone: None,
            }));
        }
        lines
    }

    /// The History tab: a header, then every revision, newest first.
    #[must_use]
    pub fn history(&self, now: Timestamp) -> Vec<(String, Option<Tone>)> {
        let mut rows = vec![[
            "REV".to_owned(),
            "STATUS".to_owned(),
            "UPDATED".to_owned(),
            "CHART".to_owned(),
            "APP".to_owned(),
            "DESCRIPTION".to_owned(),
        ]];
        let mut tones = vec![Some(Tone::Muted)];
        for release in self.revisions.iter().rev() {
            rows.push([
                release.revision().to_string(),
                release.status().to_owned(),
                release
                    .last_deployed()
                    .map_or_else(|| "?".to_owned(), |t| t.age_at(now)),
                release.chart(),
                release.app_version().to_owned(),
                release.description().to_owned(),
            ]);
            tones.push(Some(status_tone(release.status())));
        }
        let mut widths = [0usize; 6];
        for row in &rows {
            for (w, cell) in widths.iter_mut().zip(row) {
                *w = (*w).max(cell.chars().count());
            }
        }
        rows.iter()
            .zip(tones)
            .map(|(row, tone)| {
                let text = row
                    .iter()
                    .zip(widths)
                    .fold(String::new(), |mut text, (cell, w)| {
                        text.push_str(cell);
                        text.extend(std::iter::repeat_n(' ', w + 1 - cell.chars().count()));
                        text
                    });
                (text.trim_end().to_owned(), tone)
            })
            .collect()
    }

    /// The Diff tab's title line.
    #[must_use]
    pub fn diff_title(&self) -> String {
        format!(
            "revision {} → {} · {}",
            self.diff.from,
            self.diff.to,
            if self.diff.values {
                if self.computed {
                    "computed values"
                } else {
                    "values"
                }
            } else {
                "manifest"
            }
        )
    }
}

/// How a status reads.
#[must_use]
pub fn status_tone(status: &str) -> Tone {
    match status {
        helm::status::DEPLOYED => Tone::Success,
        helm::status::FAILED => Tone::Error,
        s if helm::status::in_progress(s) => Tone::Warning,
        _ => Tone::Muted,
    }
}

/// Load every revision of `release` and decode it (memory only).
///
/// # Errors
///
/// Why it could not be listed or decoded (never its contents).
pub async fn load(
    client: &Client,
    storage: &ApiResource,
    release: ReleaseRef,
) -> Result<ReleaseDetail, String> {
    let selector = format!("{},name={}", helm::SELECTOR, release.name);
    let objects = client
        .list(storage, Some(&release.namespace), Some(&selector), None)
        .await
        .map_err(|e| e.to_string())?;
    decode_all(release, &objects)
}

/// Decode the storage objects of `release` into its detail.
///
/// # Errors
///
/// A storage object that does not decode, or none at all.
pub fn decode_all(release: ReleaseRef, objects: &[Object]) -> Result<ReleaseDetail, String> {
    let mut revisions = Vec::new();
    let mut stored = Vec::new();
    for object in objects {
        let Some(record) = helm::Record::of(object).filter(|r| r.release == release.name) else {
            continue;
        };
        let decoded =
            helm::decode_storage(object).map_err(|e| format!("{}: {e}", object.name()))?;
        stored.push(Stored {
            revision: record.revision,
            name: object.name().to_owned(),
        });
        revisions.push(decoded);
    }
    if revisions.is_empty() {
        return Err(format!("no revisions of {} found", release.label()));
    }
    stored.sort_by_key(|s| s.revision);
    Ok(ReleaseDetail::new(release, revisions, stored))
}

/// What a release was fetched for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    /// Its detail.
    Detail,
    /// To uninstall it.
    Uninstall,
    /// To roll it back.
    Rollback,
}

/// The storage objects' resource for `driver`.
fn storage_resource(resources: &[ApiResource], driver: Driver) -> Option<ApiResource> {
    let plural = match driver {
        Driver::Secret => "secrets",
        Driver::ConfigMap => "configmaps",
    };
    resources
        .iter()
        .find(|r| r.group.is_empty() && r.plural == plural)
        .cloned()
}

/// `body` marked as managed by `release`, as Helm marks what it applies.
fn with_helm_metadata(mut body: Value, release: &str, namespace: &str) -> Value {
    let meta = &mut body["metadata"];
    if !meta["labels"].is_object() {
        meta["labels"] = json!({});
    }
    meta["labels"][helm::MANAGED_BY] = json!("Helm");
    if !meta["annotations"].is_object() {
        meta["annotations"] = json!({});
    }
    meta["annotations"][helm::RELEASE_NAME] = json!(release);
    meta["annotations"][helm::RELEASE_NAMESPACE] = json!(namespace);
    body
}

/// A manifest's objects, planned against `resources` (namespaced ones
/// without a namespace in `namespace`), and what could not be: kinds the
/// server does not serve.
fn manifest_objects(
    manifest: &str,
    resources: &[ApiResource],
    namespace: &str,
) -> (Vec<Planned>, Vec<String>) {
    let mut planned = Vec::new();
    let mut skipped = Vec::new();
    match documents("manifest", manifest) {
        Ok(docs) => {
            for doc in docs {
                match b9s_kube::apply::plan(vec![doc], resources, namespace) {
                    Ok(one) => planned.extend(one),
                    Err(e) => skipped.push(format!("skipped {e}")),
                }
            }
        }
        Err(e) => skipped.push(format!("the manifest does not parse: {e}")),
    }
    (planned, skipped)
}

/// Whether Helm keeps an object when its release goes.
fn kept(planned: &Planned) -> bool {
    planned
        .body
        .pointer("/metadata/annotations/helm.sh~1resource-policy")
        .and_then(Value::as_str)
        == Some("keep")
}

/// An object's identity across revisions.
fn identity(planned: &Planned) -> (String, String, Option<String>, String) {
    (
        planned.resource.group.clone(),
        planned.resource.kind.clone(),
        planned.namespace.clone(),
        planned.name.clone(),
    )
}

fn target(planned: Planned, object: bool) -> Target {
    Target {
        resource: planned.resource,
        namespace: planned.namespace,
        name: planned.name,
        object: object.then_some(Object(planned.body)),
    }
}

/// What uninstalling deletes: the latest revision's objects (not those
/// kept by `helm.sh/resource-policy: keep`), then every revision's storage
/// object; and notes for the confirmation.
#[must_use]
pub fn uninstall_targets(
    detail: &ReleaseDetail,
    resources: &[ApiResource],
) -> (Vec<Target>, Vec<String>) {
    let release = &detail.release;
    let (planned, mut notes) =
        manifest_objects(detail.latest().manifest(), resources, &release.namespace);
    let mut targets = Vec::new();
    for object in planned {
        if kept(&object) {
            notes.push(format!(
                "kept (helm.sh/resource-policy: keep): {}/{}",
                object.resource.kind.to_ascii_lowercase(),
                object.name
            ));
        } else {
            targets.push(target(object, false));
        }
    }
    if let Some(storage) = storage_resource(resources, release.driver) {
        targets.extend(detail.stored.iter().map(|s| Target {
            resource: storage.clone(),
            namespace: Some(release.namespace.clone()),
            name: s.name.clone(),
            object: None,
        }));
    }
    notes.push("hooks are not run (as helm uninstall --no-hooks)".to_owned());
    (targets, notes)
}

/// A rollback, planned: everything it writes.
#[derive(Clone, PartialEq, Eq)]
pub struct RollbackPlan {
    /// The release.
    pub release: ReleaseRef,
    /// The storage objects' resource.
    pub storage: ApiResource,
    /// The revision rolled back to.
    pub to: u32,
    /// The new revision's record (`pending-rollback`).
    pub record: Release,
    /// The latest revision before it.
    pub current: Release,
    /// Every revision deployed now (marked `superseded` once it worked).
    pub deployed: Vec<Release>,
    /// What is applied (the chosen revision's manifest).
    pub apply: Vec<Target>,
    /// What is deleted (in the current revision, not the chosen one).
    pub delete: Vec<Target>,
    /// What could not be planned.
    pub skipped: Vec<String>,
    /// When it was planned (the new revision's time).
    pub now: Timestamp,
}

impl std::fmt::Debug for RollbackPlan {
    /// What it does, never the manifests or values it writes.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "RollbackPlan({} to {}, {} applied, {} deleted)",
            self.release.label(),
            self.to,
            self.apply.len(),
            self.delete.len()
        )
    }
}

impl RollbackPlan {
    /// `Roll back shop/web to revision 1`.
    #[must_use]
    pub fn title(&self) -> String {
        format!("Roll back {} to revision {}", self.release.label(), self.to)
    }

    /// The new revision.
    #[must_use]
    pub fn revision(&self) -> u32 {
        self.record.revision()
    }
}

/// Plan rolling `detail`'s release back to revision `to`, as `helm
/// rollback` does.
///
/// # Errors
///
/// Why not: another operation in progress, no such revision, already
/// there, or nowhere to store the new revision.
pub fn rollback_plan(
    detail: &ReleaseDetail,
    to: u32,
    resources: &[ApiResource],
    now: Timestamp,
) -> Result<RollbackPlan, String> {
    let current = detail.latest();
    if helm::status::in_progress(current.status()) {
        return Err(format!(
            "another operation is in progress on {} (revision {} is {})",
            detail.release.label(),
            current.revision(),
            current.status()
        ));
    }
    let chosen = detail
        .revision(to)
        .ok_or_else(|| format!("{} has no revision {to}", detail.release.label()))?;
    if to == current.revision() {
        return Err(format!("revision {to} is the current one"));
    }
    let storage = storage_resource(resources, detail.release.driver)
        .ok_or_else(|| format!("the server has no {}s", detail.release.driver.kind()))?;
    let latest = detail
        .stored
        .iter()
        .map(|s| s.revision)
        .chain(std::iter::once(current.revision()))
        .max()
        .unwrap_or(0);
    let record = chosen.rollback_from(current, latest + 1, now);
    let ns = &detail.release.namespace;
    let (wanted, mut skipped) = manifest_objects(chosen.manifest(), resources, ns);
    let (now_there, current_skipped) = manifest_objects(current.manifest(), resources, ns);
    skipped.extend(current_skipped);
    let keep: BTreeSet<_> = wanted.iter().map(identity).collect();
    let delete = now_there
        .into_iter()
        .filter(|o| !keep.contains(&identity(o)) && !kept(o))
        .map(|o| target(o, false))
        .collect();
    let apply = wanted
        .into_iter()
        .map(|mut o| {
            o.body = with_helm_metadata(o.body, &detail.release.name, ns);
            target(o, true)
        })
        .collect();
    Ok(RollbackPlan {
        release: detail.release.clone(),
        storage,
        to,
        record,
        current: current.clone(),
        deployed: detail
            .revisions
            .iter()
            .filter(|r| r.status() == helm::status::DEPLOYED)
            .cloned()
            .collect(),
        apply,
        delete,
        skipped,
        now,
    })
}

/// The dry run of a rollback: each object's server-side apply (and its
/// diff), each delete, and the new revision's record.
#[allow(clippy::too_many_lines)] // the steps in the order they run
pub async fn check_rollback(api: &dyn KubeApi, plan: &RollbackPlan) -> Checked {
    let mut checked = Checked::default();
    let mut refused = 0usize;
    let mut blockers = Vec::new();
    let ns = Some(plan.release.namespace.as_str());
    checked.lines.push(PreviewLine::new(
        LineTone::Heading,
        format!(
            "revision {} ({}) → {}: a copy of revision {} ({})",
            plan.current.revision(),
            plan.current.status(),
            plan.revision(),
            plan.to,
            plan.record.chart()
        ),
    ));
    checked.lines.push(PreviewLine::new(
        LineTone::Muted,
        "applied server-side as b9s, taking fields other managers hold (as Helm's update does)",
    ));
    checked.lines.push(PreviewLine::new(
        LineTone::Muted,
        "hooks are not run (as helm rollback --no-hooks)",
    ));
    for note in &plan.skipped {
        checked
            .lines
            .push(PreviewLine::new(LineTone::Warning, note.clone()));
    }
    let applied = writes::bounded(
        plan.apply
            .iter()
            .map(|t| writes::apply_preview(api, t, true))
            .collect(),
        PARALLEL,
    )
    .await;
    for (target, result) in plan.apply.iter().zip(applied) {
        match result {
            Ok((lines, blocked)) => {
                checked.lines.extend(lines);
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
    for target in &plan.delete {
        let options = writes::DeleteChoice::default().options();
        match api
            .delete(
                &target.resource,
                target.namespace.as_deref(),
                &target.name,
                &options,
                true,
            )
            .await
        {
            Ok(_) => checked.lines.push(PreviewLine::new(
                LineTone::Removed,
                format!(
                    "- delete {} (not in revision {})",
                    target.long_label(),
                    plan.to
                ),
            )),
            Err(e) if e.is_not_found() => checked.lines.push(PreviewLine::new(
                LineTone::Muted,
                format!("= {} is already gone", target.long_label()),
            )),
            Err(e) => {
                refused += 1;
                checked.lines.push(PreviewLine::new(
                    LineTone::Error,
                    format!("✗ delete {}: {e}", target.long_label()),
                ));
            }
        }
    }
    let record = helm::storage_object(&plan.record, plan.release.driver, plan.now, false);
    match api.create(&plan.storage, ns, &record, true).await {
        Ok(_) => checked.lines.push(PreviewLine::new(
            LineTone::Added,
            format!(
                "+ record revision {} ({}, pending-rollback, then deployed)",
                plan.revision(),
                helm::storage_name(&plan.release.name, plan.revision())
            ),
        )),
        Err(e) => {
            refused += 1;
            checked.lines.push(PreviewLine::new(
                LineTone::Error,
                format!("✗ record revision {}: {e}", plan.revision()),
            ));
        }
    }
    for release in &plan.deployed {
        checked.lines.push(PreviewLine::new(
            LineTone::Muted,
            format!("~ revision {}: deployed → superseded", release.revision()),
        ));
    }
    checked.blocked = if refused > 0 {
        Some(format!(
            "the server refused {refused} step(s) in the dry run"
        ))
    } else if blockers.is_empty() {
        None
    } else {
        Some(blockers.join("; "))
    };
    checked
}

/// Record `release` again (its storage object replaced, `modifiedAt`).
async fn record(api: &dyn KubeApi, plan: &RollbackPlan, release: &Release) -> Outcome {
    let object = helm::storage_object(release, plan.release.driver, plan.now, true);
    let name = helm::storage_name(release.name(), release.revision());
    let result = api
        .replace(
            &plan.storage,
            Some(&plan.release.namespace),
            &name,
            &object,
            false,
        )
        .await
        .map(|_| format!("revision {}: {}", release.revision(), release.status()))
        .map_err(|e| e.to_string());
    Outcome {
        label: format!("{}/{name}", plan.release.namespace),
        result,
        conflict: false,
        follow: None,
    }
}

/// Carry a rollback out, step by step, as Helm does: record the new
/// revision (`pending-rollback`), apply and delete, then mark the
/// revisions (`superseded` and `deployed`, or `superseded` and `failed`).
pub async fn execute_rollback(api: &dyn KubeApi, plan: &RollbackPlan) -> Vec<Outcome> {
    let ns = plan.release.namespace.as_str();
    let created = helm::storage_object(&plan.record, plan.release.driver, plan.now, false);
    let storage_label = format!(
        "{ns}/{}",
        helm::storage_name(&plan.release.name, plan.revision())
    );
    if let Err(e) = api.create(&plan.storage, Some(ns), &created, false).await {
        return vec![Outcome {
            label: storage_label,
            result: Err(format!("recording revision {}: {e}", plan.revision())),
            conflict: false,
            follow: None,
        }];
    }
    let apply = WriteKind::Apply {
        force: true,
        source: plan.release.label(),
    };
    let mut outcomes = writes::bounded(
        plan.apply
            .iter()
            .map(|t| writes::execute_one(api, &apply, t))
            .collect(),
        PARALLEL,
    )
    .await;
    let options = writes::DeleteChoice::default().options();
    for target in &plan.delete {
        let result = match api
            .delete(
                &target.resource,
                target.namespace.as_deref(),
                &target.name,
                &options,
                false,
            )
            .await
        {
            Ok(_) => Ok("deleted".to_owned()),
            Err(e) if e.is_not_found() => Ok("already gone".to_owned()),
            Err(e) => Err(e.to_string()),
        };
        outcomes.push(Outcome {
            label: target.long_label(),
            result,
            conflict: false,
            follow: None,
        });
    }
    let failure = outcomes
        .iter()
        .find_map(|o| o.result.as_ref().err().map(|e| format!("{}: {e}", o.label)));
    if let Some(error) = failure {
        let message = format!("Rollback \"{}\" failed: {error}", plan.release.name);
        let current = plan.current.with_status(helm::status::SUPERSEDED, None);
        outcomes.push(record(api, plan, &current).await);
        let failed = plan
            .record
            .with_status(helm::status::FAILED, Some(&message));
        outcomes.push(record(api, plan, &failed).await);
    } else {
        for release in &plan.deployed {
            let superseded = release.with_status(helm::status::SUPERSEDED, None);
            outcomes.push(record(api, plan, &superseded).await);
        }
        let deployed = plan.record.with_status(helm::status::DEPLOYED, None);
        outcomes.push(record(api, plan, &deployed).await);
    }
    outcomes
}

impl App {
    /// The release the detail shows, if it shows one.
    #[must_use]
    pub fn release_target(&self) -> Option<(String, ReleaseRef)> {
        let target = self.detail_target()?;
        if !helm::is_release(&target.resource) {
            return None;
        }
        let driver = self
            .selected_release_object()
            .and_then(|o| ReleaseRef::of(&o))
            .map_or(Driver::Secret, |r| r.driver);
        Some((
            target.key,
            ReleaseRef {
                namespace: target.namespace.unwrap_or_default(),
                name: target.name,
                driver,
            },
        ))
    }

    /// The synthetic Release object selected (the table's row, or the
    /// graph's node).
    fn selected_release_object(&self) -> Option<Object> {
        if self.graph_active() {
            return self.selected_node().map(|n| n.object.clone());
        }
        self.selected_row().and_then(|r| r.object.clone())
    }

    /// The decoded release the detail shows (when loaded).
    #[must_use]
    pub const fn release_detail(&self) -> Option<&ReleaseDetail> {
        self.resources.detail.release.ready()
    }

    /// Fetch and decode the release the detail shows.
    pub(crate) fn fetch_release(
        &mut self,
        key: String,
        release: ReleaseRef,
        purpose: Purpose,
    ) -> Update<Msg> {
        let (Some(client), Some(storage)) = (
            self.cluster.client.clone(),
            storage_resource(&self.cluster.resources, release.driver),
        ) else {
            self.resources.detail.release =
                Loadable::Failed("not connected, or no Secrets here".to_owned());
            return Update::redraw();
        };
        if purpose == Purpose::Detail || self.resources.detail.release == Loadable::Idle {
            self.resources.detail.release = Loadable::Loading;
        }
        Update::none().with_command(Command::replace(
            CommandKey::new(RELEASE_FETCH),
            async move {
                let result = load(&client, &storage, release).await.map(Box::new);
                Some(Msg::Release {
                    key,
                    purpose,
                    result,
                })
            },
        ))
    }

    /// A release was fetched and decoded.
    pub fn on_release(
        &mut self,
        key: &str,
        purpose: Purpose,
        result: Result<Box<ReleaseDetail>, String>,
    ) -> Update<Msg> {
        if self.resources.detail.key.as_deref() != Some(key) {
            return Update::none();
        }
        match result {
            Ok(detail) => {
                for release in &detail.revisions {
                    self.resources.charts.insert(
                        (
                            release.namespace().to_owned(),
                            release.name().to_owned(),
                            release.revision(),
                        ),
                        (release.chart(), release.app_version().to_owned()),
                    );
                }
                self.resources.detail.release = Loadable::Ready(*detail);
                self.fill_release_cells();
            }
            Err(e) => {
                if purpose != Purpose::Detail {
                    self.toast(Tone::Error, e.clone());
                }
                self.resources.detail.release = Loadable::Failed(e);
                return Update::redraw();
            }
        }
        match purpose {
            Purpose::Detail => Update::redraw(),
            Purpose::Uninstall => self.request_uninstall(),
            Purpose::Rollback => self.choose_rollback(),
        }
    }

    /// Fill the table's Chart and App Version cells from the releases
    /// decoded this session.
    pub(crate) fn fill_release_cells(&mut self) {
        if !self
            .resources
            .resource
            .as_ref()
            .is_some_and(helm::is_release)
        {
            return;
        }
        let charts = &self.resources.charts;
        let Some(table) = self.resources.table.as_mut() else {
            return;
        };
        let (Some(chart), Some(app)) = (
            table.column_index("Chart"),
            table.column_index("App Version"),
        ) else {
            return;
        };
        for row in &mut table.rows {
            let Some(object) = &row.object else { continue };
            let revision = object
                .pointer("/status/revision")
                .and_then(Value::as_u64)
                .and_then(|r| u32::try_from(r).ok())
                .unwrap_or(0);
            let key = (
                object.namespace().unwrap_or_default().to_owned(),
                object.name().to_owned(),
                revision,
            );
            if let Some((c, a)) = charts.get(&key) {
                row.cells[chart] = json!(c);
                row.cells[app] = json!(a);
            }
        }
    }

    /// The Helm keys.
    pub(crate) fn helm_action(&mut self, action: Action) -> Update<Msg> {
        match action {
            Action::HelmHistory => self.show_detail(DetailTab::History),
            Action::HelmValues => self.show_detail(DetailTab::Values),
            Action::HelmManifest => self.show_detail(DetailTab::Manifest),
            Action::HelmDiff => self.show_detail(DetailTab::Diff),
            Action::HelmComputedValues => self.change_release(|d| d.computed = !d.computed),
            Action::HelmDiffValues => self.change_release(|d| d.diff.values = !d.diff.values),
            Action::HelmDiffRevision => self.choose_diff_revision(),
            Action::HelmUninstall => self.after_release(Purpose::Uninstall),
            Action::HelmRollback => self.after_release(Purpose::Rollback),
            _ => Update::none(),
        }
    }

    /// Change the loaded release's view.
    fn change_release(&mut self, change: impl FnOnce(&mut ReleaseDetail)) -> Update<Msg> {
        if let Loadable::Ready(detail) = &mut self.resources.detail.release {
            change(detail);
            detail.refresh();
        }
        Update::redraw()
    }

    /// Choose the revision the Diff tab compares the latest with.
    fn choose_diff_revision(&mut self) -> Update<Msg> {
        let Some(detail) = self.release_detail() else {
            return Update::none();
        };
        let latest = detail.latest().revision();
        let items: Vec<(String, String)> = detail
            .revisions
            .iter()
            .rev()
            .map(|r| {
                (
                    format!("revision {}", r.revision()),
                    format!("{} · {} · {}", r.status(), r.chart(), r.description()),
                )
            })
            .collect();
        let revisions = detail
            .revisions
            .iter()
            .rev()
            .map(Release::revision)
            .collect();
        self.modal = Some(Modal::Choice(crate::logs::Choice {
            title: format!("Compare revision {latest} with"),
            items,
            rows: UniformListState::default(),
            purpose: crate::logs::ChoicePurpose::HelmDiff(revisions),
        }));
        Update::redraw()
    }

    /// The Diff tab compares revision `from` with the latest.
    pub(crate) fn diff_release_with(&mut self, from: u32) -> Update<Msg> {
        let update = self.show_detail(DetailTab::Diff);
        update.merge(self.change_release(|d| {
            let latest = d.latest().revision();
            d.diff.from = from.min(latest);
            d.diff.to = from.max(latest);
        }))
    }

    /// Run `purpose` on the selected release once it is loaded (fetching
    /// it first when the detail does not have it).
    fn after_release(&mut self, purpose: Purpose) -> Update<Msg> {
        if let Some(why) = refusal(self) {
            self.toast(Tone::Warning, why);
            return Update::redraw();
        }
        let Some((key, release)) = self.release_target() else {
            self.toast(Tone::Info, "Select a Helm release (:helm)");
            return Update::redraw();
        };
        let loaded = self.resources.detail.key.as_deref() == Some(key.as_str())
            && self.release_detail().is_some();
        if loaded {
            return match purpose {
                Purpose::Uninstall => self.request_uninstall(),
                Purpose::Rollback => self.choose_rollback(),
                Purpose::Detail => Update::none(),
            };
        }
        self.resources.detail.key = Some(key.clone());
        self.fetch_release(key, release, purpose)
    }

    /// Preview and confirm uninstalling the loaded release.
    fn request_uninstall(&mut self) -> Update<Msg> {
        let Some(detail) = self.release_detail() else {
            return Update::none();
        };
        let (targets, notes) = uninstall_targets(detail, &self.cluster.resources);
        let release = detail.release.label();
        self.request_action(
            AppAction::Write(Write {
                kind: WriteKind::Uninstall { release, notes },
                targets,
            }),
            None,
        )
    }

    /// Choose the revision to roll the loaded release back to.
    fn choose_rollback(&mut self) -> Update<Msg> {
        let Some(detail) = self.release_detail() else {
            return Update::none();
        };
        let current = detail.latest().revision();
        let earlier: Vec<&Release> = detail
            .revisions
            .iter()
            .rev()
            .filter(|r| r.revision() != current)
            .collect();
        if earlier.is_empty() {
            self.toast(
                Tone::Info,
                format!("{} has no earlier revision kept", detail.release.label()),
            );
            return Update::redraw();
        }
        let items = earlier
            .iter()
            .map(|r| {
                (
                    format!("revision {}", r.revision()),
                    format!("{} · {} · {}", r.status(), r.chart(), r.description()),
                )
            })
            .collect();
        let revisions = earlier.iter().map(|r| r.revision()).collect();
        let title = format!("Roll {} back to", detail.release.label());
        self.modal = Some(Modal::Choice(crate::logs::Choice {
            title,
            items,
            rows: UniformListState::default(),
            purpose: crate::logs::ChoicePurpose::HelmRollback(revisions),
        }));
        Update::redraw()
    }

    /// Preview and confirm rolling the loaded release back to `to`.
    pub(crate) fn rollback_to(&mut self, to: u32) -> Update<Msg> {
        let now = self.now();
        let Some(detail) = self.release_detail() else {
            return Update::none();
        };
        match rollback_plan(detail, to, &self.cluster.resources, now) {
            Ok(plan) => self.request_action(
                AppAction::Write(Write {
                    kind: WriteKind::Rollback(Box::new(plan)),
                    targets: Vec::new(),
                }),
                None,
            ),
            Err(why) => {
                self.toast(Tone::Warning, why);
                Update::redraw()
            }
        }
    }
}
