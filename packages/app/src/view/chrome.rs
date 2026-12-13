//! Header, tabs, status bar, key hints, and toasts.
//!
//! Adapted from bdag's `view/chrome.rs`: the same layout, with the
//! kubeconfig context in the header where bdag shows its environment.

use b9s_theme::{Tone, color};
use bmux_tui::geometry::Rect;
use bmux_tui::paint::PaintCx;
use bmux_tui::style::{Modifier, Style};
use bmux_tui::text::{Line, Span};

use crate::keymap::Action;
use crate::state::{App, Focus, Screen, TABS, tab_icon, tab_label};
use crate::ui;
use crate::view::pointer;

#[allow(clippy::too_many_lines)] // one top-to-bottom layout reads best in one place
pub fn header(app: &App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    let theme = app.theme;
    let raised = color(theme.raised);
    let top = ui::row(area, 0);
    ui::fill(cx, top, theme.raised());

    let mark = theme.gradient_text(
        " ◆ b9s ",
        Style::new().bg(raised).add_modifier(Modifier::BOLD),
    );
    ui::put(cx, top.x, top.y, top.width, &mark);
    let mut x = top.x + ui::line_width(&mark);

    // Context badge: red for protected contexts.
    let tone = if app.context.protected {
        Tone::Error
    } else if app.context_name.is_none() {
        Tone::Warning
    } else {
        Tone::Info
    };
    let mut badge = app.context_label().to_owned();
    if app.context.protected {
        badge.push_str(" · protected");
    }
    if app.read_only() {
        badge.push_str(" · read-only");
    }
    let badge_line = Line::from_spans(vec![ui::badge(&badge, theme.badge(tone))]);
    let badge_w = ui::line_width(&badge_line).min(top.width.saturating_sub(x + 1));
    ui::put(cx, x + 1, top.y, badge_w, &badge_line);
    press(
        app,
        cx,
        Action::Context,
        Rect::new(x + 1, top.y, badge_w, 1),
    );
    x += badge_w + 2;

    // The namespace, which switches it.
    let namespace = Line::from_spans(vec![
        Span::styled("ns ", theme.muted().bg(raised)),
        Span::styled(
            app.namespace_label().to_owned(),
            theme.text().bg(raised).add_modifier(Modifier::BOLD),
        ),
    ]);
    let namespace_w = ui::line_width(&namespace);
    if x + namespace_w < top.right() {
        ui::put(cx, x, top.y, namespace_w, &namespace);
        press(
            app,
            cx,
            Action::Namespace,
            Rect::new(x, top.y, namespace_w, 1),
        );
        x += namespace_w + 2;
    }

    // At the right: reachability (none yet), then the palette button.
    let mut right: Vec<Span> = Vec::new();
    if app.busy() {
        right.push(Span::styled(
            format!("{} ", ui::spinner(app.tick)),
            theme.accent().bg(raised),
        ));
    }
    // TODO(b9s_kube): the cluster's version and reachability.
    right.push(Span::styled("○ not connected  ", theme.muted().bg(raised)));
    let button = " ☰ commands ";
    let button_w = ui::width_of(button) + 1;
    let right = Line::from_spans(right);
    let rw = ui::line_width(&right);
    if rw + button_w + x < top.right() {
        ui::put(cx, top.right() - rw - button_w, top.y, rw, &right);
    }
    if button_w + x < top.right() {
        let bx = top.right() - button_w;
        let w = ui::width_of(button);
        ui::put_str(cx, bx, top.y, w, button, theme.key());
        press(app, cx, Action::Palette, Rect::new(bx, top.y, w, 1));
    }

    // Tabs.
    let tabs_row = ui::row(area, 1);
    let rule_row = ui::row(area, 2);
    ui::fill(cx, tabs_row, theme.base());
    ui::put_str(
        cx,
        rule_row.x,
        rule_row.y,
        rule_row.width,
        &"─".repeat(usize::from(rule_row.width)),
        theme.border(),
    );
    let mut x = tabs_row.x + 1;
    for tab in &TABS {
        let is_active = *tab == app.tab;
        let label = format!(" {} {} ", tab_icon(*tab), tab_label(*tab));
        let mut spans = vec![Span::styled(
            app.keymap.key(tab_action(*tab)).unwrap_or_default(),
            if is_active {
                theme.accent()
            } else {
                theme.muted()
            }
            .add_modifier(Modifier::DIM),
        )];
        if is_active {
            spans.extend(
                theme
                    .gradient_text(&label, Style::new().add_modifier(Modifier::BOLD))
                    .spans
                    .iter()
                    .cloned(),
            );
        } else {
            spans.push(Span::styled(label, theme.muted()));
        }
        let line = Line::from_spans(spans);
        let w = ui::line_width(&line);
        if x + w >= tabs_row.right() {
            break;
        }
        ui::put(cx, x, tabs_row.y, w, &line);
        let rect = Rect::new(x, tabs_row.y, w, 1);
        app.regions.borrow_mut().tabs.push((*tab, rect));
        pointer::action(cx, rect);
        if is_active {
            for j in 0..w {
                ui::put_str(
                    cx,
                    x + j,
                    rule_row.y,
                    1,
                    "━",
                    Style::new().fg(theme.gradient_at(u64::from(j), u64::from(w))),
                );
            }
        }
        x += w + 2;
    }
}

