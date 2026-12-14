//! The screens' panes: each pane's title and frame, then its content (the
//! namespace sidebar, the resource table, the detail, the events), or an
//! empty or error state saying why there is nothing to show.

use b9s_theme::Tone;
use bmux_tui::geometry::Rect;
use bmux_tui::paint::PaintCx;
use bmux_tui::style::Modifier;
use bmux_tui::text::{Line, Span};
use bmux_tui_components::empty_state::{EmptyStateComponent, EmptyStatePolicy, EmptyStateStyles};

use super::{pane_region, panel_bg};
use crate::cluster::Reach;
use crate::keymap::Action;
use crate::panes::{PaneFrame, PaneId};
use crate::source::FeedStatus;
use crate::state::App;
use crate::ui;

/// How long ago `at` was, for titles (`3s ago`).
pub fn ago(at: b9s_kube::models::Timestamp, now: b9s_kube::models::Timestamp) -> String {
    format!("{} ago", at.age_at(now))
}

/// The feed's trouble, for titles.
pub const fn feed_note(status: Option<&FeedStatus>) -> Option<&'static str> {
    match status {
        Some(FeedStatus::Reconnecting(_)) => Some("⟳ reconnecting"),
        Some(FeedStatus::Failed(_)) => Some("✗ failing"),
        _ => None,
    }
}

/// The pane's title.
fn title(app: &App, pane: PaneId) -> String {
    match pane {
        PaneId::Resources if app.graph_active() => super::graph::title(app),
        PaneId::Resources => {
            let kind = app
                .resources
                .resource
                .as_ref()
                .map_or(app.resources.kind.as_str(), |r| r.plural.as_str());
            let mut parts = vec![format!("◇ {kind}")];
            if let Some(of) = &app.resources.containers {
                parts[0] = format!("◇ containers of pod {}/{}", of.namespace, of.pod);
            } else if app.resources.resource.as_ref().is_none_or(|r| r.namespaced) {
                parts.push(app.namespace_label().to_owned());
            }
            if let Some(table) = &app.resources.table {
                let shown = app.resources.visible.len();
                let total = table.rows.len();
                parts.push(if shown == total {
                    total.to_string()
                } else {
                    format!("{shown} of {total}")
                });
            }
            if !app.resources.marks.is_empty() {
                parts.push(format!("✓ {} marked", app.resources.marks.len()));
            }
            if app.resources.only_marked {
                parts.push("only marked".to_owned());
            }
            parts.extend(app.resources.fetched.map(|t| ago(t, app.now())));
            parts.extend(feed_note(app.resources.status.as_ref()).map(str::to_owned));
            parts.join(" · ")
        }
        PaneId::Events => {
            let mut parts = vec!["▤ Events".to_owned(), app.namespace_label().to_owned()];
            if app.events.fetched.is_some() {
                let shown = app.events.visible.len();
                let total = app.events.items.len();
                parts.push(if shown == total {
                    total.to_string()
                } else {
                    format!("{shown} of {total}")
                });
            }
            parts.extend(app.events.fetched.map(|t| ago(t, app.now())));
            parts.extend(feed_note(app.events.status.as_ref()).map(str::to_owned));
            parts.join(" · ")
        }
        PaneId::Namespaces if !app.namespaces.is_empty() => {
            format!("▦ Namespaces · {}", app.namespaces.len())
        }
        PaneId::ResourceDetail => detail_title(app),
        PaneId::Logs => super::logs::title(app),
        PaneId::Shell => super::shell::title(app),
        PaneId::PortForwards => super::forwards::title(app),
        PaneId::Cluster => super::overview::cluster_title(app),
        PaneId::Problems => super::overview::problems_title(app),
        PaneId::Assistant => "✦ Assistant".to_owned(),
        other => other.name().to_owned(),
    }
}

