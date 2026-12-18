//! Painting panes: each pane's content in the rectangle its layout gives it,
//! then the layout's chrome over them (borders, titles, tabs, minimized
//! strips, window controls, where a dragged pane would go).

use std::cell::RefCell;

use b9s_theme::{Theme, Tone, color};
use bmux_tui::composition::Column;
use bmux_tui::geometry::Rect;
use bmux_tui::paint::PaintCx;
use bmux_tui::style::{Modifier, Style};
use bmux_tui_components::pane::PaneStyles;
use bmux_tui_components::panel_layout::{
    PanelChrome, PanelContent, PanelFeatures, PanelKeymap, PanelLayout, PanelLayoutComponent,
};

use super::{panel_bg, screens};
use crate::panes::PaneId;
use crate::state::App;

/// Lay out and paint every pane of the current screen in `body`: the
/// layout's chrome, then each pane's content inside its border. While a pane
/// is dragged the chrome goes on top instead, so where it would go shows
/// (the chrome clears the panes' insides).
pub fn render(app: &mut App, cx: &mut PaintCx<'_, '_>, body: Rect) {
    app.sync_panes(body);
    let frames = app.panes.frames();
    if !frames.iter().any(|f| f.id == PaneId::Namespaces) {
        app.sidebar_rows = 0;
    }
    let dragging = app.panes.current().borrow().dragging().is_some();
    if !dragging {
        paint_chrome(app, cx, body);
    }
    for frame in &frames {
        if frame.rect.width > 2 && frame.rect.height > 2 && !frame.shape.minimized() {
            screens::pane(app, cx, *frame);
        }
    }
    if dragging {
        paint_chrome(app, cx, body);
    }
}

/// The layout's chrome.
fn paint_chrome(app: &App, cx: &mut PaintCx<'_, '_>, body: Rect) {
    cx.paint_component(&panes_component(app, app.panes.current()), body);
}

/// The component drawing (and driving) `layout`: titles from the app, the
/// app's colors, and no keys of its own (the app's keymap runs pane
/// commands). Pane contents are painted beneath it.
pub fn panes_component<'a>(
    app: &'a App,
    layout: &'a RefCell<PanelLayout<PaneId>>,
) -> PanelLayoutComponent<'a, PaneId> {
    PanelLayoutComponent::new("b9s.panes", layout)
        .contents(|pane| {
            PanelContent::new(screens::title(app, *pane), Column::new()).tab(pane.name())
        })
        .features(PanelFeatures::all().keyboard(false))
        .keymap(PanelKeymap::empty())
        .chrome(chrome(&app.theme))
}

/// Pane chrome in the theme's colors, over the panel background.
fn chrome(theme: &Theme) -> PanelChrome {
    let bg = panel_bg(theme);
    let border = Style::new().fg(color(theme.border)).bg(bg);
    let focused = Style::new().fg(color(theme.accent)).bg(bg);
    PanelChrome {
        pane: PaneStyles {
            background: Some(Style::new().bg(bg).fg(color(theme.text))),
            border,
            focused_border: focused,
            title: theme.muted().bg(bg).add_modifier(Modifier::BOLD),
            focused_title: theme.title().bg(bg),
        },
        control: theme.muted().bg(bg),
        control_hover: theme.accent().bg(bg).add_modifier(Modifier::BOLD),
        close_hover: theme.tone_text(Tone::Error).bg(bg),
        tab: theme.muted().bg(bg),
        active_tab: theme.title().bg(bg),
        divider: border,
        divider_hover: focused,
        divider_active: focused.add_modifier(Modifier::BOLD),
        drop: Style::new().bg(color(theme.selection)),
        minimized_name: theme.muted().bg(bg).add_modifier(Modifier::BOLD),
        ..PanelChrome::default()
    }
}
