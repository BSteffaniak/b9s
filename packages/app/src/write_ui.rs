//! Writes from the keyboard: what they act on, the prompts that lead to
//! them, the editor round trip, their results, and following what they
//! started.
//!
//! Every write ends in [`App::request_action`] (preview → confirm →
//! execute, see [`crate::actions`]); this module gathers what it needs
//! first:
//!
//! * Targets ([`App::write_targets`]): the graph's marked objects (else its
//!   selection), or the table's marked rows (else the cursor's row). Each
//!   action keeps the targets it applies to ([`applies`]).
//! * Prompts: replicas (prefilled), an image (after choosing the container,
//!   prefilled), labels or annotations (`key=value`, `key-` removes).
//! * Edit (`e`): the live object (without `managedFields` and `status`) is
//!   written under `$XDG_STATE_HOME/b9s/edit/`, the TUI lends the terminal
//!   to `$KUBE_EDITOR`/`$EDITOR`/`vi`, and the file is read back. Unchanged
//!   cancels quietly; invalid YAML reopens the editor with the error as a
//!   comment at the top; otherwise the edit's diff is previewed and the
//!   object replaced at the resource version it was read at, so a change on
//!   the server since is refused (409), and b9s offers to open the server's
//!   version.
//! * Results: a toast sums up; when anything failed, a results list shows
//!   each failure with its reason.
//! * Following: after a restart, scale, image change or edit of a
//!   workload, its rollout is followed (a reflector on that one object)
//!   until it completes or stalls (`ProgressDeadlineExceeded`); after a
//!   `CronJob` is run, its Job until it completes or fails. Each ends with
//!   a toast, and a desktop notification (OSC 9) when the terminal is in
//!   the background and `[ui] notify` is on.
//! * Revealing a Secret shows its decoded values in the detail (YAML and
//!   Describe) for that Secret only, until the selection changes or 60
//!   seconds pass. They are never written to disk; copying them asks first.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::Arc;

use b9s_kube::DrainOptions;
use b9s_kube::models::Object;
use b9s_theme::Tone;
use bmux_tui_components::uniform_list::UniformListState;
use bmux_tui_runtime::{Command, CommandKey, Update};
use serde_json::Value;

use crate::actions::{AppAction, refusal};
use crate::field::TextField;
use crate::keymap::Action;
use crate::msg::Msg;
use crate::state::{App, DetailTab, Loadable, Modal, Screen};
use crate::update::TICKS_PER_SEC;
use crate::writes::{
    self, DeleteChoice, FollowSpec, KubeApi, Outcome, Progress, Target, Write, WriteKind,
};

/// How long a Secret's values show.
pub const REVEAL_SECS: u64 = 60;
/// How long a rollout is followed before giving up.
pub const FOLLOW_SECS: u64 = 600;

/// What a prompt's answer is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptFor {
    /// Where to save the logs (which ones).
    SaveLogs(crate::logs::LogsSlot),
    /// How many replicas.
    Scale(Vec<Target>),
    /// A container's new image.
    Image {
        /// What to set it on.
        targets: Vec<Target>,
        /// The container.
        container: String,
    },
    /// Label (or annotation) changes.
    Meta {
        /// What to change.
        targets: Vec<Target>,
        /// Annotations, not labels.
        annotations: bool,
    },
    /// Who can (`verb resource [-n ns]`).
    WhoCan,
    /// What a subject can do.
    WhatCan,
    /// Can I (asks the server).
    CanI,
    /// What to find in a terminal session's scrollback (its id).
    ShellSearch(u64),
    /// The revision an Argo CD sync goes to (the sync, confirmed again
    /// with it).
    ArgoRevision(Box<Write>),
}

/// What an object is fetched whole for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteFetch {
    /// To edit it.
    Edit,
    /// To choose a container of the first of these targets.
    Image(Vec<Target>),
    /// To prefill its replicas.
    Scale(Vec<Target>),
}

/// An edit in progress.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditSession {
    /// What is edited.
    pub target: Target,
    /// The file.
    pub path: PathBuf,
    /// The object as opened (without `managedFields` and `status`).
    pub original: Value,
    /// The text the editor was given this time.
    pub written: String,
}

/// A rollout (or Job) being followed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Following {
    /// What.
    pub spec: FollowSpec,
    /// The tick it started at.
    pub since: u64,
    /// Where it was last.
    pub status: String,
}

/// A Secret whose values show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Revealed {
    /// The detail's key for it.
    pub key: String,
    /// The tick they hide again at.
    pub until: u64,
}

