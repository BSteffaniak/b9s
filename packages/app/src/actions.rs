//! Doing something to the cluster: preview → confirm → execute → toast.
//!
//! Ported from bdag's `actions.rs` (the flow, and the assistant's replies):
//! [`preview`] checks an [`AppAction`] against what the app knows (the
//! read-only flag, the context's settings) and describes it; then
//! [`App::request_action`] either runs it at once or opens a
//! [`Modal::Confirm`] that lists what will happen.
//!
//! How much a confirmation asks ([`AppAction::confirmation`]):
//!
//! | action | unprotected context | protected context |
//! |---|---|---|
//! | writes (delete, scale, restart, edit, set image, label, annotate, trigger, cordon, drain, evict, apply, Helm uninstall and rollback, Argo CD refresh, sync, rollback, sync policy and terminate, Argo Rollouts promote, abort, retry, pause, resume, restart, set image and undo) | yes/no, after the server's dry run | the context's name typed |
//! | a shell or attach (anything can run in it) | runs at once | the context's name typed |
//! | a node shell (a privileged pod on the node; off unless the context allows it) | yes/no, after the server's dry run of the pod | the context's name typed |
//! | a port-forward, revealing a Secret | runs at once | yes/no |
//! | copying a revealed Secret, reopening a conflicting edit | yes/no | yes/no |
//!
//! Every write asks, even in an unprotected context: what it does is only
//! known once the server has answered its dry run (`dryRun=All`), and the
//! confirmation shows that answer: `replicas 3 → 5`, the pods a delete
//! cascades to, a drain's plan, an edit's diff. A refusal in the dry run is
//! shown and blocks confirming. Destructive writes (delete, drain, evict,
//! and force above all) add a warning. `--read-only` (or a context's
//! `read_only`) refuses writes and shells outright, with a toast that says
//! why.
//!
//! Writes include applying manifests (server-side apply, a conflict listed
//! with its managers and `force` offered as an option), and uninstalling
//! or rolling back a Helm release ([`crate::helm`]); they ask like any
//! other.
//!
//! A write to an object an Argo CD app manages (by its tracking) adds a
//! warning line per app: automated sync with selfHeal reverts it;
//! otherwise the app shows `OutOfSync` until git matches; a delete without
//! automated prune comes back on the next sync. Information only.
//!
//! RBAC reviews are not writes. "Can I" sends a `SelfSubjectAccessReview`
//! and a `SelfSubjectRulesReview` ([`crate::rbac_ui`]): the API calls them
//! `create`, but the server only answers the question and stores nothing,
//! so they change no cluster state. They run at once, even read-only, and
//! never come through here; that is not an exception to "every write is
//! confirmed".
//!
//! The assistant's writes come here too ([`App::request_action`] with a
//! [`Reply`]): they always ask (at least yes/no, even what b9s's own keys
//! run at once), several of the same write asked for together join one
//! confirmation, and the reply says what happened, or that the user
//! declined. Its `exec_command` runs a command in a container, confirmed
//! like a shell (yes/no; the context's name typed where protected).
//!
//! Nothing here talks to the network: the dry run and the write are
//! runtime commands over [`crate::writes`].

use b9s_assistant_models::Reply;
use b9s_theme::Tone;
use bmux_tui_runtime::{Command, Update};

use crate::field::TextField;
use crate::msg::Msg;
use crate::state::{App, Modal};
use crate::streams::{ExecPlan, ForwardPlan, SessionKind};
use crate::writes::{LineTone, PreviewLine, Target, Write, WriteKind};

pub use crate::exec_run::ExecRun;

/// Why the assistant's write waits: another confirmation is open.
pub const BUSY: &str =
    "b9s is already asking the user to confirm something else; ask again once they have answered";

