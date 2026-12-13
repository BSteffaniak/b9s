//! Saved filters in the app.
//!
//! Adapted from bdag's `saved_filters.rs`. The ones saved here are kept in
//! the state file and shared by every context (or only the contexts they
//! name); the ones declared in configuration (`[filters.resources.<label>]`,
//! `filters.toml`) are read-only here. Both answer to `@label`. Also saving,
//! applying and deleting.

use b9s_config::FilterScreen;
use b9s_theme::Tone;
use bmux_tui_runtime::Update;
use serde::{Deserialize, Serialize};

use crate::msg::Msg;
use crate::state::{App, Screen};

/// A filter saved from the app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredFilter {
    /// Which filter it is for.
    pub screen: FilterScreen,
    /// Its label.
    pub label: String,
    /// The filter text.
    pub filter: String,
    /// What it is for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Only in these kubeconfig contexts (empty: all).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contexts: Vec<String>,
}

impl StoredFilter {
    /// Whether it applies in `context`.
    #[must_use]
    pub fn applies_to(&self, context: &str) -> bool {
        self.contexts.is_empty() || self.contexts.iter().any(|c| c == context)
    }
}

/// Where a saved filter comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// Saved from the app.
    Saved,
    /// Declared in configuration (read-only here).
    Declared,
}

/// A saved filter, from either place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Favorite {
    /// Its label.
    pub label: String,
    /// The filter text.
    pub filter: String,
    /// What it is for.
    pub description: Option<String>,
    /// Only in these contexts (empty: all).
    pub contexts: Vec<String>,
    /// Where it comes from.
    pub origin: Origin,
}

/// The saved-filter screen of a tab.
#[must_use]
pub const fn filter_screen(tab: Screen) -> Option<FilterScreen> {
    match tab {
        Screen::Resources => Some(FilterScreen::Resources),
        Screen::Events => Some(FilterScreen::Events),
        Screen::PortForwards | Screen::Overview => None,
    }
}

/// The tab of a saved-filter screen.
#[must_use]
pub const fn screen_tab(screen: FilterScreen) -> Screen {
    match screen {
        FilterScreen::Resources => Screen::Resources,
        FilterScreen::Events => Screen::Events,
    }
}

/// The saved filters for `screen` in `context` (`None`: in any context).
///
/// Declared ones come first (alphabetical), then the ones saved from the app
/// (in the order saved). A declared label hides a saved one with the same
/// label.
#[must_use]
pub fn favorites_of(
    config: &b9s_config::Config,
    saved: &[StoredFilter],
    context: Option<&str>,
    screen: FilterScreen,
) -> Vec<Favorite> {
    let declared = config.filters.of(screen);
    let mut out: Vec<Favorite> = declared
        .iter()
        .filter(|(_, f)| context.is_none_or(|c| f.applies_to(c)))
        .map(|(label, f)| Favorite {
            label: label.clone(),
            filter: f.filter.clone(),
            description: f.description.clone(),
            contexts: f.contexts.clone(),
            origin: Origin::Declared,
        })
        .collect();
    out.extend(
        saved
            .iter()
            .filter(|s| {
                s.screen == screen
                    && !declared.contains_key(&s.label)
                    && context.is_none_or(|c| s.applies_to(c))
            })
            .map(|s| Favorite {
                label: s.label.clone(),
                filter: s.filter.clone(),
                description: s.description.clone(),
                contexts: s.contexts.clone(),
                origin: Origin::Saved,
            }),
    );
    out
}

/// The filters saved from the app, read from the state file.
#[must_use]
pub fn read_saved() -> Vec<StoredFilter> {
    b9s_config::state_dir().map_or_else(Vec::new, |dir| {
        crate::session::read(&dir.join("state.toml")).filters
    })
}

impl App {
    /// The saved filters for `screen` in this context (see
    /// [`favorites_of`]).
    #[must_use]
    pub fn favorites(&self, screen: FilterScreen) -> Vec<Favorite> {
        favorites_of(
            &self.config,
            &self.saved_filters,
            Some(self.context_label()),
            screen,
        )
    }

    /// The saved filter labelled `label`.
    #[must_use]
    pub fn favorite(&self, screen: FilterScreen, label: &str) -> Option<Favorite> {
        self.favorites(screen)
            .into_iter()
            .find(|f| f.label == label)
    }

