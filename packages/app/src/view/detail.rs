//! The detail panes: the selected resource's Describe, YAML and Events
//! tabs (and Logs and Shell where they apply), and the selected event.

use b9s_kube::models::{Object, Timestamp};
use b9s_theme::{Theme, Tone};
use bmux_tui::geometry::Rect;
use bmux_tui::paint::PaintCx;
use bmux_tui::style::{Modifier, Style};
use bmux_tui::text::{Line, Span};

use super::panel_bg;
use crate::describe::{self, Line as DLine};
use crate::state::{App, DetailTab, Loadable};
use crate::ui;
use crate::writes::LineTone;

/// The tab row: each tab a button for its action (its key before it,
/// when every tab fits with its key).
fn tabs(app: &App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    let theme = app.theme;
    let bg = panel_bg(&theme);
    ui::fill(cx, area, Style::new().bg(bg));
    let shown = app.detail_tab();
    let release = app.release_target().is_some();
    let tabs: Vec<(DetailTab, String)> = app
        .detail_tabs()
        .into_iter()
        .map(|tab| (tab, app.keymap.key(tab.action()).unwrap_or_default()))
        .collect();
    let full: u16 = tabs
        .iter()
        .map(|(tab, key)| ui::width_of(key) + ui::width_of(tab_label(*tab, release)) + 3)
        .sum();
    // Narrow: no keys, and the labels' padding parts them.
    let keys = full <= area.width + 1;
    let gap = u16::from(keys);
    let mut x = area.x;
    for (tab, key) in tabs {
        let active = shown == tab;
        let label = format!(" {} ", tab_label(tab, release));
        let mut spans = Vec::new();
        if keys {
            spans.push(Span::styled(
                key,
                theme.muted().bg(bg).add_modifier(Modifier::DIM),
            ));
        }
        spans.push(Span::styled(
            label,
            if active {
                theme
                    .accent()
                    .bg(bg)
                    .add_modifier(Modifier::BOLD | Modifier::UNDERLINE)
            } else {
                theme.muted().bg(bg)
            },
        ));
        let line = Line::from_spans(spans);
        let w = ui::line_width(&line);
        if x + w > area.right() {
            break;
        }
        ui::put(cx, x, area.y, w, &line);
        super::chrome::press(app, cx, tab.action(), Rect::new(x, area.y, w, 1));
        x += w + gap;
    }
}

/// A tab's label: a Helm release's Describe is its Summary.
const fn tab_label(tab: DetailTab, release: bool) -> &'static str {
    match tab {
        DetailTab::Describe if release => "Summary",
        tab => tab.label(),
    }
}

/// A preview line's style (diffs).
const fn preview_style(theme: &Theme, tone: LineTone) -> Style {
    match tone {
        LineTone::Text => theme.text(),
        LineTone::Muted => theme.muted(),
        LineTone::Heading => theme.accent().add_modifier(Modifier::BOLD),
        LineTone::Warning => theme.tone_text(Tone::Warning),
        LineTone::Error => theme.tone_text(Tone::Error).add_modifier(Modifier::BOLD),
        LineTone::Added => theme.tone_text(Tone::Success),
        LineTone::Removed => theme.tone_text(Tone::Error),
    }
}

