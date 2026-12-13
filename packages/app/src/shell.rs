//! The shell pane: interactive sessions in a pod (`s` exec, `a` attach),
//! drawn by bmux's terminal view, inside b9s.
//!
//! A session runs `[ui] shell` (bash where the image has it, else sh) with
//! a terminal. While a running session has the keyboard, every key goes to
//! it (encoded as a terminal would send it) except the Shell scope's
//! release keys: `ctrl+]` gives the keyboard back to b9s (the session keeps
//! running; focus the pane again to type), `alt+[` / `alt+]` switch
//! sessions. The remote terminal is resized to the pane. When a session
//! ends the pane says how (`exited (code 0)`) and `enter` starts it again,
//! `esc` closes it. Several sessions are tabs of the one pane.
//!
//! Opening a session is refused with `--read-only` (or a read-only
//! context) and, in a protected context, waits for the context's name to
//! be typed ([`crate::actions`]).

use std::sync::Arc;

use b9s_kube::models::Object;
use b9s_theme::Tone;
use bmux_keyboard::{KeyCode, KeyStroke};
use bmux_tui_components::terminal_view::{TerminalState, TerminalStatus};
use bmux_tui_components::uniform_list::UniformListState;
use bmux_tui_runtime::Update;

use crate::actions::AppAction;
use crate::keymap::{Action, Resolved, Scope};
use crate::logs::{Choice, ChoicePurpose};
use crate::msg::Msg;
use crate::state::{App, Focus, Modal};
use crate::streams::{ExecPlan, SessionKind, ShellEvent, ShellIo, StreamTarget};

/// Rows of history a session keeps.
pub const SCROLLBACK: usize = 5_000;

/// Where a session is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionState {
    /// Connecting.
    Connecting,
    /// Running.
    Running,
    /// The command ended.
    Exited {
        /// Its exit code.
        code: Option<i32>,
        /// The server's message.
        message: String,
    },
    /// It could not start, or broke.
    Failed(String),
}

/// One session.
#[derive(Debug)]
pub struct ShellSession {
    /// Its id (messages for others are dropped).
    pub id: u64,
    /// What it runs.
    pub plan: ExecPlan,
    /// The terminal its output is fed to.
    pub terminal: TerminalState,
    /// Its input, once open.
    pub io: Option<Arc<dyn ShellIo>>,
    /// Where it is.
    pub state: SessionState,
    /// The size the remote terminal was last given.
    pub remote_size: Option<(u16, u16)>,
}

impl ShellSession {
    /// The tab's label (`shell web-7d9f-abcde/web`).
    #[must_use]
    pub fn label(&self) -> String {
        let mut label = format!("{} {}", self.plan.kind.verb(), self.plan.pod);
        if let Some(c) = &self.plan.container {
            label.push('/');
            label.push_str(c);
        }
        label
    }

    /// Whether keys go to it.
    #[must_use]
    pub const fn running(&self) -> bool {
        matches!(self.state, SessionState::Running | SessionState::Connecting)
    }
}

/// The shell pane.
#[derive(Debug, Default)]
pub struct ShellPane {
    /// The sessions, as tabs.
    pub sessions: Vec<ShellSession>,
    /// The tab shown.
    pub active: usize,
    /// The terminal size last drawn (layout write-back), for new sessions.
    pub drawn: Option<(u16, u16)>,
}

impl ShellPane {
    /// The session shown.
    #[must_use]
    pub fn current(&self) -> Option<&ShellSession> {
        self.sessions.get(self.active)
    }

    /// The session shown, to change.
    pub fn current_mut(&mut self) -> Option<&mut ShellSession> {
        self.sessions.get_mut(self.active)
    }
}