/// What writes left running.
#[derive(Debug, Default)]
pub struct Writes {
    /// Followed rollouts and Jobs, by id.
    pub follows: BTreeMap<u64, Following>,
    /// The Secret whose values show.
    pub revealed: Option<Revealed>,
    /// The edit last handed to the editor.
    pub editing: Option<EditSession>,
    /// Where edits are written, when not [`writes::edit_dir`] (tests).
    pub edit_dir: Option<PathBuf>,
    /// The assistant's calls waiting for a forward to start, by its id.
    pub forward_replies: BTreeMap<u64, Vec<b9s_assistant_models::Reply>>,
}

/// Whether `action` applies to `target`.
#[must_use]
pub fn applies(action: Action, target: &Target) -> bool {
    let r = &target.resource;
    match action {
        Action::Delete | Action::Kill => writes::deletable(r),
        Action::Scale => writes::scalable(target),
        Action::RolloutRestart => writes::restartable(r) || is_rollout(r),
        Action::Edit => writes::editable(r),
        Action::SetImage => writes::has_containers(r) || is_rollout(r),
        Action::Label | Action::Annotate => writes::patchable(r),
        Action::TriggerCronJob => target.is("batch", "CronJob"),
        // Each to the CronJobs it changes (unknown state: either).
        Action::SuspendCronJob | Action::ResumeCronJob => {
            let suspended = target
                .object
                .as_ref()
                .and_then(|o| o.pointer("/spec/suspend"))
                .map(|v| v.as_bool() == Some(true));
            target.is("batch", "CronJob")
                && writes::patchable(r)
                && suspended.is_none_or(|s| s == (action == Action::ResumeCronJob))
        }
        Action::Cordon | Action::Uncordon | Action::Drain => {
            target.is("", "Node") && writes::patchable(r)
        }
        Action::Evict => target.is("", "Pod"),
        _ => false,
    }
}

/// Whether `resource` is an Argo `Rollout` (restart and set image are the
/// plugin's there).
fn is_rollout(resource: &b9s_kube::models::ApiResource) -> bool {
    b9s_kube::models::rollouts::is_rollout(&resource.group, &resource.kind)
        && writes::patchable(resource)
}

/// What an action works on (when nothing selected does).
const fn works_on(action: Action) -> &'static str {
    match action {
        Action::Scale => "Deployments, StatefulSets, ReplicaSets (and kinds with spec.replicas)",
        Action::RolloutRestart => "Deployments, StatefulSets, DaemonSets and Argo Rollouts",
        Action::Edit => "one object (not a Secret) at a time",
        Action::SetImage => "pods, workloads, Jobs and CronJobs",
        Action::TriggerCronJob | Action::SuspendCronJob | Action::ResumeCronJob => "CronJobs",
        Action::Cordon | Action::Uncordon | Action::Drain => "Nodes",
        Action::Evict => "Pods",
        _ => "what the server allows",
    }
}

impl App {
    /// The requests writes make.
    #[must_use]
    pub fn write_api(&self) -> Option<Arc<dyn KubeApi>> {
        self.api.clone().or_else(|| {
            self.cluster
                .client
                .clone()
                .map(|c| Arc::new(c) as Arc<dyn KubeApi>)
        })
    }

    /// What writes act on: the graph's marked objects (else its selection),
    /// or the table's marked rows (else the cursor's row).
    #[must_use]
    pub fn write_targets(&self) -> Vec<Target> {
        if self.tab != Screen::Resources {
            return Vec::new();
        }
        let detail = self.resources.detail.object.ready();
        let with_detail = |mut target: Target| {
            if let Some(object) = detail.filter(|o| {
                o.name() == target.name
                    && o.namespace() == target.namespace.as_deref()
                    && o.kind() == Some(target.resource.kind.as_str())
            }) {
                target.object = Some(object.clone());
            }
            target
        };
        if self.graph_active() {
            let view = &self.resources.graph;
            let Some(graph) = view.graph.as_ref() else {
                return Vec::new();
            };
            let keys: Vec<&b9s_graph::NodeKey> = if view.marked.is_empty() {
                view.selected.iter().collect()
            } else {
                view.marked.iter().collect()
            };
            return keys
                .into_iter()
                .filter_map(|key| {
                    let node = graph.node(graph.index(key)?);
                    let gk = &node.key.group_kind;
                    let resource = self
                        .cluster
                        .resources
                        .iter()
                        .find(|r| r.group == gk.group && r.kind == gk.kind)?
                        .clone();
                    Some(with_detail(Target {
                        resource,
                        namespace: node.namespace().map(str::to_owned),
                        name: node.name().to_owned(),
                        object: Some(node.object.clone()),
                    }))
                })
                .collect();
        }
        let Some(resource) = self.resources.resource.clone() else {
            return Vec::new();
        };
        let name_column = self
            .resources
            .table
            .as_ref()
            .and_then(|t| t.column_index("Name"));
        let fallback = self.namespace.clone().or_else(|| {
            self.cluster
                .client
                .as_ref()
                .map(|c| c.default_namespace().to_owned())
        });
        let workloads = crate::workloads::is_workloads(&resource);
        self.selected_objects()
            .into_iter()
            .map(|row| {
                // A workload row is its object's own kind.
                let resource = row
                    .object
                    .as_ref()
                    .filter(|_| workloads)
                    .and_then(|o| crate::workloads::row_resource(&self.cluster.resources, o))
                    .unwrap_or_else(|| resource.clone());
                let namespace = if resource.namespaced {
                    row.namespace()
                        .map(str::to_owned)
                        .or_else(|| fallback.clone())
                } else {
                    None
                };
                with_detail(Target {
                    resource,
                    namespace,
                    name: crate::browse::row_name(row, name_column),
                    object: row.object.clone(),
                })
            })
            .collect()
    }

