// Copied from bdag (packages/app/src/view/assistant.rs); keep in sync until the
// shared shell is extracted. The idle hint and the placeholders are b9s's.
//! The assistant panel: transcript, permission prompts, composer.

use b9s_assistant_models::TranscriptItem;
use b9s_theme::{Theme, Tone, color};
use bmux_tui::geometry::Rect;
use bmux_tui::paint::PaintCx;
use bmux_tui::style::{Modifier, Style};
use bmux_tui::text::{Line, Span};

use super::panel_bg;
use crate::assistant::Status;
use crate::keymap::Action;
use crate::state::{App, Focus};
use crate::ui;

/// A heading and a line, in the middle of `area`.
fn note(
    cx: &mut PaintCx<'_, '_>,
    area: Rect,
    theme: &Theme,
    heading: &str,
    body: &str,
    tone: Tone,
) {
    let bg = panel_bg(theme);
    let width = usize::from(area.width.saturating_sub(2)).max(8);
    let mut lines = vec![(heading.to_owned(), super::strong(theme).bg(bg))];
    lines.extend(
        ui::wrap(body, width)
            .into_iter()
            .map(|l| (l, theme.tone_text(tone).bg(bg))),
    );
    let top = area.y
        + area
            .height
            .saturating_sub(u16::try_from(lines.len()).unwrap_or(0))
            / 2;
    for (i, (text, style)) in lines.iter().enumerate() {
        let y = top + u16::try_from(i).unwrap_or(0);
        if y >= area.bottom() {
            break;
        }
        let x = area.x + area.width.saturating_sub(ui::width_of(text)) / 2;
        ui::put_str(cx, x, y, area.width, text, *style);
    }
}

/// Render the panel into `area`.
#[allow(clippy::too_many_lines)] // the panel's states, transcript and composer in one place
/// The dock's title: the model and the cost so far.
pub fn title(app: &App) -> Line {
    let theme = app.theme;
    let bg = panel_bg(&theme);
    let panel = &app.assistant;
    let mut title = vec![Span::styled(" ✦ Assistant", theme.title().bg(bg))];
    if let Some(model) = panel
        .model_choice()
        .map(|m| m.label)
        .or_else(|| panel.transcript.as_ref().and_then(|t| t.model.clone()))
    {
        title.push(Span::styled(format!("  {model}"), theme.muted().bg(bg)));
    }
    if let Some(cost) = panel.transcript.as_ref().and_then(|t| t.cost.clone()) {
        title.push(Span::styled(format!("  {cost}"), theme.muted().bg(bg)));
    }
    title.push(Span::styled(" ", theme.muted().bg(bg)));
    Line::from_spans(title)
}

/// Paint the dock inside its border (`area` with the border, `inner`
/// without).
pub fn render(app: &App, cx: &mut PaintCx<'_, '_>, area: Rect, inner: Rect) {
    super::pane_region(app, crate::state::Focus::Assistant, area);
    let theme = app.theme;
    let bg = panel_bg(&theme);
    let panel = &app.assistant;
    if inner.height < 4 {
        return;
    }
    let composer_h: u16 = 3;
    let body = Rect::new(
        inner.x,
        inner.y,
        inner.width,
        inner.height.saturating_sub(composer_h),
    );
    match &panel.status {
        Status::Off(reason) => {
            note(cx, body, &theme, "✦ Assistant off", reason, Tone::Muted);
            return;
        }
        Status::Unavailable(reason) => {
            note(cx, body, &theme, "✗ Bcode unavailable", reason, Tone::Error);
            return;
        }
        Status::Idle | Status::Connecting if panel.transcript.is_none() => {
            note(
                cx,
                body,
                &theme,
                &format!("{} connecting to Bcode…", ui::spinner(app.tick)),
                "",
                Tone::Muted,
            );
            composer(
                app,
                cx,
                Rect::new(inner.x, body.bottom(), inner.width, composer_h),
            );
            return;
        }
        _ => {}
    }
    let (lines, toggles) = transcript_lines(app, &theme, usize::from(body.width));
    if lines.is_empty() {
        let access = app.assistant_access();
        let hint = format!(
            "Ask about what you see. The assistant reads objects, events, logs, the graph, RBAC and Helm releases (never Secret values); writes always ask you first.\n\ncontext: {}{} · assistant access: {}",
            app.context_label(),
            if app.context.protected {
                " (protected)"
            } else {
                ""
            },
            access.as_str()
        );
        for (y, line) in (body.y + 1..body.bottom()).zip(ui::wrap(&hint, usize::from(body.width))) {
            ui::put_str(cx, body.x, y, body.width, &line, theme.muted().bg(bg));
        }
    } else {
        let height = usize::from(body.height);
        let max_scroll = lines.len().saturating_sub(height);
        let scroll = panel.scroll.min(max_scroll);
        let end = lines.len() - scroll;
        let start = end.saturating_sub(height);
        for (i, line) in lines[start..end].iter().enumerate() {
            ui::put(
                cx,
                body.x,
                body.y + u16::try_from(i).unwrap_or(0),
                body.width,
                line,
            );
        }
        // A click on "▸ thinking" folds or unfolds it.
        for (row, item) in toggles {
            if (start..end).contains(&row) {
                let y = body.y + u16::try_from(row - start).unwrap_or(0);
                let rect = Rect::new(body.x, y, ui::line_width(&lines[row]).min(body.width), 1);
                app.regions.borrow_mut().reasoning.push((item, rect));
                crate::view::pointer::action(cx, rect);
            }
        }
    }
    composer(
        app,
        cx,
        Rect::new(inner.x, body.bottom(), inner.width, composer_h),
    );
}