/// A Helm release's tabs: Summary, History, Values, Manifest, Diff.
fn release(app: &mut App, cx: &mut PaintCx<'_, '_>, body: Rect, tab: DetailTab) {
    let theme = app.theme;
    let bg = panel_bg(&theme);
    let width = usize::from(body.width);
    let height = usize::from(body.height);
    let now = app.now();
    let key = |action| app.keymap.key(action).unwrap_or_default();
    let note = |text: String| Line::from_spans(vec![Span::styled(text, theme.muted().bg(bg))]);
    let detail = match &app.resources.detail.release {
        Loadable::Ready(detail) => detail,
        Loadable::Failed(e) => {
            let e = e.clone();
            return state_line(app, cx, body, &e, Tone::Error);
        }
        Loadable::Idle | Loadable::Loading => {
            let text = format!("{} Decoding the release…", ui::spinner(app.tick));
            return state_line(app, cx, body, &text, Tone::Muted);
        }
    };
    let scroll = app.resources.detail.scroll;
    let lines: Vec<Line> = match tab {
        DetailTab::History => detail
            .history(now)
            .into_iter()
            .map(|(text, tone)| {
                let style = tone
                    .map_or_else(|| theme.text(), |t| theme.tone_text(t))
                    .bg(bg);
                Line::from_spans(vec![Span::styled(ui::ellipsize(&text, width), style)])
            })
            .collect(),
        DetailTab::Values => {
            let which = if detail.computed {
                "every value (chart defaults with the user's)"
            } else {
                "the values supplied at install or upgrade"
            };
            let mut lines = vec![note(format!(
                "# revision {}: {which} · {} toggles",
                detail.latest().revision(),
                key(crate::keymap::Action::HelmComputedValues)
            ))];
            lines.extend(yaml(
                &theme,
                &detail.values,
                scroll.saturating_sub(1),
                height,
            ));
            lines
        }
        DetailTab::Manifest => {
            let mut lines = vec![note(format!(
                "# revision {}: the manifest Helm applied",
                detail.latest().revision()
            ))];
            lines.extend(yaml(
                &theme,
                &detail.manifest,
                scroll.saturating_sub(1),
                height,
            ));
            lines
        }
        DetailTab::Diff => {
            let mut lines = vec![note(format!(
                "{} · {} manifest or values · {} another revision",
                detail.diff_title(),
                key(crate::keymap::Action::HelmDiffValues),
                key(crate::keymap::Action::HelmDiffRevision)
            ))];
            lines.extend(detail.diff_lines.iter().map(|l| {
                Line::from_spans(vec![Span::styled(
                    ui::ellipsize(&l.text, width),
                    preview_style(&theme, l.tone).bg(bg),
                )])
            }));
            lines
        }
        _ => describe_lines(&theme, &detail.summary(now), width),
    };
    scrolled(cx, body, &lines, &mut app.resources.detail.scroll);
}