pub fn status(app: &App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    let theme = app.theme;
    let raised = color(theme.raised);
    ui::fill(cx, area, theme.raised());
    let list = app.list();
    let left = if list.filter_editing || !list.filter.is_empty() {
        filter_line(app, area, &list.filter, list.filter_editing)
    } else {
        Line::from_spans(vec![Span::styled(
            format!(" {} · {}", app.context_label(), app.namespace_label()),
            theme.muted().bg(raised),
        )])
    };
    ui::put(cx, area.x, area.y, area.width, &left);

    let mut right = Vec::new();
    let back_key = app
        .keymap
        .key(Action::HistoryBack)
        .map_or_default(|k| format!("{k} "));
    let back = format!("{back_key}back ({})", app.back.len());
    if !app.back.is_empty() {
        right.push(Span::styled(format!("{back}  "), theme.muted().bg(raised)));
    }
    right.push(Span::styled(
        format!("theme {} ", theme.name),
        theme.muted().bg(raised).add_modifier(Modifier::DIM),
    ));
    let right = Line::from_spans(right);
    let rw = ui::line_width(&right);
    if rw + ui::line_width(&left) + 2 < area.width {
        ui::put(cx, area.right() - rw, area.y, rw, &right);
        if !app.back.is_empty() {
            press(
                app,
                cx,
                Action::HistoryBack,
                Rect::new(area.right() - rw, area.y, ui::width_of(&back), 1),
            );
        }
    }
}

/// The filter being edited (or kept) in the status row; a click edits
/// it with the cursor where clicked.
fn filter_line(app: &App, area: Rect, field: &crate::field::TextField, editing: bool) -> Line {
    let theme = app.theme;
    let raised = color(theme.raised);
    let key = app
        .keymap
        .key(Action::Filter)
        .map_or_default(|k| format!(" {k} "));
    let (spans, bar) = if editing {
        ui::field_or_placeholder(
            field,
            theme.text().bg(raised),
            theme.muted().bg(raised),
            theme.accent().bg(raised),
        )
    } else {
        ui::field_spans(field, theme.text().bg(raised), None)
    };
    let at = area.x + ui::width_of(&key) + 1;
    ui::field_region(
        &app.regions,
        at,
        area.y,
        area.right().saturating_sub(at).min(60),
        bar,
    );
    let mut all = vec![
        Span::styled(key, theme.key()),
        Span::styled(" ", theme.text().bg(raised)),
    ];
    all.extend(spans);
    Line::from_spans(all)
}

/// The action that switches to a tab.
const fn tab_action(screen: Screen) -> Action {
    match screen {
        Screen::Resources => Action::TabResources,
        Screen::Events => Action::TabEvents,
        Screen::PortForwards => Action::TabPortForwards,
    }
}

