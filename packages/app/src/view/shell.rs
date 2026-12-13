//! The shell pane: the sessions as tabs, the terminal (bmux's terminal
//! view, the screen as the program drew it), and how a session ended.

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

/// The pane's title.
#[must_use]
pub fn title(app: &App) -> String {
    let Some(session) = app
        .shell
        .as_ref()
        .and_then(crate::shell::ShellPane::current)
    else {
        return "❯ Shell".to_owned();
    };
    let state = match &session.state {
        SessionState::Connecting => "connecting",
        SessionState::Running => "running",
        SessionState::Exited { .. } => "exited",
        SessionState::Failed(_) => "failed",
    };
    format!(
        "❯ {} · {} · {state}",
        session.label(),
        session.plan.namespace
    )
}

/// Paint the pane's content in `area`.
pub fn render(app: &mut App, cx: &mut PaintCx<'_, '_>, area: Rect, focused: bool) {
    let theme = app.theme;
    let bg = panel_bg(&theme);
    let Some(pane) = app.shell.as_ref() else {
        return;
    };
    let mut body = area;
    // Tabs, when there are several sessions.
    if pane.sessions.len() > 1 && body.height > 3 {
        let mut spans = Vec::new();
        for (i, session) in pane.sessions.iter().enumerate() {
            let style = if i == pane.active {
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
    let Some(session) = pane.current() else {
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
