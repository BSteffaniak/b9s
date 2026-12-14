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
/// (width 0), from the right.
#[must_use]
pub fn fit_widths(natural: &[usize], floors: &[usize], avail: usize) -> Vec<usize> {
    let order: Vec<usize> = (0..natural.len()).collect();
    fit_widths_by(natural, floors, &order, avail)
}

/// Columns ranked at least this go before any other column shrinks.
pub const DISPENSABLE: usize = 70;

/// How dispensable a resource table's column is when room is short (the
/// highest go first): long text, metrics percentages and wide-only
/// columns (all three shrink to their header, then go, before any other
/// column shrinks), then other columns, CPU and memory, age, ready and
/// restarts, status and namespace; never the name.
#[must_use]
pub fn drop_rank(name: &str, column: Column, wide_only: bool) -> usize {
    const LONG: [&str; 9] = [
        "message",
        "nominated node",
        "readiness gates",
        "containers",
        "images",
        "selector",
        "labels",
        "external-ip",
        "ports",
    ];
    let name = name.to_ascii_lowercase();
    match column {
        Column::Metric(metric) if metric.percent() => 75,
        Column::Metric(_) => 40,
        Column::Namespace => 10,
        Column::Argo => 45,
        Column::Custom(_) if wide_only => 70,
        Column::Custom(_) => 50,
        Column::Cell(_) => match name.as_str() {
            "name" => 0,
            "status" | "phase" => 10,
            "ready" | "restarts" => 20,
            "age" => 30,
            _ if LONG.contains(&name.as_str()) => 80,
            _ if wide_only => 70,
            _ => 50,
        },
    }
}