/// Something b9s does to the cluster when asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppAction {
    /// Open a shell in a container, or attach to it.
    Session(ExecPlan),
    /// Forward a local port.
    Forward(ForwardPlan),
    /// Change the cluster.
    Write(Write),
    /// Show a Secret's values in the detail for a while.
    Reveal {
        /// The detail's key for the Secret.
        key: String,
        /// `secret/web-tls`.
        name: String,
    },
    /// Copy a revealed Secret's values to the clipboard.
    CopySecret {
        /// `secret/web-tls`.
        name: String,
    },
    /// Open an object again in the editor, as the server has it now.
    Reopen(Target),
    /// Run one of your commands (`[commands]`).
    Command(Box<crate::usercmd::CommandRun>),
    /// Stop a port-forward (the assistant's `stop_port_forward`).
    StopForward {
        /// The forward.
        id: u64,
        /// What it forwards.
        label: String,
    },
    /// Run a command in a container without a terminal (the assistant's
    /// `exec_command`).
    Exec(ExecRun),
    /// A shell on a node: a privileged pod there, attached
    /// ([`crate::node_shell`]).
    NodeShell(Box<crate::node_shell::NodeShellPlan>),
    /// Delete a saved table or log (a local file, not the cluster's).
    DeleteFile {
        /// The file.
        path: std::path::PathBuf,
    },
}

/// How much a confirmation asks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Confirmation {
    /// Nothing: run it.
    None,
    /// Yes or no.
    YesNo,
    /// The context's name, typed.
    Typed,
}

/// What a confirm modal shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preview {
    /// Title (`Open a shell in web-7d9f-abcde`).
    pub title: String,
    /// Details, one per line.
    pub lines: Vec<PreviewLine>,
}

/// Where a write's dry run is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Check {
    /// Nothing to check (not a write).
    None,
    /// Asked; waiting for the server.
    Pending,
    /// The server answered.
    Done(crate::writes::Checked),
}

/// An open confirmation.
#[derive(Debug)]
pub struct Confirm {
    /// Which confirmation (dry runs for older ones are dropped).
    pub id: u64,
    /// The action.
    pub action: AppAction,
    /// Title.
    pub title: String,
    /// What will happen.
    pub lines: Vec<PreviewLine>,
    /// The server's dry run.
    pub check: Check,
    /// The context's name, typed (protected contexts).
    pub typed: Option<TextField>,
    /// Lines scrolled (long lists).
    pub scroll: usize,
    /// The assistant's calls waiting for the outcome (several when their
    /// writes joined this confirmation).
    pub replies: Vec<Reply>,
}

impl AppAction {
    /// Whether it can change the cluster (refused when read-only, typed
    /// confirmation when protected).
    #[must_use]
    pub const fn writes(&self) -> bool {
        match self {
            // A shell (or a command) can run anything in the container.
            Self::Session(_) | Self::Write(_) | Self::Exec(_) | Self::NodeShell(_) => true,
            // A command that does not ask is declared safe.
            Self::Command(run) => run.asks,
            Self::Forward(_)
            | Self::Reveal { .. }
            | Self::CopySecret { .. }
            | Self::Reopen(_)
            | Self::StopForward { .. }
            | Self::DeleteFile { .. } => false,
        }
    }

    /// How much confirming it asks in a context.
    #[must_use]
    pub const fn confirmation(&self, protected: bool) -> Confirmation {
        match (self, protected) {
            (Self::Command(run), false) if run.asks => Confirmation::YesNo,
            (Self::Command(_), false) => Confirmation::None,
            (Self::Write(_) | Self::Exec(_) | Self::NodeShell(_), false)
            | (Self::Forward(_) | Self::Reveal { .. }, true)
            | (
                Self::CopySecret { .. }
                | Self::Reopen(_)
                | Self::StopForward { .. }
                | Self::DeleteFile { .. },
                _,
            ) => Confirmation::YesNo,
            (
                Self::Write(_)
                | Self::Session(_)
                | Self::Command(_)
                | Self::Exec(_)
                | Self::NodeShell(_),
                true,
            ) => Confirmation::Typed,
            (Self::Session(_) | Self::Forward(_) | Self::Reveal { .. }, false) => {
                Confirmation::None
            }
        }
    }
}