    /// The saved filter whose text is exactly `text`.
    #[must_use]
    pub fn favorite_matching(&self, screen: FilterScreen, text: &str) -> Option<Favorite> {
        let text = text.trim();
        if text.is_empty() {
            return None;
        }
        self.favorites(screen)
            .into_iter()
            .find(|f| f.filter.trim() == text)
    }

    /// The filter field of a saved-filter screen.
    pub(crate) const fn screen_filter(&self, screen: FilterScreen) -> &crate::field::TextField {
        match screen {
            FilterScreen::Resources => &self.resources.list.filter,
            FilterScreen::Events => &self.events.list.filter,
        }
    }

    /// Save the current screen's filter: the editor, for the saved filter
    /// it already is or a new one.
    pub(crate) fn prompt_save_filter(&mut self) -> Update<Msg> {
        let Some(screen) = filter_screen(self.tab) else {
            return Update::none();
        };
        let filter = self.screen_filter(screen).value().to_owned();
        if filter.trim().is_empty() {
            self.toast(Tone::Info, "Type a filter first, then save it");
            return Update::redraw();
        }
        self.stop_editing();
        let existing = self
            .favorite_matching(screen, &filter)
            .filter(|f| f.origin == Origin::Saved);
        self.open_editor(screen, existing.as_ref(), false)
    }

    /// Forget a filter saved here.
    pub(crate) fn delete_filter(&mut self, screen: FilterScreen, label: &str) -> Update<Msg> {
        let before = self.saved_filters.len();
        self.saved_filters
            .retain(|s| !(s.screen == screen && s.label == label));
        if self.saved_filters.len() != before {
            self.store_saved_filters();
            self.toast(Tone::Info, format!("Deleted ★ {label}"));
        }
        self.refresh_filter_help();
        Update::redraw()
    }

    /// Use a saved filter: its screen, its text.
    pub(crate) fn apply_favorite(&mut self, screen: FilterScreen, label: &str) -> Update<Msg> {
        let Some(favorite) = self.favorite(screen, label) else {
            return Update::none();
        };
        self.modal = None;
        let tab = screen_tab(screen);
        let update = if self.tab == tab {
            Update::redraw()
        } else {
            self.open_target(crate::state::Target::Screen(tab))
        };
        self.stop_editing();
        self.list_mut().filter.set(&favorite.filter);
        update.merge(self.after_filter_change(false))
    }

    /// Write the filters saved here to the state file.
    pub(crate) fn store_saved_filters(&self) {
        if let Some(path) = &self.panes.state_file {
            let filters = self.saved_filters.clone();
            crate::session::update(path, |file| file.filters = filters);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stored(screen: FilterScreen, label: &str, filter: &str, contexts: &[&str]) -> StoredFilter {
        StoredFilter {
            screen,
            label: label.to_owned(),
            filter: filter.to_owned(),
            description: None,
            contexts: contexts.iter().map(|c| (*c).to_owned()).collect(),
        }
    }

    #[test]
    fn declared_filters_come_first_and_hide_saved_ones_with_their_label() {
        let mut config = b9s_config::Config::default();
        config.filters.resources.insert(
            "crashing".to_owned(),
            b9s_config::SavedFilter {
                filter: "status:crashloop".to_owned(),
                ..b9s_config::SavedFilter::default()
            },
        );
        let saved = vec![
            stored(FilterScreen::Resources, "web", "name:web-*", &[]),
            stored(FilterScreen::Resources, "crashing", "status:x", &[]),
            stored(
                FilterScreen::Resources,
                "staging only",
                "ns:shop",
                &["staging"],
            ),
            stored(FilterScreen::Events, "warnings", "type:warning", &[]),
        ];
        let labels = |context| {
            favorites_of(&config, &saved, context, FilterScreen::Resources)
                .into_iter()
                .map(|f| (f.label, f.origin))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            labels(Some("prod")),
            vec![
                ("crashing".to_owned(), Origin::Declared),
                ("web".to_owned(), Origin::Saved),
            ]
        );
        assert_eq!(labels(Some("staging")).len(), 3);
        assert_eq!(labels(None).len(), 3);
    }

    #[test]
    fn the_state_file_keeps_saved_filters() {
        let dir = b9s_test_support::TempDir::new();
        let path = dir.path().join("state.toml");
        let filter = stored(
            FilterScreen::Events,
            "warnings",
            "type:warning",
            &["staging"],
        );
        crate::session::update(&path, |f| f.filters = vec![filter.clone()]);
        crate::session::update(&path, |f| f.tip_shown = true);
        assert_eq!(crate::session::read(&path).filters, vec![filter]);
    }
}