/// [`fit_widths`], dropping the columns of highest `rank` first (ties: the
/// rightmost).
#[must_use]
pub fn fit_widths_by(
    natural: &[usize],
    floors: &[usize],
    rank: &[usize],
    avail: usize,
) -> Vec<usize> {
    let mut widths: Vec<usize> = natural.iter().map(|w| (*w).min(MAX_COLUMN)).collect();
    let total = |w: &[usize]| {
        w.iter().filter(|w| **w > 0).sum::<usize>()
            + GAP * w.iter().filter(|w| **w > 0).count().saturating_sub(1)
    };
    // Dispensable columns (long text, wide-only) give way first: down to
    // their floor, then out, before any other column shrinks.
    let dispensable = |i: usize| rank.get(i).is_some_and(|r| *r >= DISPENSABLE);
    if total(&widths) > avail {
        for (i, w) in widths.iter_mut().enumerate() {
            if dispensable(i) {
                *w = (*w).min(floors[i].max(4));
            }
        }
    }
    while total(&widths) > avail {
        let worst = widths
            .iter()
            .enumerate()
            .filter(|(i, w)| **w > 0 && dispensable(*i))
            .max_by_key(|(i, _)| (rank[*i], *i))
            .map(|(i, _)| i);
        match worst {
            Some(i) => widths[i] = 0,
            None => break,
        }
    }
    while total(&widths) > avail {
        // Shrink the widest column that is above its floor.
        let candidate = widths
            .iter()
            .enumerate()
            .filter(|(i, w)| **w > floors[*i].max(4))
            .max_by_key(|(i, w)| (**w, std::cmp::Reverse(*i)))
            .map(|(i, _)| i);
        if let Some(i) = candidate {
            {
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
        } else {
            {
                // Drop the most dispensable column still shown.
                let shown = widths.iter().filter(|w| **w > 0).count();
                let worst = widths
                    .iter()
                    .enumerate()
                    .filter(|(_, w)| **w > 0)
                    .max_by_key(|(i, _)| (rank.get(*i).copied().unwrap_or(*i), *i))
                    .map(|(i, _)| i);
                match worst {
                    Some(i) if shown > 1 => widths[i] = 0,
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

/// `text` padded on the left to `width` cells.
fn align_right(text: &str, width: usize) -> String {
    let used = usize::from(ui::width_of(text));
    format!("{}{text}", " ".repeat(width.saturating_sub(used)))
}

/// The tone of a cell, for the columns that have one (`argo`: an Argo
/// kind's table, whose statuses are Argo's words).
fn cell_tone(column: &str, text: &str, argo: bool) -> Option<Tone> {
    if crate::argo::toned_column(column)
        || (argo
            && ["Status", "Phase"]
                .iter()
                .any(|c| column.eq_ignore_ascii_case(c)))
    {
        return crate::argo::status_tone(text);
    }
    if ["Status", "Phase", "State"]
        .iter()
        .any(|c| column.eq_ignore_ascii_case(c))
    {
        return crate::describe::status_tone(text);
    }
    // A suspended CronJob (the server's Suspend column).
    if column.eq_ignore_ascii_case("Suspend") {
        return (text.trim() == "True").then_some(Tone::Warning);
    }
    // A container's readiness (`:containers`).
    if column.eq_ignore_ascii_case("Ready") && text.trim() == "false" {
        return Some(Tone::Warning);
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
    // Natural widths: headers and a sample of rows (the top, measured once
    // per set of rows, and what is in view).
    let first = app.resources.list.rows.offset();
    let key = (
        app.resources.facts.visible,
        app.metrics.sequence,
        columns.clone(),
    );
    let top = match &app.resources.natural {
        Some((k, widths)) if *k == key => widths.clone(),
        _ => {
            let mut widths: Vec<usize> = names.iter().map(|n| n.chars().count() + 2).collect();
            for index in visible.iter().take(SAMPLE) {
                let row = &table.rows[*index];
                for (c, column) in columns.iter().enumerate() {
                    let w = usize::from(ui::width_of(&app.cell(*index, row, *column)));
                    widths[c] = widths[c].max(w);
                }
            }
            widths
        }
    };
    let mut natural = top.clone();
    app.resources.natural = Some((key, top));
    // A column's header (with the sort's arrow) is its floor, up to 12.
    let sorted = app.resources.sort.as_ref().map(|s| s.column.as_str());
    let floors: Vec<usize> = names
        .iter()
        .map(|n| (n.chars().count() + if Some(n.as_str()) == sorted { 2 } else { 0 }).min(12))
        .collect();
    let name_column = names.iter().position(|n| n == "Name");
    for index in visible
        .iter()
        .skip(first.max(SAMPLE.min(visible.len())))
        .take(usize::from(area.height))
    {
        let row = &table.rows[*index];
        for (c, column) in columns.iter().enumerate() {
            let w = usize::from(ui::width_of(&app.cell(*index, row, *column)));
            natural[c] = natural[c].max(w);
        }
    }
    // Names give way last, then statuses.
    let workloads = app.in_workloads();
    let mut floors = floors;
    if let Some(i) = name_column {
        floors[i] = natural[i].min(40);
    }
    for (i, name) in names.iter().enumerate() {
        // `:workloads` keeps its Kind column like a status.
        let kind = workloads && name.eq_ignore_ascii_case("Kind");
        if kind || name.eq_ignore_ascii_case("Status") || name.eq_ignore_ascii_case("Phase") {
            floors[i] = natural[i].min(12);
        }
    }
    // With marks, a gutter shows them (✓).
    let marking = !app.resources.marks.is_empty();
    let gutter: u16 = if marking { 2 } else { 0 };
    let rank: Vec<usize> = columns
        .iter()
        .zip(&names)
        .map(|(column, name)| {
            let wide_only = matches!(column, Column::Cell(i)
                if table.column_definitions.get(*i).is_some_and(|c| c.priority > 0))
                || app.column_spec(*column).is_some_and(|s| s.wide);
            if workloads && name.eq_ignore_ascii_case("Kind") {
                return drop_rank("Status", *column, wide_only);
            }
            drop_rank(name, *column, wide_only)
        })
        .collect();
    let widths = fit_widths_by(
        &natural,
        &floors,
        &rank,
        usize::from(area.width.saturating_sub(1 + gutter)),
    );

    // Right-aligned columns (`|R` in a view).
    let right: Vec<bool> = columns
        .iter()
        .map(|c| app.column_spec(*c).is_some_and(|s| s.right))
        .collect();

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
        let text = if right[i] {
            align_right(&ui::ellipsize(&text, w), w)
        } else {
            text
        };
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
            ["status", "phase", "state", "suspend", "ready", "restarts"]
                .iter()
                .any(|t| n.eq_ignore_ascii_case(t))
                || crate::argo::toned_column(n)
        })
        .collect();
    let len = visible.len();
    let rows = &table.rows;
    let marks = &app.resources.marks;
    let usage = &app.resources.usage;
    let (cpu_warn, mem_warn) = (app.config.ui.cpu_warn, app.config.ui.mem_warn);
    let view = app.resources.columns_view.clone();
    let argo_cells = &app.resources.argo_cells;
    let secret = app
        .resources
        .resource
        .as_ref()
        .is_some_and(|r| crate::writes::is(r, "", "Secret"));
    let cell_text = |index: usize, row: &b9s_kube::models::TableRow, column: Column| match column {
        Column::Namespace => row.namespace().unwrap_or_default().to_owned(),
        Column::Cell(i) => row.cell_text(i),
        Column::Metric(metric) => usage
            .get(index)
            .map_or_else(String::new, |u| u.text(metric)),
        Column::Custom(i) => view
            .as_ref()
            .and_then(|v| v.columns.get(i))
            .and_then(|c| c.path.as_ref())
            .map_or_else(String::new, |p| crate::views::path_text(p, row, secret)),
        Column::Argo => argo_cells.get(index).cloned().flatten().unwrap_or_default(),
    };
    let argo_table = app
        .resources
        .resource
        .as_ref()
        .is_some_and(|r| r.group == b9s_kube::models::argo::GROUP);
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
            let value = cell_text(visible[i], row, *column);
            let plain = selected && focused;
            let tone = match column {
                Column::Metric(metric) if !plain => usage
                    .get(visible[i])
                    .and_then(|u| u.tone(*metric, cpu_warn, mem_warn)),
                _ if tones[c] && !plain => cell_tone(&names[c], &value, argo_table),
                _ => None,
            };
            let style = match tone {
                Some(tone) => theme.tone_text(tone).bg(fill.bg.unwrap_or(bg)),
                None if matches!(column, Column::Namespace) && !plain => {
                    theme.muted().bg(fill.bg.unwrap_or(bg))
                }
                None => text,
            };
            let w16 = u16::try_from(w).unwrap_or(u16::MAX);
            let room = usize::from(r.right().saturating_sub(x));
            let shown = ui::ellipsize(&value, w.min(room));
            let shown = if right[c] {
                align_right(&shown, w.min(room))
            } else {
                shown
            };
            ui::put_str(cx, x, r.y, w16, &shown, style);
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

    #[test]
    fn narrow_tables_drop_long_text_before_restarts_and_age() {
        // NAME STATUS RESTARTS MESSAGE AGE, with room for three.
        let names = ["Name", "Status", "Restarts", "Message", "Age"];
        let rank: Vec<usize> = names
            .iter()
            .enumerate()
            .map(|(i, n)| drop_rank(n, Column::Cell(i), false))
            .collect();
        let w = fit_widths_by(&[20, 10, 10, 40, 5], &[12, 10, 8, 7, 3], &rank, 52);
        assert_eq!(w[3], 0, "the message goes first: {w:?}");
        assert!(w[2] > 0 && w[4] > 0, "restarts and age stay: {w:?}");
        let w = fit_widths_by(&[20, 10, 10, 40, 5], &[12, 10, 8, 7, 3], &rank, 30);
        assert!(w[0] > 0 && w[1] > 0, "name and status stay last: {w:?}");
        let cpu = drop_rank(
            "%CPU/R",
            Column::Metric(crate::metrics::Metric::CpuOfRequest),
            false,
        );
        assert!(cpu > drop_rank("Age", Column::Cell(0), false));
    }
}
