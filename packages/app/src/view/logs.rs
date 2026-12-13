//! Logs (the detail's Logs tab, or a popped-out pane): lines (colored per source, ANSI colors in the theme's,
//! matches highlighted), wrapped or cut, and a footer with the search and
//! the stream's state.

use std::ops::Range;

use b9s_theme::{Theme, Tone, color};
use bmux_tui::geometry::Rect;
use bmux_tui::paint::PaintCx;
use bmux_tui::style::{Color, Modifier, Style};
use bmux_tui::text::{Line, Span};

use super::panel_bg;
use crate::ansi::Run;
use crate::logs::{Drawn, LogEntry, LogStatus, LogsSlot, LogsView};
use crate::state::App;
use crate::ui;

/// The colors sources are told apart by, in order.
const fn source_color(theme: &Theme, index: usize) -> Color {
    let colors = [
        theme.accent,
        theme.success,
        theme.warning,
        theme.info,
        theme.special,
        theme.accent2,
        theme.error,
    ];
    color(colors[index % colors.len()])
}

/// The popped-out pane's title.
#[must_use]
pub fn title(app: &App) -> String {
    let Some(view) = app.popped_logs.as_ref() else {
        return "▤ Logs".to_owned();
    };
    let mut parts = vec![format!("▤ Logs · {}", view.title)];
    parts.extend(summary(view));
    parts.join(" · ")
}

/// Where the stream is and what it streams (`following · 2 pods · tail
/// 1000`), for titles.
#[must_use]
pub fn summary(view: &LogsView) -> Vec<String> {
    let mut parts = Vec::new();
    match &view.status {
        LogStatus::Reconnecting(_) => parts.push("⟳ reconnecting".to_owned()),
        LogStatus::Failed(_) => parts.push("✗ failed".to_owned()),
        LogStatus::Ended => parts.push("ended".to_owned()),
        _ if view.follow => parts.push("following".to_owned()),
        _ => parts.push("paused".to_owned()),
    }
    if view.pods.len() > 1 {
        parts.push(format!("{} pods", view.pods.len()));
    }
    if let Some(c) = &view.container {
        parts.push(c.clone());
    } else if view.container_names().len() > 1 {
        parts.push("every container".to_owned());
    }
    if view.previous {
        parts.push("previous".to_owned());
    }
    parts.push(view.since.label());
    parts
}

/// Split runs so that `ranges` (chars of the text) take `style` over
/// theirs.
fn highlight(
    runs: Vec<Run>,
    ranges: &[Range<usize>],
    hit: Style,
    current: Option<Style>,
) -> Vec<Run> {
    if ranges.is_empty() {
        return runs;
    }
    let mut out: Vec<Run> = Vec::new();
    let mut pos = 0;
    for (text, style) in runs {
        let mut piece = String::new();
        let mut piece_style: Option<Style> = None;
        for c in text.chars() {
            let style = if ranges.iter().any(|r| r.contains(&pos)) {
                current.unwrap_or(hit)
            } else {
                style
            };
            if piece_style != Some(style) && !piece.is_empty() {
                out.push((std::mem::take(&mut piece), piece_style.unwrap_or(style)));
            }
            piece_style = Some(style);
            piece.push(c);
            pos += 1;
        }
        if !piece.is_empty() {
            out.push((piece, piece_style.unwrap_or(style)));
        }
    }
    out
}

/// Cut runs into rows of `width` cells (one row when not wrapping).
fn rows(runs: Vec<Run>, width: usize, wrap: bool) -> Vec<Vec<Run>> {
    let mut out: Vec<Vec<Run>> = vec![Vec::new()];
    let mut used = 0;
    for (text, style) in runs {
        let mut piece = String::new();
        for c in text.chars() {
            let w = usize::from(ui::width_of(c.encode_utf8(&mut [0; 4])));
            if used + w > width {
                if !piece.is_empty()
                    && let Some(row) = out.last_mut()
                {
                    row.push((std::mem::take(&mut piece), style));
                }
                if !wrap {
                    return out;
                }
                out.push(Vec::new());
                used = 0;
            }
            piece.push(c);
            used += w;
        }
        if !piece.is_empty()
            && let Some(row) = out.last_mut()
        {
            row.push((piece, style));
        }
    }
    out
}