/// The bytes a terminal sends for `stroke` (`None`: nothing).
#[must_use]
pub fn encode(stroke: KeyStroke, application_cursor: bool) -> Option<Vec<u8>> {
    let m = stroke.modifiers;
    if let KeyCode::Char(c) = stroke.key
        && m.ctrl
    {
        let byte = match c {
            '@' | ' ' | '2' => Some(0),
            '[' | '3' => Some(0x1b),
            '\\' | '4' => Some(0x1c),
            ']' | '5' => Some(0x1d),
            '^' | '6' => Some(0x1e),
            '_' | '/' | '7' => Some(0x1f),
            '?' | '8' => Some(0x7f),
            _ => None,
        };
        if let Some(byte) = byte {
            return Some(if m.alt { vec![0x1b, byte] } else { vec![byte] });
        }
    }
    if stroke.key == KeyCode::Space && m.ctrl {
        return Some(vec![0]);
    }
    bmux_keyboard::encode::encode_key_with_modes(
        &stroke,
        false,
        bmux_keyboard::encode::KeyEncodingModes {
            application_cursor,
            application_keypad: false,
        },
    )
}

impl App {
    /// The pod a session would open on: the first pod selected.
    fn session_target(&self) -> Option<StreamTarget> {
        self.stream_targets().into_iter().find(StreamTarget::is_pod)
    }

    /// Open a shell (`s`) or attach (`a`) on the selected pod.
    pub fn open_session(&mut self, kind: SessionKind) -> Update<Msg> {
        if self.read_only() {
            self.toast(
                Tone::Warning,
                format!(
                    "{} is read-only (--read-only or its read_only setting): no {}",
                    self.context_label(),
                    if kind == SessionKind::Exec {
                        "shells"
                    } else {
                        "attaching"
                    }
                ),
            );
            return Update::redraw();
        }
        let Some(target) = self.session_target() else {
            self.toast(Tone::Info, format!("Select a pod to {}", kind.verb()));
            return Update::redraw();
        };
        match target.object.clone() {
            Some(object) if object.pointer("/spec/containers").is_some() => {
                self.session_for(kind, &object)
            }
            _ => {
                let Some(client) = self.cluster.client.clone() else {
                    self.toast(Tone::Warning, "Not connected");
                    return Update::redraw();
                };
                Update::redraw().with_command(crate::streams::fetch(
                    client,
                    target,
                    crate::streams::Fetch::Session(kind),
                ))
            }
        }
    }

    /// The pod is known: pick its container (when it has several), then
    /// ask to open.
    pub fn session_for(&mut self, kind: SessionKind, pod: &Object) -> Update<Msg> {
        let containers = crate::streams::containers(pod);
        let namespace = pod.namespace().unwrap_or_default().to_owned();
        let name = pod.name().to_owned();
        if containers.len() > 1 {
            self.modal = Some(Modal::Choice(Choice {
                title: format!("Container for {} {name}", kind.verb()),
                items: containers
                    .iter()
                    .map(|c| (c.clone(), String::new()))
                    .collect(),
                rows: UniformListState::default(),
                purpose: ChoicePurpose::SessionContainer {
                    kind,
                    namespace,
                    pod: name,
                    containers,
                },
            }));
            return Update::redraw();
        }
        self.request_session(kind, namespace, name, containers.into_iter().next())
    }

    /// Ask to open a session (confirmed in protected contexts).
    pub fn request_session(
        &mut self,
        kind: SessionKind,
        namespace: String,
        pod: String,
        container: Option<String>,
    ) -> Update<Msg> {
        let command = match kind {
            SessionKind::Exec => self.config.ui.shell.clone(),
            SessionKind::Attach => Vec::new(),
        };
        self.request_action(AppAction::Session(ExecPlan {
            kind,
            namespace,
            pod,
            container,
            command,
        }))
    }

    /// Start a session (confirmed).
    pub fn start_session(&mut self, plan: ExecPlan) -> Update<Msg> {
        let Some(client) = self.cluster.client.clone() else {
            self.toast(Tone::Warning, "Not connected");
            return Update::redraw();
        };
        let id = self.next_stream();
        let (cols, rows) = self
            .shell
            .as_ref()
            .and_then(|s| s.drawn)
            .unwrap_or((80, 24));
        let session = ShellSession {
            id,
            plan: plan.clone(),
            terminal: TerminalState::new(cols, rows, SCROLLBACK),
            io: None,
            state: SessionState::Connecting,
            remote_size: None,
        };
        let pane = self.shell.get_or_insert_with(ShellPane::default);
        pane.sessions.push(session);
        pane.active = pane.sessions.len() - 1;
        self.focus = Focus::Shell;
        Update::redraw().with_subscription(crate::streams::exec(id, client, plan))
    }