    /// The targets `action` applies to (or a toast saying why there are
    /// none).
    fn targets_for(&mut self, action: Action) -> Option<Vec<Target>> {
        if let Some(why) = refusal(self) {
            self.toast(Tone::Warning, why);
            return None;
        }
        let targets: Vec<Target> = self
            .write_targets()
            .into_iter()
            .filter(|t| applies(action, t))
            .collect();
        if targets.is_empty() {
            self.toast(
                Tone::Info,
                format!(
                    "{} works on {}: select one",
                    action.hint(),
                    works_on(action)
                ),
            );
            return None;
        }
        Some(targets)
    }

    /// Preview and confirm a write.
    fn request_write(&mut self, kind: WriteKind, targets: Vec<Target>) -> Update<Msg> {
        // On Argo Rollouts, restart and set image are the plugin's.
        let argo = match &kind {
            _ if !targets.first().is_some_and(|t| is_rollout(&t.resource)) => None,
            WriteKind::Restart => Some(crate::argo_writes::ArgoWrite::Restart),
            WriteKind::SetImage { container, image } => {
                Some(crate::argo_writes::ArgoWrite::SetImage {
                    container: container.clone(),
                    image: image.clone(),
                })
            }
            _ => None,
        };
        if let Some(argo) = argo {
            let targets = targets
                .into_iter()
                .filter(|t| is_rollout(&t.resource))
                .collect();
            return self.request_action(
                AppAction::Write(Write {
                    kind: WriteKind::Argo(Box::new(argo)),
                    targets,
                }),
                None,
            );
        }
        let targets = if matches!(kind, WriteKind::Restart | WriteKind::SetImage { .. }) {
            targets
                .into_iter()
                .filter(|t| !is_rollout(&t.resource))
                .collect()
        } else {
            targets
        };
        self.request_action(AppAction::Write(Write { kind, targets }), None)
    }

    /// A write action's key.
    pub(crate) fn write_action(&mut self, action: Action) -> Update<Msg> {
        if action == Action::RevealSecret {
            return self.request_reveal();
        }
        let Some(targets) = self.targets_for(action) else {
            return Update::redraw();
        };
        match action {
            Action::Delete => {
                self.request_write(WriteKind::Delete(DeleteChoice::default()), targets)
            }
            Action::Kill => self.request_write(
                WriteKind::Delete(DeleteChoice {
                    force: true,
                    ..DeleteChoice::default()
                }),
                targets,
            ),
            Action::Scale => self.prompt_scale(targets),
            Action::RolloutRestart => self.request_write(WriteKind::Restart, targets),
            Action::Edit => {
                if let Ok([target]) = <[Target; 1]>::try_from(targets) {
                    self.start_edit(target)
                } else {
                    self.toast(Tone::Info, "Edit one object at a time");
                    Update::redraw()
                }
            }
            Action::SetImage => self.start_set_image(targets),
            Action::Label => self.prompt_meta(targets, false),
            Action::Annotate => self.prompt_meta(targets, true),
            Action::TriggerCronJob => self.request_write(WriteKind::Trigger, targets),
            Action::SuspendCronJob => self.request_write(WriteKind::Suspend(true), targets),
            Action::ResumeCronJob => self.request_write(WriteKind::Suspend(false), targets),
            Action::Cordon => self.request_write(WriteKind::Cordon(true), targets),
            Action::Uncordon => self.request_write(WriteKind::Cordon(false), targets),
            Action::Drain => self.request_write(WriteKind::Drain(DrainOptions::default()), targets),
            Action::Evict => self.request_write(WriteKind::Evict, targets),
            _ => Update::none(),
        }
    }

