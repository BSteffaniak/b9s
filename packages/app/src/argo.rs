//! Argo CD and Argo Rollouts in the app: everything here applies only where
//! discovery found their CRDs (`argoproj.io`), and stays out of sight
//! otherwise.
//!
//! * Applications everywhere ([`ArgoState`]): while the resources screen
//!   shows, one feed ([`crate::source::Feed::Argo`]) lists every
//!   `Application` (all namespaces, whole objects), and `argocd-cm` is read
//!   once per connection for the tracking method and instance label (only
//!   its `data`, a `ConfigMap`'s, never a Secret's). They make a
//!   [`ManagedIndex`]: which app manages an object (its tracking-id
//!   annotation, or the instance label with the `label` method) and its
//!   sync status in that app's `status.resources`. Every resource table
//!   shows it as the `ARGO` column when a row is managed, and writes to a
//!   managed object warn ([`managed_warnings`]).
//! * Tables ([`decorate`]): `Applications` (sync, health, revision, last
//!   sync, policy, project, destination, out-of-sync count),
//!   `ApplicationSets` (generators, apps, errors) and `Rollouts`
//!   (strategy, phase, step, weight, replicas, hashes, images), built from
//!   each row's object in place of the CRDs' printer columns.
//! * Detail tabs: an app's Summary, Resources (a cursor, marks for a sync
//!   of those only, `enter` jumps to the object's row) and History; an
//!   `ApplicationSet`'s and an `AppProject`'s Summary; a `Rollout`'s Steps
//!   and Analysis (its `AnalysisRuns`, listed for the detail).
//! * Actions ([`App::argo_action`]): each a write through
//!   [`crate::actions`] ([`crate::argo_writes`] does the requests).

use std::collections::BTreeMap;
use std::sync::Arc;

use b9s_kube::models::argo::{self, AppSummary, ManagedIndex, ObjectKey, Tracking};
use b9s_kube::models::rollouts::{self, RolloutSummary};
use b9s_kube::models::{ApiResource, Object, Table, TableColumn, TableRow, Timestamp};
use b9s_theme::Tone;
use bmux_tui_runtime::{Command, CommandKey, Update};
use serde_json::Value;

use crate::argo_writes::ArgoWrite;
use crate::describe::Line;
use crate::keymap::Action;
use crate::msg::Msg;
use crate::source::GraphKind;
use crate::state::{App, DetailTab, Focus, Loadable, Screen};
use crate::writes::{Target, Write, WriteKind};

/// How long an auto-synced app may stay `OutOfSync` before the overview
/// calls it a problem (a sync in flight is not one).
pub const OUT_OF_SYNC_GRACE_SECS: i64 = 5 * 60;

/// What b9s keeps of Argo CD's Applications.
#[derive(Debug, Default)]
pub struct ArgoState {
    /// Every `Application` listed.
    pub apps: Vec<Object>,
    /// Their managed objects (shared with the table's column).
    pub index: Arc<ManagedIndex>,
    /// The tracking settings from `argocd-cm` (`None`: not read, or not
    /// readable: Argo CD's defaults).
    pub tracking: Option<Tracking>,
    /// The connection `argocd-cm` was asked for in.
    pub config_asked: Option<u64>,
    /// Why the Applications could not be listed.
    pub problem: Option<String>,
}

/// An `argoproj.io` kind discovery found, listable and watchable.
#[must_use]
pub fn find<'a>(resources: &'a [ApiResource], kind: &str) -> Option<&'a ApiResource> {
    resources.iter().find(|r| {
        r.group == argo::GROUP && r.kind == kind && r.supports("list") && r.supports("watch")
    })
}

/// Whether `resource` is `argoproj.io`'s `kind`.
#[must_use]
pub fn is(resource: &ApiResource, kind: &str) -> bool {
    resource.group == argo::GROUP && resource.kind == kind
}

/// Whether `resource` is Argo CD's (the `argocd` keys' kinds).
#[must_use]
pub fn is_argo_cd(resource: &ApiResource) -> bool {
    [argo::APPLICATION, argo::APPLICATION_SET, argo::APP_PROJECT]
        .iter()
        .any(|k| is(resource, k))
}

/// The overview's Argo kinds: Applications and `ApplicationSets` in every
/// namespace (they deploy elsewhere), `Rollouts` and `AnalysisRuns` in the
/// namespace shown.
#[must_use]
pub fn overview_kinds(resources: &[ApiResource]) -> Vec<GraphKind> {
    [
        (argo::APPLICATION, true),
        (argo::APPLICATION_SET, true),
        (rollouts::ROLLOUT, false),
        (rollouts::ANALYSIS_RUN, false),
    ]
    .into_iter()
    .filter_map(|(kind, all)| {
        let mut graph = GraphKind::new(find(resources, kind)?.clone());
        graph.all_namespaces = all;
        Some(graph)
    })
    .collect()
}

/// The graph's Argo kinds (and what a rollout's traffic routing names, where
/// served): apps and projects in every namespace.
#[must_use]
pub fn graph_kinds(resources: &[ApiResource]) -> Vec<GraphKind> {
    let mut out: Vec<GraphKind> = [
        (argo::APPLICATION, true),
        (argo::APPLICATION_SET, true),
        (argo::APP_PROJECT, true),
        (rollouts::ROLLOUT, false),
        (rollouts::ANALYSIS_RUN, false),
        (rollouts::ANALYSIS_TEMPLATE, false),
        (rollouts::CLUSTER_ANALYSIS_TEMPLATE, false),
    ]
    .into_iter()
    .filter_map(|(kind, all)| {
        let mut graph = GraphKind::new(find(resources, kind)?.clone());
        graph.all_namespaces = all;
        Some(graph)
    })
    .collect();
    if find(resources, rollouts::ROLLOUT).is_some() {
        for (group, plural) in [
            ("networking.istio.io", "virtualservices"),
            ("networking.istio.io", "destinationrules"),
            ("split.smi-spec.io", "trafficsplits"),
        ] {
            if let Some(r) = resources.iter().find(|r| {
                r.group == group && r.plural == plural && r.supports("list") && r.supports("watch")
            }) {
                out.push(GraphKind::new(r.clone()));
            }
        }
    }
    out
}

// -- Tables ----------------------------------------------------------------------