/// One entry as rows.
fn entry_rows(
    view: &LogsView,
    entry: &LogEntry,
    theme: &Theme,
    palette: &[Color; 16],
    width: usize,
    bg: Color,
) -> Vec<Vec<Run>> {
    let base = theme.text().bg(bg);
    let mut runs: Vec<Run> = Vec::new();
    if view.timestamps
        && let Some(t) = entry.timestamp
    {
        runs.push((format!("{} ", t.to_rfc3339()), theme.muted().bg(bg)));
    }
    let Some(source) = entry.source else {
        // A note from b9s: a divider, an error.
        let tone = if entry.text.starts_with('✗') {
            Tone::Error
        } else {
            Tone::Warning
        };
        runs.push((
            entry.text.clone(),
            theme.tone_text(tone).bg(bg).add_modifier(Modifier::ITALIC),
        ));
        return rows(runs, width, view.wrap);
    };
    if let Some(label) = view.sources.get(source) {
        runs.push((
            format!("{label} "),
            Style::new()
                .fg(source_color(theme, source))
                .bg(bg)
                .add_modifier(Modifier::BOLD),
        ));
    }
    let text = entry.raw.as_ref().map_or_else(
        || vec![(entry.text.clone(), base)],
        |raw| crate::ansi::runs(raw, base, Some(palette)),
    );
    let ranges = view.match_ranges(&entry.text);
    let hit = Style::new()
        .fg(color(theme.bg))
        .bg(color(theme.warning))
        .add_modifier(Modifier::BOLD);
    let current = (view.current == Some(entry.seq)).then(|| {
        Style::new()
            .fg(color(theme.bg))
            .bg(color(theme.accent))
            .add_modifier(Modifier::BOLD)
    });
    runs.extend(highlight(text, &ranges, hit, current));
    rows(runs, width, view.wrap)
}

/// What the pane says while it has no lines to show.
fn empty(app: &App, view: &LogsView, cx: &mut PaintCx<'_, '_>, body: Rect) {
    let theme = app.theme;
    let bg = panel_bg(&theme);
    let width = usize::from(body.width);
    let (icon, heading, detail, tone) = match &view.status {
        LogStatus::Resolving => (
            ui::spinner(app.tick),
            "Finding the pods",
            String::new(),
            Tone::Muted,
        ),
        LogStatus::Choosing => ("▤", "Choose a container", String::new(), Tone::Muted),
        LogStatus::Connecting => (
            ui::spinner(app.tick),
            "Opening the logs",
            String::new(),
            Tone::Muted,
        ),
        LogStatus::Streaming | LogStatus::Ended if view.only_matching => (
            "▤",
            "No line matches the search",
            String::new(),
            Tone::Muted,
        ),
        LogStatus::Streaming => (
            "▤",
            "No lines yet",
            "Waiting for the container to write".to_owned(),
            Tone::Muted,
        ),
        LogStatus::Ended => ("▤", "No lines", "The log is empty".to_owned(), Tone::Muted),
        LogStatus::Reconnecting(e) => (
            ui::spinner(app.tick),
            "Waiting for the container",
            e.clone(),
            Tone::Warning,
        ),
        LogStatus::Failed(e) => ("✗", "Can't show the logs", e.clone(), Tone::Error),
    };
    let mid = body.y + body.height / 2;
    let line = Line::from_spans(vec![
        Span::styled(format!("{icon} "), theme.accent().bg(bg)),
        Span::styled(heading.to_owned(), super::strong(&theme).bg(bg)),
    ]);
    let w = ui::line_width(&line);
    ui::put(
        cx,
        body.x + body.width.saturating_sub(w) / 2,
        mid.saturating_sub(1),
        body.width,
        &line,
    );
    for (i, text) in ui::wrap(&detail, width.saturating_sub(4).max(10))
        .iter()
        .take(3)
        .enumerate()
    {
        let w = ui::width_of(text);
        let y = mid + u16::try_from(i).unwrap_or(0);
        ui::put_str(
            cx,
            body.x + body.width.saturating_sub(w) / 2,
            y,
            body.width,
            text,
            theme.tone_text(tone).bg(bg),
        );
    }
}

