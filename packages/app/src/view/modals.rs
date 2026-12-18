//! Modal overlays.
//!
//! Adapted from bdag's `view/modals.rs`: help (generated from the keymap),
//! scrollable text, the command palette, the layout menu and context menus.

use b9s_theme::{Tone, color};
use bmux_tui::geometry::Rect;
use bmux_tui::paint::PaintCx;
use bmux_tui::style::{Modifier, Style};
use bmux_tui::text::{Line, Span};
use bmux_tui_components::uniform_list::UniformList;

use super::strong;
use crate::actions::{AppAction, Check, Confirm};
use crate::keymap::{Action, Keymap, Scope, display_key};
use crate::state::{App, ListKind, ListRegion, Modal};
use crate::ui;
use crate::view::pointer;
use crate::writes::{LineTone, PreviewLine, WriteKind};

/// Help notes for what is not a key binding (the mouse, configuration),
/// shown at the top of their scope's section.
const NOTES: &[(Scope, &str, &str)] = &[
    (
        Scope::Global,
        "click",
        "select · double-click opens · right-click for actions · wheel scrolls the pane under it",
    ),
    (
        Scope::Global,
        "panes",
        "drag a divider to resize · ┤ ▾ ⤢ × ├ on a title · double-click a title · drag a title to move, dock or stack a pane",
    ),
    (
        Scope::Global,
        "config",
        "rebind any key in config.toml under [keys.<scope>]; `b9s config keys` lists them",
    ),
];