    /// Fetch `target` whole for `purpose`.
    fn fetch_for(&mut self, purpose: WriteFetch, target: Target) -> Update<Msg> {
        let Some(api) = self.write_api() else {
            self.toast(Tone::Warning, "not connected");
            return Update::redraw();
        };
        Update::none().with_command(Command::replace(
            CommandKey::new("write-fetch"),
            async move {
                let result = api
                    .get(&target.resource, target.namespace.as_deref(), &target.name)
                    .await
                    .map(Box::new)
                    .map_err(|e| e.to_string());
                Some(Msg::WriteFetched {
                    purpose,
                    target: Box::new(target),
                    result,
                })
            },
        ))
    }

    /// An object a write needs arrived.
    pub fn on_write_fetched(
        &mut self,
        purpose: WriteFetch,
        target: Target,
        result: Result<Box<Object>, String>,
    ) -> Update<Msg> {
        let object = match result {
            Ok(object) => *object,
            Err(e) => {
                self.toast(Tone::Error, format!("{}: {e}", target.label()));
                return Update::redraw();
            }
        };
        match purpose {
            WriteFetch::Edit => self.open_edit(target, &object),
            WriteFetch::Image(targets) => {
                let containers = writes::containers(&object);
                self.choose_container(targets, containers)
            }
            WriteFetch::Scale(targets) => {
                let current = object.pointer("/spec/replicas").and_then(Value::as_u64);
                self.scale_prompt(targets, current)
            }
        }
    }

    // -- Prompts --------------------------------------------------------------

    fn prompt(&mut self, title: String, field: TextField, purpose: PromptFor) -> Update<Msg> {
        self.modal = Some(Modal::Prompt {
            title,
            field,
            purpose,
        });
        Update::redraw()
    }

    /// Ask for the replicas (prefilled with the current count).
    fn prompt_scale(&mut self, targets: Vec<Target>) -> Update<Msg> {
        if let [one] = targets.as_slice() {
            match one
                .object
                .as_ref()
                .and_then(|o| o.pointer("/spec/replicas"))
            {
                Some(n) => {
                    let n = n.as_u64();
                    return self.scale_prompt(targets, n);
                }
                None => return self.fetch_for(WriteFetch::Scale(targets.clone()), one.clone()),
            }
        }
        self.scale_prompt(targets, None)
    }

    fn scale_prompt(&mut self, targets: Vec<Target>, current: Option<u64>) -> Update<Msg> {
        let what = match targets.as_slice() {
            [one] => one.label(),
            many => format!("{} objects", many.len()),
        };
        let mut field = TextField::new("replicas");
        if let Some(n) = current {
            field = field.with_value(&n.to_string());
        }
        self.prompt(
            format!("Scale {what}: replicas"),
            field,
            PromptFor::Scale(targets),
        )
    }

    /// Choose the container whose image to set (the first target's).
    fn start_set_image(&mut self, targets: Vec<Target>) -> Update<Msg> {
        let first = targets[0].clone();
        match first.object.as_ref().map(writes::containers) {
            Some(containers) if !containers.is_empty() => {
                self.choose_container(targets, containers)
            }
            _ => self.fetch_for(WriteFetch::Image(targets), first),
        }
    }

    fn choose_container(
        &mut self,
        targets: Vec<Target>,
        containers: Vec<(String, String)>,
    ) -> Update<Msg> {
        match containers.as_slice() {
            [] => {
                self.toast(Tone::Warning, "No containers found");
                Update::redraw()
            }
            [(container, image)] => {
                let (container, image) = (container.clone(), image.clone());
                self.prompt_image(targets, container, &image)
            }
            _ => {
                self.modal = Some(Modal::Choice(crate::logs::Choice {
                    title: "Set the image of which container?".to_owned(),
                    items: containers.clone(),
                    rows: UniformListState::default(),
                    purpose: crate::logs::ChoicePurpose::ImageContainer {
                        targets,
                        containers,
                    },
                }));
                Update::redraw()
            }
        }
    }

    /// Ask for `container`'s new image (prefilled with `image`).
    pub fn prompt_image(
        &mut self,
        targets: Vec<Target>,
        container: String,
        image: &str,
    ) -> Update<Msg> {
        self.prompt(
            format!("Image for {container}"),
            TextField::new("registry/name:tag").with_value(image),
            PromptFor::Image { targets, container },
        )
    }

