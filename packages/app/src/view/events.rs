//! The events list: newest first, the type tinted.

use b9s_theme::Tone;
use bmux_tui::geometry::Rect;
use bmux_tui::paint::PaintCx;
use bmux_tui::style::{Modifier, Style};
use bmux_tui_components::uniform_list::UniformList;

use super::panel_bg;
use super::table::{GAP, fit_widths, row_styles};
use crate::state::{App, ListKind, ListRegion};
use crate::ui;

/// The events list.
#[allow(clippy::too_many_lines)] // header, sizing and rows read best together
pub fn list(app: &mut App, cx: &mut PaintCx<'_, '_>, area: Rect, focused: bool) {
    let theme = app.theme;
    let bg = panel_bg(&theme);
    let all = app.namespace.is_none();
    let mut headers = vec!["LAST SEEN", "TYPE", "REASON", "OBJECT", "MESSAGE"];
    let mut natural = vec![9, 8, 18, 32, 60];
    if all {
        headers.insert(0, "NAMESPACE");
        natural.insert(0, 16);
    }
    let floors: Vec<usize> = headers.iter().map(|h| h.len().min(9)).collect();
    let widths = fit_widths(&natural, &floors, usize::from(area.width.saturating_sub(1)));
    ui::fill(cx, ui::row(area, 0), Style::new().bg(bg));
    let mut x = area.x;
    for (header, w) in headers.iter().zip(&widths) {
        if *w == 0 {
            continue;
        }
        let w16 = u16::try_from(*w).unwrap_or(u16::MAX);
        ui::put_str(
            cx,
            x,
            area.y,
            w16,
            header,
            theme.muted().bg(bg).add_modifier(Modifier::BOLD),
        );
        x = x.saturating_add(w16 + u16::try_from(GAP).unwrap_or(2));
    }
    let list_area = Rect::new(
        area.x,
        area.y + 1,
        area.width,
        area.height.saturating_sub(1),
    );
    let now = app.now();
    let len = app.events.visible.len();
    let items = &app.events.items;
    let visible = &app.events.visible;
    UniformList::new("events", len).paint(
        list_area,
        &mut app.events.list.rows,
        cx,
        |i, r, selected, cx| {
            let e = &items[visible[i]];
            let (fill, text) = row_styles(&theme, selected, focused);
            ui::fill(cx, r, fill);
            let fill_bg = fill.bg.unwrap_or(bg);
            let kind = e.str_at("/type").unwrap_or_default();
            let mut cells: Vec<(String, Style)> = vec![
                (
                    crate::browse::event_time(e).map_or_default(|t| t.age_at(now)),
                    theme.muted().bg(fill_bg),
                ),
                (
                    kind.to_owned(),
                    theme
                        .tone_text(crate::describe::event_tone(kind).unwrap_or(Tone::Muted))
                        .bg(fill_bg),
                ),
                (e.str_at("/reason").unwrap_or_default().to_owned(), text),
                (
                    format!(
                        "{}/{}",
                        e.str_at("/involvedObject/kind")
                            .unwrap_or_default()
                            .to_ascii_lowercase(),
                        e.str_at("/involvedObject/name").unwrap_or_default()
                    ),
                    text,
                ),
                (
                    e.str_at("/message").unwrap_or_default().replace('\n', " "),
                    text,
                ),
            ];
            if all {
                cells.insert(
                    0,
                    (
                        e.namespace().unwrap_or_default().to_owned(),
                        theme.muted().bg(fill_bg),
                    ),
                );
            }
            let mut x = r.x;
            for ((value, style), w) in cells.iter().zip(&widths) {
                if *w == 0 {
                    continue;
                }
                let style = if selected && focused { text } else { *style };
                let w16 = u16::try_from(*w).unwrap_or(u16::MAX);
                ui::put_str(cx, x, r.y, w16, &ui::ellipsize(value, *w), style);
                x = x.saturating_add(w16 + u16::try_from(GAP).unwrap_or(2));
            }
        },
    );
    let first = app.events.list.rows.offset();
    app.regions.borrow_mut().lists.push(ListRegion {
        kind: ListKind::Events,
        rect: list_area,
        first,
        len,
    });
}