fn column(name: &str, priority: i32) -> TableColumn {
    TableColumn {
        name: name.to_owned(),
        type_: "string".to_owned(),
        format: String::new(),
        description: String::new(),
        priority,
    }
}

fn age(object: &Object, now: Timestamp) -> String {
    object
        .creation_timestamp()
        .map_or_else(String::new, |t| t.age_at(now))
}

/// The table b9s shows for an Argo kind (`None`: the server's).
#[must_use]
pub fn decorate(resource: &ApiResource, table: &Table, now: Timestamp) -> Option<Table> {
    let build: fn(&Object, Timestamp) -> Vec<String>;
    let columns: Vec<TableColumn> = if is(resource, argo::APPLICATION) {
        build = app_cells;
        [
            ("Name", 0),
            ("Sync", 0),
            ("Health", 0),
            ("Revision", 0),
            ("Last Sync", 0),
            ("Policy", 0),
            ("Project", 0),
            ("Destination", 0),
            ("OutOfSync", 0),
            ("Server", 1),
            ("Age", 0),
        ]
        .iter()
        .map(|(n, p)| column(n, *p))
        .collect()
    } else if is(resource, argo::APPLICATION_SET) {
        build = appset_cells;
        [
            ("Name", 0),
            ("Status", 0),
            ("Generators", 0),
            ("Apps", 0),
            ("Message", 1),
            ("Age", 0),
        ]
        .iter()
        .map(|(n, p)| column(n, *p))
        .collect()
    } else if is(resource, rollouts::ROLLOUT) {
        build = rollout_cells;
        [
            ("Name", 0),
            ("Strategy", 0),
            ("Status", 0),
            ("Step", 0),
            ("Weight", 0),
            ("Desired", 0),
            ("Ready", 0),
            ("Updated", 0),
            ("Available", 0),
            ("Stable", 0),
            ("Canary", 0),
            ("Images", 0),
            ("Message", 1),
            ("Age", 0),
        ]
        .iter()
        .map(|(n, p)| column(n, *p))
        .collect()
    } else {
        return None;
    };
    let rows = table
        .rows
        .iter()
        .map(|row| {
            let cells = row
                .object
                .as_ref()
                .map_or_else(|| vec![row.cell_text(0)], |o| build(o, now));
            TableRow {
                cells: cells.into_iter().map(Value::String).collect(),
                object: row.object.clone(),
            }
        })
        .collect();
    Some(Table {
        column_definitions: columns,
        rows,
        metadata: table.metadata.clone(),
    })
}

fn app_cells(object: &Object, now: Timestamp) -> Vec<String> {
    let app = AppSummary::of(object);
    let mut sync = app.sync.clone();
    if let Some(op) = &app.operation
        && op.running()
    {
        sync = format!("{sync} ({})", op.phase);
    } else if app.requested {
        sync.push_str(" (requested)");
    }
    let mut health = app.health.clone();
    if app
        .operation
        .as_ref()
        .is_some_and(argo::OperationState::failed)
    {
        health.push_str(" · sync failed");
    }
    let revision = match &app.chart {
        Some(chart) => format!("{chart} {}", app.revision),
        None => app.revision.clone(),
    };
    vec![
        object.name().to_owned(),
        sync,
        health,
        revision,
        app.last_sync.map_or_else(String::new, |t| t.age_at(now)),
        app.policy.markers(),
        app.project,
        app.destination_namespace,
        if app.out_of_sync == 0 {
            "0".to_owned()
        } else {
            format!("{}/{}", app.out_of_sync, app.resources)
        },
        app.destination,
        age(object, now),
    ]
}

/// An `ApplicationSet`'s generators, as kinds (`list, git`; a matrix or
/// merge as `matrix(git, clusters)`).
#[must_use]
pub fn generators(set: &Value) -> String {
    fn kinds(generators: &[Value]) -> Vec<String> {
        generators
            .iter()
            .filter_map(|g| g.as_object())
            .flat_map(|g| {
                g.iter()
                    .filter(|(k, _)| k.as_str() != "selector")
                    .map(|(k, v)| match k.as_str() {
                        "matrix" | "merge" => format!(
                            "{k}({})",
                            kinds(
                                v.get("generators")
                                    .and_then(Value::as_array)
                                    .map_or(&[], Vec::as_slice)
                            )
                            .join(", ")
                        ),
                        _ => k.clone(),
                    })
            })
            .collect()
    }
    kinds(
        set.pointer("/spec/generators")
            .and_then(Value::as_array)
            .map_or(&[], Vec::as_slice),
    )
    .join(", ")
}

/// An `ApplicationSet`'s error condition (`ErrorOccurred` true), if any.
#[must_use]
pub fn appset_error(set: &Value) -> Option<String> {
    set.pointer("/status/conditions")
        .and_then(Value::as_array)?
        .iter()
        .find(|c| {
            c.get("type").and_then(Value::as_str) == Some("ErrorOccurred")
                && c.get("status").and_then(Value::as_str) == Some("True")
        })
        .map(|c| {
            c.get("message")
                .and_then(Value::as_str)
                .unwrap_or("ErrorOccurred")
                .replace('\n', " ")
        })
}

fn appset_cells(object: &Object, now: Timestamp) -> Vec<String> {
    let set = object.value();
    let error = appset_error(set);
    let apps = set
        .pointer("/status/resourcesCount")
        .and_then(Value::as_i64)
        .or_else(|| {
            set.pointer("/status/resources")
                .and_then(Value::as_array)
                .and_then(|r| i64::try_from(r.len()).ok())
        })
        .map_or_else(|| "-".to_owned(), |n| n.to_string());
    vec![
        object.name().to_owned(),
        if error.is_some() { "Error" } else { "OK" }.to_owned(),
        generators(set),
        apps,
        error.unwrap_or_default(),
        age(object, now),
    ]
}

fn rollout_cells(object: &Object, now: Timestamp) -> Vec<String> {
    let ro = RolloutSummary::of(object);
    vec![
        object.name().to_owned(),
        ro.strategy.clone(),
        ro.phase.clone(),
        ro.step_text(),
        ro.weight
            .map_or_else(|| "-".to_owned(), |w| format!("{w}%")),
        ro.desired.to_string(),
        ro.ready.to_string(),
        ro.updated.to_string(),
        ro.available.to_string(),
        ro.stable.clone(),
        if ro.canary == ro.stable {
            String::new()
        } else {
            ro.canary.clone()
        },
        ro.images.join(", "),
        ro.message.clone(),
        age(object, now),
    ]
}

