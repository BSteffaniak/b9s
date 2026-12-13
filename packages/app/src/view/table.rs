//! The resource table (the server's columns, virtualized with
//! `UniformList`) and the namespace sidebar.

use b9s_theme::{Theme, Tone, color};
use bmux_tui::geometry::Rect;
use bmux_tui::paint::PaintCx;
use bmux_tui::style::{Modifier, Style};
use bmux_tui::text::{Line, Span};
use bmux_tui_components::uniform_list::UniformList;

use super::panel_bg;
use crate::state::{App, Column, ListKind, ListRegion};
use crate::ui;
use crate::view::pointer;

/// Cells between columns.
pub const GAP: usize = 2;
/// Rows sampled to size the columns.
const SAMPLE: usize = 400;
/// Widest a column starts out.
const MAX_COLUMN: usize = 60;

/// Fit natural column widths into `avail` cells: the widest give way
/// first, down to their header; columns that still do not fit are dropped
/// (width 0).
#[must_use]
pub fn fit_widths(natural: &[usize], floors: &[usize], avail: usize) -> Vec<usize> {
    let mut widths: Vec<usize> = natural.iter().map(|w| (*w).min(MAX_COLUMN)).collect();
    let total = |w: &[usize]| {
        w.iter().filter(|w| **w > 0).sum::<usize>()
            + GAP * w.iter().filter(|w| **w > 0).count().saturating_sub(1)
    };
    while total(&widths) > avail {
        // Shrink the widest column that is above its floor.
        let candidate = widths
            .iter()
            .enumerate()
            .filter(|(i, w)| **w > floors[*i].max(4))
            .max_by_key(|(i, w)| (**w, std::cmp::Reverse(*i)))
            .map(|(i, _)| i);
        match candidate {
            Some(i) => {
                let excess = total(&widths) - avail;
                let floor = floors[i].max(4);
                let next = widths
                    .iter()
                    .enumerate()
                    .filter(|(j, w)| *j != i && **w > 0)
                    .map(|(_, w)| *w)
                    .filter(|w| *w < widths[i])
                    .max()
                    .unwrap_or(floor);
                let cut = (widths[i] - next.max(floor)).clamp(1, excess.max(1));
                widths[i] -= cut;
            }
            None => {
                // Drop columns from the right.
                match widths.iter().rposition(|w| *w > 0) {
                    Some(last) if widths.iter().filter(|w| **w > 0).count() > 1 => widths[last] = 0,
                    _ => break,
                }
            }
        }
    }
    // Give what is left to the last column.
    let used = total(&widths);
    if let Some(last) = widths.iter().rposition(|w| *w > 0) {
        widths[last] += avail.saturating_sub(used);
    }
    widths
}

/// The tone of a cell, for the columns that have one.
fn cell_tone(column: &str, text: &str) -> Option<Tone> {
    if column.eq_ignore_ascii_case("Status") || column.eq_ignore_ascii_case("Phase") {
        return crate::describe::status_tone(text);
    }
    if column.eq_ignore_ascii_case("Ready")
        && let Some((a, b)) = text.split_once('/')
        && let (Ok(a), Ok(b)) = (a.trim().parse::<u32>(), b.trim().parse::<u32>())
    {
        return (a < b).then_some(Tone::Warning);
    }
    if column.eq_ignore_ascii_case("Restarts") {
        return crate::filter::leading_number(text)
            .filter(|n| *n > 0)
            .map(|_| Tone::Warning);
    }
    None
}

/// A row's background and text style.
pub const fn row_styles(theme: &Theme, selected: bool, focused: bool) -> (Style, Style) {
    let bg = panel_bg(theme);
    match (selected, focused) {
        (true, true) => (theme.selected(), theme.selected()),
        (true, false) => (
            Style::new().bg(color(theme.selection)),
            theme.text().bg(color(theme.selection)),
        ),
        _ => (Style::new().bg(bg), theme.text().bg(bg)),
    }
}

