//! The command palette's view of the keymap: which actions it offers now,
//! and running one.
//!
//! Adapted from bdag's `commands.rs`. The palette is k9s's command bar and
//! bdag's palette in one: it lists every discovered kind (by plural, short
//! name, kind or alias: `po`, `deploy`), the actions marked for it
//! ([`Action::in_palette`]) that work in the current state
//! ([`Action::available`] mirrors each handler's conditions) with whatever
//! key is bound to them, and after `ctx ` the contexts, after `ns ` the
//! namespaces.

use bmux_tui_runtime::Update;

use crate::keymap::{Action, Scope};
use crate::msg::Msg;
use crate::state::{App, Focus, PaletteItem, PaletteTarget, Screen};
use crate::streams::StreamTarget;

impl Action {
    /// Whether the action does something right now.
    #[must_use]
    #[allow(clippy::too_many_lines)] // one table for every action
    pub fn available(self, app: &App) -> bool {
        if let Some(available) = self.stream_available(app) {
            return available;
        }
        if let Some(available) = self.write_available(app) {
            return available;
        }
        let resources = app.tab == Screen::Resources;
        let graph = app.graph_active();
        let laid_out = graph && app.resources.graph.layout.is_some();
        let on_node = laid_out && app.graph_selected().is_some();
        let frames = app.panes.frames();
        let panes = frames.len() > 1
            || frames
                .iter()
                .any(|f| f.shape != bmux_tui_components::panel_chrome::PanelShape::Normal);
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
            | Self::PaneReset
            | Self::Hotkey(_) => true,
            Self::Copy => app.copy_text().is_some(),
            Self::AllNamespaces => app.namespace.is_some(),
            Self::HistoryBack => !app.back.is_empty(),
            Self::HistoryForward => !app.forward.is_empty(),
            Self::TabResources => app.tab != Screen::Resources,
            Self::TabEvents => app.tab != Screen::Events,
            Self::TabPortForwards => app.tab != Screen::PortForwards,
            Self::TabOverview => app.tab != Screen::Overview,
            Self::ProblemOpen | Self::ProblemGraph => app.problem_selected(),
            Self::CommandOutput => !app.command_runs.is_empty(),
            Self::WhoCan | Self::WhatCan => {
                app.cluster.live() && crate::rbac_ui::feed_kinds(&app.cluster.resources).len() == 4
            }
            Self::CanI => app.cluster.live(),
            Self::Assistant => !matches!(app.assistant.status, crate::assistant::Status::Off(_)),
            Self::Apply => app.cluster.live() && !app.read_only(),
            Self::SignIn => app.sign_in_available(),
            Self::HelmHistory | Self::HelmValues | Self::HelmManifest | Self::HelmDiff => {
                resources && app.release_target().is_some()
            }
            Self::HelmComputedValues | Self::HelmDiffValues | Self::HelmDiffRevision => {
                resources && app.release_target().is_some() && app.release_detail().is_some()
            }
            Self::HelmUninstall | Self::HelmRollback => {
                resources
                    && app.cluster.live()
                    && !app.read_only()
                    && app.release_target().is_some()
            }
            Self::ArgoSummary | Self::ArgoResources | Self::ArgoHistory => {
                resources
                    && app
                        .detail_target()
                        .and_then(|t| App::argo_tabs(&t.resource))
                        .is_some_and(|tabs| tabs.iter().any(|t| t.action() == self))
            }
            Self::RolloutSteps | Self::RolloutAnalysis => {
                resources && app.argo_scope() == Some(Scope::Rollouts)
            }
            Self::ArgoSync
            | Self::ArgoRefresh
            | Self::ArgoRollback
            | Self::ArgoAutoSync
            | Self::ArgoSelfHeal
            | Self::ArgoAutoPrune
            | Self::ArgoTerminate => {
                resources
                    && app.cluster.live()
                    && !app.read_only()
                    && app.argo_kind().as_deref() == Some(b9s_kube::models::argo::APPLICATION)
            }
            Self::RolloutPromote
            | Self::RolloutPromoteFull
            | Self::RolloutAbort
            | Self::RolloutRetry
            | Self::RolloutPause
            | Self::RolloutResume
            | Self::RolloutUndo => {
                resources
                    && app.cluster.live()
                    && !app.read_only()
                    && app.argo_scope() == Some(Scope::Rollouts)
            }
            Self::User(_) => app.user_command_available(self),
            Self::ToggleGraph | Self::Describe | Self::Yaml | Self::ObjectEvents => resources,
            Self::SortNext | Self::SortReverse | Self::ToggleWide => {
                resources && !graph && app.resources.table.is_some()
            }
            Self::MarkToggle | Self::MarkRange if graph => on_node,
            Self::ShowMarked if graph => {
                app.resources.graph.only_marked || !app.resources.graph.marked.is_empty()
            }
            Self::MarkToggle | Self::MarkRange => resources && app.selected_row().is_some(),
            Self::ShowMarked => {
                resources && (app.resources.only_marked || !app.resources.marks.is_empty())
            }
            Self::PanLeft
            | Self::PanRight
            | Self::PanUp
            | Self::PanDown
            | Self::ZoomIn
            | Self::ZoomOut
            | Self::GraphFit
            | Self::GraphFocus
            | Self::GraphTrace
            | Self::GraphFoldAll
            | Self::GraphLeft
            | Self::GraphRight
            | Self::GraphUp
            | Self::GraphDown => laid_out,
            Self::GraphLineage
            | Self::GraphDetails
            | Self::GraphFold
            | Self::GraphFoldNamespace => on_node,
            Self::FindNode => graph && !app.resources.graph.members.is_empty(),
            Self::GraphEdgesOwns
            | Self::GraphEdgesSelects
            | Self::GraphEdgesRoutes
            | Self::GraphEdgesUses
            | Self::GraphNodes => graph,
            Self::SaveFilter => crate::saved_filters::filter_screen(app.tab)
                .is_some_and(|s| !app.screen_filter(s).is_empty()),
            Self::SavedFilters => crate::saved_filters::filter_screen(app.tab).is_some(),
            Self::PaneMaximize
            | Self::PaneMinimize
            | Self::PaneWider
            | Self::PaneNarrower
            | Self::PaneTaller
            | Self::PaneShorter
            | Self::PaneLeft
            | Self::PaneRight
            | Self::PaneUp
            | Self::PaneDown => panes,
            Self::PaneNextTab => app
                .focused_pane()
                .and_then(|pane| {
                    app.panes
                        .current()
                        .borrow()
                        .arrangement()?
                        .panel(&pane)
                        .cloned()
                })
                .is_some_and(|placed| placed.tabs.len() > 1),
            Self::PaneClose => app
                .focused_pane()
                .is_some_and(crate::panes::PaneId::closable),

            // Movement, menus and editing are not palette commands.
            _ => false,
        }
    }

    /// Whether a write (or revealing a Secret) does something right now
    /// (`None`: not one of those). Writes are hidden when read-only; their
    /// keys still say why.
    fn write_available(self, app: &App) -> Option<bool> {
        let connected = app.cluster.live() && app.tab == Screen::Resources;
        // Cheap first: a table of another kind has nothing they act on.
        if let Some(r) = app
            .resources
            .resource
            .as_ref()
            .filter(|r| !app.graph_active() && !crate::workloads::is_workloads(r))
        {
            let other = match self {
                Self::SuspendCronJob | Self::ResumeCronJob => {
                    !crate::writes::is(r, "batch", "CronJob")
                }
                Self::UsedBy => !b9s_graph::used_by::applies(&r.group, &r.kind),
                _ => false,
            };
            if other {
                return Some(false);
            }
        }
        match self {
            Self::UsedBy => {
                return Some(
                    connected
                        && app.write_targets().iter().any(|t| {
                            b9s_graph::used_by::applies(&t.resource.group, &t.resource.kind)
                        }),
                );
            }
            Self::RevealSecret => {
                return Some(
                    connected
                        && app
                            .detail_target()
                            .is_some_and(|t| crate::writes::is(&t.resource, "", "Secret")),
                );
            }
            Self::Delete
            | Self::Kill
            | Self::Edit
            | Self::Scale
            | Self::RolloutRestart
            | Self::SetImage
            | Self::Label
            | Self::Annotate
            | Self::TriggerCronJob
            | Self::SuspendCronJob
            | Self::ResumeCronJob
            | Self::Cordon
            | Self::Uncordon
            | Self::Drain
            | Self::Evict => {}
            _ => return None,
        }
        if !connected || app.read_only() {
            return Some(false);
        }
        let targets = app.write_targets();
        let applies = |t: &crate::writes::Target| crate::write_ui::applies(self, t);
        Some(if self == Self::Edit {
            targets.len() == 1 && targets.iter().all(applies)
        } else {
            targets.iter().any(applies)
        })
    }

    /// Whether a logs, shell or port-forward action does something right
    /// now (`None`: not one of those).
    fn stream_available(self, app: &App) -> Option<bool> {
        let connected = app.cluster.live();
        let streams = matches!(
            self,
            Self::Logs | Self::Shell | Self::Attach | Self::PortForward
        );
        let targets = if streams {
            app.stream_targets()
        } else {
            Vec::new()
        };
        Some(match self {
            Self::Logs => {
                connected
                    && targets
                        .iter()
                        .any(|t| crate::streams::has_pods(&t.resource))
            }
            Self::Shell => {
                connected
                    && !app.read_only()
                    && (targets.iter().any(StreamTarget::is_pod)
                        || app.selected_k8s_node().is_some())
            }
            Self::Attach => {
                connected && !app.read_only() && targets.iter().any(StreamTarget::is_pod)
            }
            Self::PortForward => {
                connected
                    && targets
                        .iter()
                        .any(|t| crate::streams::forward_kind(&t.resource).is_some())
            }
            Self::LogsFollow
            | Self::LogsWrap
            | Self::LogsRaw
            | Self::LogsExpand
            | Self::LogsNextProblem
            | Self::LogsPreviousProblem
            | Self::LogsTimestamps
            | Self::LogsPrevious
            | Self::LogsSince
            | Self::LogsClear
            | Self::LogsSave
            | Self::LogsSaveAs
            | Self::LogsCopy
            | Self::LogsPopOut => app.focused_logs().is_some(),
            Self::LogsContainer => app
                .focused_logs()
                .is_some_and(|l| l.container_names().len() > 1),
            Self::LogsScrollLeft | Self::LogsScrollRight => app
                .focused_logs()
                .is_some_and(|l| l.wrap == b9s_config::WrapMode::Off),
            Self::LogsNextMatch | Self::LogsPreviousMatch => {
                app.focused_logs().is_some_and(|l| !l.query.is_empty())
            }
            Self::LogsOnlyMatching => app
                .focused_logs()
                .is_some_and(|l| l.only_matching || !l.query.is_empty()),
            Self::ShellRelease => app.keys_focus() == Focus::Shell,
            Self::ShellPopOut => app.focused_session().is_some(),
            Self::ShellScroll => {
                app.keys_focus() == Focus::Shell && app.focused_session().is_some()
            }
            Self::ShellScrollSearch => app.shell_scrolling(),
            Self::ShellScrollNext | Self::ShellScrollPrevious => {
                app.shell_scrolling()
                    && app
                        .focused_session()
                        .and_then(|i| app.shell.as_ref()?.sessions.get(i)?.scrollback.as_ref())
                        .is_some_and(|s| !s.matches.is_empty())
            }
            Self::ShellNextSession | Self::ShellPreviousSession => app.focused_sessions().len() > 1,
            Self::ForwardStop | Self::ForwardRestart | Self::ForwardCopyUrl | Self::ForwardOpen => {
                app.has_selected_forward()
            }
            _ => return None,
        })
    }

    /// Whether the action belongs to what is on screen (ranked first).
    #[must_use]
    pub fn contextual(self, app: &App) -> bool {
        match self.scope() {
            Scope::Resources => app.tab == Screen::Resources,
            Scope::Graph => app.graph_active(),
            Scope::Logs => app.keys_focus() == Focus::Logs,
            Scope::Shell => app.keys_focus() == Focus::Shell,
            Scope::ShellScroll => app.shell_scrolling(),
            Scope::PortForwards => app.tab == Screen::PortForwards,
            Scope::Overview => app.tab == Screen::Overview,
            Scope::ArgoCd | Scope::Rollouts => {
                app.tab == Screen::Resources && app.argo_scope() == Some(self.scope())
            }
            _ => false,
        }
    }
}