/// The tone of an Argo status word: sync (`Synced`, `OutOfSync`), health
/// (`Healthy`, `Degraded`, …), a rollout's phase or an analysis's.
#[must_use]
pub fn status_tone(text: &str) -> Option<Tone> {
    let word = text.split([' ', '·', '(']).next().unwrap_or_default();
    match word {
        "Synced" | "Healthy" | "Successful" | "Succeeded" | "OK" => Some(Tone::Success),
        "OutOfSync" | "Progressing" | "Paused" | "Suspended" | "Missing" | "Inconclusive"
        | "Running" | "Pending" | "Terminating" => Some(Tone::Warning),
        "Degraded" | "Aborted" | "Failed" | "Error" | "SyncFailed" => Some(Tone::Error),
        "Unknown" => Some(Tone::Muted),
        _ => None,
    }
    .map(|tone| {
        if text.contains("sync failed") {
            Tone::Error
        } else {
            tone
        }
    })
}

/// Whether a table column of an Argo table is toned by [`status_tone`].
#[must_use]
pub fn toned_column(name: &str) -> bool {
    ["Sync", "Health", "Argo"]
        .iter()
        .any(|c| name.eq_ignore_ascii_case(c))
}

// -- The index -------------------------------------------------------------------

/// Write warnings for objects Argo CD manages: one line per app (several
/// objects of one app named once), from the index.
#[must_use]
pub fn managed_warnings(index: &ManagedIndex, write: &Write) -> Vec<String> {
    if index.is_empty() {
        return Vec::new();
    }
    if let WriteKind::Argo(argo_write) = &write.kind
        && !argo_write.drifts()
    {
        return Vec::new();
    }
    let delete = matches!(
        write.kind,
        WriteKind::Delete(_) | WriteKind::Uninstall { .. }
    );
    let mut apps: BTreeMap<argo::AppRef, (Option<argo::SyncPolicy>, usize)> = BTreeMap::new();
    for target in &write.targets {
        let Some(object) = target.object.as_ref() else {
            continue;
        };
        if let Some(managed) = index.managed(object) {
            let entry = apps.entry(managed.app).or_insert((managed.policy, 0));
            entry.1 += 1;
        }
    }
    let home = index.tracking.namespace.clone();
    apps.into_iter()
        .map(|(app, (policy, count))| {
            let mut line = argo::write_warning(&app.label(&home), policy, delete);
            if write.targets.len() > 1 {
                line = format!("{line} ({})", crate::ui::plural(count, "object", "objects"));
            }
            line
        })
        .collect()
}

impl App {
    /// The Applications feed's kind, when Argo CD is here.
    #[must_use]
    pub fn argo_apps_resource(&self) -> Option<ApiResource> {
        find(&self.cluster.resources, argo::APPLICATION).cloned()
    }

    /// The Applications arrived: index them, and read `argocd-cm` once.
    pub fn on_argo_apps(&mut self, apps: Vec<Object>) -> Update<Msg> {
        self.argo.apps = apps;
        self.argo.problem = None;
        self.rebuild_argo_index();
        self.ask_argo_config()
    }

    /// Rebuild the index (apps or tracking changed) and the column.
    fn rebuild_argo_index(&mut self) {
        let tracking = self.argo.tracking.clone().unwrap_or_else(|| Tracking {
            namespace: self.argo_home(),
            ..Tracking::default()
        });
        self.argo.index = Arc::new(ManagedIndex::new(&self.argo.apps, tracking));
        self.refresh_argo_cells();
    }

    /// Argo CD's own namespace: `argocd` when apps live there, else where
    /// most do.
    fn argo_home(&self) -> String {
        let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
        for app in &self.argo.apps {
            *counts
                .entry(app.namespace().unwrap_or_default())
                .or_default() += 1;
        }
        if counts.is_empty() || counts.contains_key(argo::DEFAULT_NAMESPACE) {
            return argo::DEFAULT_NAMESPACE.to_owned();
        }
        counts.into_iter().max_by_key(|(_, n)| *n).map_or_else(
            || argo::DEFAULT_NAMESPACE.to_owned(),
            |(ns, _)| ns.to_owned(),
        )
    }

    /// Read `argocd-cm`'s tracking settings once per connection.
    fn ask_argo_config(&mut self) -> Update<Msg> {
        let generation = self.cluster.generation;
        if self.argo.config_asked == Some(generation) {
            return Update::none();
        }
        let (Some(client), Some(configmaps)) = (
            self.cluster.client.clone(),
            self.cluster.find("configmaps", &BTreeMap::new()).cloned(),
        ) else {
            return Update::none();
        };
        self.argo.config_asked = Some(generation);
        let namespace = self.argo_home();
        Update::none().with_command(Command::replace(
            CommandKey::new("argo-config"),
            async move {
                let result = client
                    .get(&configmaps, Some(&namespace), argo::CONFIG_MAP)
                    .await
                    .map(|cm| Tracking::from_config(cm.pointer("/data"), &namespace))
                    .map_err(|e| e.to_string());
                Some(Msg::ArgoConfig { generation, result })
            },
        ))
    }

    /// `argocd-cm` was read (or could not be: the defaults stay).
    pub fn on_argo_config(
        &mut self,
        generation: u64,
        result: Result<Tracking, String>,
    ) -> Update<Msg> {
        if generation != self.cluster.generation {
            return Update::none();
        }
        if let Ok(tracking) = result {
            self.argo.tracking = Some(tracking);
            self.rebuild_argo_index();
            return Update::redraw();
        }
        Update::none()
    }

    /// The Applications could not be listed.
    pub fn on_argo_problem(&mut self, problem: String) {
        self.argo.problem = Some(problem);
    }

