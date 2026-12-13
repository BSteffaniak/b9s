//! Modal overlays.
//!
//! Adapted from bdag's `view/modals.rs`: help (generated from the keymap),
//! scrollable text, the command palette, the layout menu and context menus.

use b9s_theme::color;
use bmux_tui::geometry::Rect;
use bmux_tui::paint::PaintCx;
use bmux_tui::style::{Modifier, Style};
use bmux_tui::text::{Line, Span};
use bmux_tui_components::uniform_list::UniformList;

use super::strong;
use crate::keymap::{Action, Keymap, Scope, display_key};
use crate::state::{App, ListKind, ListRegion, Modal};
use crate::ui;
use crate::view::pointer;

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
        "drag a divider to resize · ┤ ▾ ⤢ × ├ on a title · double-click a title",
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
    Row(String, &'static str),
    /// Space between sections.
    Gap,
}

/// The help screen: every scope's actions with the keys bound to them.
#[must_use]
pub fn help_lines(keymap: &Keymap) -> Vec<HelpLine> {
    let mut lines = Vec::new();
    for scope in Scope::ALL {
        if !lines.is_empty() {
            lines.push(HelpLine::Gap);
        }
        lines.push(HelpLine::Section(scope.label()));
        for (_, what, note) in NOTES.iter().filter(|(s, _, _)| *s == scope) {
            lines.push(HelpLine::Row((*what).to_owned(), note));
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
            lines.push(HelpLine::Row(keys, action.label()));
        }
    }
    lines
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
        _ => {}
    }
    let theme = app.theme;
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
        | Modal::FilterEditor(_) => {}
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
            let mut wrapped: Vec<String> = Vec::new();
            for line in lines.iter() {
                wrapped.extend(ui::wrap(line, usize::from(inner.width)));
            }
            *scroll = (*scroll).min(wrapped.len().saturating_sub(height));
            for (i, line) in wrapped.iter().skip(*scroll).take(height).enumerate() {
                let y = inner.y + u16::try_from(i).unwrap_or(0);
                ui::put_str(cx, inner.x, y, inner.width, line, theme.text().bg(overlay));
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
            find,
        } => {
            let w = 100.min(stage.width.saturating_sub(4));
            let h = 18.min(stage.height);
            let area = Rect::new(stage.x + (stage.width - w) / 2, stage.y + 1, w, h);
            let title = if *find {
                " Find in the graph "
            } else {
                " Commands "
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
