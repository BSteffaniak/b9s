//! Rendering. Pure functions of [`App`] onto a bmux [`PaintCx`]; the only
//! writes back are layout facts (visible row counts).
//!
//! Adapted from bdag's `view/mod.rs`.

mod appearance;
mod assistant;
mod chrome;
mod detail;
mod events;
mod favorites;
mod forwards;
mod graph;
mod logs;
pub mod modals;
mod overview;
mod panes;
pub mod pointer;
mod screens;
pub mod shell;
mod table;

use b9s_theme::{Theme, color};
use bmux_tui::geometry::Rect;
use bmux_tui::paint::PaintCx;
use bmux_tui::style::{Color, Modifier, Style};

pub use panes::panes_component;
pub use screens::ago;

use crate::state::{App, Focus};
use crate::ui;

/// The smallest terminal b9s draws in.
pub const MIN_SIZE: (u16, u16) = (60, 14);

/// Render the whole UI.
pub fn render(app: &mut App, cx: &mut PaintCx<'_, '_>) {
    *app.regions.borrow_mut() = crate::state::Regions::default();
    let full = cx.clip();
    let theme = app.theme;
    ui::fill(cx, full, theme.base());
    if full.width < MIN_SIZE.0 || full.height < MIN_SIZE.1 {
        ui::put_str(
            cx,
            full.x + 1,
            full.y,
            full.width.saturating_sub(1),
            &format!("b9s needs at least {}×{}", MIN_SIZE.0, MIN_SIZE.1),
            theme.muted(),
        );
        return;
    }
    chrome::header(app, cx, Rect::new(full.x, full.y, full.width, 3));
    let body = Rect::new(
        full.x,
        full.y + 3,
        full.width,
        full.height.saturating_sub(5),
    );

    panes::render(app, cx, body);
    chrome::status(app, cx, ui::row(full, full.height - 2));
    chrome::hints(app, cx, ui::row(full, full.height - 1));
    if app.filter_help_open() {
        chrome::filter_help(app, cx, full);
    }
    if app.modal.is_some() {
        let stage = Rect::new(
            full.x,
            full.y + 1,
            full.width,
            full.height.saturating_sub(3),
        );
        modals::render(app, cx, stage);
    }
    chrome::toasts(app, cx, full);
}

/// The graph pane's title.
#[cfg(test)]
#[must_use]
pub fn graph_title(app: &App) -> String {
    graph::title(app)
}

/// Record a pane a click focuses.
pub fn pane_region(app: &App, focus: Focus, rect: Rect) {
    app.regions.borrow_mut().panes.push((focus, rect));
}

/// Bold text in the theme color.
pub const fn strong(theme: &Theme) -> Style {
    theme.text().add_modifier(Modifier::BOLD)
}

/// The panel background color.
pub const fn panel_bg(theme: &Theme) -> Color {
    color(theme.surface)
}