    /// Each row's `ARGO` cell (none on Argo CD's own tables, and none when
    /// no app is indexed: nothing is read per row then).
    pub fn refresh_argo_cells(&mut self) {
        let index = Arc::clone(&self.argo.index);
        let skip = self
            .resources
            .resource
            .as_ref()
            .is_none_or(|r| is(r, argo::APPLICATION));
        let cells: Vec<Option<String>> = match &self.resources.table {
            Some(table) if !index.is_empty() && !skip => {
                let home = index.tracking.namespace.clone();
                table
                    .rows
                    .iter()
                    .map(|row| {
                        row.object
                            .as_ref()
                            .and_then(|o| index.managed(o))
                            .map(|m| m.cell(&home))
                    })
                    .collect()
            }
            _ => Vec::new(),
        };
        self.resources.argo_cells = if cells.iter().any(Option::is_some) {
            cells
        } else {
            Vec::new()
        };
    }

    // -- The detail -----------------------------------------------------------------

    /// The detail's Argo tabs for `resource` (`None`: not an Argo kind).
    #[must_use]
    pub fn argo_tabs(resource: &ApiResource) -> Option<Vec<DetailTab>> {
        use DetailTab as T;
        if is(resource, argo::APPLICATION) {
            Some(vec![
                T::ArgoSummary,
                T::ArgoResources,
                T::ArgoHistory,
                T::Describe,
                T::Yaml,
                T::Events,
            ])
        } else if is(resource, argo::APPLICATION_SET) || is(resource, argo::APP_PROJECT) {
            Some(vec![T::ArgoSummary, T::Describe, T::Yaml, T::Events])
        } else if is(resource, rollouts::ROLLOUT) {
            Some(vec![
                T::Describe,
                T::RolloutSteps,
                T::RolloutAnalysis,
                T::Yaml,
                T::Events,
                T::Logs,
            ])
        } else {
            None
        }
    }

    /// The object the detail shows, as live as b9s has it: the table's (or
    /// graph's) copy, which the feed keeps current, else the one fetched.
    #[must_use]
    pub fn argo_object(&self) -> Option<&Object> {
        let target = self.detail_target()?;
        let live = if self.graph_active() {
            self.selected_node().map(|n| &n.object)
        } else {
            self.selected_row().and_then(|r| r.object.as_ref())
        };
        live.filter(|o| o.name() == target.name && o.namespace() == target.namespace.as_deref())
            .or_else(|| self.resources.detail.object.ready())
    }

    /// The Argo kind the detail shows (`Application`, `Rollout`, …).
    #[must_use]
    pub fn argo_kind(&self) -> Option<String> {
        let target = self.detail_target()?;
        (target.resource.group == argo::GROUP).then_some(target.resource.kind)
    }

    /// The scope of the Argo keys for what is selected (`None`: not an
    /// Argo kind).
    #[must_use]
    pub fn argo_scope(&self) -> Option<crate::keymap::Scope> {
        let resource = if self.graph_active() {
            let node = self.selected_node()?;
            let gk = &node.key.group_kind;
            if gk.group != argo::GROUP {
                return None;
            }
            return match gk.kind.as_str() {
                rollouts::ROLLOUT => Some(crate::keymap::Scope::Rollouts),
                argo::APPLICATION | argo::APPLICATION_SET | argo::APP_PROJECT => {
                    Some(crate::keymap::Scope::ArgoCd)
                }
                _ => None,
            };
        } else {
            self.resources.resource.as_ref()?
        };
        if is_argo_cd(resource) {
            Some(crate::keymap::Scope::ArgoCd)
        } else if is(resource, rollouts::ROLLOUT) {
            Some(crate::keymap::Scope::Rollouts)
        } else {
            None
        }
    }

    /// Fetch what the detail lists beside an Argo object: a `Rollout`'s
    /// `AnalysisRuns`, an `ApplicationSet`'s `Applications`.
    pub(crate) fn fetch_argo_related(&mut self) -> Update<Msg> {
        let Some(target) = self.detail_target() else {
            return Update::none();
        };
        let kind = if is(&target.resource, rollouts::ROLLOUT) {
            rollouts::ANALYSIS_RUN
        } else if is(&target.resource, argo::APPLICATION_SET) {
            argo::APPLICATION
        } else {
            return Update::none();
        };
        let (Some(client), Some(resource)) = (
            self.cluster.client.clone(),
            find(&self.cluster.resources, kind).cloned(),
        ) else {
            self.resources.detail.related =
                Loadable::Failed(format!("{kind}s are not served here"));
            return Update::none();
        };
        self.resources.detail.related = Loadable::Loading;
        let (key, namespace) = (target.key, target.namespace);
        Update::none().with_command(Command::replace(
            CommandKey::new("detail-related"),
            async move {
                let result = client
                    .list(&resource, namespace.as_deref(), None, None)
                    .await
                    .map_err(|e| e.to_string());
                Some(Msg::Related { key, result })
            },
        ))
    }

    /// The detail's related objects arrived.
    pub fn on_related(&mut self, key: &str, result: Result<Vec<Object>, String>) -> Update<Msg> {
        if self.resources.detail.key.as_deref() != Some(key) {
            return Update::none();
        }
        self.resources.detail.related = match result {
            Ok(objects) => Loadable::Ready(objects),
            Err(e) => Loadable::Failed(e),
        };
        Update::redraw()
    }

    /// The Resources tab's rows (the live app's `status.resources`).
    #[must_use]
    pub fn argo_resource_rows(&self) -> Vec<argo::ResourceStatus> {
        self.argo_object()
            .filter(|o| argo::object_is(o, argo::APPLICATION))
            .map_or_else(Vec::new, |o| argo::resources(o.value()))
    }

    /// Whether the detail shows the Argo Resources (or History) tab with
    /// the keyboard: movement moves its cursor.
    #[must_use]
    pub fn argo_cursor_tab(&self) -> bool {
        self.tab == Screen::Resources
            && self.focus == Focus::Detail
            && matches!(
                self.detail_tab(),
                DetailTab::ArgoResources | DetailTab::ArgoHistory
            )
    }

    /// Move the Resources (or History) tab's cursor.
    pub fn argo_move(&mut self, delta: isize) -> Update<Msg> {
        let len = match self.detail_tab() {
            DetailTab::ArgoHistory => self
                .argo_object()
                .map_or(0, |o| argo::history(o.value()).len()),
            _ => self.argo_resource_rows().len(),
        };
        let at = isize::try_from(self.resources.detail.argo_cursor).unwrap_or(0);
        let last = isize::try_from(len.saturating_sub(1)).unwrap_or(0);
        self.resources.detail.argo_cursor =
            usize::try_from(at.saturating_add(delta).clamp(0, last)).unwrap_or(0);
        Update::redraw()
    }

