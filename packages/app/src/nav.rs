//! Navigation and history, and the cluster actions that wait for the
//! client.
//!
//! Adapted from bdag's `nav.rs`: going to a target pushes where you were on
//! the back stack. The targets are screens until resources load.

use b9s_theme::Tone;
use bmux_tui_runtime::Update;

use crate::msg::Msg;
use crate::state::{App, Target};

/// How many places the back stack keeps.
const HISTORY: usize = 100;

impl App {
    /// Go to a target, remembering where we were.
    pub fn open_target(&mut self, target: Target) -> Update<Msg> {
        let current = self.current_target();
        if current != target {
            self.back.push(current);
            if self.back.len() > HISTORY {
                self.back.remove(0);
            }
            self.forward.clear();
        }
        self.go(target)
    }

    /// Go to a target without touching history.
    pub fn go(&mut self, target: Target) -> Update<Msg> {
        self.modal = None;
        match target {
            Target::Screen(screen) => self.switch_tab(screen).merge(Update::redraw()),
        }
    }

    /// Back in history.
    pub fn go_back(&mut self) -> Update<Msg> {
        let Some(target) = self.back.pop() else {
            return Update::none();
        };
        self.forward.push(self.current_target());
        self.go(target)
    }

    /// Forward in history.
    pub fn go_forward(&mut self) -> Update<Msg> {
        let Some(target) = self.forward.pop() else {
            return Update::none();
        };
        self.back.push(self.current_target());
        self.go(target)
    }

    /// Say that something needs the cluster, which b9s does not reach yet.
    // TODO(b9s_kube): run these once the client lands.
    pub(crate) fn not_connected(&mut self, what: &str) -> Update<Msg> {
        self.toast(
            Tone::Info,
            format!("{what}: not connected yet (b9s reaches the cluster in a later milestone)"),
        );
        Update::redraw()
    }
}