/// Argo's tabs: an app's Summary, Resources and History (the last two
/// with a cursor; marked resources sync alone), an `ApplicationSet`'s or
/// `AppProject`'s Summary, a rollout's Steps and Analysis.
#[allow(clippy::too_many_lines)] // one arm per tab
fn argo(app: &mut App, cx: &mut PaintCx<'_, '_>, body: Rect, tab: DetailTab, focused: bool) {
    use b9s_kube::models::argo as cd;
    let theme = app.theme;
    let bg = panel_bg(&theme);
    let width = usize::from(body.width);
    let now = app.now();
    let Some(object) = app.argo_object().cloned() else {
        if let Loadable::Failed(e) = &app.resources.detail.object {
            let e = e.clone();
            state_line(app, cx, body, &e, Tone::Error);
        } else {
            let text = format!("{} Loading…", ui::spinner(app.tick));
            state_line(app, cx, body, &text, Tone::Muted);
        }
        return;
    };
    let kind = object.kind().unwrap_or_default().to_owned();
    let key = |action| app.keymap.key(action).unwrap_or_default();
    let note = |text: String| Line::from_spans(vec![Span::styled(text, theme.muted().bg(bg))]);
    let lines: Vec<Line> = match tab {
        DetailTab::ArgoSummary if kind == cd::APPLICATION_SET => describe_lines(
            &theme,
            &crate::argo::appset_summary(&object, &app.resources.detail.related),
            width,
        ),
        DetailTab::ArgoSummary if kind == cd::APP_PROJECT => {
            describe_lines(&theme, &crate::argo::project_summary(&object), width)
        }
        DetailTab::ArgoSummary => {
            describe_lines(&theme, &crate::argo::app_summary(&object, now), width)
        }
        DetailTab::RolloutSteps => {
            describe_lines(&theme, &crate::argo::steps_lines(&object, now), width)
        }
        DetailTab::RolloutAnalysis => describe_lines(
            &theme,
            &crate::argo::analysis_lines(&object, &app.resources.detail.related, now),
            width,
        ),
        DetailTab::ArgoResources | DetailTab::ArgoHistory => {
            let resources = tab == DetailTab::ArgoResources;
            let rows: Vec<(String, Option<Tone>, bool)> = if resources {
                let marks = &app.resources.detail.argo_marks;
                cd::resources(object.value())
                    .iter()
                    .map(|r| {
                        let tone = if r.requires_pruning || r.out_of_sync() {
                            Some(Tone::Warning)
                        } else {
                            crate::argo::status_tone(&r.health).filter(|t| *t != Tone::Success)
                        };
                        (
                            crate::argo::resource_line(r),
                            tone,
                            marks.contains(&r.key()),
                        )
                    })
                    .collect()
            } else {
                cd::history(object.value())
                    .iter()
                    .map(|h| (crate::argo::history_line(h, now), None, false))
                    .collect()
            };
            let cursor = app
                .resources
                .detail
                .argo_cursor
                .min(rows.len().saturating_sub(1));
            app.resources.detail.argo_cursor = cursor;
            let head = if resources {
                let marked = app.resources.detail.argo_marks.len();
                note(format!(
                    "  {:<22} {:<40} {:<10} {:<12} {}",
                    "KIND",
                    "NAMESPACE/NAME",
                    "SYNC",
                    "HEALTH",
                    if marked > 0 {
                        format!(
                            "{marked} marked · {} syncs",
                            key(crate::keymap::Action::ArgoSync)
                        )
                    } else {
                        String::new()
                    }
                ))
            } else {
                note(format!(
                    "  {:>4}  {:<24} {:<20} {}   {} rolls back to it",
                    "ID",
                    "REVISION",
                    "DEPLOYED",
                    "BY",
                    key(crate::keymap::Action::ArgoRollback)
                ))
            };
            if rows.is_empty() {
                ui::put(cx, body.x, body.y, body.width, &head);
                let text = if resources {
                    "No managed resources yet"
                } else {
                    "No deployments yet"
                };
                return state_line(app, cx, ui::row(body, 1), text, Tone::Muted);
            }
            // Keep the cursor in view.
            let height = usize::from(body.height).saturating_sub(1).max(1);
            let scroll = &mut app.resources.detail.scroll;
            if cursor < *scroll {
                *scroll = cursor;
            } else if cursor >= *scroll + height {
                *scroll = cursor + 1 - height;
            }
            let scroll = *scroll;
            ui::put(cx, body.x, body.y, body.width, &head);
            for (i, (text, tone, marked)) in rows.iter().enumerate().skip(scroll).take(height) {
                let y = body.y + 1 + u16::try_from(i - scroll).unwrap_or(0);
                let selected = i == cursor;
                let (fill, plain) = super::table::row_styles(&theme, selected, focused);
                let row_bg = fill.bg.unwrap_or(bg);
                ui::fill(cx, Rect::new(body.x, y, body.width, 1), fill);
                let style = match tone {
                    Some(t) if !(selected && focused) => theme.tone_text(*t).bg(row_bg),
                    _ => plain,
                };
                let mark = if *marked { "✓ " } else { "  " };
                ui::put(
                    cx,
                    body.x,
                    y,
                    body.width,
                    &Line::from_spans(vec![
                        Span::styled(mark, theme.tone_text(Tone::Special).bg(row_bg)),
                        Span::styled(ui::ellipsize(text, width.saturating_sub(2)), style),
                    ]),
                );
            }
            return;
        }
        _ => Vec::new(),
    };
    scrolled(cx, body, &lines, &mut app.resources.detail.scroll);
}

/// Description lines as styled lines.
pub fn describe_lines(theme: &Theme, lines: &[DLine], width: usize) -> Vec<Line> {
    let bg = panel_bg(theme);
    let key_style = theme.muted().bg(bg);
    let mut out = Vec::new();
    for line in lines {
        match line {
            DLine::Section(title) => {
                if !out.is_empty() {
                    out.push(Line::from_spans(vec![Span::styled(
                        String::new(),
                        key_style,
                    )]));
                }
                out.push(Line::from_spans(vec![Span::styled(
                    title.clone(),
                    theme.accent().bg(bg).add_modifier(Modifier::BOLD),
                )]));
            }
            DLine::Field {
                indent,
                key,
                value,
                tone,
            } => {
                let pad = "  ".repeat(*indent);
                let head = format!("{pad}{key}: ");
                let room = width.saturating_sub(ui::width_of(&head).into());
                let style = tone.map_or(theme.text().bg(bg), |t| theme.tone_text(t).bg(bg));
                out.push(Line::from_spans(vec![
                    Span::styled(head, key_style),
                    Span::styled(ui::ellipsize(value, room), style),
                ]));
            }
            DLine::Item { indent, text, tone } => {
                let pad = "  ".repeat(*indent);
                let style = tone.map_or(theme.text().bg(bg), |t| theme.tone_text(t).bg(bg));
                out.push(Line::from_spans(vec![Span::styled(
                    ui::ellipsize(&format!("{pad}{text}"), width),
                    style,
                )]));
            }
        }
    }
    out
}