    fn prompt_meta(&mut self, targets: Vec<Target>, annotations: bool) -> Update<Msg> {
        let what = if annotations { "Annotate" } else { "Label" };
        let whom = match targets.as_slice() {
            [one] => one.label(),
            many => format!("{} objects", many.len()),
        };
        self.prompt(
            format!("{what} {whom}"),
            TextField::new("key=value  key-  (removes)"),
            PromptFor::Meta {
                targets,
                annotations,
            },
        )
    }

    /// Turn a prompt's answer into its action.
    pub(crate) fn submit_prompt(&mut self) -> Update<Msg> {
        let Some(Modal::Prompt { field, purpose, .. }) = self.modal.as_ref() else {
            return Update::none();
        };
        let raw = field.value().to_owned();
        let answer = raw.trim().to_owned();
        let purpose = purpose.clone();
        if matches!(
            purpose,
            PromptFor::WhoCan | PromptFor::WhatCan | PromptFor::CanI
        ) {
            return self.submit_rbac(&purpose, &answer);
        }
        let kind = match purpose {
            PromptFor::WhoCan | PromptFor::WhatCan | PromptFor::CanI => return Update::none(),
            PromptFor::ArgoRevision(write) => {
                self.modal = None;
                let mut write = *write;
                if let WriteKind::Argo(argo) = &mut write.kind
                    && let crate::argo_writes::ArgoWrite::Sync(options) = argo.as_mut()
                {
                    options.revision = (!answer.is_empty()).then_some(answer);
                }
                return self.request_action(AppAction::Write(write), None);
            }
            PromptFor::ShellSearch(id) => {
                self.modal = None;
                // Search as typed (spaces count).
                return self.search_scrollback(id, &raw);
            }
            PromptFor::SaveLogs(slot) => {
                self.modal = None;
                if answer.is_empty() {
                    return Update::redraw();
                }
                return self.save_logs(slot, Some(crate::dispatch::expand_home(&answer)));
            }
            PromptFor::Scale(targets) => {
                let Ok(n) = answer.parse::<u32>() else {
                    self.toast(Tone::Warning, "Replicas: a whole number, 0 or more");
                    return Update::redraw();
                };
                (WriteKind::Scale(n), targets)
            }
            PromptFor::Image { targets, container } => {
                if answer.is_empty() || answer.contains(char::is_whitespace) {
                    self.toast(Tone::Warning, "An image: registry/name:tag");
                    return Update::redraw();
                }
                (
                    WriteKind::SetImage {
                        container,
                        image: answer,
                    },
                    targets,
                )
            }
            PromptFor::Meta {
                targets,
                annotations,
            } => match writes::parse_changes(&answer) {
                Ok(changes) => (
                    WriteKind::Meta {
                        annotations,
                        changes,
                    },
                    targets,
                ),
                Err(e) => {
                    self.toast(Tone::Warning, e);
                    return Update::redraw();
                }
            },
        };
        self.modal = None;
        self.request_write(kind.0, kind.1)
    }

    // -- Editing --------------------------------------------------------------

    /// Fetch `target` and open it in the editor.
    pub fn start_edit(&mut self, target: Target) -> Update<Msg> {
        if let Some(why) = refusal(self) {
            self.toast(Tone::Warning, why);
            return Update::redraw();
        }
        if !writes::editable(&target.resource) {
            self.toast(
                Tone::Info,
                format!("{} cannot be edited here", target.resource.kind),
            );
            return Update::redraw();
        }
        self.fetch_for(WriteFetch::Edit, target)
    }

    /// Write `object` to its file and open the editor on it.
    fn open_edit(&mut self, target: Target, object: &Object) -> Update<Msg> {
        let original = writes::edit_value(object);
        let dir = self
            .writes
            .edit_dir
            .clone()
            .unwrap_or_else(writes::edit_dir);
        let session = EditSession {
            path: writes::edit_path(&dir, &target),
            target,
            written: b9s_yaml::to_string(&original),
            original,
        };
        self.run_editor(session)
    }

    /// The editor command.
    fn editor(&self) -> String {
        self.editor.clone().unwrap_or_else(writes::editor_command)
    }

    fn run_editor(&mut self, session: EditSession) -> Update<Msg> {
        self.writes.editing = Some(session.clone());
        let terminal = self.terminal.get().cloned();
        let command = self.editor();
        Update::none().with_command(Command::replace(CommandKey::new("edit"), async move {
            let result = writes::edit_file(
                terminal,
                command,
                session.path.clone(),
                session.written.clone(),
            )
            .await;
            Some(Msg::Edited {
                session: Box::new(session),
                result,
            })
        }))
    }