/// The resource table.
#[allow(clippy::too_many_lines)] // header, sizing and rows read best together
pub fn resources(app: &mut App, cx: &mut PaintCx<'_, '_>, area: Rect, focused: bool) {
    let theme = app.theme;
    let bg = panel_bg(&theme);
    let columns = app.columns();
    let names: Vec<String> = columns.iter().map(|c| app.column_name(*c)).collect();
    let Some(table) = app.resources.table.as_ref() else {
        return;
    };
    let visible = &app.resources.visible;
    // Natural widths: headers and a sample of rows (the top and what is in view).
    let first = app.resources.list.rows.offset();
    let sample = visible
        .iter()
        .take(SAMPLE)
        .chain(visible.iter().skip(first).take(usize::from(area.height)));
    let mut natural: Vec<usize> = names.iter().map(|n| n.chars().count() + 2).collect();
    let floors: Vec<usize> = names.iter().map(|n| n.chars().count().min(12)).collect();
    let name_column = names.iter().position(|n| n == "Name");
    for index in sample {
        let row = &table.rows[*index];
        for (c, column) in columns.iter().enumerate() {
            let w = usize::from(ui::width_of(&App::cell(row, *column)));
            natural[c] = natural[c].max(w);
        }
    }
    // Names give way last, then statuses.
    let mut floors = floors;
    if let Some(i) = name_column {
        floors[i] = natural[i].min(40);
    }
    for (i, name) in names.iter().enumerate() {
        if name.eq_ignore_ascii_case("Status") || name.eq_ignore_ascii_case("Phase") {
            floors[i] = natural[i].min(12);
        }
    }
    // With marks, a gutter shows them (✓).
    let marking = !app.resources.marks.is_empty();
    let gutter: u16 = if marking { 2 } else { 0 };
    let widths = fit_widths(
        &natural,
        &floors,
        usize::from(area.width.saturating_sub(1 + gutter)),
    );

    // Header.
    let sort = app.resources.sort.clone();
    let mut x = area.x + gutter;
    let header_style = theme.muted().bg(bg).add_modifier(Modifier::BOLD);
    ui::fill(cx, ui::row(area, 0), Style::new().bg(bg));
    let mut header_rects = Vec::new();
    for (i, name) in names.iter().enumerate() {
        let w = widths[i];
        if w == 0 {
            continue;
        }
        let marker = match &sort {
            Some(s) if s.column == *name => {
                if s.descending {
                    " ▼"
                } else {
                    " ▲"
                }
            }
            _ => "",
        };
        let text = format!("{}{marker}", name.to_uppercase());
        let w16 = u16::try_from(w).unwrap_or(u16::MAX);
        let style = if marker.is_empty() {
            header_style
        } else {
            theme.accent().bg(bg).add_modifier(Modifier::BOLD)
        };
        ui::put_str(cx, x, area.y, w16, &ui::ellipsize(&text, w), style);
        let rect = Rect::new(x, area.y, w16, 1);
        header_rects.push((name.clone(), rect));
        pointer::action(cx, rect);
        x = x.saturating_add(w16 + u16::try_from(GAP).unwrap_or(2));
    }
    app.regions.borrow_mut().columns = header_rects;

    // Rows.
    let list_area = Rect::new(
        area.x,
        area.y + 1,
        area.width,
        area.height.saturating_sub(1),
    );
    let tones: Vec<bool> = names
        .iter()
        .map(|n| {
            ["status", "phase", "ready", "restarts"]
                .iter()
                .any(|t| n.eq_ignore_ascii_case(t))
        })
        .collect();
    let len = visible.len();
    let rows = &table.rows;
    let marks = &app.resources.marks;
    let name_index = table.column_index("Name");
    let marked_bg = color(b9s_theme::bcode::mix(theme.surface, theme.special, 0.16));
    let state = &mut app.resources.list.rows;
    UniformList::new("resources", len).paint(list_area, state, cx, |i, r, selected, cx| {
        let row = &rows[visible[i]];
        let marked = marking && marks.contains(&crate::browse::mark_key(row, name_index));
        let (fill, text) = if marked && !selected {
            (Style::new().bg(marked_bg), theme.text().bg(marked_bg))
        } else {
            row_styles(&theme, selected, focused)
        };
        ui::fill(cx, r, fill);
        if marked {
            ui::put_str(
                cx,
                r.x,
                r.y,
                gutter,
                "✓",
                theme
                    .tone_text(Tone::Special)
                    .bg(fill.bg.unwrap_or(bg))
                    .add_modifier(Modifier::BOLD),
            );
        }
        let mut x = r.x + gutter;
        for (c, column) in columns.iter().enumerate() {
            let w = widths[c];
            if w == 0 {
                continue;
            }
            let value = App::cell(row, *column);
            let style = if tones[c] && !(selected && focused) {
                cell_tone(&names[c], &value)
                    .map_or(text, |tone| theme.tone_text(tone).bg(fill.bg.unwrap_or(bg)))
            } else if matches!(column, Column::Namespace) && !(selected && focused) {
                theme.muted().bg(fill.bg.unwrap_or(bg))
            } else {
                text
            };
            let w16 = u16::try_from(w).unwrap_or(u16::MAX);
            let room = usize::from(r.right().saturating_sub(x));
            ui::put_str(cx, x, r.y, w16, &ui::ellipsize(&value, w.min(room)), style);
            x = x.saturating_add(w16 + u16::try_from(GAP).unwrap_or(2));
        }
    });
    let first = app.resources.list.rows.offset();
    app.regions.borrow_mut().lists.push(ListRegion {
        kind: ListKind::Table,
        rect: list_area,
        first,
        len,
    });
}