/// Register a button that runs `action`.
pub(super) fn press(app: &App, cx: &mut PaintCx<'_, '_>, action: Action, rect: Rect) {
    app.regions.borrow_mut().keys.push((action, rect));
    pointer::action(cx, rect);
}

pub fn hints(app: &App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    use crate::keymap::Action as A;
    let theme = app.theme;
    let bg = color(theme.bg);
    // While a sequence (ctrl+w …) waits, show how it can continue.
    if app.keymap.is_pending() {
        let continuations = app.keymap.continuations(&app.scopes());
        let hints: Vec<(&str, &str)> = continuations
            .iter()
            .map(|(key, action)| (key.as_str(), action.hint()))
            .collect();
        ui::key_hints(cx, area, &hints, &theme, bg);
        return;
    }
    let actions: Vec<(A, &str)> = if app.modal.is_some() {
        Vec::new()
    } else if app.editing() {
        vec![(A::InputSubmit, "done"), (A::InputCancel, "clear")]
    } else {
        match (app.tab, app.focus) {
            (Screen::Resources, Focus::Sidebar) => vec![
                (A::Open, "scope"),
                (A::Namespace, "namespace"),
                (A::NextPane, "focus"),
                (A::Palette, "commands"),
                (A::Help, "help"),
            ],
            (_, Focus::Detail) => vec![
                (A::Escape, "back"),
                (A::NextPane, "focus"),
                (A::PaneMaximize, "maximize"),
                (A::Palette, "commands"),
                (A::Help, "help"),
            ],
            (Screen::Resources, _) => vec![
                (A::Filter, "filter"),
                (A::Open, "detail"),
                (A::Describe, "describe"),
                (A::Yaml, "yaml"),
                (A::ToggleGraph, "graph"),
                (A::Namespace, "namespace"),
                (A::Context, "context"),
                (A::Palette, "commands"),
                (A::Help, "help"),
            ],
            (Screen::Events, _) => vec![
                (A::Filter, "filter"),
                (A::Open, "detail"),
                (A::Namespace, "namespace"),
                (A::Palette, "commands"),
                (A::Help, "help"),
            ],
            (Screen::PortForwards, _) => vec![
                (A::Filter, "filter"),
                (A::Palette, "commands"),
                (A::Help, "help"),
            ],
        }
    };
    action_hints(app, cx, area, &actions, bg);
}

/// Key hints for `actions` with the keys bound to them (unbound actions are
/// left out); each hint runs its action when clicked.
pub fn action_hints(
    app: &App,
    cx: &mut PaintCx<'_, '_>,
    area: Rect,
    actions: &[(Action, &str)],
    bg: bmux_tui::style::Color,
) {
    let bound: Vec<(String, &str, Action)> = actions
        .iter()
        .filter_map(|(action, label)| app.keymap.key(*action).map(|key| (key, *label, *action)))
        .collect();
    let hints: Vec<(&str, &str)> = bound.iter().map(|(k, l, _)| (k.as_str(), *l)).collect();
    let rects = ui::key_hints(cx, area, &hints, &app.theme, bg);
    let mut regions = app.regions.borrow_mut();
    for ((_, _, action), rect) in bound.iter().zip(rects) {
        regions.keys.push((*action, rect));
        pointer::action(cx, rect);
    }
}

pub fn toasts(app: &App, cx: &mut PaintCx<'_, '_>, full: Rect) {
    let theme = app.theme;
    let mut y = full.bottom().saturating_sub(3);
    for toast in app.toasts.iter().rev() {
        let icon = match toast.tone {
            Tone::Success => "✓",
            Tone::Error => "✗",
            Tone::Warning => "!",
            _ => "•",
        };
        let max = usize::from(full.width.saturating_sub(8)).min(90);
        let text = ui::ellipsize(&format!(" {icon} {} ", toast.text), max);
        let w = ui::width_of(&text);
        if y <= full.y + 3 {
            break;
        }
        let x = full.right().saturating_sub(w + 2);
        ui::put_str(
            cx,
            x,
            y,
            w,
            &text,
            theme
                .tone_text(toast.tone)
                .bg(color(theme.overlay))
                .add_modifier(Modifier::BOLD),
        );
        y -= 1;
    }
}