/// The detail's title: the object, and on the Logs or Shell tab how its
/// stream or session is.
fn detail_title(app: &App) -> String {
    let Some(target) = app.detail_target() else {
        return "≡ Detail".to_owned();
    };
    let mut parts = vec![format!("≡ {}", target.title)];
    match app.detail_tab() {
        crate::state::DetailTab::Logs => {
            parts.extend(app.logs.as_ref().map_or_default(super::logs::summary));
        }
        crate::state::DetailTab::Shell => {
            if let Some((session, plan)) = app
                .tab_session()
                .and_then(|i| app.shell.as_ref()?.sessions.get(i))
                .and_then(|s| Some((s, s.plan()?)))
            {
                let mut what = plan.kind.verb().to_owned();
                if let Some(container) = &plan.container {
                    what = format!("{what} {container}");
                }
                parts.push(what);
                parts.push(super::shell::state(session).to_owned());
            }
        }
        _ => {}
    }
    parts.join(" · ")
}

/// Paint one pane.
pub fn pane(app: &mut App, cx: &mut PaintCx<'_, '_>, frame: PaneFrame) {
    if frame.id == PaneId::Assistant {
        return super::assistant::render(app, cx, frame.rect);
    }
    let theme = app.theme;
    let bg = panel_bg(&theme);
    let focused = app.focused_pane() == Some(frame.id);
    let title_style = if focused {
        theme.title().bg(bg)
    } else {
        theme.muted().bg(bg).add_modifier(Modifier::BOLD)
    };
    let text = ui::ellipsize(
        &title(app, frame.id),
        usize::from(frame.rect.width.saturating_sub(6)),
    );
    let title = Line::from_spans(vec![Span::styled(text, title_style)]);
    let inner = ui::panel(cx, frame.rect, &theme, Some(&title), focused, bg);
    pane_region(app, frame.id.focus(), frame.rect);
    let rows = usize::from(inner.height);
    match frame.id {
        PaneId::Namespaces => app.sidebar_rows = rows.max(1),
        PaneId::Resources | PaneId::Events | PaneId::PortForwards => {
            app.viewport_rows = rows.saturating_sub(1).max(1);
        }
        PaneId::Problems => app.viewport_rows = rows.max(1),
        PaneId::ResourceDetail
        | PaneId::EventDetail
        | PaneId::Logs
        | PaneId::Shell
        | PaneId::Cluster
        | PaneId::Assistant => {}
    }
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    if let Some(blocked) = blocked(app, frame.id) {
        return blocked.paint(app, cx, inner, frame.id);
    }
    match frame.id {
        PaneId::Namespaces => super::table::sidebar(app, cx, inner, focused),
        PaneId::Resources if app.graph_active() => super::graph::render(app, cx, inner, focused),
        PaneId::Resources => super::table::resources(app, cx, inner, focused),
        PaneId::ResourceDetail => super::detail::resource(app, cx, inner, focused),
        PaneId::Events => super::events::list(app, cx, inner, focused),
        PaneId::EventDetail => super::detail::event(app, cx, inner),
        PaneId::PortForwards if app.forwards.items.is_empty() => {
            let key = app
                .keymap
                .key(Action::PortForward)
                .map_or_default(|k| format!(" ({k})"));
            Notice::plain(
                "⇄",
                "No port-forwards",
                &format!(
                    "Forward to a pod, a service or a workload from Resources{key}; they are listed here"
                ),
            )
            .paint(app, cx, inner, frame.id);
        }
        PaneId::PortForwards => super::forwards::list(app, cx, inner, focused),
        PaneId::Logs => {
            super::logs::render(app, cx, inner, focused, crate::logs::LogsSlot::Popped);
        }
        PaneId::Shell => {
            let list = app.popped_sessions();
            if let Some(shown) = app.popped_session() {
                super::shell::render(app, cx, inner, focused, (&list, shown));
            }
        }
        PaneId::Cluster => super::overview::cluster(app, cx, inner),
        PaneId::Problems => super::overview::problems(app, cx, inner, focused),
        PaneId::Assistant => {}
    }
}

/// What a pane shows instead of data.
pub struct Notice {
    icon: &'static str,
    heading: String,
    body: Vec<(String, Tone)>,
    actions: Vec<(Action, &'static str)>,
}

impl Notice {
    /// A heading and a muted line.
    pub fn plain(icon: &'static str, heading: &str, body: &str) -> Self {
        Self {
            icon,
            heading: heading.to_owned(),
            body: vec![(body.to_owned(), Tone::Muted)],
            actions: Vec::new(),
        }
    }

