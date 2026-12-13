//! The screens' panes. No cluster yet: each pane is a titled panel with an
//! empty state saying what will appear there.

use bmux_tui::geometry::Rect;
use bmux_tui::paint::PaintCx;
use bmux_tui::style::Modifier;
use bmux_tui::text::{Line, Span};
use bmux_tui_components::empty_state::{EmptyStateComponent, EmptyStatePolicy, EmptyStateStyles};

use super::{pane_region, panel_bg};
use crate::panes::{PaneFrame, PaneId};
use crate::state::App;
use crate::ui;

/// What a pane says before b9s reaches the cluster: an icon, a title and
/// the body.
const fn empty(pane: PaneId) -> (&'static str, &'static str, &'static str) {
    match pane {
        PaneId::Namespaces => (
            "▦",
            "No namespaces yet",
            "Namespaces appear once b9s connects to the cluster",
        ),
        PaneId::Resources => (
            "◇",
            "No resources yet",
            "Resources will appear here once b9s connects to the cluster",
        ),
        PaneId::ResourceDetail => (
            "≡",
            "Nothing selected",
            "Select a resource to describe it, see its YAML, events and relations",
        ),
        PaneId::Events => (
            "▤",
            "No events yet",
            "Events will appear here once b9s connects to the cluster",
        ),
        PaneId::EventDetail => (
            "≡",
            "Nothing selected",
            "Select an event to see what it is about",
        ),
        PaneId::PortForwards => (
            "⇄",
            "No port-forwards",
            "Port-forwards started from b9s will be listed here",
        ),
    }
}

/// The pane's title: its name, with the namespace on the resources table.
fn title(app: &App, pane: PaneId) -> String {
    match pane {
        PaneId::Resources => format!("◇ Resources · {}", app.namespace_label()),
        other => other.name().to_owned(),
    }
}

/// Paint one pane.
pub fn pane(app: &mut App, cx: &mut PaintCx<'_, '_>, frame: PaneFrame) {
    let theme = app.theme;
    let bg = panel_bg(&theme);
    let focused = app.focused_pane() == Some(frame.id);
    let title_style = if focused {
        theme.title().bg(bg)
    } else {
        theme.muted().bg(bg).add_modifier(Modifier::BOLD)
    };
    let title = Line::from_spans(vec![Span::styled(title(app, frame.id), title_style)]);
    let inner = ui::panel(cx, frame.rect, &theme, Some(&title), focused, bg);
    pane_region(app, frame.id.focus(), frame.rect);
    let rows = usize::from(inner.height);
    match frame.id {
        PaneId::Namespaces => app.sidebar_rows = rows.max(1),
        PaneId::Resources | PaneId::Events | PaneId::PortForwards => {
            app.viewport_rows = rows.max(1);
        }
        PaneId::ResourceDetail | PaneId::EventDetail => {}
    }
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let (icon, heading, body) = empty(frame.id);
    let body = [Line::from_spans(vec![Span::styled(
        body.to_owned(),
        theme.muted().bg(bg),
    )])];
    let component = EmptyStateComponent::new(format!("b9s.empty.{}", frame.id.name()), heading)
        .icon(icon)
        .body(&body)
        .policy(EmptyStatePolicy::centered())
        .styles(EmptyStateStyles {
            icon: theme.accent().bg(bg),
            title: super::strong(&theme).bg(bg),
            body: theme.muted().bg(bg),
            action: theme.accent().bg(bg),
            background: theme.panel(),
        });
    cx.paint_component(
        &component,
        Rect::new(inner.x, inner.y, inner.width, inner.height),
    );
}