impl App {
    /// The keymap scope that describes what is on screen (where help opens).
    #[must_use]
    pub fn help_scope(&self) -> Scope {
        if self.assistant_typing() {
            return Scope::Assistant;
        }
        match self.tab {
            Screen::Resources if self.keys_focus() == Focus::Logs => Scope::Logs,
            _ if self.shell_scrolling() => Scope::ShellScroll,
            _ if self.keys_focus() == Focus::Shell => Scope::Shell,
            Screen::Resources if self.graph_active() => Scope::Graph,
            Screen::Resources => self.argo_scope().unwrap_or(Scope::Resources),
            Screen::PortForwards => Scope::PortForwards,
            Screen::Overview => Scope::Overview,
            Screen::Events => Scope::Global,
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
    // Without allocating: the filter runs this for every row.
    let mut query = query
        .chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| c.to_ascii_lowercase())
        .peekable();
    if query.peek().is_none() {
        return Some(0);
    }
    let mut score = 0i64;
    let mut run = 0i64;
    let mut prev_match: Option<usize> = None;
    let mut prev: Option<char> = None;
    let mut len = 0usize;
    for (i, c) in text.chars().map(|c| c.to_ascii_lowercase()).enumerate() {
        len = i + 1;
        if query.peek() == Some(&c) {
            let boundary = prev.is_none_or(|p| matches!(p, '/' | '_' | '-' | '.' | ' '));
            run = if prev_match == Some(i.wrapping_sub(1)) {
                run + 1
            } else {
                0
            };
            score += 10 + run * 5 + if boundary { 8 } else { 0 };
            prev_match = Some(i);
            query.next();
        }
        prev = Some(c);
    }
    query.peek().is_none().then(|| {
        // Prefer shorter texts for equal matches.
        score - i64::try_from(len).unwrap_or(i64::MAX) / 4
    })
}

/// The palette's mode: `ctx …` picks a context, `ns …` a namespace.
fn picker(query: &str) -> Option<(bool, &str)> {
    let trimmed = query.trim_start();
    let (word, rest) = trimmed.split_once(' ').unwrap_or((trimmed, ""));
    match word.to_ascii_lowercase().as_str() {
        "ctx" | "context" | "contexts" => Some((true, rest.trim())),
        "ns" if query.contains(' ') || trimmed == "ns" => Some((false, rest.trim())),
        _ => None,
    }
}

/// Contexts (`true`) or namespaces matching `rest`, best first.
fn picker_items(app: &App, contexts: bool, rest: &str) -> Vec<PaletteItem> {
    let mut scored: Vec<(i64, PaletteItem)> = Vec::new();
    if contexts {
        for (i, name) in app.cluster.contexts.iter().enumerate() {
            let Some(score) = fuzzy_score(rest, name) else {
                continue;
            };
            let settings = app.config.context_settings(name);
            let mut hint = "context".to_owned();
            if app.context_name.as_deref() == Some(name.as_str()) {
                hint.push_str(" · current");
            }
            if settings.protected {
                hint.push_str(" · protected");
            }
            let order = if rest.is_empty() {
                -i64::try_from(i).unwrap_or(0)
            } else {
                score
            };
            scored.push((
                order,
                PaletteItem {
                    target: PaletteTarget::Context(name.clone()),
                    label: name.clone(),
                    hint,
                    key: None,
                },
            ));
        }
    } else {
        for (i, ns) in app.sidebar_items().into_iter().enumerate() {
            let label = ns.clone().unwrap_or_else(|| "all namespaces".to_owned());
            let Some(score) = fuzzy_score(rest, &label) else {
                continue;
            };
            let hint = if ns == app.namespace {
                "namespace · current"
            } else {
                "namespace"
            };
            let order = if rest.is_empty() {
                -i64::try_from(i).unwrap_or(0)
            } else {
                score
            };
            scored.push((
                order,
                PaletteItem {
                    target: PaletteTarget::Namespace(ns),
                    label,
                    hint: hint.to_owned(),
                    key: None,
                },
            ));
        }
    }
    scored.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    scored.into_iter().map(|(_, item)| item).collect()
}

/// Palette commands with their own `:` names, as k9s has them.
pub const COMMAND_ALIASES: [(&str, Action); 2] =
    [("dumps", Action::SavedFiles), ("sd", Action::SavedFiles)];

/// The command `name` is a short name of (`dumps`, `sd`).
#[must_use]
pub fn command_alias(name: &str) -> Option<Action> {
    COMMAND_ALIASES
        .iter()
        .find(|(alias, _)| alias.eq_ignore_ascii_case(name.trim()))
        .map(|(_, action)| *action)
}

/// Discovered kinds matching `q`: an exact plural, singular, kind, short
/// name or alias first.
fn kind_items(app: &App, q: &str) -> Vec<(i64, PaletteItem)> {
    let exact = (!q.is_empty())
        .then(|| app.cluster.find(q, &app.config.aliases))
        .flatten();
    let mut out = Vec::new();
    for resource in &app.cluster.resources {
        if !resource.supports("list") {
            continue;
        }
        let name = app.kind_name(resource);
        let score = if exact == Some(resource) {
            Some(5_000)
        } else if q.is_empty() {
            Some(500)
        } else {
            [
                fuzzy_score(q, &name).map(|s| s + 30),
                resource
                    .short_names
                    .iter()
                    .filter_map(|n| fuzzy_score(q, n))
                    .max()
                    .map(|s| s + 20),
                fuzzy_score(q, &resource.kind),
            ]
            .into_iter()
            .flatten()
            .max()
        };
        let Some(score) = score else {
            continue;
        };
        let mut hint = resource.kind.clone();
        if !resource.short_names.is_empty() {
            hint.push_str(" · ");
            hint.push_str(&resource.short_names.join(" "));
        }
        if !resource.group.is_empty() {
            hint.push_str(" · ");
            hint.push_str(&resource.group);
        }
        out.push((
            score,
            PaletteItem {
                target: PaletteTarget::Kind(name.clone()),
                label: name,
                hint,
                key: None,
            },
        ));
    }
    // Core kinds first when nothing is typed, then by name.
    out.sort_by(|a, b| {
        b.0.cmp(&a.0).then_with(|| {
            let core = |i: &PaletteItem| !i.hint.contains('.');
            core(&b.1).cmp(&core(&a.1)).then(a.1.label.cmp(&b.1.label))
        })
    });
    out
}

/// Palette matches for `query`, best first: what works here, matched on
/// label, keywords and name, the current screen's first; the discovered
/// kinds; or, after `ctx ` / `ns `, contexts or namespaces.
#[must_use]
#[allow(clippy::too_many_lines)] // every kind of entry, ranked together
pub fn palette_items(app: &App, query: &str) -> Vec<PaletteItem> {
    if let Some((contexts, rest)) = picker(query) {
        return picker_items(app, contexts, rest);
    }
    // `apply <path>`: apply manifests (previewed and confirmed first).
    if let Some(path) = query
        .trim_start()
        .strip_prefix("apply ")
        .map(str::trim)
        .filter(|_| Action::Apply.available(app))
    {
        return vec![PaletteItem {
            target: PaletteTarget::Apply(path.to_owned()),
            label: if path.is_empty() {
                "apply <file or directory>".to_owned()
            } else {
                format!("Apply {path}")
            },
            hint: "server-side apply as b9s · dry run first · kustomize not supported".to_owned(),
            key: None,
        }];
    }
    let q = query.trim();
    let mut scored: Vec<(i64, PaletteItem)> = kind_items(app, q);
    // A command's own short names (`:dumps`, `:sd`) go straight to it.
    if let Some(action) = command_alias(q) {
        scored.push((
            6_000,
            PaletteItem {
                target: PaletteTarget::Command(action),
                label: action.label().to_owned(),
                hint: format!(":{q}"),
                key: app.keymap.key(action),
            },
        ));
    }
    // Saved filters, of either screen.
    for screen in [
        b9s_config::FilterScreen::Resources,
        b9s_config::FilterScreen::Events,
    ] {
        for favorite in app.favorites(screen) {
            let score = if q.is_empty() {
                Some(600)
            } else {
                [
                    fuzzy_score(q, &favorite.label).map(|s| s + 30),
                    fuzzy_score(q, &format!("filter {}", favorite.label)),
                ]
                .into_iter()
                .flatten()
                .max()
            };
            if let Some(score) = score {
                scored.push((
                    score,
                    PaletteItem {
                        target: PaletteTarget::Favorite {
                            screen,
                            label: favorite.label.clone(),
                        },
                        label: format!("★ {}", favorite.label),
                        hint: format!("{} filter", screen.name()),
                        key: None,
                    },
                ));
            }
        }
    }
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
    // Your hotkeys, by description, name and command.
    for hotkey in app.keymap.hotkeys() {
        let score = if q.is_empty() {
            Some(1_800)
        } else {
            [
                fuzzy_score(q, &hotkey.description).map(|s| s + 40),
                fuzzy_score(q, &hotkey.name).map(|s| s + 30),
                fuzzy_score(q, &hotkey.command).map(|s| s + 20),
                fuzzy_score(q, "hotkey").map(|s| s - 20),
            ]
            .into_iter()
            .flatten()
            .max()
        };
        if let Some(score) = score {
            scored.push((
                score,
                PaletteItem {
                    target: PaletteTarget::Command(hotkey.action),
                    label: hotkey.description.clone(),
                    hint: format!("your hotkey · {}", hotkey.name),
                    key: app.keymap.key(hotkey.action),
                },
            ));
        }
    }
    // Your commands that apply here, by description and name.
    for action in app.user_commands_here() {
        let Some(user) = app.keymap.user(action) else {
            continue;
        };
        let score = if q.is_empty() {
            Some(1_900)
        } else {
            [
                fuzzy_score(q, &user.description).map(|s| s + 40),
                fuzzy_score(q, &user.name).map(|s| s + 30),
                fuzzy_score(q, "command plugin").map(|s| s - 20),
            ]
            .into_iter()
            .flatten()
            .max()
        };
        if let Some(score) = score {
            scored.push((
                score,
                PaletteItem {
                    target: PaletteTarget::Command(action),
                    label: user.description.clone(),
                    hint: format!("your command · {}", user.name),
                    key: app.keymap.key(action),
                },
            ));
        }
    }
    // Stable: equal scores keep command order (help order), kinds after.
    scored.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    scored.truncate(400);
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
