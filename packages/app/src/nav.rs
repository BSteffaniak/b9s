//! Navigation and history, and the actions that come in later milestones.
//!
//! Adapted from bdag's `nav.rs`: going to a target pushes where you were on
//! the back stack. The targets are screens until resources load.

use bmux_tui_runtime::Update;

use crate::msg::Msg;
use crate::state::{App, Screen, Target};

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
            // The Resources screen is its kind's table: leave a pod's
            // containers.
            Target::Screen(Screen::Resources) if self.resources.containers.is_some() => {
                let tab = self.switch_tab(Screen::Resources);
                tab.merge(self.leave_containers()).merge(Update::redraw())
            }
            Target::Screen(screen) => self.switch_tab(screen).merge(Update::redraw()),
            Target::Containers { namespace, pod } => {
                let tab = self.switch_tab(Screen::Resources);
                tab.merge(self.enter_containers(namespace, pod))
                    .merge(Update::redraw())
            }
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
}
