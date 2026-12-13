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
use crate::shell::SessionState;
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
    format!(
        "❯ {} · {} · {}",
        session.label(),
        session.plan.namespace,
        state(session)
    )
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
        .filter(|s| s.plan.pod == pod)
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
    let footer = app.session_footer(session);
    if footer.is_some() && body.height > 2 {
        body = Rect::new(body.x, body.y, body.width, body.height - 1);
    }
    let palette = TerminalPalette::new(crate::ansi::theme_ansi(&theme))
        .with_foreground(color(theme.text))
        .with_background(bg);
    let view = TerminalViewComponent::new(format!("b9s.shell.{}", session.id), &session.terminal)
        .mode(TerminalViewMode::Screen)
        .cursor(focused)
        .palette(palette);
    cx.paint_component(&view, body);
    if matches!(session.state, SessionState::Connecting) && session.terminal.is_empty() {
        ui::put_str(
            cx,
            body.x + 1,
            body.y,
            body.width.saturating_sub(1),
            &format!(
                "{} connecting to {}…",
                ui::spinner(app.tick),
                session.plan.pod
            ),
            theme.muted().bg(bg),
        );
    }
    if let Some((text, tone)) = footer {
        let raised = color(theme.raised);
        let row = Rect::new(area.x, body.bottom(), area.width, 1);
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
