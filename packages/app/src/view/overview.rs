//! The overview's panes: the cluster (server, nodes, pods by phase, CPU
//! and memory with sparklines) and the problems (a list) with the latest
//! Warning events.

use b9s_theme::{Theme, Tone};
use bmux_tui::geometry::Rect;
use bmux_tui::paint::PaintCx;
use bmux_tui::style::{Modifier, Style};
use bmux_tui::text::{Line, Span};
use bmux_tui_components::bar_chart::{
    BarChartComponent, BarChartItem, BarChartPolicy, BarChartStyles,
};
use bmux_tui_components::progress_bar::{
    ProgressBarComponent, ProgressBarPolicy, ProgressBarStyles, ProgressBarValue,
};
use bmux_tui_components::sparkline::{SparklineComponent, SparklinePolicy, SparklineStyles};
use bmux_tui_components::uniform_list::UniformList;

use super::panel_bg;
use crate::metrics::{Availability, Usage, format_bytes};
use crate::overview::{NodeInfo, Summary};
use crate::state::{App, ListKind, ListRegion};
use crate::ui;

/// The cluster pane's title.
pub fn cluster_title(app: &App) -> String {
    ["◎ Cluster", app.context_label(), app.namespace_label()].join(" · ")
}

/// The problems pane's title.
pub fn problems_title(app: &App) -> String {
    let mut parts = vec!["⚠ Problems".to_owned()];
    if let Some(summary) = &app.overview.summary {
        let shown = app.overview.visible.len();
        let total = summary.problems.len();
        parts.push(if shown == total {
            total.to_string()
        } else {
            format!("{shown} of {total}")
        });
    }
    parts.extend(
        app.overview
            .fetched
            .map(|t| super::screens::ago(t, app.now())),
    );
    if let Some(note) = super::screens::feed_note(app.overview.status.as_ref()) {
        parts.push(note.to_owned());
    }
    parts.join(" · ")
}

/// One line of the cluster pane.
enum Row {
    /// Text.
    Text(Line),
    /// A section's header.
    Section(String),
    /// Pods in a phase: a bar.
    Phase {
        label: &'static str,
        count: usize,
        of: usize,
        tone: Tone,
    },
    /// Use and requests of a capacity, with the use's history.
    Gauge {
        label: &'static str,
        used: Option<i64>,
        requested: i64,
        capacity: i64,
        history: Vec<u64>,
        warn: u8,
        bytes: bool,
    },
    /// Nothing.
    Blank,
}

/// Memory, short: `512Mi`, `12.5Gi`.
fn compact_bytes(bytes: i64) -> String {
    const GI: i64 = 1 << 30;
    if bytes.abs() >= GI {
        let tenths = bytes.saturating_mul(10) / GI;
        format!("{}.{}Gi", tenths / 10, tenths % 10)
    } else {
        format_bytes(bytes)
    }
}

/// `used / capacity` as a whole percentage.
fn percent(used: i64, capacity: i64) -> Option<i64> {
    (capacity > 0).then(|| used.saturating_mul(100) / capacity)
}

/// The tone of a percentage against `warn`.
fn percent_tone(value: i64, warn: u8) -> Tone {
    if value >= 100 {
        Tone::Error
    } else if value >= i64::from(warn) {
        Tone::Warning
    } else {
        Tone::Success
    }
}

/// The nodes' line: how many, ready, cordoned.
fn nodes_line(theme: &Theme, bg: bmux_tui::style::Color, summary: &Summary) -> Line {
    let total = summary.nodes.len();
    let ready = summary.nodes.iter().filter(|n| n.ready).count();
    let cordoned = summary.nodes.iter().filter(|n| n.cordoned).count();
    let mut spans = vec![
        Span::styled("Nodes  ", theme.muted().bg(bg)),
        Span::styled(
            ui::plural(total, "node", "nodes"),
            theme.text().bg(bg).add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!(" · {ready} ready"), theme.text().bg(bg)),
    ];
    if ready < total {
        spans.push(Span::styled(
            format!(" · {} not ready", total - ready),
            theme.tone_text(Tone::Error).bg(bg),
        ));
    }
    if cordoned > 0 {
        spans.push(Span::styled(
            format!(" · {cordoned} cordoned"),
            theme.tone_text(Tone::Warning).bg(bg),
        ));
    }
    Line::from_spans(spans)
}

