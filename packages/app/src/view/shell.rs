//! Shell sessions (the detail's Shell tab, or a popped-out pane): the
//! sessions as tabs, the terminal (bmux's terminal view, the screen as the
//! program drew it), how a session ended, and, in a tab without a session,
//! which keys open one.

use b9s_theme::{Tone, color};
use bmux_tui::geometry::Rect;
use bmux_tui::paint::PaintCx;
use bmux_tui::style::{Modifier, Style};
use bmux_tui::text::{Line, Span};
use bmux_tui_components::terminal_view::{
    TerminalPalette, TerminalViewComponent, TerminalViewMode,
};

use super::panel_bg;
use crate::shell::{SessionSource, SessionState};
use crate::state::App;
use crate::ui;

/// The popped-out pane's title.
#[must_use]
pub fn title(app: &App) -> String {
    let Some(session) = app
        .popped_session()
        .and_then(|i| app.shell.as_ref()?.sessions.get(i))
    else {
        return "❯ Shell".to_owned();
    };
    let state = state(session);
    match &session.source {
        SessionSource::Pod(plan) => {
            format!("❯ {} · {} · {state}", session.label(), plan.namespace)
        }
        SessionSource::Command(run) => {
            let mut title = format!("❯ {}", run.name);
            if let Some(target) = run.targets.first() {
                title.push_str(" · ");
                title.push_str(target);
                if run.targets.len() > 1 {
                    let _ = std::fmt::Write::write_fmt(
                        &mut title,
                        format_args!(" +{}", run.targets.len() - 1),
                    );
                }
            }
            format!("{title} · {state}")
        }
        SessionSource::SignIn(run) => format!("{} · {state}", run.label()),
        SessionSource::Exec(run) => format!(
            "✦ assistant · {}/{}{} · {} · {state}",
            run.namespace,
            run.pod,
            run.container
                .as_ref()
                .map_or_else(String::new, |c| format!(" ({c})")),
            run.command.join(" ")
        ),
    }
}

/// Where a session is, in a word.
#[must_use]
pub const fn state(session: &crate::shell::ShellSession) -> &'static str {
    match &session.state {
        SessionState::Connecting => "connecting",
        SessionState::Running => "running",
        SessionState::Exited { .. } => "exited",
        SessionState::Failed(_) => "failed",
    }
}

/// The Shell tab of a pod without a session: which keys open one.
pub fn prompt(app: &App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    use crate::keymap::Action;
    let theme = app.theme;
    let bg = panel_bg(&theme);
    let pod = app.detail_target().map_or_default(|t| t.name);
    let key = |action: Action| app.keymap.key(action).unwrap_or_default();
    let (heading, body) = if app.read_only() {
        (
            format!("No shell in {pod}"),
            format!(
                "{} is read-only: no shells or attaching",
                app.context_label()
            ),
        )
    } else {
        (
            format!("No shell in {pod}"),
            format!(
                "{} opens a shell in the pod, {} attaches to its main process",
                key(Action::Shell),
                key(Action::Attach)
            ),
        )
    };
    let popped = app
        .popped_sessions()
        .iter()
        .filter_map(|i| app.shell.as_ref()?.sessions.get(*i))
        .filter(|s| s.plan().is_some_and(|p| p.pod == pod))
        .count();
    let mut lines = vec![
        Line::from_spans(vec![
            Span::styled("❯ ", theme.accent().bg(bg)),
            Span::styled(heading, super::strong(&theme).bg(bg)),
        ]),
        Line::from_spans(vec![Span::styled(String::new(), theme.muted().bg(bg))]),
    ];
    for text in ui::wrap(&body, usize::from(area.width.saturating_sub(2)).max(10)) {
        lines.push(Line::from_spans(vec![Span::styled(
            text,
            theme.muted().bg(bg),
        )]));
    }
    if popped > 0 {
        lines.push(Line::from_spans(vec![Span::styled(
            format!(
                "{} popped out beside",
                ui::plural(popped, "session", "sessions")
            ),
            theme.muted().bg(bg),
        )]));
    }
    let mut y = area.y + 1;
    for line in &lines {
        if y + 2 >= area.bottom() {
            break;
        }
        ui::put(cx, area.x + 1, y, area.width.saturating_sub(1), line);
        y += 1;
    }
    if !app.read_only() && y + 1 < area.bottom() {
        let row = Rect::new(area.x, y + 1, area.width, 1);
        super::chrome::action_hints(
            app,
            cx,
            row,
            &[(Action::Shell, "shell"), (Action::Attach, "attach")],
            bg,
        );
    }
}