fn composer(app: &App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    let theme = app.theme;
    let raised = color(theme.raised);
    let panel = &app.assistant;
    let focused = app.focus == Focus::Assistant;
    ui::put_str(
        cx,
        area.x,
        area.y,
        area.width,
        &"─".repeat(usize::from(area.width)),
        theme.border().bg(panel_bg(&theme)),
    );
    let row = Rect::new(
        area.x,
        area.y + 1,
        area.width,
        area.height.saturating_sub(1),
    );
    ui::fill(cx, row, Style::new().bg(raised));
    let key = |action: Action| app.keymap.key(action);
    let status = if panel.busy() {
        key(Action::AssistantEscape).map_or_else(
            || format!("{} working…", ui::spinner(app.tick)),
            |k| format!("{} working… {k} stops", ui::spinner(app.tick)),
        )
    } else if let Status::Ready(runtime) = &panel.status {
        runtime.clone()
    } else if matches!(panel.status, Status::Connecting | Status::Idle) {
        format!("{} connecting…", ui::spinner(app.tick))
    } else {
        String::new()
    };
    let text = panel.composer.value();
    let shown = if text.is_empty() {
        Span::styled(panel.composer.placeholder.clone(), theme.muted().bg(raised))
    } else {
        // Show the tail of long input.
        let w = usize::from(area.width.saturating_sub(4));
        let chars: Vec<char> = text.chars().collect();
        let tail: String = chars[chars.len().saturating_sub(w)..].iter().collect();
        Span::styled(tail, theme.text().bg(raised))
    };
    ui::put(
        cx,
        row.x,
        row.y,
        row.width,
        &Line::from_spans(vec![
            Span::styled("› ", theme.accent().bg(raised)),
            shown,
            Span::styled(if focused { "▏" } else { "" }, theme.accent().bg(raised)),
        ]),
    );
    if row.height > 1 {
        let y = row.y + 1;
        // Buttons on the right: the model (and effort), and conversations.
        let model = panel
            .model_choice()
            .map_or_else(|| "default model".to_owned(), |m| m.label);
        let effort = panel.effort.as_ref().map_or_default(|e| format!(" · {e}"));
        let buttons = [
            (Action::AssistantModel, format!(" ◆ {model}{effort} ")),
            (Action::AssistantHistory, " ☰ chats ".to_owned()),
        ];
        let buttons_w: u16 = buttons.iter().map(|(_, t)| ui::width_of(t) + 1).sum();
        let room = row.width.saturating_sub(buttons_w);
        ui::put_str(
            cx,
            row.x,
            y,
            room,
            &ui::ellipsize(&status, usize::from(room)),
            theme.muted().bg(raised).add_modifier(Modifier::ITALIC),
        );
        if row.width > buttons_w + 8 {
            let mut x = row.right() - buttons_w;
            for (action, text) in &buttons {
                let w = ui::width_of(text);
                ui::put_str(cx, x, y, w, text, theme.key());
                super::chrome::press(app, cx, *action, Rect::new(x, y, w, 1));
                x += w + 1;
            }
        }
    }
}