    /// The editor closed: cancel, reopen with the error, or preview the
    /// edit.
    pub fn on_edited(
        &mut self,
        mut session: EditSession,
        result: Result<String, String>,
    ) -> Update<Msg> {
        // The terminal was someone else's: repaint every cell.
        let repaint = Update::reset();
        let text = match result {
            Ok(text) => text,
            Err(e) => {
                writes::remove_edit_file(&session.path);
                self.toast(Tone::Error, format!("Editor: {e}"));
                return repaint;
            }
        };
        if text == session.written {
            writes::remove_edit_file(&session.path);
            self.toast(Tone::Info, "Edit cancelled: nothing changed");
            return repaint;
        }
        let value = match writes::parse_edit(&text, &session.original) {
            Ok(value) => value,
            Err(e) => {
                session.written = writes::with_error(&text, &e);
                return repaint.merge(self.run_editor(session));
            }
        };
        writes::remove_edit_file(&session.path);
        let before = b9s_yaml::to_string(&session.original);
        let after = b9s_yaml::to_string(&value);
        if before == after {
            self.toast(Tone::Info, "Edit cancelled: nothing changed");
            return repaint;
        }
        repaint.merge(self.request_write(
            WriteKind::Edit(Box::new(writes::EditPlan {
                object: value,
                before,
                after,
            })),
            vec![session.target],
        ))
    }

    // -- Results --------------------------------------------------------------

    /// Carry a confirmed write out.
    pub(crate) fn start_write(
        &mut self,
        write: Write,
        replies: Vec<b9s_assistant_models::Reply>,
    ) -> Update<Msg> {
        let Some(api) = self.write_api() else {
            for reply in replies {
                let _ = reply.send(Err("not connected".to_owned()));
            }
            self.toast(Tone::Warning, "not connected");
            return Update::redraw();
        };
        self.toast(Tone::Info, format!("{}…", write.title()));
        Update::redraw().with_command(Command::concurrent(async move {
            let outcomes = writes::execute(api.as_ref(), &write).await;
            Some(Msg::Written {
                write: Box::new(write),
                outcomes,
                replies,
            })
        }))
    }

    /// A write finished: sum it up, list failures, follow what it started,
    /// and tell the assistant when it asked.
    pub fn on_written(
        &mut self,
        write: &Write,
        outcomes: Vec<Outcome>,
        replies: Vec<b9s_assistant_models::Reply>,
    ) -> Update<Msg> {
        let total = outcomes.len();
        let failed: Vec<&Outcome> = outcomes.iter().filter(|o| o.result.is_err()).collect();
        let summary: Vec<String> = outcomes
            .iter()
            .map(|o| match &o.result {
                Ok(text) => format!("{}: {text}", o.label),
                Err(e) => format!("{}: failed: {e}", o.label),
            })
            .collect();
        self.note_activity(format!(
            "{} → {}",
            write.title(),
            if failed.is_empty() {
                "done".to_owned()
            } else {
                format!("{} of {total} failed", failed.len())
            }
        ));
        for reply in replies {
            let _ = reply.send(if failed.is_empty() {
                Ok(serde_json::json!({ "ok": true, "result": summary }))
            } else {
                Err(format!(
                    "{} of {total} failed: {}",
                    failed.len(),
                    summary.join("; ")
                ))
            });
        }
        if matches!(write.kind, WriteKind::Edit(_))
            && outcomes.iter().any(|o| o.conflict)
            && let Some(target) = write.targets.first().cloned()
        {
            self.toast(
                Tone::Error,
                format!(
                    "{} changed on the server since you opened it",
                    target.label()
                ),
            );
            return self.request_action(AppAction::Reopen(target), None);
        }
        match (failed.len(), outcomes.as_slice()) {
            (0, [one]) => {
                let text = one.result.clone().unwrap_or_default();
                self.toast(Tone::Success, format!("{}: {text}", one.label));
            }
            (0, _) => self.toast(
                Tone::Success,
                format!("{total} objects {}", write.kind.done()),
            ),
            (n, _) => {
                self.toast(
                    Tone::Error,
                    if total == 1 {
                        format!("{} failed", write.title())
                    } else {
                        format!("{n} of {total} failed ({})", write.title())
                    },
                );
                let mut lines = Vec::new();
                for outcome in &failed {
                    lines.push(format!(
                        "✗ {}: {}",
                        outcome.label,
                        outcome.result.clone().err().unwrap_or_default()
                    ));
                }
                let done: Vec<&Outcome> = outcomes.iter().filter(|o| o.result.is_ok()).collect();
                if !done.is_empty() {
                    lines.push(String::new());
                    for outcome in done {
                        lines.push(format!(
                            "✓ {}: {}",
                            outcome.label,
                            outcome.result.clone().unwrap_or_default()
                        ));
                    }
                }
                self.modal = Some(Modal::Text {
                    title: format!("{}: {n} of {total} failed", write.title()),
                    lines,
                    scroll: 0,
                });
            }
        }
        let mut update = Update::redraw();
        for spec in outcomes.into_iter().filter_map(|o| o.follow) {
            update = update.merge(self.follow(spec));
        }
        // Show the object as it is now.
        self.resources.detail.key = None;
        update.merge(self.sync_detail())
    }

