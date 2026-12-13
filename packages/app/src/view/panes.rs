// Copied from bdag (packages/app/src/view/panes.rs); keep in sync until the shared shell is extracted.
//! Painting panes: each pane's content in its rectangle, minimized panes as
//! strips, and the window controls on title rows.

use b9s_theme::color;
use bmux_tui::geometry::Rect;
use bmux_tui::paint::PaintCx;
use bmux_tui::style::{Modifier, Style};
use bmux_tui_components::panel_window::{PanelShape, WindowControl};

use super::{panel_bg, screens};
use crate::panes::{PaneFrame, PaneId};
use crate::state::App;
use crate::ui;
use crate::view::pointer;

/// Lay out and paint every pane of the current screen in `body`.
pub fn render(app: &mut App, cx: &mut PaintCx<'_, '_>, body: Rect) {
    let frames = app.layout_panes(body);
    if !frames
        .iter()
        .any(|f| f.id == PaneId::Namespaces && f.rect.width > 0)
    {
        app.sidebar_rows = 0;
    }
    for frame in &frames {
        if frame.rect.width == 0 || frame.rect.height == 0 {
            continue;
        }
        if frame.shape.minimized() {
            strip(app, cx, *frame);
            continue;
        }
        screens::pane(app, cx, *frame);
    }
    for frame in &frames {
        controls(app, cx, *frame);
    }
    // Divider handles take the resize pointer.
    let dividers = app.panes.dividers.clone();
    for divider in dividers {
        cx.push_hit(
            bmux_tui::hit::HitRegion::new(format!("b9s.divider.{}", divider.index), divider.rect)
                .role(bmux_tui::hit::HitRole::ResizeHandle),
        );
    }
}

/// A minimized pane: a strip with its restore control and its name down it.
fn strip(app: &App, cx: &mut PaintCx<'_, '_>, frame: PaneFrame) {
    let theme = app.theme;
    let bg = panel_bg(&theme);
    let rect = frame.rect;
    let _ = ui::panel(cx, rect, &theme, None, false, bg);
    let glyph = app.panes.controls(frame.id).glyph(WindowControl::Minimize);
    let x = rect.x + rect.width / 2;
    ui::put_str(cx, x, rect.y, 1, glyph, theme.accent().bg(bg));
    let style = theme.muted().bg(bg).add_modifier(Modifier::BOLD);
    for (i, c) in frame.id.name().chars().enumerate() {
        let y = rect.y + 2 + u16::try_from(i).unwrap_or(u16::MAX);
        if y + 1 >= rect.bottom() {
            break;
        }
        ui::put_str(cx, x, y, 1, c.encode_utf8(&mut [0; 4]), style);
    }
    app.regions.borrow_mut().strips.push((frame.id, rect));
    pointer::action(cx, rect);
}

/// The window controls on a pane's title row (the focused pane, the pane
/// under the pointer), plus the title row itself for double clicks.
fn controls(app: &App, cx: &mut PaintCx<'_, '_>, frame: PaneFrame) {
    let rect = frame.rect;
    if rect.width < 24 || rect.height < 3 || frame.shape.minimized() {
        return;
    }
    let title_row = Rect::new(rect.x + 1, rect.y, rect.width.saturating_sub(2), 1);
    app.regions.borrow_mut().titles.push((frame.id, title_row));
    let alone = app.panes.frames.iter().filter(|f| f.rect.width > 0).count() <= 1
        && frame.shape != PanelShape::Maximized;
    let focused = app.focused_pane() == Some(frame.id);
    let hovered = app.panes.hover.filter(|(pane, _)| *pane == frame.id);
    if alone || !(focused || hovered.is_some()) {
        return;
    }
    let theme = app.theme;
    let bg = panel_bg(&theme);
    let controls = app.panes.controls(frame.id);
    let list = controls.painted();
    if list.is_empty() {
        return;
    }
    let widths: Vec<u16> = list
        .iter()
        .map(|c| ui::width_of(controls.glyph(*c)))
        .collect();
    let cluster: u16 = widths.iter().sum::<u16>() + u16::try_from(list.len() - 1).unwrap_or(0);
    // `┤ ▾ ⤢ × ├` one cell in from the corner.
    let total = cluster + 4;
    let start = rect.right().saturating_sub(total + 1);
    let border = Style::new().fg(color(theme.border)).bg(bg);
    ui::fill(cx, Rect::new(start, rect.y, total, 1), Style::new().bg(bg));
    ui::put_str(cx, start, rect.y, 2, "┤ ", border);
    ui::put_str(cx, start + 2 + cluster, rect.y, 2, " ├", border);
    let mut x = start + 2;
    for (control, w) in list.iter().zip(widths) {
        let hover = hovered.and_then(|(_, c)| c) == Some(*control);
        let style = match (control, hover) {
            (WindowControl::Close, true) => theme.tone_text(b9s_theme::Tone::Error).bg(bg),
            (_, true) => theme.accent().bg(bg).add_modifier(Modifier::BOLD),
            _ => theme.muted().bg(bg),
        };
        ui::put_str(cx, x, rect.y, w, controls.glyph(*control), style);
        let r = Rect::new(x, rect.y, w, 1);
        app.regions
            .borrow_mut()
            .window_controls
            .push((frame.id, *control, r));
        pointer::action(cx, r);
        x += w + 1;
    }
}