/// The namespace sidebar: every namespace, then each; the one shown is
/// marked.
pub fn sidebar(app: &mut App, cx: &mut PaintCx<'_, '_>, area: Rect, focused: bool) {
    let theme = app.theme;
    let items = app.sidebar_items();
    let current = app.namespace.clone();
    let len = items.len();
    UniformList::new("namespaces", len).paint(
        area,
        &mut app.resources.sidebar,
        cx,
        |i, r, selected, cx| {
            let (fill, text) = row_styles(&theme, selected, focused);
            ui::fill(cx, r, fill);
            let shown = items[i] == current;
            let label = items[i].as_deref().unwrap_or("all namespaces");
            let mark = if shown { "● " } else { "  " };
            let style = if items[i].is_none() && !(selected && focused) {
                theme
                    .muted()
                    .bg(fill.bg.unwrap_or_else(|| panel_bg(&theme)))
            } else {
                text
            };
            let line = Line::from_spans(vec![
                Span::styled(
                    mark,
                    theme
                        .accent()
                        .bg(fill.bg.unwrap_or_else(|| panel_bg(&theme))),
                ),
                Span::styled(
                    ui::ellipsize(label, usize::from(r.width.saturating_sub(2))),
                    if shown {
                        style.add_modifier(Modifier::BOLD)
                    } else {
                        style
                    },
                ),
            ]);
            ui::put(cx, r.x, r.y, r.width, &line);
        },
    );
    let first = app.resources.sidebar.offset();
    app.regions.borrow_mut().lists.push(ListRegion {
        kind: ListKind::Namespaces,
        rect: area,
        first,
        len,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widths_fit_by_shrinking_the_widest_first() {
        let w = fit_widths(&[10, 40, 6], &[4, 4, 4], 50);
        assert_eq!(w.iter().sum::<usize>() + 2 * 2, 50, "{w:?}");
        assert_eq!(w[0], 10);
        assert_eq!(w[2], 6 + (50 - 4 - 10 - 6 - w[1]), "{w:?}");
        // Plenty of room: the last column takes the rest.
        assert_eq!(fit_widths(&[4, 4], &[4, 4], 20), vec![4, 14]);
    }
}