    // -- Following ------------------------------------------------------------

    /// Follow a rollout or a Job.
    pub(crate) fn follow(&mut self, spec: FollowSpec) -> Update<Msg> {
        let id = self.next_stream();
        self.writes.follows.insert(
            id,
            Following {
                spec: spec.clone(),
                since: self.tick,
                status: "starting".to_owned(),
            },
        );
        self.cluster
            .client
            .clone()
            .map_or_else(Update::none, |client| {
                Update::none().with_subscription(writes::follow(id, client, spec))
            })
    }

    /// Stop following `id` with a toast (and a notification when the
    /// terminal is in the background).
    fn finish_follow(&mut self, id: u64, tone: Tone, text: String) -> Update<Msg> {
        self.writes.follows.remove(&id);
        if !self.terminal_focused && self.config.ui.notify {
            crate::outside::notify(&format!("b9s: {text}"));
        }
        self.toast(tone, text);
        Update::redraw().cancel_subscription(writes::follow_key(id))
    }

    /// A followed object changed.
    pub fn on_followed(&mut self, id: u64, object: Option<Object>) -> Update<Msg> {
        let Some(following) = self.writes.follows.get_mut(&id) else {
            return Update::none().cancel_subscription(writes::follow_key(id));
        };
        let label = following.spec.label();
        let job = following.spec.job;
        let Some(object) = object else {
            return self.finish_follow(id, Tone::Warning, format!("{label} is gone"));
        };
        match writes::progress(&object, job) {
            Progress::Waiting(status) => {
                following.status = status;
                Update::none()
            }
            Progress::Done(how) if job => {
                self.finish_follow(id, Tone::Success, format!("{label} {how}"))
            }
            Progress::Done(how) if following.spec.resource.kind == "Application" => {
                self.finish_follow(id, Tone::Success, format!("{label} synced: {how}"))
            }
            Progress::Done(how) => {
                self.finish_follow(id, Tone::Success, format!("{label} rolled out ({how})"))
            }
            Progress::Failed(why) if job => {
                self.finish_follow(id, Tone::Error, format!("{label} failed: {why}"))
            }
            Progress::Failed(why) if following.spec.resource.kind == "Application" => {
                self.finish_follow(id, Tone::Error, format!("{label} sync failed: {why}"))
            }
            Progress::Failed(why) => {
                self.finish_follow(id, Tone::Error, format!("{label} stalled: {why}"))
            }
        }
    }

    /// Once a tick: give up on long follows, hide a revealed Secret.
    pub(crate) fn writes_tick(&mut self) -> Update<Msg> {
        let mut update = Update::none();
        let expired: Vec<(u64, String, String)> = self
            .writes
            .follows
            .iter()
            .filter(|(_, f)| self.tick >= f.since + FOLLOW_SECS * TICKS_PER_SEC)
            .map(|(id, f)| (*id, f.spec.label(), f.status.clone()))
            .collect();
        for (id, label, status) in expired {
            update = update.merge(self.finish_follow(
                id,
                Tone::Warning,
                format!(
                    "{label}: still going after {} minutes ({status}); no longer followed",
                    FOLLOW_SECS / 60
                ),
            ));
        }
        if self
            .writes
            .revealed
            .as_ref()
            .is_some_and(|r| self.tick >= r.until)
        {
            self.writes.revealed = None;
            self.refresh_yaml();
            self.toast(Tone::Info, "The Secret's values are hidden again");
            update = update.merge(Update::redraw());
        }
        update
    }

    // -- Secrets --------------------------------------------------------------

    /// Whether the detail shows a revealed Secret.
    #[must_use]
    pub fn secret_revealed(&self) -> bool {
        self.writes.revealed.as_ref().is_some_and(|r| {
            self.resources.detail.key.as_deref() == Some(r.key.as_str()) && self.tick < r.until
        })
    }

