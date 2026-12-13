//! The detail panes: the selected resource's Describe, YAML and Events
//! tabs, and the selected event.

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

/// The tab row: each tab a button for its action.
fn tabs(app: &App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    let theme = app.theme;
    let bg = panel_bg(&theme);
    ui::fill(cx, area, Style::new().bg(bg));
    let mut x = area.x;
    for tab in DetailTab::ALL {
        let key = app.keymap.key(tab.action()).unwrap_or_default();
        let active = app.resources.detail.tab == tab;
        let label = format!(" {} ", tab.label());
        let spans = vec![
            Span::styled(key, theme.muted().bg(bg).add_modifier(Modifier::DIM)),
            Span::styled(
                label,
                if active {
                    theme
                        .accent()
                        .bg(bg)
                        .add_modifier(Modifier::BOLD | Modifier::UNDERLINE)
                } else {
                    theme.muted().bg(bg)
                },
            ),
        ];
        let line = Line::from_spans(spans);
        let w = ui::line_width(&line);
        if x + w > area.right() {
            break;
        }
        ui::put(cx, x, area.y, w, &line);
        super::chrome::press(app, cx, tab.action(), Rect::new(x, area.y, w, 1));
        x += w + 1;
    }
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
pub fn resource(app: &mut App, cx: &mut PaintCx<'_, '_>, area: Rect, _focused: bool) {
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
    let detail = &app.resources.detail;
    let lines = match (detail.tab, &detail.object) {
        (DetailTab::Events, _) => match &detail.events {
            Loadable::Ready(events) if events.is_empty() => {
                return state_line(
                    app,
                    cx,
                    body,
                    "No events (they expire after an hour)",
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
