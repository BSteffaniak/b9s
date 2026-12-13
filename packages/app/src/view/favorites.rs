//! The saved filters panel and the saved filter editor.
//!
//! Adapted from bdag's `view/favorites.rs`.

use b9s_theme::{Tone, color};
use bmux_tui::geometry::Rect;
use bmux_tui::paint::PaintCx;
use bmux_tui::style::{Modifier, Style};
use bmux_tui::text::{Line, Span};

use super::chrome::action_hints;
use super::modals::frame;
use crate::favorites_ui::{EditorField, Hit};
use crate::keymap::Action;
use crate::saved_filters::Origin;
use crate::state::{App, Modal};
use crate::ui;
use crate::view::pointer;

fn hit(app: &App, cx: &mut PaintCx<'_, '_>, what: Hit, rect: Rect) {
    app.regions.borrow_mut().favorites.push((what, rect));
    pointer::action(cx, rect);
}

/// The saved filters of a screen: apply, edit, delete, new.
#[allow(clippy::too_many_lines)] // one panel, top to bottom
pub fn panel(app: &App, cx: &mut PaintCx<'_, '_>, stage: Rect) {
    let Some(Modal::Favorites(panel)) = &app.modal else {
        return;
    };
    let theme = app.theme;
    let bg = color(theme.overlay);
    let favorites = app.favorites(panel.screen);
    let visible = usize::from(stage.height.saturating_sub(8)).max(3);
    let shown = favorites.len().clamp(1, visible);
    let h = u16::try_from(shown * 2 + 4).unwrap_or(20).min(stage.height);
    let area = ui::center(stage, 96.min(stage.width.saturating_sub(4)), h);
    pointer::backdrop(cx, stage);
    app.regions.borrow_mut().modal = Some(area);
    ui::shadow(cx, area, &theme);
    let inner = frame(
        cx,
        area,
        &theme,
        &format!(" Saved {} filters ", panel.screen.name()),
    );
    if inner.height < 2 {
        return;
    }
    let footer = Rect::new(inner.x, inner.y + inner.height - 1, inner.width, 1);
    if favorites.is_empty() {
        ui::put_str(
            cx,
            inner.x + 1,
            inner.y,
            inner.width.saturating_sub(2),
            "No saved filters yet. Make one from the current filter, or declare them in filters.toml.",
            theme.muted().bg(bg),
        );
    }
    // Two lines per filter: label and buttons, then the filter text.
    let first = panel.rows.selected.saturating_sub(shown.saturating_sub(1));
    for (row, (i, f)) in favorites
        .iter()
        .enumerate()
        .skip(first)
        .take(shown)
        .enumerate()
    {
        let y = inner.y + u16::try_from(row * 2).unwrap_or(0);
        if y + 1 >= footer.y {
            break;
        }
        let picked = i == panel.rows.selected;
        let row_bg = if picked { color(theme.selection) } else { bg };
        let rect = Rect::new(inner.x, y, inner.width, 2);
        ui::fill(cx, rect, Style::new().bg(row_bg));
        // The buttons, at the right of the first line.
        let armed = panel.armed.as_deref() == Some(f.label.as_str());
        let (edit, delete) = match f.origin {
            Origin::Declared => (" ✎ view ", " declared "),
            Origin::Saved if armed => (" ✎ edit ", " × again to delete "),
            Origin::Saved => (" ✎ edit ", " × "),
        };
        let dw = ui::width_of(delete);
        let ew = ui::width_of(edit);
        let dx = inner.right().saturating_sub(dw + 1);
        let ex = dx.saturating_sub(ew + 1);
        let label_room = ex.saturating_sub(inner.x + 4);
        let label_style = theme.accent().bg(row_bg).add_modifier(Modifier::BOLD);
        ui::put_str(
            cx,
            inner.x + 1,
            y,
            2,
            if picked { "▸" } else { " " },
            label_style,
        );
        ui::put_str(
            cx,
            inner.x + 3,
            y,
            label_room,
            &ui::ellipsize(&format!("★ {}", f.label), usize::from(label_room)),
            label_style,
        );
        if let Some(d) = &f.description {
            let used = ui::width_of(&format!("★ {}", f.label)) + 2;
            if used < label_room {
                ui::put_str(
                    cx,
                    inner.x + 3 + used,
                    y,
                    label_room - used,
                    &ui::ellipsize(d, usize::from(label_room - used)),
                    theme.muted().bg(row_bg),
                );
            }
        }
        ui::put_str(cx, ex, y, ew, edit, theme.key().bg(row_bg));
        hit(app, cx, Hit::Edit(i), Rect::new(ex, y, ew, 1));
        let delete_style = match (f.origin, armed) {
            (Origin::Declared, _) => theme.muted().bg(row_bg),
            (Origin::Saved, true) => theme.tone_text(Tone::Error).bg(row_bg),
            (Origin::Saved, false) => theme.key().bg(row_bg),
        };
        ui::put_str(cx, dx, y, dw, delete, delete_style);
        if f.origin == Origin::Saved {
            hit(app, cx, Hit::Delete(i), Rect::new(dx, y, dw, 1));
        }
        let room = inner.width.saturating_sub(6);
        ui::put_str(
            cx,
            inner.x + 5,
            y + 1,
            room,
            &ui::ellipsize(&f.filter, usize::from(room)),
            theme.text().bg(row_bg),
        );
        // The rest of the row applies it.
        hit(
            app,
            cx,
            Hit::Row(i),
            Rect::new(inner.x, y, ex.saturating_sub(inner.x), 1),
        );
        hit(
            app,
            cx,
            Hit::Row(i),
            Rect::new(inner.x, y + 1, inner.width, 1),
        );
    }
    let mut actions = vec![
        (Action::MenuConfirm, "apply"),
        (Action::SavedFilterEdit, "edit"),
        (Action::SavedFilterNew, "new"),
        (Action::SavedFilterDelete, "delete"),
        (Action::MenuClose, "close"),
    ];
    if favorites.is_empty() {
        actions.retain(|(a, _)| matches!(a, Action::SavedFilterNew | Action::MenuClose));
    }
    action_hints(app, cx, footer, &actions, bg);
}