/// Paint `lines` from `scroll`, clamping it (layout write-back).
fn scrolled(cx: &mut PaintCx<'_, '_>, area: Rect, lines: &[Line], scroll: &mut usize) {
    let height = usize::from(area.height);
    *scroll = (*scroll).min(lines.len().saturating_sub(height));
    for (i, line) in lines.iter().skip(*scroll).take(height).enumerate() {
        let y = area.y + u16::try_from(i).unwrap_or(u16::MAX);
        ui::put(cx, area.x, y, area.width, line);
    }
}

/// YAML lines, highlighted when the highlighter knows YAML.
fn yaml(theme: &Theme, lines: &[String], scroll: usize, height: usize) -> Vec<Line> {
    use bmux_syntax_render::{SyntaxColor, SyntaxHighlighter, SyntaxPalette};
    let bg = panel_bg(theme);
    let syntax = |rgb: b9s_theme::Rgb| SyntaxColor::Rgb(rgb.r, rgb.g, rgb.b);
    let highlighter = SyntaxHighlighter::with_palette(SyntaxPalette {
        text: syntax(theme.text),
        comment: syntax(theme.muted),
        keyword: syntax(theme.accent),
        function: syntax(theme.accent2),
        variable: syntax(theme.accent),
        string: syntax(theme.success),
        number: syntax(theme.warning),
        type_name: syntax(theme.special),
        operator: syntax(theme.muted),
        punctuation: syntax(theme.muted),
        ..SyntaxPalette::default()
    });
    let highlight = highlighter.can_highlight("yaml");
    // Only the lines in view are highlighted; the rest stay plain (they are
    // never painted).
    lines
        .iter()
        .enumerate()
        .map(|(i, text)| {
            if highlight && i >= scroll && i < scroll + height {
                let spans = highlighter
                    .highlight_line("yaml", text)
                    .into_iter()
                    .map(|mut span| {
                        span.style = span.style.bg(bg);
                        span
                    })
                    .collect::<Vec<Span>>();
                Line::from_spans(spans)
            } else {
                Line::from_spans(vec![Span::styled(text.clone(), theme.text().bg(bg))])
            }
        })
        .collect()
}

/// Events as lines: age, type, reason, message.
fn event_lines(theme: &Theme, events: &[Object], width: usize, now: Timestamp) -> Vec<Line> {
    let bg = panel_bg(theme);
    events
        .iter()
        .map(|e| {
            let age =
                crate::browse::event_time(e).map_or_else(|| "?".to_owned(), |t| t.age_at(now));
            let kind = e.str_at("/type").unwrap_or_default();
            let tone = describe::event_tone(kind).unwrap_or(Tone::Muted);
            let reason = e.str_at("/reason").unwrap_or_default();
            let message = e.str_at("/message").unwrap_or_default().replace('\n', " ");
            let head = format!("{age:>6}  ");
            let reason = format!("{reason:<20} ");
            let room = width.saturating_sub(head.len() + 9 + reason.chars().count());
            Line::from_spans(vec![
                Span::styled(head, theme.muted().bg(bg)),
                Span::styled(format!("{kind:<8} "), theme.tone_text(tone).bg(bg)),
                Span::styled(reason, theme.text().bg(bg).add_modifier(Modifier::BOLD)),
                Span::styled(ui::ellipsize(&message, room), theme.text().bg(bg)),
            ])
        })
        .collect()
}

