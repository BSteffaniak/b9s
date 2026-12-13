//! Logs (the detail's Logs tab, or a popped-out pane): lines with a level
//! gutter, structured lines compact, colored per source and with ANSI
//! colors in the theme's, query matches highlighted, wrapped or cut (see
//! [`crate::log_layout`]), and a footer with the query and the stream's
//! state.

use b9s_logs::Level;
use b9s_theme::Tone;
use bmux_tui::geometry::Rect;
use bmux_tui::paint::PaintCx;
use bmux_tui::style::Style;
use bmux_tui::text::{Line, Span};

use super::panel_bg;
use crate::log_layout::{self, Styles};
use crate::logs::{Drawn, LogStatus, LogsSlot, LogsView};
use crate::state::App;
use crate::ui;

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
/// 1000 · E 3 · W 12`), for titles.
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
    let errors = view.count(Level::Error) + view.count(Level::Fatal);
    let warnings = view.count(Level::Warn);
    if errors > 0 {
        parts.push(format!("E {errors}"));
    }
    if warnings > 0 {
        parts.push(format!("W {warnings}"));
    }
    parts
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
        LogStatus::Streaming | LogStatus::Ended if view.only_matching => {
            ("▤", "No line matches the query", String::new(), Tone::Muted)
        }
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

/// Draw the shown lines from the top (or, following, so the newest line
/// ends at the bottom), in rows: a wrapped line takes several, and the top
/// may be partway into a line.
fn lines(
    view: &LogsView,
    cx: &mut PaintCx<'_, '_>,
    body: Rect,
    styles: &Styles,
    drawn: &mut Drawn,
) {
    let width = usize::from(body.width);
    let height = usize::from(body.height);
    let visible = view.visible();
    let rows_of = |i: usize| log_layout::count(view, &view.lines[visible.index(i)], width);
    // The top when following: as many of the newest rows as fit.
    let mut need = height.max(1);
    let mut bottom = (visible.len() - 1, 0);
    let mut i = visible.len();
    while i > 0 {
        i -= 1;
        let n = rows_of(i);
        if n >= need {
            bottom = (i, n - need);
            break;
        }
        need -= n;
        bottom = (i, 0);
    }
    let seq = |i: usize| view.lines[visible.index(i)].seq;
    drawn.bottom_top = Some((seq(bottom.0), bottom.1));
    let top = match (view.follow, view.top) {
        (false, Some((at, row))) => {
            let p = view.position(&visible, at);
            (p, row.min(rows_of(p).saturating_sub(1))).min(bottom)
        }
        _ => bottom,
    };
    drawn.top = Some((seq(top.0), top.1));
    let mut y = 0;
    let mut skip = top.1;
    for i in top.0..visible.len() {
        if y >= height {
            break;
        }
        let entry = &view.lines[visible.index(i)];
        drawn.lines.push(entry.seq);
        for row in log_layout::rows(view, entry, width, styles, true)
            .into_iter()
            .skip(skip)
        {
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
            drawn.rows_seq.push(Some(entry.seq));
            y += 1;
        }
        skip = 0;
    }
}

/// Paint the logs in `slot` in `area`.
pub fn render(app: &mut App, cx: &mut PaintCx<'_, '_>, area: Rect, focused: bool, slot: LogsSlot) {
    let theme = app.theme;
    let styles = Styles::new(&theme, panel_bg(&theme));
    let Some(view) = app.logs_view(slot) else {
        return;
    };
    let editing = view.searching;
    let body = Rect::new(area.x, area.y, area.width, area.height.saturating_sub(1));
    let footer_row = ui::row(area, area.height.saturating_sub(1));
    let mut drawn = Drawn {
        rows: usize::from(body.height),
        width: usize::from(body.width),
        body: Some(body),
        footer: Some(footer_row),
        ..Drawn::default()
    };
    if view.visible().is_empty() {
        empty(app, view, cx, body);
    } else {
        lines(view, cx, body, &styles, &mut drawn);
    }
    footer(app, cx, footer_row, (editing, focused), slot);
    app.regions.borrow_mut().logs.push((slot, body));
    if let Some(view) = app.logs_view_mut(slot) {
        view.drawn = drawn;
    }
}

/// The footer: the query (or how to start one) and the stream's numbers.
fn footer(
    app: &App,
    cx: &mut PaintCx<'_, '_>,
    row: Rect,
    (editing, focused): (bool, bool),
    slot: LogsSlot,
) {
    let theme = app.theme;
    let raised = b9s_theme::color(theme.raised);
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
        if let Some(problem) = view.query.problems.first() {
            left.push(Span::styled(
                format!("  ⚠ {problem}"),
                theme.tone_text(Tone::Warning).bg(raised),
            ));
        } else if !view.query.is_empty() {
            let count = view.matches.hits.len();
            let tone = if count == 0 {
                Tone::Warning
            } else {
                Tone::Muted
            };
            left.push(Span::styled(
                format!("  {}", ui::plural(count, "match", "matches")),
                theme.tone_text(tone).bg(raised),
            ));
        }
        if view.only_matching && !view.query.is_empty() {
            left.push(Span::styled("  only matching", theme.accent().bg(raised)));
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
    flags.push(match view.wrap {
        b9s_config::WrapMode::Off if view.hscroll > 0 => format!("cut →{}", view.hscroll),
        b9s_config::WrapMode::Off => "cut".to_owned(),
        b9s_config::WrapMode::Soft => "wrap".to_owned(),
        b9s_config::WrapMode::Hard => "wrap hard".to_owned(),
    });
    if view.raw {
        flags.push("raw".to_owned());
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