/// One line of the help screen: a section title, or keys and a description.
pub enum HelpLine {
    /// A section title.
    Section(&'static str),
    /// Keys (as bound) and what they do.
    Row(String, String),
    /// Space between sections.
    Gap,
}

/// The help section of your commands.
pub const YOUR_COMMANDS: &str = "Your commands ([commands] in config.toml)";

/// The help section of your hotkeys.
pub const YOUR_HOTKEYS: &str = "Your hotkeys ([hotkeys] in config.toml)";

/// The help screen: every scope's actions with the keys bound to them, and
/// your commands after the resources' keys.
#[must_use]
pub fn help_lines(keymap: &Keymap) -> Vec<HelpLine> {
    let mut lines = Vec::new();
    for scope in Scope::ALL {
        if !lines.is_empty() {
            lines.push(HelpLine::Gap);
        }
        if scope == Scope::Navigation && !keymap.hotkeys().is_empty() {
            lines.push(HelpLine::Section(YOUR_HOTKEYS));
            for hotkey in keymap.hotkeys() {
                let keys: Vec<String> = keymap
                    .keys(hotkey.action)
                    .iter()
                    .map(|k| display_key(k))
                    .collect();
                lines.push(HelpLine::Row(
                    keys.join("  "),
                    format!(
                        "{} ({}: :{})",
                        hotkey.description, hotkey.name, hotkey.command
                    ),
                ));
            }
            lines.push(HelpLine::Gap);
        }
        if scope == Scope::Graph && !keymap.user_actions().is_empty() {
            lines.push(HelpLine::Section(YOUR_COMMANDS));
            for user in keymap.user_actions() {
                let keys: Vec<String> = keymap
                    .keys(user.action)
                    .iter()
                    .map(|k| display_key(k))
                    .collect();
                let keys = if keys.is_empty() {
                    "—".to_owned()
                } else {
                    keys.join("  ")
                };
                lines.push(HelpLine::Row(
                    keys,
                    format!("{} ({})", user.description, user.name),
                ));
            }
            lines.push(HelpLine::Gap);
        }
        lines.push(HelpLine::Section(scope.label()));
        for (_, what, note) in NOTES.iter().filter(|(s, _, _)| *s == scope) {
            lines.push(HelpLine::Row((*what).to_owned(), (*note).to_owned()));
        }
        for action in Action::ALL.iter().filter(|a| a.scope() == scope) {
            let keys: Vec<String> = keymap
                .keys(*action)
                .iter()
                .map(|k| display_key(k))
                .collect();
            let keys = if keys.is_empty() {
                "—".to_owned()
            } else {
                keys.join("  ")
            };
            lines.push(HelpLine::Row(keys, action.label().to_owned()));
        }
    }
    lines
}

/// What a confirmation lists: its lines, then the dry run (the targets
/// while it is on its way).
#[must_use]
pub fn confirm_body(confirm: &Confirm, tick: u64) -> Vec<PreviewLine> {
    let mut body = confirm.lines.clone();
    match &confirm.check {
        Check::None => {}
        Check::Pending => {
            if let AppAction::Write(write) = &confirm.action {
                if write.targets.len() > 1 {
                    body.push(PreviewLine::new(
                        LineTone::Heading,
                        format!("{} objects:", write.targets.len()),
                    ));
                }
                for target in &write.targets {
                    body.push(PreviewLine::text(format!("  • {}", target.long_label())));
                }
            }
            body.push(PreviewLine::new(
                LineTone::Muted,
                format!("{} Asking the server (dry run)…", ui::spinner(tick)),
            ));
        }
        Check::Done(checked) => {
            body.push(PreviewLine::new(LineTone::Muted, "The server's dry run:"));
            body.extend(checked.lines.iter().cloned());
            if let Some(why) = &checked.blocked {
                body.push(PreviewLine::new(
                    LineTone::Error,
                    format!("Cannot confirm: {why}"),
                ));
            }
        }
    }
    body
}

/// Lines a confirmation lists (for scrolling).
#[must_use]
pub fn confirm_len(confirm: &Confirm) -> usize {
    confirm_body(confirm, 0).len()
}

/// A footer row: action hints and, at the right, a note.
struct Footer {
    area: Rect,
    actions: Vec<(Action, &'static str)>,
    note: String,
}

/// Render the open modal.
#[allow(clippy::too_many_lines)] // one arm per modal
pub fn render(app: &mut App, cx: &mut PaintCx<'_, '_>, stage: Rect) {
    match app.modal {
        Some(Modal::Appearance(_)) => return super::appearance::render(app, cx, stage),
        Some(Modal::Layout { .. }) => return layout(app, cx, stage),
        Some(Modal::Context(_)) => return context(app, cx, stage),
        Some(Modal::Favorites(_)) => return super::favorites::panel(app, cx, stage),
        Some(Modal::FilterEditor(_)) => return super::favorites::editor(app, cx, stage),
        Some(Modal::Choice(_)) => return choice(app, cx, stage),
        Some(Modal::Forward(_)) => return forward(app, cx, stage),
        Some(Modal::SignIn(_)) => return sign_in(app, cx, stage),
        _ => {}
    }
    let theme = app.theme;
    let tick = app.tick;
    let overlay = color(theme.overlay);
    let help = help_lines(&app.keymap);
    let mut footer: Option<Footer> = None;
    let Some(modal) = app.modal.as_mut() else {
        return;
    };
    pointer::backdrop(cx, stage);
    match modal {
        Modal::Appearance(_)
        | Modal::Layout { .. }
        | Modal::Context(_)
        | Modal::Favorites(_)
        | Modal::FilterEditor(_)
        | Modal::Choice(_)
        | Modal::Forward(_)
        | Modal::SignIn(_) => {}
        Modal::Confirm(confirm) => {
            let protected = confirm.typed.is_some();
            let body = confirm_body(confirm, tick);
            let extra = 4 + usize::from(protected) * 3;
            let h = u16::try_from(body.len() + extra)
                .unwrap_or(u16::MAX)
                .min(stage.height.saturating_sub(2))
                .max(7);
            let area = ui::center(stage, 96.min(stage.width.saturating_sub(4)), h);
            ui::shadow(cx, area, &theme);
            let title = format!(" {} ", confirm.title);
            app.regions.borrow_mut().modal = Some(area);
            let inner = frame(cx, area, &theme, &title);
            let rows = usize::from(inner.height).saturating_sub(extra - 2);
            confirm.scroll = confirm.scroll.min(body.len().saturating_sub(rows));
            let mut y = inner.y;
            for line in body.iter().skip(confirm.scroll).take(rows) {
                let style = match line.tone {
                    LineTone::Text => theme.text(),
                    LineTone::Muted => theme.muted(),
                    LineTone::Heading => strong(&theme),
                    LineTone::Warning => theme.tone_text(Tone::Warning),
                    LineTone::Error => theme.tone_text(Tone::Error).add_modifier(Modifier::BOLD),
                    LineTone::Added => theme.tone_text(Tone::Success),
                    LineTone::Removed => theme.tone_text(Tone::Error),
                }
                .bg(overlay);
                ui::put_str(cx, inner.x, y, inner.width, &line.text, style);
                y += 1;
            }
            y += 1;
            if let Some(typed) = &confirm.typed {
                ui::put_str(
                    cx,
                    inner.x,
                    y,
                    inner.width,
                    &typed.placeholder,
                    theme.tone_text(Tone::Warning).bg(overlay),
                );
                y += 1;
                let (mut spans, bar) = ui::field_spans(
                    typed,
                    strong(&theme).bg(overlay),
                    Some(theme.accent().bg(overlay)),
                );
                spans.insert(0, Span::styled("› ", theme.accent().bg(overlay)));
                ui::put(cx, inner.x, y, inner.width, &Line::from_spans(spans));
                ui::field_region(
                    &app.regions,
                    inner.x + 2,
                    y,
                    inner.width.saturating_sub(2),
                    bar,
                );
            }
            let (yes, no) = if protected {
                (Action::InputSubmit, Action::InputCancel)
            } else {
                (Action::ConfirmYes, Action::ConfirmNo)
            };
            let mut actions = vec![(yes, "confirm"), (no, "cancel")];
            if let AppAction::Write(write) = &confirm.action {
                match &write.kind {
                    WriteKind::Delete(choice) => {
                        actions.push((Action::ConfirmPropagation, "propagation"));
                        if !choice.force {
                            actions.push((Action::ConfirmGrace, "grace"));
                        }
                        actions.push((Action::ConfirmForce, "force"));
                    }
                    WriteKind::Drain(_) => {
                        actions.push((Action::ConfirmForce, "force"));
                        actions.push((Action::ConfirmEmptyDir, "emptyDir"));
                    }
                    WriteKind::Argo(argo) => {
                        use crate::argo_writes::ArgoWrite;
                        match argo.as_ref() {
                            ArgoWrite::Sync(_) => {
                                actions.extend([
                                    (Action::ConfirmPrune, "prune"),
                                    (Action::ConfirmDryRun, "dry run"),
                                    (Action::ConfirmApplyOnly, "apply only"),
                                    (Action::ConfirmForce, "force"),
                                ]);
                                if confirm.replies.is_empty() {
                                    actions.push((Action::ConfirmRevision, "revision"));
                                }
                            }
                            ArgoWrite::Rollback { .. } => actions.extend([
                                (Action::ConfirmPrune, "prune"),
                                (Action::ConfirmDryRun, "dry run"),
                            ]),
                            ArgoWrite::Refresh { .. } => {
                                actions.push((Action::ConfirmHard, "hard"));
                            }
                            _ => {}
                        }
                    }
                    WriteKind::Apply { force, .. } => {
                        actions.push((
                            Action::ConfirmForce,
                            if *force {
                                "don't force"
                            } else {
                                "force conflicts"
                            },
                        ));
                    }
                    _ => {}
                }
            }
            let note = if body.len() > rows {
                format!(
                    "{}–{} of {} ",
                    confirm.scroll + 1,
                    (confirm.scroll + rows).min(body.len()),
                    body.len()
                )
            } else {
                String::new()
            };
            footer = Some(Footer {
                area: Rect::new(
                    inner.x.saturating_sub(1),
                    inner.bottom().saturating_sub(1),
                    inner.width,
                    1,
                ),
                actions,
                note,
            });
        }
        Modal::Prompt { title, field, .. } => {
            let area = ui::center(stage, 84.min(stage.width.saturating_sub(4)), 5);
            ui::shadow(cx, area, &theme);
            app.regions.borrow_mut().modal = Some(area);
            let inner = frame(cx, area, &theme, &format!(" {title} "));
            let (mut spans, bar) = ui::field_or_placeholder(
                field,
                theme.text().bg(overlay),
                theme.muted().bg(overlay),
                theme.accent().bg(overlay),
            );
            spans.insert(0, Span::styled("› ", theme.accent().bg(overlay)));
            ui::put(cx, inner.x, inner.y, inner.width, &Line::from_spans(spans));
            ui::field_region(
                &app.regions,
                inner.x + 2,
                inner.y,
                inner.width.saturating_sub(2),
                bar,
            );
            footer = Some(Footer {
                area: ui::row(inner, inner.height - 1),
                actions: vec![
                    (Action::InputSubmit, "save"),
                    (Action::InputCancel, "cancel"),
                ],
                note: String::new(),
            });
        }
        Modal::Help { scroll } => {
            let lines = &help;
            let h = u16::try_from(lines.len() + 3)
                .unwrap_or(40)
                .min(stage.height);
            let w = 96.min(stage.width.saturating_sub(4));
            let area = ui::center(stage, w, h);
            let inner = frame(cx, area, &theme, " Keys ");
            app.regions.borrow_mut().modal = Some(area);
            let height = usize::from(inner.height.saturating_sub(1));
            *scroll = (*scroll).min(lines.len().saturating_sub(height));
            for (i, line) in lines.iter().skip(*scroll).take(height).enumerate() {
                let y = inner.y + u16::try_from(i).unwrap_or(0);
                match line {
                    HelpLine::Section(title) => {
                        ui::section(cx, inner.x, y, inner.width, title, &theme, overlay);
                    }
                    HelpLine::Row(keys, what) => ui::put(
                        cx,
                        inner.x,
                        y,
                        inner.width,
                        &Line::from_spans(vec![
                            Span::styled(format!(" {:<11} ", ui::ellipsize(keys, 11)), theme.key()),
                            Span::styled(format!(" {what}"), theme.text().bg(overlay)),
                        ]),
                    ),
                    HelpLine::Gap => {}
                }
            }
            footer = Some(Footer {
                area: ui::row(inner, inner.height - 1),
                actions: vec![
                    (Action::ScrollDown, "scroll"),
                    (Action::ScrollPageDown, "page"),
                    (Action::PagerClose, "close"),
                ],
                note: format!("{}/{}", (*scroll + height).min(lines.len()), lines.len()),
            });
        }
        Modal::Text {
            title,
            lines,
            scroll,
        } => {
            let w = stage.width.saturating_sub(8).min(140);
            let h = stage.height.saturating_sub(2);
            let area = ui::center(stage, w, h);
            app.regions.borrow_mut().modal = Some(area);
            let inner = frame(cx, area, &theme, &format!(" {title} "));
            let height = usize::from(inner.height.saturating_sub(1));
            let base = theme.text().bg(overlay);
            let palette = crate::ansi::theme_ansi(&theme);
            let mut wrapped: Vec<Line> = Vec::new();
            for line in lines.iter() {
                wrapped.extend(pager_rows(line, usize::from(inner.width), base, &palette));
            }
            *scroll = (*scroll).min(wrapped.len().saturating_sub(height));
            for (i, line) in wrapped.iter().skip(*scroll).take(height).enumerate() {
                let y = inner.y + u16::try_from(i).unwrap_or(0);
                ui::put(cx, inner.x, y, inner.width, line);
            }
            footer = Some(Footer {
                area: ui::row(inner, inner.height - 1),
                actions: vec![
                    (Action::ScrollDown, "scroll"),
                    (Action::PagerCopy, "copy"),
                    (Action::PagerClose, "close"),
                ],
                note: format!(
                    "{}/{}",
                    (*scroll + height).min(wrapped.len()),
                    wrapped.len()
                ),
            });
        }
        Modal::Palette {
            query,
            items,
            rows,
            mode,
        } => {
            let w = 100.min(stage.width.saturating_sub(4));
            let h = 18.min(stage.height);
            let area = Rect::new(stage.x + (stage.width - w) / 2, stage.y + 1, w, h);
            let title = match mode {
                crate::state::PaletteMode::Find => " Find in the graph ",
                crate::state::PaletteMode::Commands => " Commands ",
                crate::state::PaletteMode::Models => " Assistant model ",
                crate::state::PaletteMode::Conversations => " Conversations ",
            };
            let inner = frame(cx, area, &theme, title);
            app.regions.borrow_mut().modal = Some(area);
            let (mut spans, bar) = ui::field_or_placeholder(
                query,
                theme.text().bg(overlay),
                theme.muted().bg(overlay),
                theme.accent().bg(overlay),
            );
            spans.insert(0, Span::styled("› ", theme.accent().bg(overlay)));
            ui::put(cx, inner.x, inner.y, inner.width, &Line::from_spans(spans));
            ui::field_region(
                &app.regions,
                inner.x + 2,
                inner.y,
                inner.width.saturating_sub(2),
                bar,
            );
            let list_area = Rect::new(
                inner.x,
                inner.y + 2,
                inner.width,
                inner.height.saturating_sub(2),
            );
            let items = items.clone();
            UniformList::new("palette", items.len()).paint(
                list_area,
                rows,
                cx,
                |i, r, selected, cx| {
                    let item = &items[i];
                    let bg = if selected {
                        color(theme.selection)
                    } else {
                        overlay
                    };
                    ui::fill(cx, r, Style::new().bg(bg));
                    let key = item
                        .key
                        .as_ref()
                        .map_or_else(String::new, |k| format!(" {k} "));
                    let key_w = ui::width_of(&key);
                    let hint_w = usize::from(ui::width_of(&item.hint)) + 2;
                    let label_w =
                        usize::from(r.width).saturating_sub(hint_w + usize::from(key_w) + 3);
                    ui::put(
                        cx,
                        r.x,
                        r.y,
                        r.width,
                        &Line::from_spans(vec![
                            Span::styled("› ", theme.accent().bg(bg)),
                            Span::styled(
                                ui::pad(&ui::ellipsize_middle(&item.label, label_w), label_w),
                                if selected {
                                    strong(&theme).bg(bg)
                                } else {
                                    theme.text().bg(bg)
                                },
                            ),
                            Span::styled(format!("{:>hint_w$}", item.hint), theme.muted().bg(bg)),
                            Span::styled(" ", Style::new().bg(bg)),
                        ]),
                    );
                    if key_w > 0 {
                        ui::put_str(cx, r.right() - key_w, r.y, key_w, &key, theme.key());
                    }
                },
            );
            app.regions.borrow_mut().lists.push(ListRegion {
                kind: ListKind::Palette,
                rect: list_area,
                first: rows.offset(),
                len: items.len(),
            });
        }
    }
    if let Some(footer) = footer {
        let overlay = color(app.theme.overlay);
        ui::fill(cx, footer.area, Style::new().bg(overlay));
        super::chrome::action_hints(app, cx, footer.area, &footer.actions, overlay);
        let w = ui::width_of(&footer.note);
        if w > 0 && footer.area.width > w {
            ui::put_str(
                cx,
                footer.area.right() - w,
                footer.area.y,
                w,
                &footer.note,
                app.theme.muted().bg(overlay).add_modifier(Modifier::ITALIC),
            );
        }
    }
}

/// The layout menu: show or hide this screen's panes, or reset the layout.
fn layout(app: &mut App, cx: &mut PaintCx<'_, '_>, stage: Rect) {
    let theme = app.theme;
    let overlay = color(theme.overlay);
    let rows = app.layout_rows();
    let open: Vec<bool> = rows
        .iter()
        .map(|row| match row {
            crate::panes::LayoutRow::Pane(pane) => app.pane_open(*pane),
            crate::panes::LayoutRow::Reset => false,
        })
        .collect();
    let h = u16::try_from(rows.len() + 4)
        .unwrap_or(10)
        .min(stage.height);
    let area = ui::center(stage, 52.min(stage.width), h);
    pointer::backdrop(cx, stage);
    app.regions.borrow_mut().modal = Some(area);
    ui::shadow(cx, area, &theme);
    let inner = frame(cx, area, &theme, " Layout ");
    let Some(Modal::Layout { rows: list }) = app.modal.as_mut() else {
        return;
    };
    let list_area = Rect::new(
        inner.x,
        inner.y,
        inner.width,
        inner.height.saturating_sub(1),
    );
    UniformList::new("layout", rows.len()).paint(list_area, list, cx, |i, r, selected, cx| {
        let bg = if selected {
            color(theme.selection)
        } else {
            overlay
        };
        ui::fill(cx, r, Style::new().bg(bg));
        let line = match rows[i] {
            crate::panes::LayoutRow::Pane(pane) => Line::from_spans(vec![
                Span::styled(if open[i] { " ● " } else { " ○ " }, theme.accent().bg(bg)),
                Span::styled(pane.name().to_owned(), theme.text().bg(bg)),
                Span::styled(
                    if open[i] { "  shown" } else { "  closed" },
                    theme.muted().bg(bg),
                ),
            ]),
            crate::panes::LayoutRow::Reset => Line::from_spans(vec![
                Span::styled(" ↺ ", theme.accent().bg(bg)),
                Span::styled("Reset the layout", theme.text().bg(bg)),
            ]),
        };
        ui::put(cx, r.x, r.y, r.width, &line);
    });
    let first = list.offset();
    app.regions.borrow_mut().lists.push(ListRegion {
        kind: ListKind::Layout,
        rect: list_area,
        first,
        len: rows.len(),
    });
    super::chrome::action_hints(
        app,
        cx,
        Rect::new(
            inner.x.saturating_sub(1),
            inner.bottom().saturating_sub(1),
            inner.width,
            1,
        ),
        &[
            (Action::MenuConfirm, "show / hide"),
            (Action::MenuClose, "close"),
        ],
        overlay,
    );
}

/// A context menu, at the pointer where it fits (flipped left or up
/// where it does not).
fn context(app: &mut App, cx: &mut PaintCx<'_, '_>, stage: Rect) {
    let theme = app.theme;
    let overlay = color(theme.overlay);
    let Some(Modal::Context(menu)) = app.modal.as_ref() else {
        return;
    };
    let keys: Vec<String> = menu
        .items
        .iter()
        .map(|item| app.keymap.key(item.action).unwrap_or_default())
        .collect();
    let label_w = menu
        .items
        .iter()
        .map(|i| ui::width_of(&i.label))
        .max()
        .unwrap_or(0);
    let key_w = keys.iter().map(|k| ui::width_of(k)).max().unwrap_or(0);
    let title = format!(" {} ", menu.title);
    // Borders, a cell of padding each side, and a gap before the keys.
    let w = (label_w + key_w + if key_w > 0 { 3 } else { 0 } + 4)
        .max(ui::width_of(&title) + 4)
        .min(stage.width.saturating_sub(2).max(20))
        .min(stage.width);
    let h = u16::try_from(menu.items.len() + 2)
        .unwrap_or(u16::MAX)
        .min(stage.height);
    let (px, py) = menu.at;
    let x = if px + w <= stage.right() {
        px
    } else {
        px.saturating_sub(w).max(stage.x)
    };
    let y = if py + h <= stage.bottom() {
        py
    } else {
        py.saturating_sub(h.saturating_sub(1))
            .max(stage.y)
            .min(stage.bottom().saturating_sub(h))
    };
    let area = Rect::new(x, y, w, h);
    pointer::backdrop(cx, stage);
    app.regions.borrow_mut().modal = Some(area);
    ui::shadow(cx, area, &theme);
    let title = ui::ellipsize(&title, usize::from(w.saturating_sub(4)));
    let inner = frame(cx, area, &theme, &title);
    let Some(Modal::Context(menu)) = app.modal.as_mut() else {
        return;
    };
    let labels: Vec<String> = menu.items.iter().map(|i| i.label.clone()).collect();
    UniformList::new("context", labels.len()).paint(
        inner,
        &mut menu.rows,
        cx,
        |i, r, selected, cx| {
            let bg = if selected {
                color(theme.selection)
            } else {
                overlay
            };
            ui::fill(cx, r, Style::new().bg(bg));
            let key = &keys[i];
            let kw = ui::width_of(key);
            let room = usize::from(r.width.saturating_sub(kw + 3));
            ui::put_str(
                cx,
                r.x + 1,
                r.y,
                r.width.saturating_sub(1),
                &ui::ellipsize(&labels[i], room),
                theme.text().bg(bg),
            );
            if kw > 0 && r.width > kw + 1 {
                ui::put_str(cx, r.right() - kw - 1, r.y, kw, key, theme.muted().bg(bg));
            }
            pointer::action(cx, r);
        },
    );
    let first = menu.rows.offset();
    let len = menu.items.len();
    app.regions.borrow_mut().lists.push(ListRegion {
        kind: ListKind::Context,
        rect: inner,
        first,
        len,
    });
}

/// A choice menu's key hints (the saved files panel has its own keys).
const fn choice_hints(purpose: &crate::logs::ChoicePurpose) -> &'static [(Action, &'static str)] {
    if matches!(purpose, crate::logs::ChoicePurpose::SavedFiles(_)) {
        &[
            (Action::SavedFileView, "view"),
            (Action::SavedFileOpen, "$PAGER"),
            (Action::SavedFileDelete, "delete"),
            (Action::SavedFileCopyPath, "copy path"),
            (Action::MenuClose, "close"),
        ]
    } else {
        &[
            (Action::MenuConfirm, "choose"),
            (Action::MenuClose, "cancel"),
        ]
    }
}

