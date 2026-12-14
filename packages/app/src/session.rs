//! What b9s remembers between runs.
//!
//! Adapted from bdag's `session.rs`. `$XDG_STATE_HOME/b9s/state.toml` holds
//! the pane layout (`[panes]`), and per kubeconfig context the screen, the
//! kind, its filters, the namespace, the selected row and the detail tab
//! (`[sessions.<context>]`), the filters saved from the app (`[[filters]]`,
//! shared by every context), plus whether the first-run tip was shown.
//!
//! Each part is written by reading the file, changing its own table and
//! writing it back, so the parts never overwrite each other.

use std::collections::BTreeMap;
use std::path::Path;

use b9s_theme::Tone;
use serde::{Deserialize, Serialize};

use crate::keymap::Action;
use crate::panes::SavedPanes;
use crate::state::{App, Screen};

/// Where a session without a kubeconfig context is kept.
const NO_CONTEXT: &str = "";

/// The whole state file.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct StateFile {
    /// Window layout.
    pub panes: SavedPanes,
    /// Where each context was left.
    pub sessions: BTreeMap<String, Session>,
    /// The first-run tip has been shown.
    pub tip_shown: bool,
    /// Filters saved from the app, shared by every context.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub filters: Vec<crate::saved_filters::StoredFilter>,
    /// The assistant's model and reasoning effort.
    pub assistant: crate::assistant_pick::Remembered,
}

/// Where one context was left.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Session {
    /// The screen.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tab: Option<Screen>,
    /// The namespace (`None`: every namespace, or the context's).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    /// The resources filter.
    pub resources_filter: String,
    /// The events filter.
    pub events_filter: String,
    /// The kind shown (`pods`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// The selected row's name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selected: Option<String>,
    /// The detail tab chosen (kept even where it does not apply, so a
    /// Logs tab comes back once a pod is selected again).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<crate::state::DetailTab>,
}

/// Read the state file (empty when missing or unreadable).
#[must_use]
pub fn read(path: &Path) -> StateFile {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| toml::from_str(&text).ok())
        .unwrap_or_default()
}

/// Change the state file (best effort).
pub fn update(path: &Path, change: impl FnOnce(&mut StateFile)) {
    let mut file = read(path);
    change(&mut file);
    if let Ok(text) = toml::to_string(&file) {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(path, text);
    }
}

impl App {
    /// The `[sessions.<key>]` this context's session is kept under.
    #[must_use]
    pub fn session_key(&self) -> &str {
        self.context_name.as_deref().unwrap_or(NO_CONTEXT)
    }

    /// Where this context is now.
    #[must_use]
    pub fn session(&self) -> Session {
        // In a pod's containers: the table they came from, at the pod.
        if let Some(of) = &self.resources.containers {
            return Session {
                tab: Some(self.tab),
                namespace: self.namespace.clone(),
                resources_filter: of.filter.clone(),
                events_filter: self.events.list.filter.value().to_owned(),
                kind: Some(of.kind.clone()),
                selected: Some(of.pod.clone()),
                detail: Some(self.resources.detail.tab),
            };
        }
        Session {
            tab: Some(self.tab),
            namespace: self.namespace.clone(),
            resources_filter: self.resources.list.filter.value().to_owned(),
            events_filter: self.events.list.filter.value().to_owned(),
            kind: Some(self.resources.kind.clone()),
            selected: self
                .selected_row_name()
                .or_else(|| self.resources.restore.clone()),
            detail: Some(self.resources.detail.tab),
        }
    }

    /// Remember where this context is (when state is saved at all).
    pub fn save_session(&mut self) {
        let Some(path) = self.panes.state_file.clone() else {
            let (key, session) = (self.session_key().to_owned(), self.session());
            self.sessions.insert(key, session);
            return;
        };
        let (key, session) = (self.session_key().to_owned(), self.session());
        self.sessions.insert(key.clone(), session.clone());
        update(&path, |file| {
            file.sessions.insert(key, session.clone());
        });
        self.saved_session = Some(session);
    }

    /// Save the session if it changed since it was last saved.
    pub fn save_session_if_changed(&mut self) {
        if self.panes.state_file.is_none() {
            return;
        }
        if self.saved_session.as_ref() != Some(&self.session()) {
            self.save_session();
        }
    }

    /// Go back to where this context was left. A namespace given on the
    /// command line (or in the context's settings) wins over the saved one.
    pub fn restore_session(&mut self, session: &Session) {
        if let Some(tab) = session.tab {
            self.tab = tab;
        }
        if !self.namespace_chosen {
            self.namespace.clone_from(&session.namespace);
        }
        self.namespace_chosen = true;
        self.resources.list.filter.set(&session.resources_filter);
        self.events.list.filter.set(&session.events_filter);
        if let Some(kind) = &session.kind {
            self.resources.kind.clone_from(kind);
        }
        self.resources.restore.clone_from(&session.selected);
        // Logs starts streaming once the restored row is selected; Shell
        // only shows which keys open a session, never opening one itself.
        if let Some(tab) = session.detail {
            self.resources.detail.tab = tab;
        }
        self.saved_session = Some(session.clone());
    }

    /// On a first run, point at help and the command palette (once).
    pub fn first_run_tip(&mut self, shown: bool) {
        let Some(path) = self.panes.state_file.clone() else {
            return;
        };
        if shown {
            return;
        }
        let keys: Vec<String> = [(Action::Help, "help"), (Action::Palette, "every command")]
            .into_iter()
            .filter_map(|(action, what)| self.keymap.key(action).map(|k| format!("{k} {what}")))
            .collect();
        if !keys.is_empty() {
            self.toast(Tone::Info, format!("Welcome to b9s · {}", keys.join(" · ")));
        }
        update(&path, |file| file.tip_shown = true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parts_of_the_file_keep_each_other() {
        let dir = b9s_test_support::TempDir::new();
        let path = dir.path().join("state.toml");
        update(&path, |f| {
            f.sessions.insert(
                "staging".to_owned(),
                Session {
                    tab: Some(Screen::Events),
                    namespace: Some("shop".to_owned()),
                    ..Session::default()
                },
            );
        });
        update(&path, |f| {
            f.panes.closed.insert(crate::panes::PaneId::Namespaces);
        });
        let file = read(&path);
        assert_eq!(file.sessions["staging"].tab, Some(Screen::Events));
        assert_eq!(file.sessions["staging"].namespace.as_deref(), Some("shop"));
        assert!(
            file.panes
                .closed
                .contains(&crate::panes::PaneId::Namespaces)
        );
    }

    #[test]
    fn a_context_comes_back_where_it_was_left() {
        let dir = b9s_test_support::TempDir::new();
        let path = dir.path().join("state.toml");
        let launch = || crate::state::Launch {
            context: Some("staging".to_owned()),
            panes: Some(crate::panes::Panes::new(
                SavedPanes::default(),
                Some(path.clone()),
            )),
            ..crate::state::Launch::default()
        };
        let mut app = App::new(launch());
        app.tab = Screen::PortForwards;
        app.namespace = Some("shop".to_owned());
        app.resources.detail.tab = crate::state::DetailTab::Logs;
        app.save_session();
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .contains("detail = \"logs\"")
        );
        let app = App::new(launch());
        assert_eq!(app.tab, Screen::PortForwards);
        assert_eq!(app.resources.detail.tab, crate::state::DetailTab::Logs);
        assert_eq!(app.namespace.as_deref(), Some("shop"));
        assert!(read(&path).tip_shown);
    }
}
