//! Shells: interactive sessions in a pod (`s` exec, `a` attach), drawn by
//! bmux's terminal view, inside b9s.
//!
//! Sessions live in the detail pane's Shell tab (pods only): the tab shows
//! the selected pod's session, or says which keys open one. `s` and `a`
//! switch to the tab and open a session (a running one of the same kind is
//! focused instead). Sessions keep running while the selection moves on;
//! selecting the pod again shows them. `alt+o` pops the session out into
//! its own pane beside the detail (several popped-out sessions are tabs of
//! that pane); closing that pane ends them.
//!
//! A session runs `[ui] shell` (bash where the image has it, else sh) with
//! a terminal. While a running session has the keyboard, every key goes to
//! it (encoded as a terminal would send it) except the Shell scope's
//! release keys: `ctrl+]` gives the keyboard back to b9s (the session keeps
//! running; focus the pane again to type), `alt+[` / `alt+]` switch
//! sessions. The remote terminal is resized to the pane. When a session
//! ends the pane says how (`exited (code 0)`) and `enter` starts it again,
//! `esc` closes it. Several sessions of one pod are tabs of the Shell tab.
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
    /// Popped out into its own pane (else in the detail's Shell tab).
    pub popped: bool,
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

/// Every session.
#[derive(Debug, Default)]
pub struct ShellPane {
    /// The sessions, oldest first.
    pub sessions: Vec<ShellSession>,
    /// The session the popped-out pane shows (an index).
    pub active: usize,
    /// The session the Shell tab shows when its pod has several (an id).
    pub tab_active: Option<u64>,
    /// The next session opens popped out (reconnecting a popped-out one).
    pub pop_next: bool,
    /// The terminal size last drawn (layout write-back), for new sessions.
    pub drawn: Option<(u16, u16)>,
}

impl ShellPane {
    /// The session at `active`.
    #[must_use]
    pub fn current(&self) -> Option<&ShellSession> {
        self.sessions.get(self.active)
    }