/// Paint sessions `list` (indices), `shown` the one shown, in `area`.
pub fn render(
    app: &mut App,
    cx: &mut PaintCx<'_, '_>,
    area: Rect,
    focused: bool,
    (list, shown): (&[usize], usize),
) {
    let theme = app.theme;
    let bg = panel_bg(&theme);
    let Some(pane) = app.shell.as_ref() else {
        return;
    };
    let mut body = area;
    // Tabs, when there are several sessions.
    if list.len() > 1 && body.height > 3 {
        let mut spans = Vec::new();
        for i in list {
            let session = &pane.sessions[*i];
            let style = if *i == shown {
                theme.title().bg(color(theme.selection))
            } else {
                theme.muted().bg(bg)
            };
            spans.push(Span::styled(format!(" {} ", session.label()), style));
            spans.push(Span::styled(" ", Style::new().bg(bg)));
        }
        ui::put(cx, body.x, body.y, body.width, &Line::from_spans(spans));
        body = Rect::new(body.x, body.y + 1, body.width, body.height - 1);
    }
    let Some(session) = pane.sessions.get(shown) else {
        return;
    };
    // The status line covers the terminal's last row rather than resizing
    // it (shrinking a terminal pushes its top rows into the history).
    let footer = app.session_footer(session);
    let palette = TerminalPalette::new(crate::ansi::theme_ansi(&theme))
        .with_foreground(color(theme.text))
        .with_background(bg);
    let view = TerminalViewComponent::new(format!("b9s.shell.{}", session.id), &session.terminal)
        .mode(TerminalViewMode::Screen)
        .cursor(focused)
        .palette(palette);
    cx.paint_component(&view, body);
    highlight_matches(app, cx, session, body);
    if matches!(session.state, SessionState::Connecting) && session.terminal.is_empty() {
        ui::put_str(
            cx,
            body.x + 1,
            body.y,
            body.width.saturating_sub(1),
            &match &session.source {
                SessionSource::Pod(plan) => {
                    format!("{} connecting to {}…", ui::spinner(app.tick), plan.pod)
                }
                SessionSource::Command(run) => {
                    format!("{} starting {}…", ui::spinner(app.tick), run.name)
                }
                SessionSource::Exec(run) => {
                    format!("{} running in {}…", ui::spinner(app.tick), run.pod)
                }
                SessionSource::SignIn(run) => format!(
                    "{} starting {}…",
                    ui::spinner(app.tick),
                    b9s_kube::sign_in::command_line(&run.argv)
                ),
            },
            theme.muted().bg(bg),
        );
    }
    if let Some((text, tone)) = footer {
        // Too narrow for the keys too: how it ended (the hints say the keys).
        let room = usize::from(area.width.saturating_sub(2));
        let text = if ui::width_of(&text) > u16::try_from(room).unwrap_or(u16::MAX) {
            text.split(" — ").next().unwrap_or(&text).to_owned()
        } else {
            text
        };
        let text = ui::ellipsize(&text, room);
        let raised = color(theme.raised);
        let row = Rect::new(area.x, body.bottom().saturating_sub(1), area.width, 1);
        ui::fill(cx, row, Style::new().bg(raised));
        ui::put_str(
            cx,
            row.x + 1,
            row.y,
            row.width.saturating_sub(1),
            &text,
            theme
                .tone_text(if tone == Tone::Muted {
                    Tone::Info
                } else {
                    tone
                })
                .bg(raised)
                .add_modifier(Modifier::BOLD),
        );
    }
    if let Some(pane) = app.shell.as_mut() {
        pane.drawn = Some((body.width.max(1), body.height.max(1)));
    }
}

/// Scroll mode's search matches on view (the one `n`/`N` went to stands
/// out).
fn highlight_matches(
    app: &App,
    cx: &mut PaintCx<'_, '_>,
    session: &crate::shell::ShellSession,
    body: Rect,
) {
    let Some(scroll) = &session.scrollback else {
        return;
    };
    let theme = app.theme;
    let hit = Style::new()
        .fg(color(theme.bg))
        .bg(color(theme.warning))
        .add_modifier(Modifier::BOLD);
    let current = Style::new()
        .fg(color(theme.bg))
        .bg(color(theme.accent))
        .add_modifier(Modifier::BOLD);
    // The view has just clamped the position to what it painted.
    let first = session.first_row();
    let rows = usize::from(body.height);
    for (i, found) in scroll.matches.iter().enumerate() {
        if found.row < first || found.row >= first + rows {
            continue;
        }
        let Ok(x) = u16::try_from(found.start) else {
            continue;
        };
        if x >= body.width {
            continue;
        }
        let y = body.y + u16::try_from(found.row - first).unwrap_or(0);
        let style = if scroll.current == Some(i) {
            current
        } else {
            hit
        };
        ui::put_str(cx, body.x + x, y, body.width - x, &found.text, style);
    }
}