/// Why writes are refused here, if they are.
#[must_use]
pub fn refusal(app: &App) -> Option<String> {
    if app.read_only() {
        let why = if app.read_only_flag {
            "--read-only"
        } else {
            "its read_only setting"
        };
        return Some(format!(
            "{} is read-only ({why}): nothing is changed",
            app.context_label()
        ));
    }
    if app.cluster.client.is_none() && app.api.is_none() {
        return Some("not connected".to_owned());
    }
    None
}

/// The lines a write's confirmation starts with: what it is, and warnings.
fn write_lines(write: &Write) -> Vec<PreviewLine> {
    let mut lines = Vec::new();
    match &write.kind {
        WriteKind::Delete(choice) => {
            lines.push(PreviewLine::text(choice.describe()));
            if choice.force {
                lines.push(PreviewLine::new(
                    LineTone::Error,
                    "FORCE: removed from the API at once, without waiting for its containers to stop; they may keep running on their nodes",
                ));
            }
        }
        WriteKind::Apply { force, .. } => {
            lines.push(PreviewLine::text(format!(
                "{} · server-side apply as b9s",
                crate::ui::plural(write.targets.len(), "object", "objects")
            )));
            if *force {
                lines.push(PreviewLine::new(
                    LineTone::Warning,
                    "FORCE: fields other managers hold are taken over by b9s",
                ));
            }
        }
        WriteKind::Uninstall { notes, .. } => {
            lines.push(PreviewLine::text(format!(
                "deletes {} (what the release manages, then its storage)",
                crate::ui::plural(write.targets.len(), "object", "objects")
            )));
            for target in &write.targets {
                lines.push(PreviewLine::new(
                    LineTone::Removed,
                    format!("  - {}", target.long_label()),
                ));
            }
            for note in notes {
                lines.push(PreviewLine::new(LineTone::Muted, note.clone()));
            }
        }
        WriteKind::Drain(options) => {
            let on = |b: bool| if b { "on" } else { "off" };
            lines.push(PreviewLine::text(format!(
                "force: {} · delete emptyDir data: {}",
                on(options.force),
                on(options.delete_empty_dir_data)
            )));
        }
        WriteKind::Meta {
            annotations,
            changes,
        } => {
            let field = if *annotations {
                "annotations"
            } else {
                "labels"
            };
            lines.push(PreviewLine::text(format!(
                "{field}: {}",
                changes
                    .iter()
                    .map(|(k, v)| v
                        .as_ref()
                        .map_or_else(|| format!("{k}-"), |v| format!("{k}={v}")))
                    .collect::<Vec<_>>()
                    .join(" ")
            )));
        }
        WriteKind::Argo(argo) => lines.extend(argo.describe()),
        _ => {}
    }
    if write.kind.destructive() {
        lines.push(PreviewLine::new(
            LineTone::Warning,
            "This cannot be undone.",
        ));
    }
    lines
}