/// Everything the cluster pane shows, top to bottom.
#[allow(clippy::too_many_lines)] // the pane's rows, top to bottom, in one place
fn rows(app: &App, summary: &Summary) -> Vec<Row> {
    let theme = app.theme;
    let bg = panel_bg(&theme);
    let ui_config = &app.config.ui;
    let mut rows = Vec::new();
    let server = app
        .cluster
        .version
        .clone()
        .unwrap_or_else(|| "unknown".to_owned());
    rows.push(Row::Text(Line::from_spans(vec![
        Span::styled("Server ", theme.muted().bg(bg)),
        Span::styled(server, theme.text().bg(bg).add_modifier(Modifier::BOLD)),
        Span::styled(
            format!(
                " · {} · {}",
                ui::plural(summary.workloads, "workload", "workloads"),
                app.namespace_label()
            ),
            theme.muted().bg(bg),
        ),
    ])));
    if summary.nodes_listed {
        rows.push(Row::Text(nodes_line(&theme, bg, summary)));
    } else {
        rows.push(Row::Text(Line::from_spans(vec![Span::styled(
            "Nodes  not allowed to list them",
            theme.muted().bg(bg),
        )])));
    }
    if !summary.hidden.is_empty() {
        let hidden: Vec<String> = summary
            .hidden
            .iter()
            .map(|h| format!("{} ({})", h.plural, h.reason))
            .collect();
        rows.push(Row::Text(Line::from_spans(vec![Span::styled(
            format!("Left out: {}", hidden.join(", ")),
            theme.tone_text(Tone::Warning).bg(bg),
        )])));
    }
    rows.push(Row::Blank);
    let pods = summary.pods;
    rows.push(Row::Section(format!(
        "PODS {}",
        ui::plural(pods.total(), "pod", "pods")
    )));
    for (label, count, tone) in [
        ("running", pods.running, Tone::Success),
        ("pending", pods.pending, Tone::Warning),
        ("failed", pods.failed, Tone::Error),
        ("succeeded", pods.succeeded, Tone::Muted),
        ("unknown", pods.unknown, Tone::Muted),
    ] {
        if count > 0 || matches!(label, "running" | "pending" | "failed") {
            rows.push(Row::Phase {
                label,
                count,
                of: pods.total(),
                tone,
            });
        }
    }
    rows.push(Row::Blank);
    // Usage: the whole cluster, then each node.
    let metrics = &app.metrics;
    let note = match &metrics.availability {
        Availability::Available => format!("every {}s", ui_config.metrics_secs),
        Availability::Unknown => "sampling…".to_owned(),
        Availability::Unavailable => "metrics unavailable (no metrics-server)".to_owned(),
        Availability::Failed(e) => format!("metrics unavailable: {e}"),
    };
    // Requests count the pods in scope: say which when that is not all.
    let scope = app
        .namespace
        .as_deref()
        .map_or_else(String::new, |ns| format!(" · req: pods in {ns}"));
    rows.push(Row::Section(format!("USAGE {note}{scope}")));
    let total = |f: fn(&NodeInfo) -> Usage| {
        summary
            .nodes
            .iter()
            .map(f)
            .fold(Usage::default(), |a, b| Usage {
                cpu: a.cpu + b.cpu,
                mem: a.mem + b.mem,
            })
    };
    let allocatable = total(|n| n.allocatable);
    let requests = total(|n| n.requests);
    let used = metrics.nodes.as_ref().map(|nodes| {
        summary
            .nodes
            .iter()
            .filter_map(|n| nodes.get(&n.name))
            .fold(Usage::default(), |a, b| Usage {
                cpu: a.cpu + b.cpu,
                mem: a.mem + b.mem,
            })
    });
    let history = |f: fn(&Usage) -> i64, samples: &std::collections::VecDeque<Usage>| {
        samples
            .iter()
            .map(|u| u64::try_from(f(u)).unwrap_or(0))
            .collect::<Vec<u64>>()
    };
    rows.push(Row::Gauge {
        label: "cpu",
        used: used.map(|u| u.cpu),
        requested: requests.cpu,
        capacity: allocatable.cpu,
        history: history(|u| u.cpu, &metrics.total),
        warn: ui_config.cpu_warn,
        bytes: false,
    });
    rows.push(Row::Gauge {
        label: "mem",
        used: used.map(|u| u.mem),
        requested: requests.mem,
        capacity: allocatable.mem,
        history: history(|u| u.mem, &metrics.total),
        warn: ui_config.mem_warn,
        bytes: true,
    });
    for node in &summary.nodes {
        rows.push(Row::Blank);
        let (dot, tone) = if node.ready {
            ("●", Tone::Success)
        } else {
            ("●", Tone::Error)
        };
        let mut spans = vec![
            Span::styled(format!("{dot} "), theme.tone_text(tone).bg(bg)),
            Span::styled(
                node.name.clone(),
                theme.text().bg(bg).add_modifier(Modifier::BOLD),
            ),
        ];
        let mut notes = Vec::new();
        if !node.ready {
            notes.push(("not ready".to_owned(), Tone::Error));
        }
        if node.cordoned {
            notes.push(("cordoned".to_owned(), Tone::Warning));
        }
        if !node.roles.is_empty() {
            notes.push((node.roles.join(","), Tone::Muted));
        }
        notes.push((ui::plural(node.pods, "pod", "pods"), Tone::Muted));
        for (text, tone) in notes {
            spans.push(Span::styled(" · ", theme.muted().bg(bg)));
            spans.push(Span::styled(text, theme.tone_text(tone).bg(bg)));
        }
        rows.push(Row::Text(Line::from_spans(spans)));
        let used = metrics.nodes.as_ref().and_then(|n| n.get(&node.name));
        let samples = metrics.history.get(&node.name);
        let empty = std::collections::VecDeque::new();
        let samples = samples.unwrap_or(&empty);
        rows.push(Row::Gauge {
            label: "cpu",
            used: used.map(|u| u.cpu),
            requested: node.requests.cpu,
            capacity: node.allocatable.cpu,
            history: history(|u| u.cpu, samples),
            warn: ui_config.cpu_warn,
            bytes: false,
        });
        rows.push(Row::Gauge {
            label: "mem",
            used: used.map(|u| u.mem),
            requested: node.requests.mem,
            capacity: node.allocatable.mem,
            history: history(|u| u.mem, samples),
            warn: ui_config.mem_warn,
            bytes: true,
        });
    }
    rows
}