    /// Mark the Resources tab's row (a sync of the marked rows only).
    pub fn argo_toggle_mark(&mut self) -> Update<Msg> {
        let rows = self.argo_resource_rows();
        let Some(row) = rows.get(self.resources.detail.argo_cursor) else {
            return Update::none();
        };
        let key = row.key();
        if !self.resources.detail.argo_marks.remove(&key) {
            self.resources.detail.argo_marks.insert(key);
        }
        Update::redraw()
    }

    /// Show the Resources tab's object in its table (`graph`: the graph).
    pub fn argo_jump(&mut self, graph: bool) -> Update<Msg> {
        let rows = self.argo_resource_rows();
        let Some(row) = rows.get(self.resources.detail.argo_cursor).cloned() else {
            return Update::none();
        };
        let namespace = (!row.namespace.is_empty()).then(|| row.namespace.clone());
        self.jump_to(&row.group, &row.kind, namespace, &row.name, graph)
    }

    // -- Actions --------------------------------------------------------------------

    /// The targets of an Argo write: the marked rows (else the selection)
    /// of `kind`.
    fn argo_targets(&mut self, kind: &str, verb: &str) -> Option<Vec<Target>> {
        if let Some(why) = crate::actions::refusal(self) {
            self.toast(Tone::Warning, why);
            return None;
        }
        let targets: Vec<Target> = self
            .write_targets()
            .into_iter()
            .filter(|t| is(&t.resource, kind) && crate::writes::patchable(&t.resource))
            .collect();
        if targets.is_empty() {
            self.toast(Tone::Info, format!("{verb} works on {kind}s: select one"));
            return None;
        }
        Some(targets)
    }

    fn argo_write(&mut self, write: ArgoWrite, targets: Vec<Target>) -> Update<Msg> {
        self.request_action(
            crate::actions::AppAction::Write(Write {
                kind: WriteKind::Argo(Box::new(write)),
                targets,
            }),
            None,
        )
    }

    /// An Argo action's key.
    #[allow(clippy::too_many_lines)] // one arm per action
    pub(crate) fn argo_action(&mut self, action: Action) -> Update<Msg> {
        use argo::PolicyChange as P;
        match action {
            Action::ArgoSummary => return self.show_detail(DetailTab::ArgoSummary),
            Action::ArgoResources => return self.show_detail(DetailTab::ArgoResources),
            Action::ArgoHistory => return self.show_detail(DetailTab::ArgoHistory),
            Action::RolloutSteps => return self.show_detail(DetailTab::RolloutSteps),
            Action::RolloutAnalysis => {
                let update = self.show_detail(DetailTab::RolloutAnalysis);
                return update.merge(self.fetch_argo_related());
            }
            _ => {}
        }
        let app_kind = argo::APPLICATION;
        let ro = rollouts::ROLLOUT;
        let (kind, verb) = match action {
            Action::ArgoSync => (app_kind, "Sync"),
            Action::ArgoRefresh => (app_kind, "Refresh"),
            Action::ArgoRollback => (app_kind, "Rollback"),
            Action::ArgoAutoSync => (app_kind, "Auto-sync"),
            Action::ArgoSelfHeal => (app_kind, "Self-heal"),
            Action::ArgoAutoPrune => (app_kind, "Auto-prune"),
            Action::ArgoTerminate => (app_kind, "Terminate"),
            Action::RolloutPromote | Action::RolloutPromoteFull => (ro, "Promote"),
            Action::RolloutAbort => (ro, "Abort"),
            Action::RolloutRetry => (ro, "Retry"),
            Action::RolloutPause => (ro, "Pause"),
            Action::RolloutResume => (ro, "Resume"),
            Action::RolloutUndo => (ro, "Undo"),
            _ => return Update::none(),
        };
        let Some(targets) = self.argo_targets(kind, verb) else {
            return Update::redraw();
        };
        let current = |t: &Target| t.object.as_ref().map(|o| argo::SyncPolicy::of(o.value()));
        let write = match action {
            Action::ArgoSync => {
                let resources: Vec<ObjectKey> = if targets.len() == 1 {
                    self.resources.detail.argo_marks.iter().cloned().collect()
                } else {
                    Vec::new()
                };
                ArgoWrite::Sync(argo::SyncOptions {
                    resources,
                    ..argo::SyncOptions::default()
                })
            }
            Action::ArgoRefresh => ArgoWrite::Refresh { hard: false },
            Action::ArgoRollback => return self.start_argo_rollback(targets),
            // A toggle: from the first target's state.
            Action::ArgoAutoSync => ArgoWrite::Policy(P::Automated(
                !current(&targets[0]).is_some_and(|p| p.automated),
            )),
            Action::ArgoSelfHeal => ArgoWrite::Policy(P::SelfHeal(
                !current(&targets[0]).is_some_and(|p| p.self_heal),
            )),
            Action::ArgoAutoPrune => {
                ArgoWrite::Policy(P::Prune(!current(&targets[0]).is_some_and(|p| p.prune)))
            }
            Action::ArgoTerminate => ArgoWrite::Terminate,
            Action::RolloutPromote => ArgoWrite::Promote { full: false },
            Action::RolloutPromoteFull => ArgoWrite::Promote { full: true },
            Action::RolloutAbort => ArgoWrite::Abort,
            Action::RolloutRetry => ArgoWrite::Retry,
            Action::RolloutPause => ArgoWrite::Pause,
            Action::RolloutResume => ArgoWrite::Resume,
            Action::RolloutUndo => ArgoWrite::Undo { revision: 0 },
            _ => return Update::none(),
        };
        self.argo_write(write, targets)
    }