    /// Hide the values again (the selection changed).
    pub(crate) fn hide_secret(&mut self) {
        self.writes.revealed = None;
    }

    /// The detail's YAML again (masked or not).
    fn refresh_yaml(&mut self) {
        let reveal = self.secret_revealed();
        if let Loadable::Ready(object) = &self.resources.detail.object {
            self.resources.detail.yaml = crate::browse::yaml_lines_with(object, reveal);
        }
    }

    fn request_reveal(&mut self) -> Update<Msg> {
        let Some(target) = self
            .detail_target()
            .filter(|t| writes::is(&t.resource, "", "Secret"))
        else {
            self.toast(Tone::Info, "Reveal works on Secrets: select one");
            return Update::redraw();
        };
        self.request_action(
            AppAction::Reveal {
                key: target.key,
                name: format!("secret/{}", target.name),
            },
            None,
        )
    }

    /// Show the Secret's values (the detail's YAML) for a while.
    pub(crate) fn reveal(&mut self, key: String, name: &str) -> Update<Msg> {
        let tab = if self.resources.detail.tab == DetailTab::Describe {
            DetailTab::Describe
        } else {
            DetailTab::Yaml
        };
        let update = self.show_detail(tab);
        self.writes.revealed = Some(Revealed {
            key,
            until: self.tick + REVEAL_SECS * TICKS_PER_SEC,
        });
        self.refresh_yaml();
        self.toast(
            Tone::Info,
            format!("{name}'s values show for {REVEAL_SECS} s"),
        );
        update.merge(Update::redraw())
    }

    /// Ask before copying a revealed Secret's values.
    pub(crate) fn request_copy_secret(&mut self) -> Update<Msg> {
        let name = self
            .detail_target()
            .map_or_else(|| "the Secret".to_owned(), |t| format!("secret/{}", t.name));
        self.request_action(AppAction::CopySecret { name }, None)
    }

    /// Copy the revealed Secret's values (`key=value` lines).
    pub(crate) fn copy_secret(&mut self, name: &str) -> Update<Msg> {
        if !self.secret_revealed() {
            self.toast(Tone::Info, "Reveal the Secret first");
            return Update::redraw();
        }
        let Some(object) = self.resources.detail.object.ready() else {
            return Update::none();
        };
        let lines = crate::browse::secret_values(object);
        let text = lines.iter().fold(String::new(), |mut text, (k, v)| {
            let _ = writeln!(text, "{k}={v}");
            text
        });
        match crate::outside::copy(&text) {
            Ok(()) => self.toast(
                Tone::Success,
                format!("Copied {} of {name}'s values", lines.len()),
            ),
            Err(e) => self.toast(Tone::Error, format!("Clipboard: {e}")),
        }
        Update::redraw()
    }

    // -- Apply ------------------------------------------------------------------

    /// Read and plan the manifests at `path`, then preview applying them.
    pub(crate) fn load_apply(&mut self, path: &str) -> Update<Msg> {
        if let Some(why) = refusal(self) {
            self.toast(Tone::Warning, why);
            return Update::redraw();
        }
        let path = path.trim();
        if path.is_empty() {
            self.toast(
                Tone::Info,
                "Apply: write a file or directory after `apply `",
            );
            return Update::redraw();
        }
        let resources = self.cluster.resources.clone();
        let namespace = self
            .namespace
            .clone()
            .or_else(|| {
                self.cluster
                    .client
                    .as_ref()
                    .map(|c| c.default_namespace().to_owned())
            })
            .unwrap_or_else(|| "default".to_owned());
        let file = crate::dispatch::expand_home(path);
        let path = path.to_owned();
        Update::redraw().with_command(Command::replace(
            CommandKey::new("apply-load"),
            async move {
                let result = switchy_async::task::spawn_blocking(move || {
                    writes::apply_targets(&file, &resources, &namespace)
                })
                .await
                .map_err(|e| e.to_string())
                .and_then(|r| r);
                Some(Msg::ApplyLoaded { path, result })
            },
        ))
    }

    /// Manifests were read: preview and confirm applying them.
    pub fn on_apply_loaded(
        &mut self,
        path: &str,
        result: Result<Vec<Target>, String>,
    ) -> Update<Msg> {
        match result {
            Ok(targets) => self.request_write(
                WriteKind::Apply {
                    force: false,
                    source: path.to_owned(),
                },
                targets,
            ),
            Err(e) => {
                self.toast(Tone::Error, format!("Apply: {e}"));
                Update::redraw()
            }
        }
    }
}