/// A gauge of `value` of `total`, in `tone`.
fn gauge(
    app: &App,
    cx: &mut PaintCx<'_, '_>,
    area: Rect,
    id: &str,
    (value, total): (u64, u64),
    tone: Tone,
) {
    let theme = app.theme;
    let bg = panel_bg(&theme);
    let component = ProgressBarComponent::new(
        format!("b9s.overview.{id}"),
        ProgressBarValue::determinate(value.min(total), total),
    )
    .policy(ProgressBarPolicy::bare().symbols("█", "░", "▌"))
    .styles(ProgressBarStyles {
        filled: theme.tone_text(tone).bg(bg),
        empty: theme.border().bg(bg),
        label: theme.text().bg(bg),
        complete: theme.tone_text(tone).bg(bg),
        indeterminate: theme.muted().bg(bg),
        background: Style::new().bg(bg),
    });
    cx.paint_component(&component, area);
}

/// Paint a gauge row.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)] // one row's pieces, left to right
fn gauge_row(
    app: &App,
    cx: &mut PaintCx<'_, '_>,
    area: Rect,
    id: &str,
    label: &str,
    used: Option<i64>,
    (requested, capacity): (i64, i64),
    history: &[u64],
    warn: u8,
    bytes: bool,
) {
    let theme = app.theme;
    let bg = panel_bg(&theme);
    let amount = |v: i64| {
        if bytes {
            compact_bytes(v)
        } else {
            format!("{v}m")
        }
    };
    let mut x = area.x;
    let right = area.right();
    ui::put_str(
        cx,
        x,
        area.y,
        5,
        &format!("  {label}"),
        theme.muted().bg(bg),
    );
    x += 6;
    let room = right.saturating_sub(x);
    // used bar + " 100% " + "req " bar + " 100% ", then the sparkline and
    // the amounts in what is left (the sparkline first).
    let bar = (room.saturating_sub(14 + 20) / 2).clamp(4, 18);
    let used_percent = used.and_then(|u| percent(u, capacity));
    let to_u64 = |v: i64| u64::try_from(v.max(0)).unwrap_or(0);
    if room < bar + 6 {
        return;
    }
    match (used, used_percent) {
        (Some(u), Some(p)) => {
            gauge(
                app,
                cx,
                Rect::new(x, area.y, bar, 1),
                &format!("{id}.used"),
                (to_u64(u), to_u64(capacity)),
                percent_tone(p, warn),
            );
            ui::put_str(
                cx,
                x + bar + 1,
                area.y,
                5,
                &format!("{p:>3}%"),
                theme.tone_text(percent_tone(p, warn)).bg(bg),
            );
        }
        _ => ui::put_str(cx, x, area.y, bar + 5, "  —", theme.muted().bg(bg)),
    }
    x += bar + 6;
    if right.saturating_sub(x) < bar + 10 {
        return;
    }
    ui::put_str(cx, x, area.y, 4, "req ", theme.muted().bg(bg));
    x += 4;
    let req_percent = percent(requested, capacity).unwrap_or(0);
    gauge(
        app,
        cx,
        Rect::new(x, area.y, bar, 1),
        &format!("{id}.req"),
        (to_u64(requested), to_u64(capacity)),
        Tone::Info,
    );
    ui::put_str(
        cx,
        x + bar + 1,
        area.y,
        5,
        &format!("{req_percent:>3}%"),
        theme.muted().bg(bg),
    );
    x += bar + 6;
    let detail = format!(
        "{} / {}",
        used.map_or_else(|| "—".to_owned(), amount),
        amount(capacity)
    );
    let room = right.saturating_sub(x);
    let detail_w = u16::try_from(detail.chars().count() + 1).unwrap_or(u16::MAX);
    // The sparkline as wide as its samples (8 to 40), the amounts after it
    // when they fit.
    let wanted = u16::try_from(history.len().clamp(8, 40) + 1).unwrap_or(41);
    let spark_w = if room >= detail_w + wanted {
        wanted
    } else {
        room.min(41)
    };
    if spark_w >= 8 {
        if !history.is_empty() {
            let component = SparklineComponent::new(format!("b9s.overview.{id}.spark"), history)
                .policy(
                    // Against the capacity: a flat line near the top is full.
                    SparklinePolicy::compact()
                        .window(Some(usize::from(spark_w - 1)))
                        .max(u64::try_from(capacity).ok().filter(|c| *c > 0)),
                )
                .styles(SparklineStyles {
                    normal: theme.accent().bg(bg),
                    latest: theme.accent().bg(bg).add_modifier(Modifier::BOLD),
                    first: theme.accent().bg(bg),
                    high: theme.accent().bg(bg),
                    low: theme.accent().bg(bg),
                    empty: theme.muted().bg(bg),
                    background: Style::new().bg(bg),
                });
            cx.paint_component(&component, Rect::new(x, area.y, spark_w - 1, 1));
        }
        x += spark_w;
    }
    let room = right.saturating_sub(x);
    ui::put_str(
        cx,
        x,
        area.y,
        room,
        &ui::ellipsize(&detail, usize::from(room)),
        theme.muted().bg(bg),
    );
}

