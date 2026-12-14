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

    // Signing in: needed (or running), or the SSO session expires soon. A
    // click asks "Sign in again?".
    if let Some((text, tone)) = app.sign_in_badge() {
        let line = Line::from_spans(vec![ui::badge(&text, theme.badge(tone))]);
        let w = ui::line_width(&line);
        if x + w < top.right() {
            ui::put(cx, x, top.y, w, &line);
            press(app, cx, Action::SignIn, Rect::new(x, top.y, w, 1));
            x += w + 2;
        }
    }

    // At the right: reachability and the server's version, then the
    // palette button.
    let mut right: Vec<Span> = Vec::new();
    if app.cluster.insecure() {
        right.push(ui::badge("insecure TLS", theme.badge(Tone::Warning)));
        right.push(Span::styled(" ", theme.muted().bg(raised)));
    }
    if app.busy() {
        right.push(Span::styled(
            format!("{} ", ui::spinner(app.tick)),
            theme.accent().bg(raised),
        ));
    }
    // What b9s keeps going in the background: followed rollouts, forwards.
    let mut counts: Vec<(String, Option<Action>)> = Vec::new();
    let follows = app.writes.follows.len();
    if follows > 0 {
        counts.push((
            format!("⟳ {}", ui::plural(follows, "rollout", "rollouts")),
            None,
        ));
    }
    let forwards = app.forwards.items.len();
    if forwards > 0 {
        counts.push((
            format!("⇄ {}", ui::plural(forwards, "forward", "forwards")),
            Some(Action::TabPortForwards),
        ));
    }
    right.extend(reach(app));
    // Buttons at the far right: the palette, then the assistant.
    let mut buttons: Vec<(Action, String)> = vec![(Action::Palette, " ☰ commands ".to_owned())];
    if !matches!(app.assistant.status, crate::assistant::Status::Off(_)) {
        let key = app
            .keymap
            .key(Action::Assistant)
            .filter(|_| !app.assistant.open)
            .map_or_else(String::new, |k| format!("{k} "));
        buttons.push((Action::Assistant, format!(" ✦ ask {key}")));
    }
    let button_w: u16 = buttons.iter().map(|(_, t)| ui::width_of(t) + 1).sum();
    let right = Line::from_spans(right);
    let rw = ui::line_width(&right);
    if rw + button_w + x < top.right() {
        ui::put(cx, top.right() - rw - button_w, top.y, rw, &right);
        // The counts go left of it while they fit; each is a button.
        let mut cx_right = top.right() - rw - button_w;
        for (text, action) in counts.iter().rev() {
            let w = ui::width_of(text) + 2;
            if cx_right < x + w + 1 {
                break;
            }
            cx_right -= w;
            ui::put_str(cx, cx_right, top.y, w - 2, text, theme.accent().bg(raised));
            if let Some(action) = action {
                press(app, cx, *action, Rect::new(cx_right, top.y, w - 2, 1));
            }
        }
    }
    if button_w + x < top.right() {
        let mut bx = top.right() - button_w;
        for (action, text) in &buttons {
            let w = ui::width_of(text);
            ui::put_str(cx, bx, top.y, w, text, theme.key());
            press(app, cx, *action, Rect::new(bx, top.y, w, 1));
            bx += w + 1;
        }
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

/// The reachability dot and what it means.
fn reach(app: &App) -> Vec<Span> {
    use crate::cluster::Reach;
    use crate::source::FeedStatus;
    let theme = app.theme;
    let raised = color(theme.raised);
    let feed = match app.tab {
        Screen::Resources => app.resources.status.as_ref(),
        Screen::Events => app.events.status.as_ref(),
        Screen::Overview => app.overview.status.as_ref(),
        Screen::PortForwards => None,
    };
    let (dot, tone, text) = match (&app.cluster.reach, feed) {
        (Reach::Idle, _) => ("○", Tone::Muted, "not connected".to_owned()),
        (Reach::Connecting, _) => ("◌", Tone::Warning, "connecting".to_owned()),
        (Reach::Error(_), _) => ("●", Tone::Error, "unreachable".to_owned()),
        (Reach::Live, Some(FeedStatus::Reconnecting(_) | FeedStatus::Failed(_))) => {
            ("●", Tone::Warning, "reconnecting".to_owned())
        }
        (Reach::Live, _) => (
            "●",
            Tone::Success,
            app.cluster
                .version
                .clone()
                .unwrap_or_else(|| "live".to_owned()),
        ),
    };
    vec![
        Span::styled(format!("{dot} "), theme.tone_text(tone).bg(raised)),
        Span::styled(format!("{text}  "), theme.muted().bg(raised)),
    ]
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
    // A kept filter: ★ its saved label (the saved filters), or ☆ to save it.
    if !list.filter_editing
        && !list.filter.is_empty()
        && let Some(screen) = crate::saved_filters::filter_screen(app.tab)
    {
        let (label, action) = app
            .favorite_matching(screen, list.filter.value())
            .map_or_else(
                || (" ☆ save ".to_owned(), Action::SaveFilter),
                |f| (format!(" ★ {} ", f.label), Action::SavedFilters),
            );
        let x = area.x + ui::line_width(&left) + 2;
        let w = ui::width_of(&label);
        if x + w < area.right() {
            ui::put_str(cx, x, area.y, w, &label, theme.accent().bg(raised));
            press(app, cx, action, Rect::new(x, area.y, w, 1));
        }
    }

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
    let problems = app.filter_problems();
    if !problems.is_empty() && !editing {
        all.push(Span::styled(
            format!("  ⚠ {}", problems[0]),
            theme.tone_text(Tone::Warning).bg(raised),
        ));
    }
    Line::from_spans(all)
}

/// The filter helper, above the filter row: the filter as typed, its
/// problems, and suggestions to complete with.
pub fn filter_help(app: &App, cx: &mut PaintCx<'_, '_>, full: Rect) {
    if app.modal.is_some() {
        return;
    }
    let Some((scope, field)) = app.help_target() else {
        return;
    };
    // The logs' query box is the logs pane's footer: grow up from it.
    if scope == crate::filter::Scope::Logs {
        let Some(view) = app.searching_slot().and_then(|slot| app.logs_view(slot)) else {
            return;
        };
        let Some(footer) = view.drawn.footer else {
            return;
        };
        let summary = if view.query.is_empty() {
            ui::plural(view.lines.len(), "line", "lines")
        } else {
            format!("{} of {} lines", view.matches.hits.len(), view.lines.len())
        };
        help_panel(
            app,
            cx,
            HelpPlace::Above {
                x: footer.x,
                width: footer.width.min(96),
                top: full.y + 3,
                bottom: footer.y,
            },
            field.value(),
            &summary,
            app.filter_problems(),
            ("done", "clear"),
        );
        return;
    }
    let summary = match app.tab {
        Screen::Resources => app.resources.table.as_ref().map_or_else(String::new, |t| {
            format!("{} of {}", app.resources.visible.len(), t.rows.len())
        }),
        Screen::Events => format!("{} of {}", app.events.visible.len(), app.events.items.len()),
        Screen::Overview => app.overview.summary.as_ref().map_or_else(String::new, |s| {
            format!("{} of {}", app.overview.visible.len(), s.problems.len())
        }),
        Screen::PortForwards => String::new(),
    };
    help_panel(
        app,
        cx,
        HelpPlace::Above {
            x: full.x + 1,
            width: full.width.saturating_sub(2).min(96),
            top: full.y + 3,
            bottom: full.y + full.height.saturating_sub(2),
        },
        field.value(),
        &summary,
        app.filter_problems(),
        ("done", "clear"),
    );
}

/// Where the filter helper goes.
#[derive(Debug, Clone, Copy)]
pub enum HelpPlace {
    /// Growing up from `bottom` (the screen's filter row).
    Above {
        /// Left edge.
        x: u16,
        /// Width.
        width: u16,
        /// Highest it may reach.
        top: u16,
        /// Its bottom edge.
        bottom: u16,
    },
    /// Growing down from `top` (under the editor's filter field).
    Below {
        /// Left edge.
        x: u16,
        /// Width.
        width: u16,
        /// Its top edge.
        top: u16,
        /// Lowest it may reach.
        bottom: u16,
    },
}

/// The filter helper panel: the filter as typed (with `summary`), its
/// problems, and suggestions; `labels` name what enter and escape do.
#[allow(clippy::too_many_lines, clippy::too_many_arguments)] // one panel, top to bottom
pub fn help_panel(
    app: &App,
    cx: &mut PaintCx<'_, '_>,
    place: HelpPlace,
    typed: &str,
    summary: &str,
    problems: &[String],
    labels: (&str, &str),
) {
    let typed = typed.to_owned();
    let theme = app.theme;
    let bg = super::panel_bg(&theme);
    let help = &app.filter_help;
    let shown_problems = problems.len().min(2);
    let rows = shown_problems + 1 + usize::from(!help.items.is_empty()) + help.items.len() + 1;
    let wanted = u16::try_from(rows + 2).unwrap_or(u16::MAX);
    let (HelpPlace::Above {
        x,
        width,
        top,
        bottom,
    }
    | HelpPlace::Below {
        x,
        width,
        top,
        bottom,
    }) = place;
    if bottom < top + 4 {
        return;
    }
    let height = wanted.min(bottom - top);
    let y = match place {
        HelpPlace::Above { .. } => bottom - height,
        HelpPlace::Below { .. } => top,
    };
    let area = Rect::new(x, y, width, height);
    app.regions.borrow_mut().filter_help = Some(area);
    ui::fill(cx, area, theme.base());
    let title = Line::from_spans(vec![Span::styled(" Filter help ", theme.title().bg(bg))]);
    let inner = ui::panel(cx, area, &theme, Some(&title), true, bg);
    if inner.height < 2 {
        return;
    }
    let w = inner.width.saturating_sub(2);
    let mut y = inner.y;
    let last = inner.y + inner.height - 1;
    for problem in problems.iter().take(shown_problems) {
        if y >= last {
            return;
        }
        let text = ui::ellipsize(&format!("⚠ {problem}"), usize::from(w));
        ui::put_str(
            cx,
            inner.x + 1,
            y,
            w,
            &text,
            theme.tone_text(Tone::Warning).bg(bg),
        );
        y += 1;
    }
    let typed = if typed.trim().is_empty() {
        "everything (no filter)".to_owned()
    } else {
        typed.trim().to_owned()
    };
    let label_w = help
        .items
        .iter()
        .map(|s| ui::width_of(&s.label))
        .chain([ui::width_of(&typed)])
        .max()
        .unwrap_or(0)
        .min(inner.width.saturating_sub(5) * 3 / 5);
    let row = |cx: &mut PaintCx<'_, '_>, y: u16, index: usize, label: &str, detail: &str| {
        let rect = Rect::new(inner.x, y, inner.width, 1);
        let picked = index == app.filter_pick;
        let plain = theme.text().bg(bg);
        ui::fill(cx, rect, if picked { theme.selected() } else { plain });
        ui::put_str(
            cx,
            inner.x,
            y,
            1,
            if picked { "▸" } else { " " },
            if picked {
                theme.selected()
            } else {
                theme.accent().bg(bg)
            },
        );
        let label_style = match (picked, index) {
            (true, _) => theme.selected(),
            (false, 0) => plain,
            _ => theme.accent().bg(bg),
        };
        ui::put_str(
            cx,
            inner.x + 2,
            y,
            label_w,
            &ui::ellipsize(label, usize::from(label_w)),
            label_style,
        );
        let dx = inner.x + 2 + label_w + 2;
        let room = inner.right().saturating_sub(dx + 1);
        ui::put_str(
            cx,
            dx,
            y,
            room,
            &ui::ellipsize(detail, usize::from(room)),
            if picked {
                theme.selected()
            } else {
                theme.muted().bg(bg)
            },
        );
        app.regions.borrow_mut().suggestions.push((index, rect));
        pointer::action(cx, rect);
    };
    if y < last {
        let detail = if summary.is_empty() {
            "as typed".to_owned()
        } else {
            format!("as typed · {summary}")
        };
        row(cx, y, 0, &typed, &detail);
        y += 1;
    }
    if !help.items.is_empty() && y < last {
        ui::put_str(
            cx,
            inner.x + 1,
            y,
            w,
            &help.title,
            theme.muted().bg(bg).add_modifier(Modifier::BOLD),
        );
        y += 1;
    }
    for (i, item) in help.items.iter().enumerate() {
        if y >= last {
            break;
        }
        row(cx, y, i + 1, &item.label, &item.detail);
        y += 1;
    }
    let enter = if app.filter_pick > 0 { "use" } else { labels.0 };
    let mut hints = vec![
        (Action::InputSubmit, enter),
        (Action::InputCancel, labels.1),
    ];
    if !help.items.is_empty() {
        hints.push((Action::FilterComplete, "complete"));
        hints.push((Action::FilterNextSuggestion, "choose"));
    }
    action_hints(
        app,
        cx,
        Rect::new(inner.x, last, inner.width, 1),
        &hints,
        bg,
    );
}

/// The action that switches to a tab.
const fn tab_action(screen: Screen) -> Action {
    match screen {
        Screen::Resources => Action::TabResources,
        Screen::Events => Action::TabEvents,
        Screen::PortForwards => Action::TabPortForwards,
        Screen::Overview => Action::TabOverview,
    }
}

/// Register a button that runs `action`.
pub(super) fn press(app: &App, cx: &mut PaintCx<'_, '_>, action: Action, rect: Rect) {
    app.regions.borrow_mut().keys.push((action, rect));
    pointer::action(cx, rect);
}

#[allow(clippy::too_many_lines)] // one table of hints for every screen and state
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
    } else if app.assistant_typing() {
        if app.assistant.pending_permission().is_some() {
            vec![
                (A::PermissionAllow, "allow"),
                (A::PermissionAlways, "always"),
                (A::PermissionDeny, "deny"),
                (A::PermissionNever, "never"),
            ]
        } else {
            vec![
                (A::AssistantSend, "send"),
                (
                    A::AssistantEscape,
                    if app.assistant.busy() {
                        "stop"
                    } else {
                        "leave"
                    },
                ),
                (A::AssistantNew, "new"),
                (A::AssistantHistory, "history"),
                (A::AssistantModel, "model"),
                (A::AssistantScrollUp, "scroll"),
            ]
        }
    } else if app.log_searching() {
        vec![
            (A::InputSubmit, "done"),
            (A::InputCancel, "clear"),
            (A::LogsNextMatch, "next"),
        ]
    } else if app.editing() {
        vec![(A::InputSubmit, "done"), (A::InputCancel, "clear")]
    } else {
        match (app.tab, app.keys_focus()) {
            (Screen::Resources, Focus::Logs) => {
                let following = app.focused_logs().is_some_and(|l| l.follow);
                let mut hints = vec![
                    (A::LogsFollow, if following { "pause" } else { "follow" }),
                    (A::Filter, "search"),
                ];
                if app.focused_logs().is_some_and(|l| !l.query.is_empty()) {
                    hints.push((A::LogsNextMatch, "next"));
                    hints.push((A::LogsOnlyMatching, "only matching"));
                }
                if app.focused_logs().is_some_and(|l| {
                    l.count(b9s_logs::Level::Warn)
                        + l.count(b9s_logs::Level::Error)
                        + l.count(b9s_logs::Level::Fatal)
                        > 0
                }) {
                    hints.push((A::LogsNextProblem, "next error"));
                }
                if app
                    .focused_logs()
                    .is_some_and(|l| !l.expanded.is_empty() || l.cursor.is_some())
                {
                    hints.push((A::LogsExpand, "expand"));
                }
                hints.extend([
                    (A::LogsWrap, "wrap"),
                    (A::LogsTimestamps, "times"),
                    (A::LogsPrevious, "previous"),
                ]);
                if A::LogsContainer.available(app) {
                    hints.push((A::LogsContainer, "container"));
                }
                let popped = app.focus == Focus::Logs;
                hints.extend([
                    (A::LogsSince, "since"),
                    (A::LogsSave, "save"),
                    (A::LogsPopOut, if popped { "pop in" } else { "pop out" }),
                ]);
                if popped {
                    hints.push((A::PaneClose, "close"));
                }
                hints.push((A::Help, "help"));
                hints
            }
            (_, Focus::Shell) if app.shell_scrolling() => {
                let mut hints = vec![(A::PagerClose, "back"), (A::ScrollPageUp, "page up")];
                hints.push((A::ShellScrollSearch, "search"));
                if A::ShellScrollNext.available(app) {
                    hints.extend([
                        (A::ShellScrollNext, "next"),
                        (A::ShellScrollPrevious, "previous"),
                    ]);
                }
                hints.extend([(A::PagerCopy, "copy"), (A::Help, "help")]);
                hints
            }
            (_, Focus::Shell) => {
                let session = app
                    .focused_session()
                    .and_then(|i| app.shell.as_ref()?.sessions.get(i));
                let running = session.is_some_and(crate::shell::ShellSession::running);
                let takes_keys = session.is_some_and(crate::shell::ShellSession::takes_keys);
                let local = session.is_some_and(|s| s.plan().is_none());
                let pop = if local {
                    "maximize"
                } else if app.focus == Focus::Shell {
                    "pop in"
                } else {
                    "pop out"
                };
                let mut hints = if takes_keys {
                    vec![(A::ShellRelease, "back to b9s")]
                } else if running {
                    vec![(A::NextPane, "focus")]
                } else {
                    let again = match session.map(|s| &s.source) {
                        Some(crate::shell::SessionSource::Command(_)) => Some("run again"),
                        Some(crate::shell::SessionSource::SignIn(_)) => Some("sign in again"),
                        Some(crate::shell::SessionSource::Exec(_)) => None,
                        _ => Some("reconnect"),
                    };
                    let mut hints: Vec<(A, &str)> =
                        again.map(|a| (A::ShellReconnect, a)).into_iter().collect();
                    hints.push((A::ShellClose, "close"));
                    hints
                };
                hints.push((A::ShellScroll, "scrollback"));
                if app.focused_sessions().len() > 1 {
                    hints.push((A::ShellNextSession, "next session"));
                }
                hints.push((A::ShellPopOut, pop));
                if !running {
                    hints.extend([(A::NextPane, "focus"), (A::Help, "help")]);
                }
                hints
            }
            (Screen::Resources, Focus::Sidebar) => vec![
                (A::Open, "show"),
                (A::AllNamespaces, "all"),
                (A::Namespace, "namespace"),
                (A::NextPane, "focus"),
                (A::Palette, "commands"),
                (A::Help, "help"),
            ],
            (Screen::Resources, Focus::Detail)
                if app.argo_cursor_tab()
                    && app.detail_tab() == crate::state::DetailTab::ArgoResources =>
            {
                vec![
                    (A::Escape, "back"),
                    (A::MarkToggle, "mark"),
                    (A::Open, "show"),
                    (A::ToggleGraph, "graph"),
                    (A::ArgoSync, "sync"),
                    (A::ArgoHistory, "history"),
                    (A::Help, "help"),
                ]
            }
            (Screen::Resources, Focus::Detail | Focus::List)
                if !app.graph_active()
                    && app.argo_scope() == Some(crate::keymap::Scope::ArgoCd) =>
            {
                let mut hints = if app.focus == Focus::Detail {
                    vec![(A::Escape, "back")]
                } else {
                    vec![(A::Filter, "filter")]
                };
                if app.argo_kind().as_deref() == Some(b9s_kube::models::argo::APPLICATION) {
                    hints.extend([
                        (A::ArgoSummary, "summary"),
                        (A::ArgoResources, "resources"),
                        (A::ArgoHistory, "history"),
                        (A::ArgoSync, "sync"),
                        (A::ArgoRefresh, "refresh"),
                        (A::ArgoRollback, "rollback"),
                        (A::ArgoAutoSync, "auto-sync"),
                    ]);
                } else {
                    hints.extend([(A::ArgoSummary, "summary"), (A::Describe, "describe")]);
                }
                hints.push((A::Help, "help"));
                hints
            }
            (Screen::Resources, Focus::Detail | Focus::List)
                if !app.graph_active()
                    && app.argo_scope() == Some(crate::keymap::Scope::Rollouts) =>
            {
                let mut hints = if app.focus == Focus::Detail {
                    vec![(A::Escape, "back")]
                } else {
                    vec![(A::Filter, "filter")]
                };
                hints.extend([
                    (A::RolloutSteps, "steps"),
                    (A::RolloutAnalysis, "analysis"),
                    (A::RolloutPromote, "promote"),
                    (A::RolloutPromoteFull, "full"),
                    (A::RolloutAbort, "abort"),
                    (A::RolloutRetry, "retry"),
                    (A::Logs, "logs"),
                    (A::Help, "help"),
                ]);
                hints
            }
            (Screen::Resources, Focus::Detail | Focus::List)
                if !app.graph_active() && app.release_target().is_some() =>
            {
                let mut hints = if app.focus == Focus::Detail {
                    vec![(A::Escape, "back"), (A::Describe, "summary")]
                } else {
                    vec![(A::Filter, "filter"), (A::Describe, "summary")]
                };
                hints.extend([
                    (A::HelmHistory, "history"),
                    (A::HelmValues, "values"),
                    (A::HelmManifest, "manifest"),
                    (A::HelmDiff, "diff"),
                    (A::HelmRollback, "rollback"),
                    (A::HelmUninstall, "uninstall"),
                    (A::Help, "help"),
                ]);
                hints
            }
            (Screen::Resources, Focus::Detail) => vec![
                (A::Escape, "back"),
                (A::Describe, "describe"),
                (A::Yaml, "yaml"),
                (A::ObjectEvents, "events"),
                (A::PaneMaximize, "maximize"),
                (A::Help, "help"),
            ],
            (_, Focus::Detail) => vec![
                (A::Escape, "back"),
                (A::NextPane, "focus"),
                (A::PaneMaximize, "maximize"),
                (A::Palette, "commands"),
                (A::Help, "help"),
            ],
            (Screen::Resources, _)
                if app.graph_active() && !app.resources.graph.marked.is_empty() =>
            {
                vec![
                    (A::MarkToggle, "toggle"),
                    (A::MarkRange, "range"),
                    (
                        A::ShowMarked,
                        if app.resources.graph.only_marked {
                            "everything"
                        } else {
                            "only these"
                        },
                    ),
                    (A::GraphFocus, "fit them"),
                    (A::Copy, "copy names"),
                    (A::Escape, "clear"),
                    (A::Help, "help"),
                ]
            }
            (Screen::Resources, _) if app.graph_active() => vec![
                (A::Filter, "select"),
                (A::ToggleGraph, "table"),
                (A::GraphDetails, "details"),
                (A::GraphFocus, "focus"),
                (A::GraphFit, "fit"),
                (A::GraphTrace, "trace"),
                (A::GraphFold, "fold"),
                (A::FindNode, "find"),
                (A::Palette, "commands"),
                (A::Help, "help"),
            ],
            (Screen::Resources, _) if !app.resources.marks.is_empty() => vec![
                (A::MarkToggle, "toggle"),
                (A::MarkRange, "range"),
                (
                    A::ShowMarked,
                    if app.resources.only_marked {
                        "every row"
                    } else {
                        "only these"
                    },
                ),
                (A::Copy, "copy names"),
                (A::Escape, "clear"),
                (A::Palette, "commands"),
                (A::Help, "help"),
            ],
            (Screen::Resources, _) => {
                let mut hints = vec![
                    (A::Filter, "filter"),
                    (A::Palette, "kind"),
                    (A::Describe, "describe"),
                    (A::Yaml, "yaml"),
                ];
                let streams: Vec<(A, &str)> = [
                    (A::Logs, "logs"),
                    (A::Shell, "shell"),
                    (A::PortForward, "forward"),
                ]
                .into_iter()
                .filter(|(action, _)| action.available(app))
                .collect();
                if streams.is_empty() {
                    hints.extend([(A::ObjectEvents, "events"), (A::SortNext, "sort")]);
                } else {
                    hints.extend(streams);
                }
                hints.extend([
                    (A::Namespace, "namespace"),
                    (A::Context, "context"),
                    (A::Help, "help"),
                ]);
                hints
            }
            (Screen::Events, _) => vec![
                (A::Filter, "filter"),
                (A::Open, "detail"),
                (A::Namespace, "namespace"),
                (A::Palette, "commands"),
                (A::Help, "help"),
            ],
            (Screen::PortForwards, _) if app.has_selected_forward() => vec![
                (A::ForwardOpen, "open"),
                (A::ForwardCopyUrl, "copy URL"),
                (A::ForwardRestart, "restart"),
                (A::ForwardStop, "stop"),
                (A::Filter, "filter"),
                (A::Help, "help"),
            ],
            (Screen::PortForwards, _) => vec![
                (A::Filter, "filter"),
                (A::Palette, "commands"),
                (A::Help, "help"),
            ],
            (Screen::Overview, _) => {
                let mut hints = Vec::new();
                if app.problem_selected() {
                    hints.extend([(A::ProblemOpen, "show"), (A::ProblemGraph, "graph")]);
                }
                hints.extend([
                    (A::Filter, "filter"),
                    (A::NextPane, "focus"),
                    (A::Namespace, "namespace"),
                    (A::Context, "context"),
                    (A::Palette, "commands"),
                    (A::Help, "help"),
                ]);
                hints
            }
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