/// A choice menu (a container, how far back), centered.
fn choice(app: &mut App, cx: &mut PaintCx<'_, '_>, stage: Rect) {
    let theme = app.theme;
    let overlay = color(theme.overlay);
    let Some(Modal::Choice(menu)) = app.modal.as_ref() else {
        return;
    };
    let label_w = menu
        .items
        .iter()
        // ` › ` before the label, two spaces before the hint.
        .map(|(l, h)| ui::width_of(l) + ui::width_of(h) + 5)
        .max()
        .unwrap_or(0);
    let title = format!(" {} ", menu.title);
    let w = (label_w + 4)
        .max(ui::width_of(&title) + 4)
        .max(36)
        .min(stage.width.saturating_sub(4));
    let h = u16::try_from(menu.items.len() + 3)
        .unwrap_or(u16::MAX)
        .min(stage.height);
    let area = ui::center(stage, w, h);
    pointer::backdrop(cx, stage);
    app.regions.borrow_mut().modal = Some(area);
    ui::shadow(cx, area, &theme);
    let inner = frame(cx, area, &theme, &title);
    let Some(Modal::Choice(menu)) = app.modal.as_mut() else {
        return;
    };
    let list_area = Rect::new(
        inner.x,
        inner.y,
        inner.width,
        inner.height.saturating_sub(1),
    );
    let items = menu.items.clone();
    UniformList::new("choice", items.len()).paint(
        list_area,
        &mut menu.rows,
        cx,
        |i, r, selected, cx| {
            let bg = if selected {
                color(theme.selection)
            } else {
                overlay
            };
            ui::fill(cx, r, Style::new().bg(bg));
            let (label, hint) = &items[i];
            ui::put(
                cx,
                r.x,
                r.y,
                r.width,
                &Line::from_spans(vec![
                    Span::styled(" › ", theme.accent().bg(bg)),
                    Span::styled(
                        label.clone(),
                        if selected {
                            strong(&theme).bg(bg)
                        } else {
                            theme.text().bg(bg)
                        },
                    ),
                    Span::styled(format!("  {hint}"), theme.muted().bg(bg)),
                ]),
            );
            pointer::action(cx, r);
        },
    );
    let first = menu.rows.offset();
    app.regions.borrow_mut().lists.push(ListRegion {
        kind: ListKind::Choice,
        rect: list_area,
        first,
        len: items.len(),
    });
    let hints = choice_hints(&menu.purpose);
    super::chrome::action_hints(
        app,
        cx,
        Rect::new(
            inner.x.saturating_sub(1),
            inner.bottom().saturating_sub(1),
            inner.width,
            1,
        ),
        hints,
        overlay,
    );
}