    /// The newest session.
    #[must_use]
    pub fn newest(&self) -> Option<&ShellSession> {
        self.sessions.last()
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

    /// The pod the detail shows, when it shows one: its namespace and
    /// name.
    fn detail_pod(&self) -> Option<(String, String)> {
        let target = self.detail_target()?;
        crate::streams::is_pod(&target.resource)
            .then(|| (target.namespace.unwrap_or_default(), target.name))
    }

    /// The sessions the detail's Shell tab shows: the selected pod's that
    /// are not popped out (indices).
    #[must_use]
    pub fn tab_sessions(&self) -> Vec<usize> {
        let (Some(pane), Some((namespace, pod))) = (self.shell.as_ref(), self.detail_pod()) else {
            return Vec::new();
        };
        pane.sessions
            .iter()
            .enumerate()
            .filter(|(_, s)| !s.popped && s.plan.namespace == namespace && s.plan.pod == pod)
            .map(|(i, _)| i)
            .collect()
    }

    /// The sessions popped out into their own pane (indices).
    #[must_use]
    pub fn popped_sessions(&self) -> Vec<usize> {
        self.shell.as_ref().map_or_else(Vec::new, |pane| {
            pane.sessions
                .iter()
                .enumerate()
                .filter(|(_, s)| s.popped)
                .map(|(i, _)| i)
                .collect()
        })
    }

    /// The session the Shell tab shows (an index).
    #[must_use]
    pub fn tab_session(&self) -> Option<usize> {
        let list = self.tab_sessions();
        let pane = self.shell.as_ref()?;
        list.iter()
            .copied()
            .find(|i| Some(pane.sessions[*i].id) == pane.tab_active)
            .or_else(|| list.last().copied())
    }

    /// The session the popped-out pane shows (an index).
    #[must_use]
    pub fn popped_session(&self) -> Option<usize> {
        let list = self.popped_sessions();
        let pane = self.shell.as_ref()?;
        if list.contains(&pane.active) {
            Some(pane.active)
        } else {
            list.first().copied()
        }
    }

    /// The sessions where the keys are: the popped-out pane's while it has
    /// the keyboard, else the Shell tab's.
    #[must_use]
    pub fn focused_sessions(&self) -> Vec<usize> {
        if self.focus == Focus::Shell {
            self.popped_sessions()
        } else {
            self.tab_sessions()
        }
    }

    /// The session the keys act on.
    #[must_use]
    pub fn focused_session(&self) -> Option<usize> {
        if self.focus == Focus::Shell {
            self.popped_session()
        } else {
            self.tab_session()
        }
    }

    fn focused_session_mut(&mut self) -> Option<&mut ShellSession> {
        let index = self.focused_session()?;
        self.shell.as_mut()?.sessions.get_mut(index)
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
        if let Some(pane) = self.shell.as_mut() {
            pane.pop_next = false;
        }
        let update = self.set_detail_tab(crate::state::DetailTab::Shell);
        // A running session of this kind in the pod (in the container,
        // from a container row): show it.
        let container = crate::containers::narrowed(target.object.as_ref());
        let running = self.shell.as_ref().and_then(|pane| {
            pane.sessions.iter().find(|s| {
                !s.popped
                    && s.running()
                    && s.plan.kind == kind
                    && s.plan.namespace == target.namespace
                    && s.plan.pod == target.name
                    && container.is_none_or(|c| s.plan.container.as_deref() == Some(c))
            })
        });
        if let Some(id) = running.map(|s| s.id) {
            if let Some(pane) = self.shell.as_mut() {
                pane.tab_active = Some(id);
            }
            return update;
        }
        update.merge(match target.object.clone() {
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
        })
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
        self.request_action(
            AppAction::Session(ExecPlan {
                kind,
                namespace,
                pod,
                container,
                command,
            }),
            None,
        )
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
        let pane = self.shell.get_or_insert_with(ShellPane::default);
        let popped = std::mem::take(&mut pane.pop_next);
        pane.sessions.push(ShellSession {
            id,
            plan: plan.clone(),
            terminal: TerminalState::new(cols, rows, SCROLLBACK),
            io: None,
            state: SessionState::Connecting,
            remote_size: None,
            popped,
        });
        let update = if popped {
            pane.active = pane.sessions.len() - 1;
            self.focus = Focus::Shell;
            Update::redraw()
        } else {
            pane.tab_active = Some(id);
            let update = if self.tab == crate::state::Screen::Resources {
                self.set_detail_tab(crate::state::DetailTab::Shell)
            } else {
                Update::redraw()
            };
            self.focus = Focus::Detail;
            update
        };
        update.with_subscription(crate::streams::exec(id, client, plan))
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
                return self.node_shell_session_done(id).merge(Update::redraw());
            }
            ShellEvent::Failed(error) => {
                session.terminal.finish(TerminalStatus::Exited(None));
                session.state = SessionState::Failed(error);
                session.io = None;
                return self.node_shell_session_done(id).merge(Update::redraw());
            }
        }
        Update::redraw()
    }

    /// Whether a running session has the keyboard.
    #[must_use]
    pub fn shell_has_keys(&self) -> bool {
        self.modal.is_none()
            && self.keys_focus() == Focus::Shell
            && self
                .focused_session()
                .and_then(|i| self.shell.as_ref()?.sessions.get(i))
                .is_some_and(ShellSession::running)
    }

    /// A key while a running session has the keyboard: the release keys
    /// act, every other key goes to the session.
    pub fn shell_key(&mut self, stroke: KeyStroke) -> Update<Msg> {
        match self.keymap.feed(&[Scope::Shell], stroke) {
            Resolved::Action(
                action @ (Action::ShellRelease
                | Action::ShellNextSession
                | Action::ShellPreviousSession
                | Action::ShellPopOut),
            ) => return self.run_action(action),
            Resolved::Pending => return Update::redraw(),
            _ => {}
        }
        let Some(session) = self.focused_session_mut() else {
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
        let Some(session) = self.focused_session_mut() else {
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

    /// Shell scope actions, on the session the keys act on.
    pub fn shell_action(&mut self, action: Action) -> Update<Msg> {
        let list = self.focused_sessions();
        let Some(index) = self.focused_session() else {
            return Update::none();
        };
        let popped = self.focus == Focus::Shell;
        let Some(pane) = self.shell.as_mut() else {
            return Update::none();
        };
        let step = |by: usize| {
            let at = list.iter().position(|i| *i == index).unwrap_or(0);
            list[(at + by) % list.len().max(1)]
        };
        let next = match action {
            Action::ShellRelease => {
                self.focus = Focus::List;
                let key = self
                    .keymap
                    .key(Action::NextPane)
                    .map_or_default(|k| format!(" ({k} or a click to go back)"));
                self.toast(Tone::Info, format!("The shell keeps running{key}"));
                return Update::redraw();
            }
            Action::ShellNextSession => step(1),
            Action::ShellPreviousSession => step(list.len().saturating_sub(1)),
            Action::ShellReconnect => {
                // A node shell starts over: a new pod, asked again.
                let id = pane.sessions[index].id;
                if let Some(node) = self.node_of_session(id).map(str::to_owned) {
                    let close = self.close_session(index);
                    return close.merge(self.open_node_shell(&node));
                }
                let Some(pane) = self.shell.as_mut() else {
                    return Update::none();
                };
                let plan = pane.sessions[index].plan.clone();
                let close = self.close_session(index);
                if let Some(pane) = self.shell.as_mut() {
                    pane.pop_next = popped;
                } else if popped {
                    self.shell = Some(ShellPane {
                        pop_next: true,
                        ..ShellPane::default()
                    });
                }
                return close.merge(self.request_action(AppAction::Session(plan), None));
            }
            Action::ShellClose => return self.close_session(index),
            Action::ShellPopOut => return self.pop_session(index),
            _ => return Update::none(),
        };
        if popped {
            pane.active = next;
        } else {
            pane.tab_active = Some(pane.sessions[next].id);
        }
        Update::redraw()
    }

    /// Pop session `index` out into its own pane (the detail goes back to
    /// Describe), or a popped-out one back into the detail's Shell tab.
    fn pop_session(&mut self, index: usize) -> Update<Msg> {
        let Some(pane) = self.shell.as_mut() else {
            return Update::none();
        };
        let Some(session) = pane.sessions.get_mut(index) else {
            return Update::none();
        };
        session.popped = !session.popped;
        if session.popped {
            pane.active = index;
            self.resources.detail.tab = crate::state::DetailTab::Describe;
            self.resources.detail.scroll = 0;
            self.focus = Focus::Shell;
            return Update::redraw();
        }
        pane.tab_active = Some(session.id);
        let pod = session.plan.pod.clone();
        let shown = self.tab_session() == Some(index);
        let update = self.set_detail_tab(crate::state::DetailTab::Shell);
        if !shown {
            self.toast(
                Tone::Info,
                format!("Back in the Shell tab: select {pod} to see it"),
            );
        }
        update
    }

    /// End session `index` (it leaves its tab or pane).
    pub fn close_session(&mut self, index: usize) -> Update<Msg> {
        let Some(pane) = self.shell.as_mut() else {
            return Update::none();
        };
        if index >= pane.sessions.len() {
            return Update::none();
        }
        let session = pane.sessions.remove(index);
        if pane.active > index {
            pane.active -= 1;
        }
        pane.active = pane.active.min(pane.sessions.len().saturating_sub(1));
        if let Some(io) = &session.io {
            io.close();
        }
        if pane.sessions.is_empty() {
            self.shell = None;
        }
        if self.focus == Focus::Shell && self.popped_sessions().is_empty() {
            self.focus = Focus::List;
        }
        self.node_shell_session_done(session.id)
            .merge(Update::redraw())
            .cancel_subscription(crate::streams::shell_key(session.id))
    }

    /// End the popped-out sessions (their pane closed).
    pub fn close_popped_sessions(&mut self) -> Update<Msg> {
        let mut update = Update::redraw();
        while let Some(index) = self.popped_sessions().first().copied() {
            update = update.merge(self.close_session(index));
        }
        update
    }

    /// End every session (the context changed, b9s quits).
    pub fn close_shells(&mut self) -> Update<Msg> {
        let mut update = Update::redraw();
        while self.shell.is_some() {
            update = update.merge(self.close_session(0));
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