    /// An error: the message, a hint, and a retry.
    pub fn error(heading: &str, message: &str, hint: &str) -> Self {
        let mut body = vec![(message.to_owned(), Tone::Error)];
        if !hint.is_empty() {
            body.push((hint.to_owned(), Tone::Muted));
        }
        Self {
            icon: "✗",
            heading: heading.to_owned(),
            body,
            actions: vec![(Action::Refresh, "retry")],
        }
    }

    /// With a `Sign in` button first, while the context's sign-in has expired.
    fn signing_in(mut self, app: &App) -> Self {
        if app.cluster.sign_in.is_some() {
            self.actions.insert(0, (Action::SignIn, "sign in"));
        }
        self
    }

    /// Paint it centered in `area`, with its actions on the bottom row.
    pub fn paint(self, app: &App, cx: &mut PaintCx<'_, '_>, area: Rect, pane: PaneId) {
        let theme = app.theme;
        let bg = panel_bg(&theme);
        let width = usize::from(area.width.saturating_sub(4)).max(10);
        let body: Vec<Line> = self
            .body
            .iter()
            .flat_map(|(text, tone)| {
                let style = theme.tone_text(*tone).bg(bg);
                ui::wrap(text, width)
                    .into_iter()
                    .map(move |l| Line::from_spans(vec![Span::styled(l, style)]))
            })
            .collect();
        let component =
            EmptyStateComponent::new(format!("b9s.empty.{}", pane.name()), &self.heading)
                .icon(self.icon)
                .body(&body)
                .policy(EmptyStatePolicy::centered())
                .styles(EmptyStateStyles {
                    icon: if self.actions.is_empty() {
                        theme.accent().bg(bg)
                    } else {
                        theme.tone_text(Tone::Error).bg(bg)
                    },
                    title: super::strong(&theme).bg(bg),
                    body: theme.muted().bg(bg),
                    action: theme.accent().bg(bg),
                    background: theme.panel(),
                });
        let content = if self.actions.is_empty() || area.height < 4 {
            area
        } else {
            Rect::new(area.x, area.y, area.width, area.height - 1)
        };
        cx.paint_component(&component, content);
        if !self.actions.is_empty() && area.height >= 4 {
            super::chrome::action_hints(app, cx, ui::row(area, area.height - 1), &self.actions, bg);
        }
    }
}

/// Why a pane has nothing to show yet, if it does not.
fn blocked(app: &App, pane: PaneId) -> Option<Notice> {
    if matches!(pane, PaneId::PortForwards | PaneId::Logs | PaneId::Shell) {
        return None;
    }
    let context = app.context_label();
    let main = matches!(pane, PaneId::Resources | PaneId::Events | PaneId::Problems);
    match &app.cluster.reach {
        Reach::Idle => Some(if main && app.context_name.is_none() {
            Notice::plain(
                "◇",
                "No kubeconfig context",
                "Set $KUBECONFIG or ~/.kube/config, or pass --context",
            )
        } else if main {
            Notice {
                icon: "○",
                heading: format!("Not connected to {context}"),
                body: Vec::new(),
                actions: vec![(Action::Refresh, "connect")],
            }
        } else {
            Notice::plain("·", "Nothing here", "Waiting for a context")
        }),
        Reach::Connecting => Some(Notice::plain(
            ui::spinner(app.tick),
            &format!("Connecting to {context}"),
            "Asking for the server's version and its kinds",
        )),
        Reach::Error(error) if main => Some(
            Notice::error(
                &format!("Can't reach {context}"),
                &error.message,
                &error.hint,
            )
            .signing_in(app),
        ),
        Reach::Error(_) => Some(Notice::plain("·", "Not connected", "See the error beside")),
        Reach::Live => live_blocked(app, pane),
    }
}

/// Connected, but the pane's data is not there (yet).
fn live_blocked(app: &App, pane: PaneId) -> Option<Notice> {
    match pane {
        PaneId::Resources if app.graph_active() => graph_blocked(app),
        PaneId::Resources => {
            let kind = app
                .resources
                .resource
                .as_ref()
                .map_or_else(|| app.resources.kind.clone(), |r| r.plural.clone());
            if app.resources.resource.is_none() {
                return Some(Notice::plain(
                    "◇",
                    &format!("No kind `{kind}` here"),
                    "Pick one with the palette",
                ));
            }
            match (&app.resources.table, &app.resources.status) {
                (None, Some(FeedStatus::Failed(e) | FeedStatus::Reconnecting(e))) => Some(
                    Notice::error(&format!("Can't list {kind}"), e, &list_hint(e)).signing_in(app),
                ),
                (None, _) => Some(Notice::plain(
                    ui::spinner(app.tick),
                    &format!("Listing {kind}"),
                    &format!("in {}", app.namespace_label()),
                )),
                (Some(table), _) if table.rows.is_empty() => Some(Notice::plain(
                    "◇",
                    &format!("No {kind}"),
                    &format!("None in {}", app.namespace_label()),
                )),
                (Some(_), _) if app.resources.visible.is_empty() => Some(Notice::plain(
                    "◇",
                    "Nothing matches the filter",
                    "Change it, or clear it with escape",
                )),
                _ => None,
            }
        }
        PaneId::Events => match (&app.events.fetched, &app.events.status) {
            (None, Some(FeedStatus::Failed(e) | FeedStatus::Reconnecting(e))) => {
                Some(Notice::error("Can't list events", e, &list_hint(e)).signing_in(app))
            }
            (None, _) => Some(Notice::plain(
                ui::spinner(app.tick),
                "Listing events",
                &format!("in {}", app.namespace_label()),
            )),
            (Some(_), _) if app.events.items.is_empty() => Some(Notice::plain(
                "▤",
                "No events",
                &format!(
                    "None in {} (the API server keeps events for an hour by default)",
                    app.namespace_label()
                ),
            )),
            (Some(_), _) if app.events.visible.is_empty() => Some(Notice::plain(
                "▤",
                "Nothing matches the filter",
                "Change it, or clear it with escape",
            )),
            _ => None,
        },
        PaneId::Problems | PaneId::Cluster if app.overview.summary.is_none() => {
            match &app.overview.status {
                Some(FeedStatus::Failed(e) | FeedStatus::Reconnecting(e))
                    if pane == PaneId::Problems =>
                {
                    Some(Notice::error("Can't read the cluster", e, &list_hint(e)).signing_in(app))
                }
                _ if app.overview_kinds().is_empty() => Some(Notice::plain(
                    "◎",
                    "Nothing to summarize",
                    "The server lists none of the kinds the overview reads",
                )),
                _ => Some(Notice::plain(
                    ui::spinner(app.tick),
                    "Reading the cluster",
                    &format!("nodes, pods and workloads in {}", app.namespace_label()),
                )),
            }
        }
        PaneId::ResourceDetail if app.detail_target().is_none() => Some(Notice::plain(
            "≡",
            "Nothing selected",
            "Select a resource to describe it, see its YAML and its events",
        )),
        PaneId::EventDetail if app.selected_event().is_none() => Some(Notice::plain(
            "≡",
            "Nothing selected",
            "Select an event to see what it is about",
        )),
        PaneId::Namespaces if app.namespaces.is_empty() => Some(Notice::plain(
            "▦",
            "No namespaces",
            "Listing them (or not allowed to)",
        )),
        _ => None,
    }
}

/// Why the graph has nothing to show yet, if it does not.
fn graph_blocked(app: &App) -> Option<Notice> {
    let view = &app.resources.graph;
    if view.graph.is_some() {
        return None;
    }
    match &view.status {
        Some(FeedStatus::Failed(e) | FeedStatus::Reconnecting(e)) => {
            Some(Notice::error("Can't list the graph's kinds", e, &list_hint(e)).signing_in(app))
        }
        _ if app.graph_kinds().is_empty() => Some(Notice::plain(
            "◇",
            "Nothing to graph",
            "The server lists none of the kinds the graph relates",
        )),
        _ => Some(Notice::plain(
            ui::spinner(app.tick),
            "Listing what the graph relates",
            &format!("in {}", app.namespace_label()),
        )),
    }
}

/// A hint for a failed list.
fn list_hint(error: &str) -> String {
    if error.starts_with("forbidden") {
        "Your user may not list these: check its RBAC permissions".to_owned()
    } else if error.contains("; sign in again with `") {
        "The sign-in expired: sign in again, then b9s reconnects".to_owned()
    } else if error.starts_with("unauthorized") {
        "The cluster rejected the credentials: sign in again, then retry".to_owned()
    } else {
        "b9s keeps trying".to_owned()
    }
}