/// Check and describe an action.
///
/// # Errors
///
/// Why it cannot run (read-only, not connected).
#[allow(clippy::too_many_lines)] // one description per kind of action
pub fn preview(app: &App, action: &AppAction) -> Result<Preview, String> {
    // Your commands need no connection; read-only refuses those that ask.
    if let AppAction::Command(run) = action {
        if run.asks && app.read_only() {
            return Err(format!(
                "{} is read-only: only commands with `confirm = false` run",
                app.context_label()
            ));
        }
        return Ok(Preview {
            title: format!("Run {}", run.description),
            lines: app.command_preview(run),
        });
    }
    // A saved file is local: no connection needed, and read-only allows
    // it.
    if let AppAction::DeleteFile { path } = action {
        return Ok(Preview {
            title: format!(
                "Delete {}",
                path.file_name()
                    .map_or_default(|n| n.to_string_lossy().into_owned())
            ),
            lines: vec![PreviewLine::text(path.display().to_string())],
        });
    }
    if action.writes()
        && let Some(why) = refusal(app)
    {
        return Err(why);
    }
    if app.cluster.client.is_none() && app.api.is_none() {
        return Err("not connected".to_owned());
    }
    let context = if app.context.protected {
        PreviewLine::new(
            LineTone::Error,
            format!("context: {}  (PROTECTED)", app.context_label()),
        )
    } else {
        PreviewLine::text(format!("context: {}", app.context_label()))
    };
    Ok(match action {
        AppAction::Session(plan) => {
            let mut lines = vec![
                context,
                PreviewLine::text(format!("namespace: {}", plan.namespace)),
                PreviewLine::text(format!(
                    "pod: {}{}",
                    plan.pod,
                    plan.container
                        .as_ref()
                        .map_or_else(String::new, |c| format!("  container: {c}"))
                )),
            ];
            let title = match plan.kind {
                SessionKind::Exec => {
                    lines.push(PreviewLine::text(format!(
                        "runs: {}",
                        plan.command.join(" ")
                    )));
                    lines.push(PreviewLine::text("Anything typed runs in the container."));
                    format!("Open a shell in {}", plan.pod)
                }
                SessionKind::Attach => {
                    lines.push(PreviewLine::text("Keys go to its main process."));
                    format!("Attach to {}", plan.pod)
                }
            };
            Preview { title, lines }
        }
        AppAction::Forward(plan) => Preview {
            title: format!("Forward {}", crate::forwards::forward_label(plan)),
            lines: vec![
                context,
                PreviewLine::text(format!("namespace: {}", plan.namespace)),
                PreviewLine::text(format!("listen on: {}", plan.local)),
            ],
        },
        AppAction::Write(write) => {
            let mut lines = vec![context];
            lines.extend(write_lines(write));
            // Information only: Argo CD manages some of the targets.
            lines.extend(
                crate::argo::managed_warnings(&app.argo.index, write)
                    .into_iter()
                    .map(|w| PreviewLine::new(LineTone::Warning, w)),
            );
            Preview {
                title: write.title(),
                lines,
            }
        }
        AppAction::Reveal { name, .. } => Preview {
            title: format!("Reveal {name}"),
            lines: vec![
                context,
                PreviewLine::text(
                    "Its values show in the detail for 60 seconds, or until the selection changes.",
                ),
                PreviewLine::text("They are not written anywhere."),
            ],
        },
        AppAction::CopySecret { name } => Preview {
            title: format!("Copy {name}'s values"),
            lines: vec![
                context,
                PreviewLine::new(
                    LineTone::Warning,
                    "The decoded values go to the system clipboard (other programs can read it).",
                ),
            ],
        },
        AppAction::Command(run) => Preview {
            title: format!("Run {}", run.description),
            lines: app.command_preview(run),
        },
        AppAction::StopForward { label, .. } => Preview {
            title: format!("Stop forwarding {label}"),
            lines: vec![context],
        },
        AppAction::Exec(run) => Preview {
            title: format!("Run a command in {}", run.pod),
            lines: vec![
                context,
                PreviewLine::text(format!("namespace: {}", run.namespace)),
                PreviewLine::text(format!(
                    "pod: {}{}",
                    run.pod,
                    run.container
                        .as_ref()
                        .map_or_else(String::new, |c| format!("  container: {c}"))
                )),
                PreviewLine::text(format!("runs: {}", run.command.join(" "))),
                PreviewLine::new(
                    LineTone::Warning,
                    "The assistant asked for this; anything can run in the container. Its output goes back to the assistant.",
                ),
            ],
        },
        AppAction::DeleteFile { path } => Preview {
            title: format!("Delete {}", path.display()),
            lines: Vec::new(),
        },
        AppAction::NodeShell(plan) => {
            let mut lines = vec![context];
            lines.extend(crate::node_shell::preview_lines(plan));
            Preview {
                title: format!("Open a shell on node {}", plan.node),
                lines,
            }
        }
        AppAction::Reopen(target) => Preview {
            title: format!("{} changed on the server", target.label()),
            lines: vec![
                context,
                PreviewLine::text("It changed since you opened it, so your edit was not applied."),
                PreviewLine::text("Open it again as the server has it now?"),
            ],
        },
    })
}

