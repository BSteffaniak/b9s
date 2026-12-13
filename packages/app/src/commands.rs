//! The command palette's view of the keymap: which actions it offers now,
//! and running one.
//!
//! Adapted from bdag's `commands.rs`. The palette lists the actions marked
//! for it ([`Action::in_palette`]) that work in the current state
//! ([`Action::available`] mirrors each handler's conditions), with whatever
//! key is bound to them.

use bmux_tui_runtime::Update;

use crate::keymap::{Action, Scope};
use crate::msg::Msg;
use crate::state::{App, Focus, PaletteItem, PaletteTarget, Screen};

impl Action {
    /// Whether the action does something right now.
    #[must_use]
    pub fn available(self, app: &App) -> bool {
        let resources = app.tab == Screen::Resources;
        let panes = app.panes.frames.iter().filter(|f| f.rect.width > 0).count() > 1
            || app
                .panes
                .frames
                .iter()
                .any(|f| f.shape != bmux_tui_components::panel_window::PanelShape::Normal);
        match self {
            Self::Help
            | Self::Appearance
            | Self::Refresh
            | Self::NextPane
            | Self::PreviousPane
            | Self::Quit
            | Self::Context
            | Self::Namespace
            | Self::Filter
            | Self::PaneLayout
            | Self::PaneReset => true,
            Self::Copy => app.context_name.is_some(),
            Self::HistoryBack => !app.back.is_empty(),
            Self::HistoryForward => !app.forward.is_empty(),
            Self::TabResources => app.tab != Screen::Resources,
            Self::TabEvents => app.tab != Screen::Events,
            Self::TabPortForwards => app.tab != Screen::PortForwards,
            Self::ToggleGraph | Self::Describe | Self::Yaml => resources,
            Self::PaneMaximize
            | Self::PaneMinimize
            | Self::PaneWider
            | Self::PaneNarrower
            | Self::PaneLeft
            | Self::PaneRight => panes,
            Self::PaneClose => app
                .focused_pane()
                .is_some_and(crate::panes::PaneId::closable),
            // Saved filters arrive with the filter language; every
            // arrangement is side by side, so taller and shorter never
            // apply; movement, menus and editing are not palette commands.
            _ => false,
        }
    }

    /// Whether the action belongs to what is on screen (ranked first).
    #[must_use]
    pub fn contextual(self, app: &App) -> bool {
        match self.scope() {
            Scope::Resources => app.tab == Screen::Resources,
            _ => false,
        }
    }
}

impl App {
    /// The keymap scope that describes what is on screen (where help opens).
    #[must_use]
    pub const fn help_scope(&self) -> Scope {
        match self.tab {
            Screen::Resources => Scope::Resources,
            Screen::Events | Screen::PortForwards => Scope::Global,
        }
    }

    /// Run an action chosen in the palette, from the pane it acts on.
    pub fn run_command(&mut self, action: Action) -> Update<Msg> {
        let screen = !matches!(action.scope(), Scope::Global | Scope::Always);
        // Screen actions act on the main panes, not the sidebar.
        if screen && self.focus == Focus::Sidebar {
            self.focus = Focus::List;
        }
        self.dispatch_action(action)
    }
}

/// How well `query` matches `text` as a subsequence (`None`: it does not),
/// rewarding runs and word starts and preferring shorter texts.
#[must_use]
pub fn fuzzy_score(query: &str, text: &str) -> Option<i64> {
    let query: Vec<char> = query
        .to_ascii_lowercase()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    if query.is_empty() {
        return Some(0);
    }
    let chars: Vec<char> = text.to_ascii_lowercase().chars().collect();
    let mut score = 0i64;
    let mut qi = 0;
    let mut run = 0i64;
    let mut prev_match: Option<usize> = None;
    for (i, c) in chars.iter().enumerate() {
        if qi < query.len() && *c == query[qi] {
            let boundary = i == 0 || matches!(chars[i - 1], '/' | '_' | '-' | '.' | ' ');
            run = if prev_match == Some(i.wrapping_sub(1)) {
                run + 1
            } else {
                0
            };
            score += 10 + run * 5 + if boundary { 8 } else { 0 };
            prev_match = Some(i);
            qi += 1;
        }
    }
    (qi == query.len()).then(|| {
        // Prefer shorter texts for equal matches.
        score - i64::try_from(chars.len()).unwrap_or(i64::MAX) / 4
    })
}

/// Palette matches for `query`, best first: what works here, matched on
/// label, keywords and name, the current screen's first.
#[must_use]
pub fn palette_items(app: &App, query: &str) -> Vec<PaletteItem> {
    let q = query.trim();
    let mut scored: Vec<(i64, PaletteItem)> = Vec::new();
    for action in Action::ALL {
        if !action.in_palette() || !action.available(app) {
            continue;
        }
        let contextual = action.contextual(app);
        let score = if q.is_empty() {
            Some(if contextual { 2_000 } else { 1_000 })
        } else {
            // The label decides; keywords and the name only catch synonyms.
            [
                fuzzy_score(q, action.label()).map(|s| s + 40),
                fuzzy_score(q, action.name()).map(|s| s + 15),
                fuzzy_score(q, action.keywords()).map(|s| s - 20),
            ]
            .into_iter()
            .flatten()
            .max()
            // A nudge only: a better label match wins across screens.
            .map(|s| s + i64::from(contextual) * 3)
        };
        if let Some(score) = score {
            scored.push((
                score,
                PaletteItem {
                    target: PaletteTarget::Command(*action),
                    label: action.label().to_owned(),
                    hint: action.scope().label().to_lowercase(),
                    key: app.keymap.key(*action),
                },
            ));
        }
    }
    // Stable: equal scores keep command order (help order).
    scored.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    scored.truncate(200);
    scored.into_iter().map(|(_, item)| item).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fuzzy_prefers_word_starts_and_runs() {
        assert!(fuzzy_score("desc", "Describe the resource").is_some());
        assert!(fuzzy_score("xyz", "Describe").is_none());
        assert!(
            fuzzy_score("ns", "Switch the namespace") > fuzzy_score("ns", "Show every key binding")
                || fuzzy_score("ns", "Show every key binding").is_none()
        );
    }
}