/// Editing one saved filter.
#[allow(clippy::too_many_lines)] // one dialog, top to bottom
pub fn editor(app: &App, cx: &mut PaintCx<'_, '_>, stage: Rect) {
    let Some(Modal::FilterEditor(editor)) = &app.modal else {
        return;
    };
    let theme = app.theme;
    let bg = color(theme.overlay);
    let problems = editor.problems.len().min(3);
    let h = u16::try_from(14 + problems).unwrap_or(18).min(stage.height);
    let area = ui::center(stage, 96.min(stage.width.saturating_sub(4)), h);
    pointer::backdrop(cx, stage);
    app.regions.borrow_mut().modal = Some(area);
    ui::shadow(cx, area, &theme);
    let what = editor.screen.name();
    let title = match (&editor.original, editor.read_only) {
        (Some(label), true) => format!(" ★ {label} (declared) "),
        (Some(label), false) => format!(" Edit ★ {label} "),
        (None, _) => format!(" New saved {what} filter "),
    };
    let inner = frame(cx, area, &theme, &title);
    if inner.height < 6 {
        return;
    }
    let label_w: u16 = 13;
    let field_x = inner.x + 1 + label_w;
    let field_w = inner.right().saturating_sub(field_x + 1);
    let mut y = inner.y;
    for (field, name, text) in [
        (EditorField::Label, "label", &editor.label),
        (EditorField::Filter, "filter", &editor.filter),
        (EditorField::Description, "description", &editor.description),
        (EditorField::Contexts, "contexts", &editor.contexts),
    ] {
        let focused = editor.focus == Some(field) && !editor.read_only;
        let row = Rect::new(field_x.saturating_sub(1), y, field_w + 2, 1);
        let field_bg = if focused { color(theme.raised) } else { bg };
        ui::fill(cx, row, Style::new().bg(field_bg));
        ui::put_str(
            cx,
            inner.x + 1,
            y,
            label_w,
            name,
            if focused {
                theme.accent().bg(bg)
            } else {
                theme.muted().bg(bg)
            },
        );
        let (spans, bar) = if focused {
            ui::field_or_placeholder(
                text,
                theme.text().bg(field_bg),
                theme.muted().bg(field_bg),
                theme.accent().bg(field_bg),
            )
        } else if text.is_empty() {
            (
                vec![Span::styled(
                    text.placeholder.clone(),
                    theme.muted().bg(field_bg),
                )],
                None,
            )
        } else {
            ui::field_spans(text, theme.text().bg(field_bg), None)
        };
        ui::put(cx, field_x, y, field_w, &Line::from_spans(spans));
        if focused {
            ui::field_region(&app.regions, field_x, y, field_w, bar);
        } else if !editor.read_only {
            hit(app, cx, Hit::Field(field), row);
        }
        y += 2;
    }
    // What the filter selects, or what it can't use.
    if editor.problems.is_empty() {
        let line = if editor.preview.is_empty() {
            String::new()
        } else {
            format!("✓ {}", editor.preview)
        };
        ui::put_str(
            cx,
            field_x,
            y,
            field_w,
            &line,
            theme.tone_text(Tone::Success).bg(bg),
        );
        y += 1;
    } else {
        for problem in editor.problems.iter().take(3) {
            ui::put_str(
                cx,
                field_x,
                y,
                field_w,
                &ui::ellipsize(&format!("⚠ {problem}"), usize::from(field_w)),
                theme.tone_text(Tone::Warning).bg(bg),
            );
            y += 1;
        }
    }
    let note = if editor.read_only {
        Some((
            "Declared in your configuration (filters.toml or [filters]); edit it there.".to_owned(),
            theme.muted().bg(bg),
        ))
    } else {
        editor
            .error
            .as_ref()
            .map(|e| (e.clone(), theme.tone_text(Tone::Error).bg(bg)))
    };
    if let Some((text, style)) = note {
        ui::put_str(
            cx,
            field_x,
            y,
            field_w,
            &ui::ellipsize(&text, usize::from(field_w)),
            style,
        );
    }
    // Buttons.
    let by = inner.y + inner.height - 2;
    let mut x = field_x;
    let mut buttons: Vec<(&str, Hit, Style)> = Vec::new();
    if !editor.read_only {
        buttons.push((" Save ", Hit::Save, theme.badge(Tone::Success)));
    }
    buttons.push((
        if editor.read_only {
            " Close "
        } else {
            " Cancel "
        },
        Hit::Cancel,
        theme.key().bg(bg),
    ));
    if editor.original.is_some() && !editor.read_only {
        buttons.push((" Delete ", Hit::Remove, theme.tone_text(Tone::Error).bg(bg)));
    }
    for (text, what, style) in buttons {
        let w = ui::width_of(text);
        ui::put_str(cx, x, by, w, text, style);
        hit(app, cx, what, Rect::new(x, by, w, 1));
        x += w + 2;
    }
    let footer = Rect::new(inner.x, inner.y + inner.height - 1, inner.width, 1);
    let mut actions = vec![
        (Action::EditorNextField, "next field"),
        (
            Action::InputCancel,
            if editor.focus.is_some() {
                "leave field"
            } else {
                "cancel"
            },
        ),
    ];
    if !editor.read_only {
        actions.insert(0, (Action::InputSubmit, "save"));
        if editor.original.is_some() {
            actions.push((Action::EditorDelete, "delete"));
        }
    }
    action_hints(app, cx, footer, &actions, bg);
    // Typing the filter: the filter helper, under the field, on top.
    if app.filter_help_open() {
        super::chrome::help_panel(
            app,
            cx,
            super::chrome::HelpPlace::Below {
                x: field_x.saturating_sub(1),
                width: field_w + 2,
                top: inner.y + 3,
                bottom: stage.y + stage.height,
            },
            editor.filter.value(),
            &editor.preview,
            &editor.problems,
            ("save", "close"),
        );
    }
}