/// The transcript as display lines.
#[allow(clippy::too_many_lines)] // one arm per transcript item kind
/// Also returns the rows that fold a reasoning block, with its item index.
fn transcript_lines(app: &App, theme: &Theme, width: usize) -> (Vec<Line>, Vec<(usize, usize)>) {
    let bg = panel_bg(theme);
    let mut out: Vec<Line> = Vec::new();
    let mut toggles: Vec<(usize, usize)> = Vec::new();
    let Some(t) = &app.assistant.transcript else {
        return (out, toggles);
    };
    let push_wrapped = |out: &mut Vec<Line>, prefix: &str, text: &str, style: Style| {
        let w = width.saturating_sub(ui::width_of(prefix).into()).max(8);
        let mut in_code = false;
        for raw in text.lines() {
            if raw.trim_start().starts_with("```") {
                in_code = !in_code;
                continue;
            }
            let line_style = if in_code {
                theme.tone_text(Tone::Special).bg(bg)
            } else if raw.starts_with('#') {
                style.add_modifier(Modifier::BOLD)
            } else {
                style
            };
            let raw = if in_code {
                raw.to_owned()
            } else {
                raw.trim_start_matches('#').trim_start().replace("**", "")
            };
            for (i, piece) in ui::wrap(&raw, w).into_iter().enumerate() {
                out.push(Line::from_spans(vec![
                    Span::styled(
                        if i == 0 {
                            prefix.to_owned()
                        } else {
                            " ".repeat(ui::width_of(prefix).into())
                        },
                        theme.muted().bg(bg),
                    ),
                    Span::styled(piece, line_style),
                ]));
            }
        }
    };
    for (index, item) in t.items.iter().enumerate() {
        match item {
            TranscriptItem::User { text } => {
                out.push(Line::from_spans(Vec::new()));
                push_wrapped(
                    &mut out,
                    "› ",
                    text,
                    theme.accent().bg(bg).add_modifier(Modifier::BOLD),
                );
            }
            TranscriptItem::Assistant { text, .. } => {
                out.push(Line::from_spans(Vec::new()));
                let streaming = t.turn_active && index + 1 == t.items.len();
                if !markdown(&mut out, theme, text, width, streaming) {
                    push_wrapped(&mut out, "", text, theme.text().bg(bg));
                }
            }
            TranscriptItem::Reasoning { text } => {
                let open =
                    app.assistant.show_reasoning || app.assistant.reasoning_open.contains(&index);
                let words = text.split_whitespace().count();
                toggles.push((out.len(), index));
                out.push(Line::from_spans(vec![Span::styled(
                    format!(
                        "  {} thinking · {words} words",
                        if open { "▾" } else { "▸" }
                    ),
                    theme.muted().bg(bg).add_modifier(Modifier::ITALIC),
                )]));
                if open {
                    push_wrapped(
                        &mut out,
                        "    ",
                        text,
                        theme.muted().bg(bg).add_modifier(Modifier::ITALIC),
                    );
                }
            }
            TranscriptItem::Tool {
                name,
                status,
                summary,
                result,
            } => {
                let (glyph, tone) = match status.as_str() {
                    "done" => ("✓", Tone::Success),
                    "error" => ("✗", Tone::Error),
                    "denied" => ("⊘", Tone::Warning),
                    "waiting" => ("?", Tone::Warning),
                    _ => ("●", Tone::Info),
                };
                out.push(Line::from_spans(vec![
                    Span::styled(format!("  {glyph} "), theme.tone_text(tone).bg(bg)),
                    Span::styled(name.clone(), theme.tone_text(Tone::Special).bg(bg)),
                    Span::styled(
                        format!(
                            " {}",
                            ui::ellipsize(summary, width.saturating_sub(name.len() + 6))
                        ),
                        theme.muted().bg(bg),
                    ),
                ]));
                if status == "error"
                    && let Some(result) = result
                {
                    push_wrapped(
                        &mut out,
                        "    ",
                        result.lines().next().unwrap_or_default(),
                        theme.tone_text(Tone::Error).bg(bg),
                    );
                }
            }
            TranscriptItem::Permission { tool, summary, .. } => {
                out.push(Line::from_spans(Vec::new()));
                out.push(Line::from_spans(vec![Span::styled(
                    format!(" ? {tool} wants to run "),
                    theme.badge(Tone::Warning),
                )]));
                push_wrapped(&mut out, "   ", summary, theme.text().bg(bg));
                let mut keys = vec![Span::styled("   ", Style::new().bg(bg))];
                for (action, label) in [
                    (Action::PermissionAllow, "allow"),
                    (Action::PermissionAlways, "always"),
                    (Action::PermissionDeny, "deny"),
                    (Action::PermissionNever, "never"),
                ] {
                    if let Some(k) = app.keymap.key(action) {
                        keys.push(Span::styled(format!(" {k} "), theme.key()));
                        keys.push(Span::styled(format!(" {label}  "), theme.muted().bg(bg)));
                    }
                }
                out.push(Line::from_spans(keys));
            }
            TranscriptItem::Notice { text, error } => {
                let style = if *error {
                    theme.tone_text(Tone::Error).bg(bg)
                } else {
                    theme.muted().bg(bg)
                };
                push_wrapped(&mut out, "  ", text, style);
            }
        }
    }
    if let Some(thinking) = &t.thinking
        && t.turn_active
    {
        let last = thinking.lines().last().unwrap_or_default();
        push_wrapped(
            &mut out,
            "  ",
            &format!("{} {last}", ui::spinner(app.tick)),
            theme.muted().bg(bg).add_modifier(Modifier::ITALIC),
        );
    }
    if let Some(error) = &t.error {
        push_wrapped(&mut out, "  ", error, theme.tone_text(Tone::Error).bg(bg));
    }
    (out, toggles)
}