/// The cluster pane.
pub fn cluster(app: &mut App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    let Some(summary) = app.overview.summary.clone() else {
        return;
    };
    let theme = app.theme;
    let bg = panel_bg(&theme);
    let rows = rows(app, &summary);
    let height = usize::from(area.height);
    let max_scroll = rows.len().saturating_sub(height);
    if app.overview.scroll > max_scroll {
        app.overview.scroll = max_scroll;
    }
    let scroll = app.overview.scroll;
    for (i, row) in rows.iter().skip(scroll).take(height).enumerate() {
        let y = area.y + u16::try_from(i).unwrap_or(0);
        let line_area = Rect::new(area.x, y, area.width, 1);
        let id = format!("{}", scroll + i);
        match row {
            Row::Blank => {}
            Row::Text(line) => ui::put(cx, area.x, y, area.width, line),
            Row::Section(label) => ui::section(cx, area.x, y, area.width, label, &theme, bg),
            Row::Phase {
                label,
                count,
                of,
                tone,
            } => {
                ui::put_str(
                    cx,
                    area.x,
                    y,
                    12,
                    &format!("  {label}"),
                    theme.muted().bg(bg),
                );
                let count = u64::try_from(*count).unwrap_or(0);
                let items = [BarChartItem::new("", count)];
                let width = area.width.saturating_sub(13).min(48);
                let policy = BarChartPolicy {
                    label_width: 0,
                    separator: "",
                    ..BarChartPolicy::with_values()
                }
                .max(Some(u64::try_from(*of).unwrap_or(0).max(1)));
                let chart = BarChartComponent::new(format!("b9s.overview.phase.{label}"), &items)
                    .policy(policy)
                    .styles(BarChartStyles {
                        label: theme.muted().bg(bg),
                        bar: theme.tone_text(*tone).bg(bg),
                        empty: theme.border().bg(bg),
                        value: theme.text().bg(bg),
                        empty_message: theme.muted().bg(bg),
                    });
                cx.paint_component(&chart, Rect::new(area.x + 12, y, width, 1));
            }
            Row::Gauge {
                label,
                used,
                requested,
                capacity,
                history,
                warn,
                bytes,
            } => gauge_row(
                app,
                cx,
                line_area,
                &id,
                label,
                *used,
                (*requested, *capacity),
                history,
                *warn,
                *bytes,
            ),
        }
    }
}