/// The port-forward dialog: the declared ports, then the fields.
#[allow(clippy::too_many_lines)] // one dialog, top to bottom
fn forward(app: &mut App, cx: &mut PaintCx<'_, '_>, stage: Rect) {
    use crate::forwards::ForwardField;
    let theme = app.theme;
    let overlay = color(theme.overlay);
    let Some(Modal::Forward(dialog)) = app.modal.as_ref() else {
        return;
    };
    let ports = dialog.ports.len().min(6);
    let h = u16::try_from(ports + 11).unwrap_or(20).min(stage.height);
    let area = ui::center(stage, 72.min(stage.width.saturating_sub(4)), h);
    pointer::backdrop(cx, stage);
    app.regions.borrow_mut().modal = Some(area);
    ui::shadow(cx, area, &theme);
    let title = format!(" Port-forward {} ", dialog.target.label());
    let inner = frame(cx, area, &theme, &title);
    ui::put_str(
        cx,
        inner.x,
        inner.y,
        inner.width,
        &format!(
            "{} in {} · {}",
            dialog.target.label(),
            dialog.target.namespace,
            app.context_label()
        ),
        theme.muted().bg(overlay),
    );
    let mut y = inner.y + 2;
    let Some(Modal::Forward(dialog)) = app.modal.as_mut() else {
        return;
    };
    if dialog.ports.is_empty() {
        ui::put_str(
            cx,
            inner.x,
            y,
            inner.width,
            "No ports declared: type the remote port",
            theme.muted().bg(overlay),
        );
        y += 2;
    } else {
        ui::section(
            cx,
            inner.x,
            y,
            inner.width,
            "Declared ports",
            &theme,
            overlay,
        );
        y += 1;
        let list_area = Rect::new(inner.x, y, inner.width, u16::try_from(ports).unwrap_or(1));
        let items: Vec<(u16, String)> = dialog
            .ports
            .iter()
            .map(|p| (p.port, p.label.clone()))
            .collect();
        let remote = dialog.remote.value().trim().to_owned();
        UniformList::new("forward-ports", items.len()).paint(
            list_area,
            &mut dialog.rows,
            cx,
            |i, r, _, cx| {
                let (port, label) = &items[i];
                let chosen = remote == port.to_string();
                let bg = if chosen {
                    color(theme.selection)
                } else {
                    overlay
                };
                ui::fill(cx, r, Style::new().bg(bg));
                ui::put(
                    cx,
                    r.x,
                    r.y,
                    r.width,
                    &Line::from_spans(vec![
                        Span::styled(if chosen { " ● " } else { " ○ " }, theme.accent().bg(bg)),
                        Span::styled(format!("{port:<6}"), strong(&theme).bg(bg)),
                        Span::styled(label.clone(), theme.muted().bg(bg)),
                    ]),
                );
                pointer::action(cx, r);
            },
        );
        let first = dialog.rows.offset();
        app.regions.borrow_mut().lists.push(ListRegion {
            kind: ListKind::ForwardPorts,
            rect: list_area,
            first,
            len: items.len(),
        });
        y += u16::try_from(ports).unwrap_or(1) + 1;
    }
    let Some(Modal::Forward(dialog)) = app.modal.as_ref() else {
        return;
    };
    let fields = [
        (ForwardField::Remote, "Remote port", &dialog.remote),
        (ForwardField::Local, "Local port", &dialog.local),
        (ForwardField::Address, "Address", &dialog.address),
    ];
    for (field, label, text) in fields {
        let active = dialog.field == field;
        let label_style = if active {
            theme.accent().bg(overlay).add_modifier(Modifier::BOLD)
        } else {
            theme.muted().bg(overlay)
        };
        ui::put_str(cx, inner.x, y, 14, &format!("{label:<13}"), label_style);
        let (mut spans, bar) = if active {
            ui::field_or_placeholder(
                text,
                theme.text().bg(overlay),
                theme.muted().bg(overlay),
                theme.accent().bg(overlay),
            )
        } else {
            (
                vec![Span::styled(
                    if text.is_empty() {
                        text.placeholder.clone()
                    } else {
                        text.value().to_owned()
                    },
                    if text.is_empty() {
                        theme.muted().bg(overlay)
                    } else {
                        theme.text().bg(overlay)
                    },
                )],
                None,
            )
        };
        if field == ForwardField::Local && !dialog.local_typed {
            spans.push(Span::styled(
                "  (any free port if taken)",
                theme.muted().bg(overlay).add_modifier(Modifier::ITALIC),
            ));
        }
        let x = inner.x + 14;
        ui::put(
            cx,
            x,
            y,
            inner.width.saturating_sub(14),
            &Line::from_spans(spans),
        );
        if active {
            ui::field_region(&app.regions, x, y, inner.width.saturating_sub(14), bar);
        }
        y += 1;
    }
    if let Some(error) = &dialog.error {
        ui::put_str(
            cx,
            inner.x,
            y,
            inner.width,
            &format!("✗ {error}"),
            theme.tone_text(b9s_theme::Tone::Error).bg(overlay),
        );
    }
    super::chrome::action_hints(
        app,
        cx,
        Rect::new(
            inner.x.saturating_sub(1),
            inner.bottom().saturating_sub(1),
            inner.width,
            1,
        ),
        &[
            (Action::MenuConfirm, "start"),
            (Action::MenuDown, "port"),
            (Action::DialogNextField, "next field"),
            (Action::MenuClose, "cancel"),
        ],
        overlay,
    );
}