impl App {
    /// Preview an action, then run it or open its confirmation (or explain
    /// why not). A write's confirmation asks the server for a dry run.
    ///
    /// With a `reply` (the assistant asked), it always asks, at least yes
    /// or no; a write like the one already waiting joins its confirmation;
    /// and a refusal goes back to the assistant instead of a toast.
    pub fn request_action(&mut self, action: AppAction, reply: Option<Reply>) -> Update<Msg> {
        if let Some(reply) = reply {
            if self.joinable(&action) {
                return self.merge_write(action, reply);
            }
            if self.modal.is_some() {
                let _ = reply.send(Err(BUSY.to_owned()));
                return Update::none();
            }
            return self.confirm_or_refuse(action, vec![reply]);
        }
        self.confirm_or_refuse(action, Vec::new())
    }

    fn confirm_or_refuse(&mut self, action: AppAction, replies: Vec<Reply>) -> Update<Msg> {
        let preview = match preview(self, &action) {
            Ok(preview) => preview,
            Err(reason) => {
                if replies.is_empty() {
                    self.toast(Tone::Warning, reason);
                } else {
                    for reply in replies {
                        let _ = reply.send(Err(reason.clone()));
                    }
                }
                return Update::redraw();
            }
        };
        let confirmation = match action.confirmation(self.context.protected) {
            // The assistant's actions always ask.
            Confirmation::None if !replies.is_empty() => Confirmation::YesNo,
            other => other,
        };
        let typed = match confirmation {
            Confirmation::None => return self.execute(action),
            Confirmation::YesNo => None,
            Confirmation::Typed => Some(TextField::new(format!(
                "type {} to confirm",
                self.context_label()
            ))),
        };
        let id = self.next_stream();
        let (check, update) = match &action {
            AppAction::Write(write) => (Check::Pending, self.dry_run(id, write.clone())),
            AppAction::NodeShell(plan) => (Check::Pending, self.node_shell_dry_run(id, plan)),
            _ => (Check::None, Update::none()),
        };
        self.modal = Some(Modal::Confirm(Box::new(Confirm {
            id,
            action,
            title: preview.title,
            lines: preview.lines,
            check,
            typed,
            scroll: 0,
            replies,
        })));
        update.merge(Update::redraw())
    }

    /// Whether the assistant's `action` can join the open confirmation:
    /// it holds the assistant's write of the same kind (several deletes,
    /// several restarts).
    fn joinable(&self, action: &AppAction) -> bool {
        let (Some(Modal::Confirm(open)), AppAction::Write(write)) = (&self.modal, action) else {
            return false;
        };
        let AppAction::Write(waiting) = &open.action else {
            return false;
        };
        !open.replies.is_empty()
            && waiting.kind == write.kind
            && !matches!(
                write.kind,
                WriteKind::Edit(_)
                    | WriteKind::Apply { .. }
                    | WriteKind::Uninstall { .. }
                    | WriteKind::Rollback(_)
            )
    }

    /// Add the assistant's write to the open confirmation of the same
    /// write: one confirmation (and dry run) for every target, one answer
    /// to every call.
    fn merge_write(&mut self, action: AppAction, reply: Reply) -> Update<Msg> {
        let AppAction::Write(write) = action else {
            return Update::none();
        };
        let id = self.next_stream();
        let Some(Modal::Confirm(open)) = self.modal.as_mut() else {
            return Update::none();
        };
        let AppAction::Write(waiting) = &mut open.action else {
            return Update::none();
        };
        for target in write.targets {
            if !waiting.targets.contains(&target) {
                waiting.targets.push(target);
            }
        }
        let merged = waiting.clone();
        let mut lines = vec![open.lines[0].clone()];
        lines.extend(write_lines(&merged));
        lines.extend(
            crate::argo::managed_warnings(&self.argo.index, &merged)
                .into_iter()
                .map(|w| PreviewLine::new(LineTone::Warning, w)),
        );
        open.lines = lines;
        open.title = merged.title();
        open.id = id;
        open.check = Check::Pending;
        open.replies.push(reply);
        self.dry_run(id, merged).merge(Update::redraw())
    }