/// A reply rendered as Markdown (headings, lists, tables, highlighted code)
/// when the renderer is built in (with the assistant); `false` otherwise.
#[cfg(feature = "assistant")]
fn markdown(out: &mut Vec<Line>, theme: &Theme, text: &str, width: usize, streaming: bool) -> bool {
    use bmux_markdown::{MarkdownRenderOptions, MarkdownTheme};
    use bmux_syntax_render::{SyntaxColor, SyntaxPalette};
    let bg = panel_bg(theme);
    let ink = |rgb: b9s_theme::Rgb| Style::new().fg(color(rgb)).bg(bg);
    let syntax = |rgb: b9s_theme::Rgb| SyntaxColor::Rgb(rgb.r, rgb.g, rgb.b);
    let markdown_theme = MarkdownTheme {
        text: ink(theme.text),
        heading: ink(theme.accent).add_modifier(Modifier::BOLD),
        link: ink(theme.accent).add_modifier(Modifier::UNDERLINE),
        strong: ink(theme.text).add_modifier(Modifier::BOLD),
        emphasis: ink(theme.text).add_modifier(Modifier::ITALIC),
        inline_code: ink(theme.special),
        code_block_text: ink(theme.text),
        code_block_border: ink(theme.border),
        blockquote_bar: ink(theme.muted),
        list_marker: ink(theme.muted),
        table_border: ink(theme.border),
        horizontal_rule: ink(theme.border),
        ..MarkdownTheme::default()
    };
    let palette = SyntaxPalette {
        text: syntax(theme.text),
        comment: syntax(theme.muted),
        keyword: syntax(theme.accent),
        function: syntax(theme.accent2),
        variable: syntax(theme.text),
        string: syntax(theme.success),
        number: syntax(theme.warning),
        type_name: syntax(theme.special),
        operator: syntax(theme.muted),
        punctuation: syntax(theme.muted),
        heading: syntax(theme.accent),
        link: syntax(theme.accent),
        raw: syntax(theme.special),
        ..SyntaxPalette::default()
    };
    let mut options = MarkdownRenderOptions::new(u16::try_from(width).unwrap_or(u16::MAX))
        .with_theme(markdown_theme)
        .with_syntax_palette(palette);
    options.streaming = streaming;
    out.extend(bmux_markdown::render_markdown_lines(text, options));
    true
}

/// Without the assistant built in there is nothing to render.
#[cfg(not(feature = "assistant"))]
const fn markdown(
    _out: &mut Vec<Line>,
    _theme: &Theme,
    _text: &str,
    _width: usize,
    _streaming: bool,
) -> bool {
    false
}