/// "Sign in again?": what expired, what signing in runs, and the answers.
fn sign_in(app: &App, cx: &mut PaintCx<'_, '_>, stage: Rect) {
    let Some(Modal::SignIn(sign_in)) = app.modal.as_ref() else {
        return;
    };
    let theme = app.theme;
    let overlay = color(theme.overlay);
    pointer::backdrop(cx, stage);
    let width = 84.min(stage.width.saturating_sub(4));
    let text_w = usize::from(width.saturating_sub(4)).max(10);
    let rows: Vec<(String, LineTone)> = crate::sign_in::prompt_lines(app, sign_in)
        .into_iter()
        .flat_map(|line| {
            let wrapped = ui::wrap(&line.text, text_w);
            let wrapped = if wrapped.is_empty() {
                vec![String::new()]
            } else {
                wrapped
            };
            wrapped.into_iter().map(move |row| (row, line.tone))
        })
        .collect();
    let h = u16::try_from(rows.len() + 4)
        .unwrap_or(u16::MAX)
        .min(stage.height.saturating_sub(2))
        .max(7);
    let area = ui::center(stage, width, h);
    ui::shadow(cx, area, &theme);
    app.regions.borrow_mut().modal = Some(area);
    let inner = frame(cx, area, &theme, " Sign in again? ");
    let visible = usize::from(inner.height).saturating_sub(2);
    for (i, (text, tone)) in rows.iter().take(visible).enumerate() {
        let style = match tone {
            LineTone::Muted => theme.muted(),
            LineTone::Heading => strong(&theme),
            _ => theme.text(),
        }
        .bg(overlay);
        let y = inner.y + u16::try_from(i).unwrap_or(u16::MAX);
        ui::put_str(cx, inner.x, y, inner.width, text, style);
    }
    let footer = Rect::new(
        inner.x.saturating_sub(1),
        inner.bottom().saturating_sub(1),
        inner.width,
        1,
    );
    ui::fill(cx, footer, Style::new().bg(overlay));
    super::chrome::action_hints(
        app,
        cx,
        footer,
        &[
            (Action::SignInConfirm, "sign in"),
            (Action::SignInLater, "not now"),
            (Action::SignInAlways, "always for this context"),
        ],
        overlay,
    );
}