/// The problems pane: the list, then the latest warnings.
#[allow(clippy::too_many_lines)] // the list and the warnings below it
pub fn problems(app: &mut App, cx: &mut PaintCx<'_, '_>, area: Rect, focused: bool) {
    let Some(summary) = app.overview.summary.clone() else {
        return;
    };
    let theme = app.theme;
    let bg = panel_bg(&theme);
    let visible = app.overview.visible.clone();
    let warnings = &summary.warnings;
    // The list takes what it needs, up to two thirds when there are warnings.
    let wanted = u16::try_from(visible.len().max(1)).unwrap_or(u16::MAX);
    let list_h = if warnings.is_empty() {
        area.height
    } else {
        wanted.min(area.height.saturating_mul(2) / 3).max(1)
    };
    let list_area = Rect::new(area.x, area.y, area.width, list_h);
    app.viewport_rows = usize::from(list_h).max(1);
    if visible.is_empty() {
        let text = if summary.problems.is_empty() {
            "✓ Nothing wrong here"
        } else {
            "Nothing matches the filter"
        };
        ui::put_str(
            cx,
            area.x,
            area.y,
            area.width,
            text,
            theme.tone_text(Tone::Success).bg(bg),
        );
    } else {
        let width = usize::from(area.width);
        let label_w = summary
            .problems
            .iter()
            .map(|p| p.label().chars().count())
            .max()
            .unwrap_or(0)
            .min(width / 2);
        let ns_w = if app.namespace.is_none() {
            summary
                .problems
                .iter()
                .map(|p| p.namespace.as_deref().unwrap_or_default().chars().count())
                .max()
                .unwrap_or(0)
                .min(16)
        } else {
            0
        };
        let problems = &summary.problems;
        let len = visible.len();
        let state = &mut app.overview.list.rows;
        UniformList::new("problems", len).paint(list_area, state, cx, |i, r, selected, cx| {
            let problem = &problems[visible[i]];
            let (fill, text) = super::table::row_styles(&theme, selected, focused);
            ui::fill(cx, r, fill);
            let row_bg = fill.bg.unwrap_or(bg);
            let plain = selected && focused;
            let tone = problem.severity.tone();
            let icon = if tone == Tone::Error { "✗ " } else { "! " };
            let mut spans = vec![
                Span::styled(
                    icon,
                    if plain {
                        text
                    } else {
                        theme.tone_text(tone).bg(row_bg)
                    },
                ),
                Span::styled(
                    ui::pad(&ui::ellipsize(&problem.label(), label_w), label_w),
                    text,
                ),
            ];
            if ns_w > 0 {
                spans.push(Span::styled(
                    format!(
                        "  {}",
                        ui::pad(
                            &ui::ellipsize(problem.namespace.as_deref().unwrap_or_default(), ns_w),
                            ns_w
                        )
                    ),
                    if plain {
                        text
                    } else {
                        theme.muted().bg(row_bg)
                    },
                ));
            }
            spans.push(Span::styled(
                format!("  {}", problem.reason),
                if plain {
                    text
                } else {
                    theme.tone_text(tone).bg(row_bg)
                },
            ));
            if let Some(restarts) = problem.restarts.filter(|r| *r > 0) {
                spans.push(Span::styled(
                    format!("  ↻{restarts}"),
                    if plain {
                        text
                    } else {
                        theme.muted().bg(row_bg)
                    },
                ));
            }
            ui::put(cx, r.x, r.y, r.width, &Line::from_spans(spans));
        });
        let first = app.overview.list.rows.offset();
        app.regions.borrow_mut().lists.push(ListRegion {
            kind: ListKind::Problems,
            rect: list_area,
            first,
            len,
        });
    }
    if warnings.is_empty() || area.height <= list_h + 2 {
        return;
    }
    let mut y = area.y + list_h + 1;
    ui::section(
        cx,
        area.x,
        y,
        area.width,
        &format!("RECENT WARNINGS {}", warnings.len()),
        &theme,
        bg,
    );
    y += 1;
    let now = app.now();
    for warning in warnings {
        if y >= area.bottom() {
            break;
        }
        let age = warning.at.map_or_else(|| "—".to_owned(), |t| t.age_at(now));
        let count = if warning.count > 1 {
            format!(" ×{}", warning.count)
        } else {
            String::new()
        };
        let line = Line::from_spans(vec![
            Span::styled(format!("{age:>4} "), theme.muted().bg(bg)),
            Span::styled(format!("{} ", warning.object), theme.text().bg(bg)),
            Span::styled(
                format!("{}{count} ", warning.reason),
                theme.tone_text(Tone::Warning).bg(bg),
            ),
            Span::styled(warning.message.clone(), theme.muted().bg(bg)),
        ]);
        ui::put(cx, area.x, y, area.width, &line);
        y += 1;
    }
}