/// A one-line state (loading, failed, empty).
fn state_line(app: &App, cx: &mut PaintCx<'_, '_>, area: Rect, text: &str, tone: Tone) {
    let bg = panel_bg(&app.theme);
    for (i, line) in ui::wrap(text, usize::from(area.width)).iter().enumerate() {
        let y = area.y + u16::try_from(i).unwrap_or(u16::MAX);
        if y >= area.bottom() {
            break;
        }
        ui::put_str(
            cx,
            area.x,
            y,
            area.width,
            line,
            app.theme.tone_text(tone).bg(bg),
        );
    }
}

/// The selected resource's detail.
pub fn resource(app: &mut App, cx: &mut PaintCx<'_, '_>, area: Rect, focused: bool) {
    let theme = app.theme;
    tabs(app, cx, ui::row(area, 0));
    let body = Rect::new(
        area.x,
        area.y + 2,
        area.width,
        area.height.saturating_sub(2),
    );
    if body.height == 0 {
        return;
    }
    let width = usize::from(body.width);
    let height = usize::from(body.height);
    let loading = format!("{} Loading…", ui::spinner(app.tick));
    let tab = app.detail_tab();
    match tab {
        DetailTab::Logs if app.logs.is_some() => {
            let focused = focused && app.keys_focus() == crate::state::Focus::Logs;
            return super::logs::render(app, cx, body, focused, crate::logs::LogsSlot::Tab);
        }
        DetailTab::Logs => {
            let text = format!("{} Opening the logs…", ui::spinner(app.tick));
            return state_line(app, cx, body, &text, Tone::Muted);
        }
        DetailTab::Shell => {
            let list = app.tab_sessions();
            return match app.tab_session() {
                Some(shown) => super::shell::render(app, cx, body, focused, (&list, shown)),
                None => super::shell::prompt(app, cx, body),
            };
        }
        _ => {}
    }
    if app.release_target().is_some() {
        return release(app, cx, body, tab);
    }
    if matches!(
        tab,
        DetailTab::ArgoSummary
            | DetailTab::ArgoResources
            | DetailTab::ArgoHistory
            | DetailTab::RolloutSteps
            | DetailTab::RolloutAnalysis
    ) {
        return argo(app, cx, body, tab, focused);
    }
    let detail = &app.resources.detail;
    let lines = match (tab, &detail.object) {
        (DetailTab::Events, _) => match &detail.events {
            Loadable::Ready(events) if events.is_empty() => {
                return state_line(
                    app,
                    cx,
                    body,
                    "No events (the API server keeps them for an hour by default)",
                    Tone::Muted,
                );
            }
            Loadable::Ready(events) => event_lines(&theme, events, width, app.now()),
            Loadable::Failed(e) => return state_line(app, cx, body, e, Tone::Error),
            Loadable::Idle | Loadable::Loading => {
                return state_line(app, cx, body, &loading, Tone::Muted);
            }
        },
        (_, Loadable::Failed(e)) => return state_line(app, cx, body, e, Tone::Error),
        (_, Loadable::Idle | Loadable::Loading) => {
            return state_line(app, cx, body, &loading, Tone::Muted);
        }
        (DetailTab::Describe, Loadable::Ready(object)) => {
            let reveal = app.secret_revealed();
            describe_lines(
                &theme,
                &describe::describe_with(object, app.now(), reveal),
                width,
            )
        }
        (DetailTab::Yaml, Loadable::Ready(_)) => {
            let scroll = detail.scroll.min(detail.yaml.len().saturating_sub(height));
            yaml(&theme, &detail.yaml, scroll, height)
        }
        (
            DetailTab::Logs
            | DetailTab::Shell
            | DetailTab::History
            | DetailTab::Values
            | DetailTab::Manifest
            | DetailTab::Diff
            | DetailTab::ArgoSummary
            | DetailTab::ArgoResources
            | DetailTab::ArgoHistory
            | DetailTab::RolloutSteps
            | DetailTab::RolloutAnalysis,
            Loadable::Ready(_),
        ) => return,
    };
    scrolled(cx, body, &lines, &mut app.resources.detail.scroll);
}

/// The selected event.
pub fn event(app: &mut App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    let Some(event) = app.selected_event() else {
        return;
    };
    let lines = describe::describe(event, app.now());
    let lines = describe_lines(&app.theme, &lines, usize::from(area.width));
    scrolled(cx, area, &lines, &mut app.events.scroll);
}
