//! The port-forwards screen: every forward started from b9s, with its
//! traffic.

use b9s_theme::Tone;
use bmux_tui::geometry::Rect;
use bmux_tui::paint::PaintCx;
use bmux_tui::style::{Modifier, Style};
use bmux_tui_components::uniform_list::UniformList;

use super::panel_bg;
use super::table::{GAP, fit_widths, row_styles};
use crate::forwards::bytes;
use crate::state::{App, ListKind, ListRegion};
use crate::ui;

/// The pane's title.
#[must_use]
pub fn title(app: &App) -> String {
    let total = app.forwards.items.len();
    let active = app
        .forwards
        .items
        .iter()
        .filter(|f| matches!(f.state, crate::forwards::ForwardState::Active(_)))
        .count();
    if total == 0 {
        return "⇄ Port forwards".to_owned();
    }
    format!("⇄ Port forwards · {active} active of {total}")
}

/// The list.
#[allow(clippy::too_many_lines)] // header, sizing and rows read best together
pub fn list(app: &mut App, cx: &mut PaintCx<'_, '_>, area: Rect, focused: bool) {
    let theme = app.theme;
    let bg = panel_bg(&theme);
    let headers = [
        "TARGET",
        "LOCAL",
        "POD",
        "STATE",
        "CONN",
        "IN",
        "OUT",
        "ERR",
        "UPTIME",
        "LAST ERROR",
    ];
    // As wide as what they hold (the last error takes what is left).
    let mut natural: Vec<usize> = headers.iter().map(|h| h.len()).collect();
    let now = app.now();
    for f in &app.forwards.items {
        let cells = [
            f.label.len(),
            f.local().to_string().len(),
            f.pod
                .as_ref()
                .map_or(1, |(p, port)| p.len() + port.to_string().len() + 1),
            8,
            5,
            8,
            8,
            3,
            f.started.map_or(1, |t| t.age_at(now).len()),
            30,
        ];
        for (n, c) in natural.iter_mut().zip(cells) {
            *n = (*n).max(c);
        }
    }
    // The target and the address give way last.
    let floors = [18, 14, 12, 6, 4, 6, 6, 3, 6, 10];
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
    let visible = app.visible_forwards();
    let len = visible.len();
    let items = &app.forwards.items;
    UniformList::new("forwards", len).paint(
        list_area,
        &mut app.port_forwards.rows,
        cx,
        |i, r, selected, cx| {
            let f = &items[visible[i]];
            let (fill, text) = row_styles(&theme, selected, focused);
            ui::fill(cx, r, fill);
            let fill_bg = fill.bg.unwrap_or(bg);
            let traffic = f.stats();
            let (status, tone) = f.state_text();
            let status = status.split(':').next().unwrap_or_default().to_owned();
            let last_error = match &f.state {
                crate::forwards::ForwardState::Failed(e) => e.clone(),
                _ => traffic.last_error.clone().unwrap_or_default(),
            };
            let cells: Vec<(String, Style)> = vec![
                (f.label.clone(), text),
                (f.local().to_string(), text),
                (
                    f.pod
                        .as_ref()
                        .map_or_else(|| "—".to_owned(), |(pod, port)| format!("{pod}:{port}")),
                    theme.muted().bg(fill_bg),
                ),
                (status, theme.tone_text(tone).bg(fill_bg)),
                (format!("{}/{}", traffic.active, traffic.connections), text),
                (bytes(traffic.bytes_in), text),
                (bytes(traffic.bytes_out), text),
                (
                    traffic.errors.to_string(),
                    if traffic.errors > 0 {
                        theme.tone_text(Tone::Error).bg(fill_bg)
                    } else {
                        theme.muted().bg(fill_bg)
                    },
                ),
                (
                    f.started.map_or_else(|| "—".to_owned(), |t| t.age_at(now)),
                    theme.muted().bg(fill_bg),
                ),
                (last_error, theme.tone_text(Tone::Error).bg(fill_bg)),
            ];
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
    let first = app.port_forwards.rows.offset();
    app.regions.borrow_mut().lists.push(ListRegion {
        kind: ListKind::Forwards,
        rect: list_area,
        first,
        len,
    });
}