    /// Ask the server to dry-run `write` for confirmation `id`.
    fn dry_run(&self, id: u64, write: Write) -> Update<Msg> {
        let Some(api) = self.write_api() else {
            return Update::none();
        };
        Update::none().with_command(Command::concurrent(async move {
            let checked = crate::writes::check(api.as_ref(), &write).await;
            Some(Msg::Checked { id, checked })
        }))
    }

    /// Ask the server for a dry run of a node shell's pod.
    fn node_shell_dry_run(&self, id: u64, plan: &crate::node_shell::NodeShellPlan) -> Update<Msg> {
        let Some(api) = self.write_api() else {
            return Update::none();
        };
        let plan = plan.clone();
        Update::none().with_command(Command::concurrent(async move {
            let checked = crate::node_shell::check(api.as_ref(), &plan).await;
            Some(Msg::Checked { id, checked })
        }))
    }

    /// A dry run finished.
    pub fn on_checked(&mut self, id: u64, checked: crate::writes::Checked) -> Update<Msg> {
        match self.modal.as_mut() {
            Some(Modal::Confirm(confirm)) if confirm.id == id => {
                confirm.check = Check::Done(checked);
                Update::redraw()
            }
            _ => Update::none(),
        }
    }

    /// Change the open write's options (and ask for a new dry run).
    pub fn change_write(&mut self, change: impl FnOnce(&mut WriteKind) -> bool) -> Update<Msg> {
        let id = self.next_stream();
        let Some(Modal::Confirm(confirm)) = self.modal.as_mut() else {
            return Update::none();
        };
        let AppAction::Write(write) = &mut confirm.action else {
            return Update::none();
        };
        if !change(&mut write.kind) {
            return Update::none();
        }
        let write = write.clone();
        let mut lines = vec![confirm.lines[0].clone()];
        lines.extend(write_lines(&write));
        lines.extend(
            crate::argo::managed_warnings(&self.argo.index, &write)
                .into_iter()
                .map(|w| PreviewLine::new(LineTone::Warning, w)),
        );
        confirm.lines = lines;
        confirm.title = write.title();
        confirm.id = id;
        confirm.check = Check::Pending;
        self.dry_run(id, write).merge(Update::redraw())
    }

    /// The confirmation's yes: run the action if the dry run allows it and
    /// the typed name matches.
    pub fn confirm_action(&mut self) -> Update<Msg> {
        let context = self.context_label().to_owned();
        let Some(Modal::Confirm(confirm)) = self.modal.as_ref() else {
            return Update::none();
        };
        match &confirm.check {
            Check::Pending => {
                self.toast(Tone::Info, "Waiting for the server's dry run…");
                return Update::redraw();
            }
            Check::Done(checked) if checked.blocked.is_some() => {
                let why = checked.blocked.clone().unwrap_or_default();
                self.toast(Tone::Warning, format!("Cannot confirm: {why}"));
                return Update::redraw();
            }
            _ => {}
        }
        if let Some(typed) = &confirm.typed
            && typed.value().trim() != context
        {
            self.toast(Tone::Warning, format!("type `{context}` to confirm"));
            return Update::redraw();
        }
        let Some(Modal::Confirm(confirm)) = self.modal.take() else {
            return Update::none();
        };
        let confirm = *confirm;
        self.execute_with(confirm.action, confirm.replies)
    }

    /// The confirmation's no (the assistant hears that the user declined).
    pub fn cancel_action(&mut self) -> Update<Msg> {
        if let Some(Modal::Confirm(confirm)) = self.modal.take() {
            if !confirm.replies.is_empty() {
                self.note_activity(format!("declined: {}", confirm.title));
            }
            for reply in confirm.replies {
                let _ = reply.send(Err("the user declined".to_owned()));
            }
        }
        Update::redraw()
    }

