//! Doing something to the cluster: preview → confirm → execute → toast.
//!
//! Ported from bdag's `actions.rs` (the flow, without the assistant):
//! [`preview`] checks an [`AppAction`] against what the app knows (the
//! read-only flag, the context's settings) and describes it; then
//! [`App::request_action`] either runs it at once or opens a
//! [`Modal::Confirm`] that lists what will happen. How much a confirmation
//! asks is the action's [`Confirmation`] in the context: protected contexts
//! need their name typed for anything that can change the cluster (shells
//! today, the writes of the next milestone), a plain yes/no for what only
//! reads (port-forwards). `--read-only` (or a context's `read_only`)
//! refuses shells and writes outright.
//!
//! Nothing here talks to the network: executing an action returns the
//! runtime work ([`App::execute`]).

use b9s_theme::Tone;
use bmux_tui_runtime::Update;

use crate::field::TextField;
use crate::msg::Msg;
use crate::state::{App, Modal};
use crate::streams::{ExecPlan, ForwardPlan, SessionKind};

/// Something b9s does to the cluster when asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppAction {
    /// Open a shell in a container, or attach to it.
    Session(ExecPlan),
    /// Forward a local port.
    Forward(ForwardPlan),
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
    pub lines: Vec<String>,
}

/// An open confirmation.
#[derive(Debug)]
pub struct Confirm {
    /// The action.
    pub action: AppAction,
    /// Title.
    pub title: String,
    /// What will happen.
    pub lines: Vec<String>,
    /// The context's name, typed (protected contexts).
    pub typed: Option<TextField>,
}

impl AppAction {
    /// Whether it can change the cluster (refused when read-only, typed
    /// confirmation when protected).
    #[must_use]
    pub const fn writes(&self) -> bool {
        match self {
            // A shell can run anything in the container.
            Self::Session(_) => true,
            Self::Forward(_) => false,
        }
    }

    /// How much confirming it asks in a context.
    #[must_use]
    pub const fn confirmation(&self, protected: bool) -> Confirmation {
        match (protected, self.writes()) {
            (false, _) => Confirmation::None,
            (true, true) => Confirmation::Typed,
            (true, false) => Confirmation::YesNo,
        }
    }
}

/// Check and describe an action.
///
/// # Errors
///
/// Why it cannot run (read-only, not connected).
pub fn preview(app: &App, action: &AppAction) -> Result<Preview, String> {
    if action.writes() && app.read_only() {
        return Err(format!(
            "{} is read-only (--read-only or its read_only setting)",
            app.context_label()
        ));
    }
    if app.cluster.client.is_none() {
        return Err("not connected".to_owned());
    }
    let context = format!(
        "context: {}{}",
        app.context_label(),
        if app.context.protected {
            "  (PROTECTED)"
        } else {
            ""
        }
    );
    Ok(match action {
        AppAction::Session(plan) => {
            let mut lines = vec![
                context,
                format!("namespace: {}", plan.namespace),
                format!(
                    "pod: {}{}",
                    plan.pod,
                    plan.container
                        .as_ref()
                        .map_or_else(String::new, |c| format!("  container: {c}"))
                ),
            ];
            let title = match plan.kind {
                SessionKind::Exec => {
                    lines.push(format!("runs: {}", plan.command.join(" ")));
                    lines.push("Anything typed runs in the container.".to_owned());
                    format!("Open a shell in {}", plan.pod)
                }
                SessionKind::Attach => {
                    lines.push("Keys go to its main process.".to_owned());
                    format!("Attach to {}", plan.pod)
                }
            };
            Preview { title, lines }
        }
        AppAction::Forward(plan) => Preview {
            title: format!("Forward {}", crate::forwards::forward_label(plan)),
            lines: vec![
                context,
                format!("namespace: {}", plan.namespace),
                format!("listen on: {}", plan.local),
            ],
        },
    })
}

impl App {
    /// Preview an action, then run it or open its confirmation (or explain
    /// why not).
    pub fn request_action(&mut self, action: AppAction) -> Update<Msg> {
        let preview = match preview(self, &action) {
            Ok(preview) => preview,
            Err(reason) => {
                self.toast(Tone::Warning, reason);
                return Update::redraw();
            }
        };
        let typed = match action.confirmation(self.context.protected) {
            Confirmation::None => return self.execute(action),
            Confirmation::YesNo => None,
            Confirmation::Typed => Some(TextField::new(format!(
                "type {} to confirm",
                self.context_label()
            ))),
        };
        self.modal = Some(Modal::Confirm(Confirm {
            action,
            title: preview.title,
            lines: preview.lines,
            typed,
        }));
        Update::redraw()
    }

    /// The confirmation's yes: run the action if the typed name matches.
    pub fn confirm_action(&mut self) -> Update<Msg> {
        let context = self.context_label().to_owned();
        let Some(Modal::Confirm(confirm)) = self.modal.as_ref() else {
            return Update::none();
        };
        if let Some(typed) = &confirm.typed
            && typed.value().trim() != context
        {
            self.toast(Tone::Warning, format!("type `{context}` to confirm"));
            return Update::redraw();
        }
        let Some(Modal::Confirm(confirm)) = self.modal.take() else {
            return Update::none();
        };
        self.execute(confirm.action)
    }

    /// The confirmation's no.
    pub fn cancel_action(&mut self) -> Update<Msg> {
        if matches!(self.modal, Some(Modal::Confirm(_))) {
            self.modal = None;
        }
        Update::redraw()
    }

    /// Run a confirmed action.
    pub fn execute(&mut self, action: AppAction) -> Update<Msg> {
        match action {
            AppAction::Session(plan) => self.start_session(plan),
            AppAction::Forward(plan) => self.start_forward(plan),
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
    }
}