    /// News from a session.
    pub fn on_shell(&mut self, id: u64, event: ShellEvent) -> Update<Msg> {
        let Some(session) = self
            .shell
            .as_mut()
            .and_then(|p| p.sessions.iter_mut().find(|s| s.id == id))
        else {
            // Closed meanwhile: end it.
            if let ShellEvent::Opened(io) = event {
                io.close();
            }
            return Update::none();
        };
        match event {
            ShellEvent::Opened(io) => {
                let (cols, rows) = session.terminal.size();
                io.resize(cols, rows);
                session.remote_size = Some((cols, rows));
                session.io = Some(io);
                session.state = SessionState::Running;
            }
            ShellEvent::Output(bytes) => session.terminal.feed(&bytes),
            ShellEvent::Exited { code, message } => {
                session.terminal.finish(TerminalStatus::Exited(code));
                session.state = SessionState::Exited { code, message };
                session.io = None;
            }
            ShellEvent::Failed(error) => {
                session.terminal.finish(TerminalStatus::Exited(None));
                session.state = SessionState::Failed(error);
                session.io = None;
            }
        }
        Update::redraw()
    }

    /// Whether a running session has the keyboard.
    #[must_use]
    pub fn shell_has_keys(&self) -> bool {
        self.modal.is_none()
            && self.focus == Focus::Shell
            && self
                .shell
                .as_ref()
                .and_then(ShellPane::current)
                .is_some_and(ShellSession::running)
    }

    /// A key while a running session has the keyboard: the release keys
    /// act, every other key goes to the session.
    pub fn shell_key(&mut self, stroke: KeyStroke) -> Update<Msg> {
        match self.keymap.feed(&[Scope::Shell], stroke) {
            Resolved::Action(
                action @ (Action::ShellRelease
                | Action::ShellNextSession
                | Action::ShellPreviousSession),
            ) => return self.run_action(action),
            Resolved::Pending => return Update::redraw(),
            _ => {}
        }
        let Some(session) = self.shell.as_mut().and_then(ShellPane::current_mut) else {
            return Update::none();
        };
        let application_cursor = session.terminal.grid().protocol_state().application_cursor;
        let stroke = crate::keymap::terminal_stroke(stroke);
        let Some(bytes) = encode(stroke, application_cursor) else {
            return Update::none();
        };
        session.terminal.follow();
        session.write(&bytes)
    }

    /// Paste into the running session.
    pub fn shell_paste(&mut self, text: &str) -> Update<Msg> {
        let Some(session) = self.shell.as_mut().and_then(ShellPane::current_mut) else {
            return Update::none();
        };
        let bracketed = session.terminal.grid().protocol_state().bracketed_paste;
        let mut bytes = Vec::new();
        if bracketed {
            bytes.extend_from_slice(b"\x1b[200~");
        }
        bytes.extend_from_slice(text.as_bytes());
        if bracketed {
            bytes.extend_from_slice(b"\x1b[201~");
        }
        session.write(&bytes)
    }

    /// Give the remote terminals the size their pane was drawn at.
    pub fn sync_shell_sizes(&mut self) {
        let Some(pane) = self.shell.as_mut() else {
            return;
        };
        for session in &mut pane.sessions {
            if let Some((cols, rows)) = session.terminal.requested_size() {
                session.terminal.resize(cols, rows);
            }
            let size = session.terminal.size();
            if session.remote_size != Some(size)
                && let Some(io) = &session.io
            {
                io.resize(size.0, size.1);
                session.remote_size = Some(size);
            }
        }
    }

    /// Shell scope actions.
    pub fn shell_action(&mut self, action: Action) -> Update<Msg> {
        let Some(pane) = self.shell.as_mut() else {
            return Update::none();
        };
        let n = pane.sessions.len().max(1);
        match action {
            Action::ShellRelease => {
                self.focus = Focus::List;
                let key = self
                    .keymap
                    .key(Action::NextPane)
                    .map_or_default(|k| format!(" ({k} or a click to go back)"));
                self.toast(Tone::Info, format!("The shell keeps running{key}"));
            }
            Action::ShellNextSession => pane.active = (pane.active + 1) % n,
            Action::ShellPreviousSession => pane.active = (pane.active + n - 1) % n,
            Action::ShellReconnect => {
                let Some(plan) = pane.current().map(|s| s.plan.clone()) else {
                    return Update::none();
                };
                let close = self.close_session();
                return close.merge(self.request_action(AppAction::Session(plan)));
            }
            Action::ShellClose => return self.close_session(),
            _ => return Update::none(),
        }
        Update::redraw()
    }