    /// Rollback: refused while automated sync is on (as Argo CD refuses
    /// it), offering to turn it off first; else choose the entry.
    fn start_argo_rollback(&mut self, targets: Vec<Target>) -> Update<Msg> {
        let [target] = targets.as_slice() else {
            self.toast(Tone::Info, "Roll back one app at a time");
            return Update::redraw();
        };
        let Some(object) = target.object.clone() else {
            return Update::none();
        };
        if argo::SyncPolicy::of(object.value()).automated {
            self.toast(
                Tone::Warning,
                "rollback cannot be initiated when auto-sync is enabled: turn auto-sync off first",
            );
            return self.argo_write(
                ArgoWrite::Policy(argo::PolicyChange::Automated(false)),
                targets,
            );
        }
        let history = argo::history(object.value());
        if history.len() < 2 {
            self.toast(Tone::Info, "No earlier deployment to roll back to");
            return Update::redraw();
        }
        // From the History tab, its cursor's entry.
        if self.detail_tab() == DetailTab::ArgoHistory
            && let Some(entry) = history.get(self.resources.detail.argo_cursor)
        {
            let id = entry.id;
            return self.argo_write(
                ArgoWrite::Rollback {
                    id,
                    prune: false,
                    dry_run: false,
                },
                targets,
            );
        }
        let now = self.now();
        let items: Vec<(String, String)> = history
            .iter()
            .skip(1)
            .map(|h| {
                (
                    format!("{}  {}", h.id, argo::short_revision(&h.revision)),
                    format!(
                        "{} · {}",
                        h.deployed_at
                            .map_or_else(|| "?".to_owned(), |t| t.age_at(now)),
                        if h.initiated_by.is_empty() {
                            "?"
                        } else {
                            &h.initiated_by
                        }
                    ),
                )
            })
            .collect();
        let ids = history.iter().skip(1).map(|h| h.id).collect();
        self.modal = Some(crate::state::Modal::Choice(crate::logs::Choice {
            title: format!("Roll {} back to which deployment?", target.label()),
            items,
            rows: bmux_tui_components::uniform_list::UniformListState::default(),
            purpose: crate::logs::ChoicePurpose::ArgoRollback {
                target: Box::new(target.clone()),
                ids,
            },
        }));
        Update::redraw()
    }

    /// Ask for the revision of the sync being confirmed (the confirmation
    /// opens again with it; empty: the target revision).
    pub(crate) fn prompt_argo_revision(&mut self) -> Update<Msg> {
        let Some(crate::state::Modal::Confirm(confirm)) = self.modal.as_ref() else {
            return Update::none();
        };
        let crate::actions::AppAction::Write(write) = &confirm.action else {
            return Update::none();
        };
        let WriteKind::Argo(argo) = &write.kind else {
            return Update::none();
        };
        let ArgoWrite::Sync(options) = argo.as_ref() else {
            return Update::none();
        };
        // The assistant's sync names its own revision.
        if !confirm.replies.is_empty() {
            return Update::none();
        }
        let field =
            crate::field::TextField::new("a branch, tag or commit (empty: the target revision)")
                .with_value(options.revision.as_deref().unwrap_or_default());
        let write = Box::new(write.clone());
        self.modal = Some(crate::state::Modal::Prompt {
            title: "Sync to which revision?".to_owned(),
            field,
            purpose: crate::write_ui::PromptFor::ArgoRevision(write),
        });
        Update::redraw()
    }

    /// The deployment to roll back to was chosen.
    pub(crate) fn argo_rollback_chosen(&mut self, target: Target, id: i64) -> Update<Msg> {
        self.argo_write(
            ArgoWrite::Rollback {
                id,
                prune: false,
                dry_run: false,
            },
            vec![target],
        )
    }
}

// -- Detail lines ----------------------------------------------------------------

fn field(indent: usize, key: &str, value: impl Into<String>, tone: Option<Tone>) -> Line {
    Line::Field {
        indent,
        key: key.to_owned(),
        value: value.into(),
        tone,
    }
}

fn item(indent: usize, text: impl Into<String>, tone: Option<Tone>) -> Line {
    Line::Item {
        indent,
        text: text.into(),
        tone,
    }
}

fn when(t: Option<Timestamp>, now: Timestamp) -> String {
    t.map_or_else(
        || "-".to_owned(),
        |t| format!("{} ago ({})", t.age_at(now), t.to_rfc3339()),
    )
}

/// An Application's Summary tab.
#[must_use]
pub fn app_summary(object: &Object, now: Timestamp) -> Vec<Line> {
    let app = AppSummary::of(object);
    let value = object.value();
    let mut out = vec![
        Line::Section("Application".to_owned()),
        field(0, "name", app.app.label(""), None),
        field(0, "project", &app.project, None),
        field(0, "sync", &app.sync, status_tone(&app.sync)),
        field(0, "health", &app.health, status_tone(&app.health)),
    ];
    if !app.health_message.is_empty() {
        out.push(field(1, "message", &app.health_message, None));
    }
    out.push(field(0, "revision", &app.revision, None));
    out.push(field(0, "last sync", when(app.last_sync, now), None));
    if app.reconciled_at.is_some() {
        out.push(field(0, "reconciled", when(app.reconciled_at, now), None));
    }
    out.push(Line::Section("Sources".to_owned()));
    for line in argo::source_lines(value) {
        out.push(item(0, line, None));
    }
    out.push(Line::Section("Destination".to_owned()));
    out.push(field(0, "server", &app.destination, None));
    out.push(field(0, "namespace", &app.destination_namespace, None));
    out.push(Line::Section("Sync policy".to_owned()));
    let on = |b: bool| if b { "on" } else { "off" };
    out.push(field(0, "automated", on(app.policy.automated), None));
    out.push(field(0, "self-heal", on(app.policy.self_heal), None));
    out.push(field(0, "prune", on(app.policy.prune), None));
    let options: Vec<&str> = value
        .pointer("/spec/syncPolicy/syncOptions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    if !options.is_empty() {
        out.push(field(0, "options", options.join(", "), None));
    }
    if let Some(limit) = value
        .pointer("/spec/syncPolicy/retry/limit")
        .and_then(Value::as_i64)
    {
        out.push(field(0, "retry limit", limit.to_string(), None));
    }
    if !app.conditions.is_empty() {
        out.push(Line::Section("Conditions".to_owned()));
        for (kind, message) in &app.conditions {
            let tone = if kind.ends_with("Error") {
                Some(Tone::Error)
            } else {
                Some(Tone::Warning)
            };
            out.push(field(0, kind, message, tone));
        }
    }
    out.push(Line::Section("Operation".to_owned()));
    match &app.operation {
        None if app.requested => out.push(item(
            0,
            "a sync is asked for; the controller has not taken it yet",
            Some(Tone::Warning),
        )),
        None => out.push(item(0, "none yet", Some(Tone::Muted))),
        Some(op) => {
            out.push(field(0, "phase", &op.phase, status_tone(&op.phase)));
            if !op.message.is_empty() {
                out.push(field(0, "message", &op.message, None));
            }
            if !op.initiated_by.is_empty() {
                out.push(field(0, "by", &op.initiated_by, None));
            }
            out.push(field(0, "started", when(op.started_at, now), None));
            out.push(field(0, "finished", when(op.finished_at, now), None));
            if op.retry_count > 0 {
                out.push(field(0, "retries", op.retry_count.to_string(), None));
            }
            if !op.revision.is_empty() {
                out.push(field(
                    0,
                    "revision",
                    argo::short_revision(&op.revision),
                    None,
                ));
            }
            sync_results(&op.results, &mut out);
        }
    }
    out
}