/// A modal frame with a title; returns the inner area.
pub(super) fn frame(
    cx: &mut PaintCx<'_, '_>,
    area: Rect,
    theme: &b9s_theme::Theme,
    title: &str,
) -> Rect {
    let overlay = color(theme.overlay);
    let title = Line::from_spans(vec![Span::styled(
        title.to_owned(),
        theme.title().bg(overlay),
    )]);
    ui::panel(cx, area, theme, Some(&title), true, overlay)
}

/// One line of scrollable text as rows `width` wide: plain text wraps at
/// words; a line with ANSI colors (a command's output) keeps them and
/// wraps at the edge.
fn pager_rows(
    line: &str,
    width: usize,
    base: Style,
    palette: &[bmux_tui::style::Color; 16],
) -> Vec<Line> {
    if !crate::ansi::has_escapes(line) {
        return ui::wrap(line, width)
            .into_iter()
            .map(|row| Line::from_spans(vec![Span::styled(row, base)]))
            .collect();
    }
    let width = width.max(1);
    let mut rows: Vec<Line> = Vec::new();
    let mut row: Vec<Span> = Vec::new();
    let mut used = 0;
    for (text, style) in crate::ansi::runs(line, base, Some(palette)) {
        let mut piece = String::new();
        for c in text.chars() {
            let w = bmux_tui::text_width::display_width(c.encode_utf8(&mut [0; 4]));
            if used + w > width && used > 0 {
                if !piece.is_empty() {
                    row.push(Span::styled(std::mem::take(&mut piece), style));
                }
                rows.push(Line::from_spans(std::mem::take(&mut row)));
                used = 0;
            }
            piece.push(c);
            used += w;
        }
        if !piece.is_empty() {
            row.push(Span::styled(piece, style));
        }
    }
    rows.push(Line::from_spans(row));
    rows
}