    /// Run a confirmed action.
    pub fn execute(&mut self, action: AppAction) -> Update<Msg> {
        self.execute_with(action, Vec::new())
    }

    /// Run a confirmed action; `replies` hear how it went.
    pub fn execute_with(&mut self, action: AppAction, replies: Vec<Reply>) -> Update<Msg> {
        let label = preview(self, &action).map_or_else(|_| String::new(), |p| p.title);
        match action {
            AppAction::Write(write) => return self.start_write(write, replies),
            AppAction::Exec(run) => return self.start_exec(run, replies),
            AppAction::Forward(plan) => {
                let update = self.start_forward(plan);
                if let Some(forward) = self.forwards.items.last()
                    && !replies.is_empty()
                {
                    self.writes.forward_replies.insert(forward.id, replies);
                }
                return update;
            }
            AppAction::StopForward { id, label } => {
                let update = self.stop_forward_by_id(id);
                self.note_activity(format!("stopped forwarding {label}"));
                for reply in replies {
                    let _ = reply.send(Ok(serde_json::json!({
                        "ok": true,
                        "result": format!("stopped forwarding {label}"),
                    })));
                }
                return update;
            }
            _ => {}
        }
        for reply in replies {
            let _ = reply.send(Ok(serde_json::json!({ "ok": true, "result": label })));
        }
        match action {
            AppAction::Session(plan) => self.start_session(plan),
            AppAction::Reveal { key, name } => self.reveal(key, &name),
            AppAction::CopySecret { name } => self.copy_secret(&name),
            AppAction::Reopen(target) => self.start_edit(target),
            AppAction::Command(run) => self.start_command(*run),
            AppAction::NodeShell(plan) => self.start_node_shell(*plan),
            AppAction::DeleteFile { path } => self.delete_file(&path),
            AppAction::Write(_)
            | AppAction::Exec(_)
            | AppAction::Forward(_)
            | AppAction::StopForward { .. } => Update::none(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protected_contexts_ask_more_for_what_writes() {
        let shell = AppAction::Session(ExecPlan {
            kind: SessionKind::Exec,
            namespace: "shop".to_owned(),
            pod: "web".to_owned(),
            container: None,
            command: vec!["sh".to_owned()],
        });
        assert_eq!(shell.confirmation(false), Confirmation::None);
        assert_eq!(shell.confirmation(true), Confirmation::Typed);
        let forward = AppAction::Forward(ForwardPlan {
            kind: b9s_kube::TargetKind::Pod,
            namespace: "shop".to_owned(),
            name: "web".to_owned(),
            remote: b9s_kube::TargetPort::Number(80),
            local: "127.0.0.1:0".parse().unwrap(),
            local_auto: true,
        });
        assert_eq!(forward.confirmation(true), Confirmation::YesNo);
        let write = AppAction::Write(Write {
            kind: WriteKind::Restart,
            targets: Vec::new(),
        });
        assert_eq!(write.confirmation(false), Confirmation::YesNo);
        assert_eq!(write.confirmation(true), Confirmation::Typed);
        let reveal = AppAction::Reveal {
            key: "k".to_owned(),
            name: "secret/x".to_owned(),
        };
        assert_eq!(reveal.confirmation(false), Confirmation::None);
        assert_eq!(reveal.confirmation(true), Confirmation::YesNo);
        let exec = AppAction::Exec(ExecRun {
            namespace: "shop".to_owned(),
            pod: "web".to_owned(),
            container: None,
            command: vec!["env".to_owned()],
        });
        assert!(exec.writes(), "read-only refuses it");
        assert_eq!(
            exec.confirmation(false),
            Confirmation::YesNo,
            "asked every time"
        );
        assert_eq!(exec.confirmation(true), Confirmation::Typed);
    }
}