/// The last sync's result, one line per object (a hook's phase only for
/// hooks: Argo CD records one for plain resources too).
fn sync_results(results: &[argo::SyncResult], out: &mut Vec<Line>) {
    if results.is_empty() {
        return;
    }
    out.push(Line::Section("Last sync result".to_owned()));
    for r in results {
        let phase = if r.hook_type.is_empty() || r.hook_phase.is_empty() {
            String::new()
        } else {
            format!(" ({} hook {})", r.hook_type, r.hook_phase)
        };
        out.push(item(
            0,
            format!("{:<10} {}{phase}  {}", r.status, r.label, r.message),
            status_tone(&r.status),
        ));
    }
}

/// An `ApplicationSet`'s Summary: generators, conditions, its apps.
#[must_use]
pub fn appset_summary(object: &Object, apps: &Loadable<Vec<Object>>) -> Vec<Line> {
    let set = object.value();
    let mut out = vec![
        Line::Section("ApplicationSet".to_owned()),
        field(0, "generators", generators(set), None),
    ];
    if let Some(template) = set
        .pointer("/spec/template/metadata/name")
        .and_then(Value::as_str)
    {
        out.push(field(0, "app name", template, None));
    }
    let conditions: Vec<&Value> = set
        .pointer("/status/conditions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .collect();
    if !conditions.is_empty() {
        out.push(Line::Section("Conditions".to_owned()));
        for c in conditions {
            let s = |k: &str| c.get(k).and_then(Value::as_str).unwrap_or_default();
            let bad = s("type") == "ErrorOccurred" && s("status") == "True";
            out.push(field(
                0,
                s("type"),
                format!("{} {}", s("status"), s("message").replace('\n', " ")),
                bad.then_some(Tone::Error),
            ));
        }
    }
    out.push(Line::Section("Applications".to_owned()));
    match apps {
        Loadable::Ready(apps) => {
            let mine: Vec<&Object> = apps
                .iter()
                .filter(|a| {
                    a.owner_references().iter().any(|o| {
                        o.kind == argo::APPLICATION_SET
                            && object
                                .uid()
                                .map_or_else(|| o.name == object.name(), |uid| o.uid == uid)
                    })
                })
                .collect();
            if mine.is_empty() {
                out.push(item(0, "none generated", Some(Tone::Muted)));
            }
            for app in mine {
                let s = AppSummary::of(app);
                out.push(item(
                    0,
                    format!("{:<32} {:<10} {}", app.name(), s.sync, s.health),
                    status_tone(&s.health)
                        .filter(|t| *t != Tone::Success)
                        .or_else(|| status_tone(&s.sync)),
                ));
            }
        }
        Loadable::Failed(e) => out.push(item(0, e.clone(), Some(Tone::Error))),
        Loadable::Idle | Loadable::Loading => out.push(item(0, "listing…", Some(Tone::Muted))),
    }
    out
}

/// An `AppProject`'s Summary: destinations and sources.
#[must_use]
pub fn project_summary(object: &Object) -> Vec<Line> {
    let project = object.value();
    let list = |pointer: &str| -> Vec<&Value> {
        project
            .pointer(pointer)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .collect()
    };
    let mut out = vec![Line::Section("Destinations".to_owned())];
    for d in list("/spec/destinations") {
        let s = |k: &str| d.get(k).and_then(Value::as_str).unwrap_or("*");
        out.push(item(
            0,
            format!(
                "{} · namespace {}",
                d.get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_else(|| s("server")),
                s("namespace")
            ),
            None,
        ));
    }
    out.push(Line::Section("Source repositories".to_owned()));
    for repo in list("/spec/sourceRepos") {
        out.push(item(0, repo.as_str().unwrap_or_default(), None));
    }
    if let Some(description) = project.pointer("/spec/description").and_then(Value::as_str) {
        out.insert(0, field(0, "description", description, None));
    }
    out
}

/// The Resources tab's rows as text: kind, namespace/name, sync, health,
/// hook and prune markers.
#[must_use]
pub fn resource_line(row: &argo::ResourceStatus) -> String {
    let mut marks = Vec::new();
    if row.hook {
        marks.push("hook");
    }
    if row.requires_pruning {
        marks.push("prune");
    }
    let name = if row.namespace.is_empty() {
        row.name.clone()
    } else {
        format!("{}/{}", row.namespace, row.name)
    };
    format!(
        "{:<22} {:<40} {:<10} {:<12} {}",
        row.kind,
        name,
        if row.status.is_empty() {
            "-"
        } else {
            &row.status
        },
        if row.health.is_empty() {
            "-"
        } else {
            &row.health
        },
        marks.join(" ")
    )
}

/// The History tab's rows: id, revision, deployed, by.
#[must_use]
pub fn history_line(entry: &argo::HistoryEntry, now: Timestamp) -> String {
    let revision = if entry.revisions.len() > 1 {
        // Several sources often share a repository (and so a revision).
        let mut shown: Vec<String> = Vec::new();
        for r in &entry.revisions {
            let r = argo::short_revision(r);
            if !shown.contains(&r) {
                shown.push(r);
            }
        }
        shown.join(", ")
    } else {
        argo::short_revision(&entry.revision)
    };
    format!(
        "{:>4}  {:<24} {:<20} {}",
        entry.id,
        revision,
        entry
            .deployed_at
            .map_or_else(|| "-".to_owned(), |t| format!("{} ago", t.age_at(now))),
        if entry.initiated_by.is_empty() {
            "-"
        } else {
            &entry.initiated_by
        }
    )
}

/// A rollout's Steps tab.
#[must_use]
pub fn steps_lines(object: &Object, now: Timestamp) -> Vec<Line> {
    let value = object.value();
    let ro = RolloutSummary::of(object);
    let mut out = vec![
        Line::Section("Rollout".to_owned()),
        field(0, "strategy", &ro.strategy, None),
        field(0, "status", &ro.phase, status_tone(&ro.phase)),
    ];
    if !ro.message.is_empty() {
        out.push(field(0, "message", &ro.message, None));
    }
    if let Some(weight) = ro.weight {
        out.push(field(0, "canary weight", format!("{weight}%"), None));
    }
    out.push(field(0, "stable", &ro.stable, None));
    out.push(field(0, "current", &ro.canary, None));
    for (reason, since) in &ro.pauses {
        out.push(field(
            0,
            "paused",
            format!(
                "{reason} since {}",
                since.map_or_else(|| "?".to_owned(), |t| format!("{} ago", t.age_at(now)))
            ),
            Some(Tone::Warning),
        ));
    }
    if let Some((active, preview)) = rollouts::blue_green_services(value) {
        out.push(Line::Section("Blue-green".to_owned()));
        out.push(field(0, "active service", active, None));
        out.push(field(
            0,
            "preview service",
            preview.unwrap_or_else(|| "-".to_owned()),
            None,
        ));
        let auto = value
            .pointer("/spec/strategy/blueGreen/autoPromotionEnabled")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        out.push(field(
            0,
            "auto-promotion",
            if auto { "on" } else { "off" },
            None,
        ));
        for (key, pointer) in [
            ("active selector", "/status/blueGreen/activeSelector"),
            ("preview selector", "/status/blueGreen/previewSelector"),
        ] {
            if let Some(s) = value.pointer(pointer).and_then(Value::as_str) {
                out.push(field(0, key, s, None));
            }
        }
        return out;
    }
    let services = rollouts::services(value);
    let traffic = rollouts::traffic_refs(value);
    if !services.is_empty() || !traffic.is_empty() {
        out.push(Line::Section("Services and traffic".to_owned()));
        for (role, name) in services {
            out.push(field(0, role, name, None));
        }
        for (_, kind, name) in traffic {
            out.push(field(0, "traffic", format!("{kind} {name}"), None));
        }
    }
    let steps = rollouts::steps(value);
    out.push(Line::Section(format!("Steps ({})", ro.step_text())));
    if steps.is_empty() {
        out.push(item(
            0,
            "no steps: a plain rolling update",
            Some(Tone::Muted),
        ));
    }
    for step in steps {
        let (mark, tone) = match step.state {
            rollouts::StepState::Done => ("✓", Some(Tone::Success)),
            rollouts::StepState::Current => ("▶", Some(Tone::Warning)),
            rollouts::StepState::Pending => ("·", Some(Tone::Muted)),
        };
        let until = step.until.map_or_else(String::new, |t| {
            let left = t.unix_seconds() - now.unix_seconds();
            if left > 0 {
                format!("  (until {}, {left}s left)", t.to_rfc3339())
            } else {
                format!("  (until {})", t.to_rfc3339())
            }
        });
        out.push(item(
            0,
            format!("{mark} {:>2}. {}{until}", step.index, step.text),
            tone,
        ));
    }
    out
}

/// A rollout's Analysis tab.
#[must_use]
pub fn analysis_lines(object: &Object, runs: &Loadable<Vec<Object>>, now: Timestamp) -> Vec<Line> {
    let runs = match runs {
        Loadable::Ready(runs) => runs,
        Loadable::Failed(e) => return vec![item(0, e.clone(), Some(Tone::Error))],
        Loadable::Idle | Loadable::Loading => {
            return vec![item(0, "listing AnalysisRuns…", Some(Tone::Muted))];
        }
    };
    let mut mine: Vec<rollouts::AnalysisSummary> = runs
        .iter()
        .filter(|r| rollouts::run_of(r, object))
        .map(|r| rollouts::AnalysisSummary::of(r, 3))
        .collect();
    mine.sort_by_key(|r| std::cmp::Reverse(r.started.map(Timestamp::unix_seconds)));
    if mine.is_empty() {
        return vec![item(
            0,
            "No AnalysisRuns for this rollout",
            Some(Tone::Muted),
        )];
    }
    let mut out = Vec::new();
    for run in mine {
        let kind = match (&run.kind, &run.step) {
            (k, Some(step)) if !k.is_empty() => format!("{k} {step}"),
            (k, _) => k.clone(),
        };
        out.push(Line::Section(format!(
            "{}  {}{}",
            run.name,
            run.phase,
            run.started
                .map_or_else(String::new, |t| format!(" · {} ago", t.age_at(now)))
        )));
        if !kind.is_empty() {
            out.push(field(0, "for", kind, None));
        }
        if !run.message.is_empty() {
            out.push(field(0, "message", &run.message, status_tone(&run.phase)));
        }
        for m in &run.metrics {
            out.push(field(
                0,
                &m.name,
                format!(
                    "{}  {} measured · {} ok · {} failed · {} inconclusive · {} errors · last {}",
                    m.phase,
                    m.count,
                    m.successful,
                    m.failed,
                    m.inconclusive,
                    m.errors,
                    if m.values.is_empty() {
                        "-".to_owned()
                    } else {
                        m.values.join(", ")
                    }
                ),
                status_tone(&m.phase),
            ));
            if !m.message.is_empty() {
                out.push(field(1, "message", &m.message, None));
            }
        }
    }
    out
}

/// What the logs of a rollout's pod are: `stable` or `canary` (by its
/// pod-template hash against the rollout's stable and current ones).
#[must_use]
pub fn pod_side(rollout: &Object, pod_labels: &BTreeMap<String, String>) -> Option<&'static str> {
    let hash = pod_labels.get(rollouts::POD_HASH)?;
    let ro = RolloutSummary::of(rollout);
    if *hash == ro.stable {
        Some("stable")
    } else if *hash == ro.canary {
        Some(if ro.strategy == "blueGreen" {
            "preview"
        } else {
            "canary"
        })
    } else {
        Some("old")
    }
}