    /// Close the session shown (the pane closes with its last one).
    pub fn close_session(&mut self) -> Update<Msg> {
        let Some(pane) = self.shell.as_mut() else {
            return Update::none();
        };
        if pane.active >= pane.sessions.len() {
            return Update::none();
        }
        let session = pane.sessions.remove(pane.active);
        pane.active = pane.active.min(pane.sessions.len().saturating_sub(1));
        if let Some(io) = &session.io {
            io.close();
        }
        if pane.sessions.is_empty() {
            self.shell = None;
            if self.focus == Focus::Shell {
                self.focus = Focus::List;
            }
        }
        Update::redraw().cancel_subscription(crate::streams::shell_key(session.id))
    }

    /// Close every session (the pane closed, the context changed, b9s quits).
    pub fn close_shells(&mut self) -> Update<Msg> {
        let mut update = Update::redraw();
        while self.shell.is_some() {
            update = update.merge(self.close_session());
        }
        update
    }

    /// The line under a finished session.
    #[must_use]
    pub fn session_footer(&self, session: &ShellSession) -> Option<(String, Tone)> {
        let keys = format!(
            "{} to reconnect, {} to close",
            self.keymap
                .key(Action::ShellReconnect)
                .unwrap_or_else(|| "reconnect".to_owned()),
            self.keymap
                .key(Action::ShellClose)
                .unwrap_or_else(|| "close".to_owned()),
        );
        match &session.state {
            SessionState::Exited { code, message } => {
                let how = code.map_or_else(
                    || {
                        if message.is_empty() {
                            "ended".to_owned()
                        } else {
                            format!("ended: {message}")
                        }
                    },
                    |c| format!("exited (code {c})"),
                );
                let tone = if *code == Some(0) {
                    Tone::Muted
                } else {
                    Tone::Warning
                };
                Some((format!("{how} — {keys}"), tone))
            }
            SessionState::Failed(e) => Some((format!("failed: {e} — {keys}"), Tone::Error)),
            _ => None,
        }
    }
}

impl ShellSession {
    /// Write to the session.
    fn write(&self, bytes: &[u8]) -> Update<Msg> {
        if let Some(io) = &self.io {
            let _ = io.write(bytes);
        }
        Update::none()
    }
}

#[cfg(test)]
mod tests {
    use bmux_keyboard::Modifiers;

    use super::*;

    fn stroke(key: KeyCode, modifiers: Modifiers) -> KeyStroke {
        KeyStroke { key, modifiers }
    }

    #[test]
    fn keys_encode_as_a_terminal_sends_them() {
        let none = Modifiers::NONE;
        let ctrl = Modifiers {
            ctrl: true,
            ..Modifiers::NONE
        };
        let shift = Modifiers {
            shift: true,
            ..Modifiers::NONE
        };
        assert_eq!(
            encode(stroke(KeyCode::Char('a'), none), false),
            Some(b"a".to_vec())
        );
        assert_eq!(
            encode(stroke(KeyCode::Char('a'), shift), false),
            Some(b"A".to_vec())
        );
        assert_eq!(
            encode(stroke(KeyCode::Char('c'), ctrl), false),
            Some(vec![3])
        );
        assert_eq!(
            encode(stroke(KeyCode::Char('\\'), ctrl), false),
            Some(vec![0x1c])
        );
        assert_eq!(
            encode(stroke(KeyCode::Enter, none), false),
            Some(b"\r".to_vec())
        );
        assert_eq!(
            encode(stroke(KeyCode::Up, none), false),
            Some(b"\x1b[A".to_vec())
        );
        assert_eq!(
            encode(stroke(KeyCode::Up, none), true),
            Some(b"\x1bOA".to_vec())
        );
    }
}