/// Paint the logs in `slot` in `area`.
pub fn render(app: &mut App, cx: &mut PaintCx<'_, '_>, area: Rect, focused: bool, slot: LogsSlot) {
    let theme = app.theme;
    let bg = panel_bg(&theme);
    let palette = crate::ansi::theme_ansi(&theme);
    let Some(view) = app.logs_view(slot) else {
        return;
    };
    let editing = view.searching;
    let body = Rect::new(area.x, area.y, area.width, area.height.saturating_sub(1));
    let width = usize::from(body.width);
    let height = usize::from(body.height);
    let visible = view.visible();
    let mut drawn = Drawn {
        rows: height,
        ..Drawn::default()
    };
    if visible.is_empty() {
        empty(app, view, cx, body);
    } else {
        // The first line when following: as many of the newest lines as fit.
        let mut used = 0;
        let mut bottom = visible.len();
        while bottom > 0 {
            let n = entry_rows(
                view,
                &view.lines[visible[bottom - 1]],
                &theme,
                &palette,
                width,
                bg,
            )
            .len();
            if used + n > height && used > 0 {
                break;
            }
            used += n;
            bottom -= 1;
        }
        let bottom = bottom.min(visible.len() - 1);
        drawn.bottom_top = Some(view.lines[visible[bottom]].seq);
        let top = match (view.follow, view.top) {
            (false, Some(seq)) => visible
                .iter()
                .position(|i| view.lines[*i].seq >= seq)
                .unwrap_or(bottom)
                .min(bottom),
            _ => bottom,
        };
        let mut y = 0;
        for i in &visible[top..] {
            if y >= height {
                break;
            }
            let entry = &view.lines[*i];
            drawn.lines.push(entry.seq);
            for row in entry_rows(view, entry, &theme, &palette, width, bg) {
                if y >= height {
                    break;
                }
                let line = Line::from_spans(
                    row.into_iter()
                        .map(|(t, s)| Span::styled(t, s))
                        .collect::<Vec<_>>(),
                );
                ui::put(
                    cx,
                    body.x,
                    body.y + u16::try_from(y).unwrap_or(0),
                    body.width,
                    &line,
                );
                y += 1;
            }
        }
    }
    footer(
        app,
        cx,
        ui::row(area, area.height.saturating_sub(1)),
        (editing, focused),
        slot,
    );
    if let Some(view) = app.logs_view_mut(slot) {
        view.drawn = drawn;
    }
}

/// The footer: the search (or how to start one) and the stream's numbers.
fn footer(
    app: &App,
    cx: &mut PaintCx<'_, '_>,
    row: Rect,
    (editing, focused): (bool, bool),
    slot: LogsSlot,
) {
    let theme = app.theme;
    let raised = color(theme.raised);
    let Some(view) = app.logs_view(slot) else {
        return;
    };
    ui::fill(cx, row, Style::new().bg(raised));
    let mut left: Vec<Span> = Vec::new();
    if editing || !view.search.is_empty() {
        let (mut spans, bar) = if editing {
            ui::field_or_placeholder(
                &view.search,
                theme.text().bg(raised),
                theme.muted().bg(raised),
                theme.accent().bg(raised),
            )
        } else {
            (
                vec![Span::styled(
                    view.search.value().to_owned(),
                    theme.text().bg(raised),
                )],
                None,
            )
        };
        spans.insert(0, Span::styled(" / ", theme.accent().bg(raised)));
        if editing {
            ui::field_region(
                &app.regions,
                row.x + 3,
                row.y,
                row.width.saturating_sub(3),
                bar,
            );
        }
        left.extend(spans);
        if !view.search.is_empty() {
            let count = view.lines.iter().filter(|e| view.matches(e)).count();
            let tone = if count == 0 {
                Tone::Warning
            } else {
                Tone::Muted
            };
            left.push(Span::styled(
                format!("  {}", ui::plural(count, "match", "matches")),
                theme.tone_text(tone).bg(raised),
            ));
            if view.only_matching {
                left.push(Span::styled("  only matching", theme.accent().bg(raised)));
            }
        }
    } else if focused {
        let key = app
            .keymap
            .key(crate::keymap::Action::Filter)
            .unwrap_or_default();
        left.push(Span::styled(
            format!(" {key} search"),
            theme.muted().bg(raised),
        ));
    }
    let line = Line::from_spans(left);
    ui::put(cx, row.x, row.y, row.width, &line);
    let mut flags = vec![ui::plural(view.lines.len(), "line", "lines")];
    if view.dropped > 0 {
        flags.push(format!("{} dropped", view.dropped));
    }
    if view.wrap {
        flags.push("wrap".to_owned());
    }
    if view.timestamps {
        flags.push("times".to_owned());
    }
    let right = format!("{} ", flags.join(" · "));
    let w = ui::width_of(&right);
    if w + ui::line_width(&line) + 2 < row.width {
        ui::put_str(
            cx,
            row.right() - w,
            row.y,
            w,
            &right,
            theme.muted().bg(raised),
        );
    }
}
