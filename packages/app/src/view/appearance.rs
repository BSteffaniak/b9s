// Copied from bdag (packages/app/src/view/appearance.rs); keep in sync until the shared shell is extracted.
//! The appearance picker: Follow Bcode, the palettes and the profiles on the
//! left, a sample of b9s in the previewed colors on the right, and bcode's
//! contrast rows below. The whole UI behind it is restyled too.

use b9s_theme::{Theme, Tone, color};
use bcode_tui_theme::picker::app::AppPickerRowKind;
use bcode_tui_theme::picker::contrast::ContrastRow;
use bmux_tui::geometry::Rect;
use bmux_tui::paint::PaintCx;
use bmux_tui::style::{Modifier, Style};
use bmux_tui::text::{Line, Span};

use super::strong;
use crate::state::{App, ListKind, ListRegion, Modal};
use crate::ui;
use crate::view::pointer;

/// Rows the contrast controls take.
#[allow(clippy::cast_possible_truncation)] // five rows
const CONTRAST_ROWS: u16 = ContrastRow::ALL.len() as u16;

/// Render the open picker.
#[allow(clippy::too_many_lines)] // list, preview, notes, contrast: one modal
pub fn render(app: &App, cx: &mut PaintCx<'_, '_>, stage: Rect) {
    let Some(Modal::Appearance(picker)) = &app.modal else {
        return;
    };
    let theme = app.theme;
    let overlay = color(theme.overlay);
    let w = stage.width.saturating_sub(4).min(118);
    let h = stage.height.saturating_sub(2).min(36);
    let area = ui::center(stage, w, h);
    pointer::backdrop(cx, stage);
    app.regions.borrow_mut().modal = Some(area);
    ui::shadow(cx, area, &theme);
    let title = Line::from_spans(vec![Span::styled(
        format!(" Appearance · {} ", theme.name),
        theme.title().bg(overlay),
    )]);
    let inner = ui::panel(cx, area, &theme, Some(&title), true, overlay);
    if inner.height < 8 {
        return;
    }

    // Notes and contrast rows at the bottom.
    let mut notes: Vec<(String, Style)> = vec![(
        picker.model.mode_label(),
        theme.accent().bg(overlay).add_modifier(Modifier::BOLD),
    )];
    if let Some(note) = picker.model.pinned_note() {
        notes.push((note, theme.tone_text(Tone::Warning).bg(overlay)));
    }
    if let Some(error) = &picker.error {
        notes.push((error.clone(), theme.tone_text(Tone::Error).bg(overlay)));
    }
    let contrast_h = if inner.height >= 18 { CONTRAST_ROWS } else { 0 };
    let notes_h = u16::try_from(notes.len()).unwrap_or(1) + 1;
    let body_h = inner.height.saturating_sub(contrast_h + notes_h + 1);
    let body = Rect::new(inner.x, inner.y, inner.width, body_h);
    let wide = body.width >= 84;
    let list_w = if wide { 44.min(body.width) } else { body.width };
    let list = Rect::new(body.x, body.y, list_w, body.height);
    rows(app, cx, list, overlay);
    if wide {
        sample(
            app,
            &theme,
            cx,
            Rect::new(
                list.right() + 2,
                body.y,
                body.width - list_w - 2,
                body.height,
            ),
        );
    }

    let mut y = body.bottom();
    for (text, style) in &notes {
        ui::put_str(cx, inner.x, y, inner.width, text, *style);
        y += 1;
    }
    {
        use crate::keymap::Action;
        super::chrome::action_hints(
            app,
            cx,
            Rect::new(inner.x.saturating_sub(1), y, inner.width, 1),
            &[
                (Action::MenuConfirm, "apply"),
                (Action::MenuClose, "cancel"),
                (Action::FollowBcode, "follow Bcode"),
                (Action::ContrastNext, "contrast & color"),
                (Action::ContrastRaise, "adjust"),
                (Action::ContrastReset, "reset"),
            ],
            overlay,
        );
    }
    if contrast_h > 0 {
        let rows_area = Rect::new(
            inner.x,
            inner.bottom() - contrast_h,
            inner.width,
            contrast_h,
        );
        contrast_rows(app, cx, rows_area, overlay);
        app.regions.borrow_mut().lists.push(ListRegion {
            kind: ListKind::Contrast,
            rect: rows_area,
            first: 0,
            len: ContrastRow::ALL.len(),
        });
    }
}

/// bcode's contrast and color controls, one row each: the label, a gauge
/// and the value (the focused row marked). Painted here rather than with
/// bcode's `ContrastRowsComponent`, whose `components` feature builds
/// bmux's Mermaid renderer (a wasm32 guest) that b9s does not need.
fn contrast_rows(app: &App, cx: &mut PaintCx<'_, '_>, area: Rect, overlay: bmux_tui::style::Color) {
    let Some(Modal::Appearance(picker)) = &app.modal else {
        return;
    };
    let theme = app.theme;
    let controls = picker.model.contrast();
    let shown = controls.shown();
    let label_w = ContrastRow::ALL
        .iter()
        .map(|row| ui::width_of(row.label()))
        .max()
        .unwrap_or(0)
        + 2;
    for (i, row) in ContrastRow::ALL.iter().enumerate() {
        let y = area.y + u16::try_from(i).unwrap_or(0);
        if y >= area.bottom() {
            break;
        }
        let focused = controls.focus() == Some(*row);
        let r = Rect::new(area.x, y, area.width, 1);
        ui::fill(cx, r, Style::new().bg(overlay));
        let (marker, style) = if focused {
            (
                "▸ ",
                theme.accent().bg(overlay).add_modifier(Modifier::BOLD),
            )
        } else {
            ("  ", theme.muted().bg(overlay))
        };
        ui::put_str(
            cx,
            r.x,
            y,
            label_w,
            &format!("{marker}{}", row.label()),
            style,
        );
        let value = row
            .slider_label(&shown)
            .unwrap_or_else(|| shown.minimum.to_string());
        let value_w = ui::width_of(&value);
        let gauge_x = r.x + label_w + 1;
        let gauge_w = r.width.saturating_sub(label_w + value_w + 3);
        if let Some(position) = row.slider_position(&shown)
            && gauge_w > 4
        {
            #[allow(clippy::cast_precision_loss)] // hundredths
            let fraction = position as f64 / 100.0;
            ui::gradient_bar(
                cx,
                Rect::new(gauge_x, y, gauge_w, 1),
                fraction,
                &theme,
                overlay,
            );
        }
        let value_style = if focused {
            theme.text().bg(overlay).add_modifier(Modifier::BOLD)
        } else {
            theme.text().bg(overlay)
        };
        ui::put_str(
            cx,
            r.right().saturating_sub(value_w + 1),
            y,
            value_w,
            &value,
            value_style,
        );
        pointer::action(cx, r);
    }
}

/// The picker rows, scrolled to keep the cursor in view.
fn rows(app: &App, cx: &mut PaintCx<'_, '_>, area: Rect, overlay: bmux_tui::style::Color) {
    let Some(Modal::Appearance(picker)) = &app.modal else {
        return;
    };
    let theme = app.theme;
    let rows = picker.model.rows();
    let cursor = picker.model.cursor();
    let height = usize::from(area.height);
    let first = cursor
        .saturating_sub(height / 2)
        .min(rows.len().saturating_sub(height));
    let focused = picker.model.contrast().focus().is_none();
    for (i, row) in rows.iter().enumerate().skip(first).take(height) {
        let y = area.y + u16::try_from(i - first).unwrap_or(0);
        let r = Rect::new(area.x, y, area.width, 1);
        let selected = i == cursor;
        let bg = if selected {
            if focused {
                color(theme.selection)
            } else {
                color(theme.raised)
            }
        } else {
            overlay
        };
        ui::fill(cx, r, Style::new().bg(bg));
        let line = match row.kind {
            AppPickerRowKind::Heading(_) => Line::from_spans(vec![Span::styled(
                format!(" {}", row.label),
                theme.accent().bg(bg).add_modifier(Modifier::BOLD),
            )]),
            AppPickerRowKind::Pinned(_) => Line::from_spans(vec![Span::styled(
                format!("   {}", row.label),
                theme.tone_text(Tone::Warning).bg(bg),
            )]),
            _ => {
                let label_w = usize::from(r.width).saturating_sub(4);
                let detail = row.detail.as_deref().map_or_default(|d| format!("  {d}"));
                let label = ui::ellipsize(&row.label, label_w);
                let detail_w = label_w.saturating_sub(ui::width_of(&label).into());
                Line::from_spans(vec![
                    Span::styled(
                        if row.chosen { " ● " } else { "   " },
                        theme.accent().bg(bg),
                    ),
                    Span::styled(
                        label,
                        if selected {
                            strong(&theme).bg(bg)
                        } else {
                            theme.text().bg(bg)
                        },
                    ),
                    Span::styled(ui::ellipsize(&detail, detail_w), theme.muted().bg(bg)),
                ])
            }
        };
        ui::put(cx, r.x, y, r.width, &line);
        if !matches!(row.kind, AppPickerRowKind::Heading(_)) {
            pointer::action(cx, r);
        }
    }
    app.regions.borrow_mut().lists.push(ListRegion {
        kind: ListKind::Appearance,
        rect: area,
        first,
        len: rows.len(),
    });
}

/// A small sample of b9s in `theme`'s colors.
#[allow(clippy::too_many_lines)] // a still life, line by line
fn sample(app: &App, theme: &Theme, cx: &mut PaintCx<'_, '_>, area: Rect) {
    if area.width < 30 || area.height < 14 {
        return;
    }
    let bg = color(theme.bg);
    let raised = color(theme.raised);
    let surface = color(theme.surface);
    ui::fill(cx, area, Style::new().bg(bg));
    let w = area.width;
    // Header and tabs.
    ui::fill(cx, ui::row(area, 0), Style::new().bg(raised));
    ui::put(
        cx,
        area.x,
        area.y,
        w,
        &Line::from_spans(vec![
            Span::styled(
                " ◆ b9s ",
                theme.accent().bg(raised).add_modifier(Modifier::BOLD),
            ),
            Span::styled(" staging ", theme.badge(Tone::Info)),
            Span::styled("  ns shop", theme.muted().bg(raised)),
        ]),
    );
    ui::put(
        cx,
        area.x,
        area.y + 1,
        w,
        &Line::from_spans(vec![
            Span::styled(
                " 1 ◇ Resources ",
                theme.accent().bg(bg).add_modifier(Modifier::BOLD),
            ),
            Span::styled("  2 ▤ Events   3 ⇄ Port forwards", theme.muted().bg(bg)),
        ]),
    );
    // A table panel.
    let list = Rect::new(area.x, area.y + 2, w, 7);
    let title = Line::from_spans(vec![Span::styled("◇ Pods", theme.title().bg(surface))]);
    let inner = ui::panel(cx, list, theme, Some(&title), true, surface);
    let rows: [(&str, Tone, &str, &str); 4] = [
        ("●", Tone::Success, "web-7d9f8c6b5-x2kqz", "Running"),
        ("●", Tone::Error, "web-7d9f8c6b5-p9tln", "CrashLoopBackOff"),
        (
            "●",
            Tone::Info,
            "worker-5c4b7f9d8-q7wmr",
            "ContainerCreating",
        ),
        ("○", Tone::Muted, "migrate-28937415-zx4vb", "Completed"),
    ];
    for (i, (dot, tone, name, status)) in rows.iter().enumerate() {
        let y = inner.y + u16::try_from(i).unwrap_or(0);
        if y >= inner.bottom() {
            break;
        }
        let selected = i == 1;
        let rbg = if selected {
            color(theme.selection)
        } else {
            surface
        };
        ui::fill(
            cx,
            Rect::new(inner.x, y, inner.width, 1),
            Style::new().bg(rbg),
        );
        let name_w = usize::from(inner.width).saturating_sub(22).max(8);
        ui::put(
            cx,
            inner.x,
            y,
            inner.width,
            &Line::from_spans(vec![
                Span::styled(format!("{dot} "), theme.tone_text(*tone).bg(rbg)),
                Span::styled(
                    ui::pad(name, name_w),
                    if selected {
                        strong(theme).bg(rbg)
                    } else {
                        theme.text().bg(rbg)
                    },
                ),
                Span::styled((*status).to_owned(), theme.tone_text(*tone).bg(rbg)),
            ]),
        );
    }
    // Two graph cards and an edge.
    let y = list.bottom() + 1;
    let card_w = (w.saturating_sub(6) / 2).min(26);
    let card = |cx: &mut PaintCx<'_, '_>, x: u16, name: &str, tone: Tone, selected: bool| {
        let r = Rect::new(x, y, card_w, 4);
        let cbg = color(theme.raised);
        let border = if selected { theme.accent } else { theme.border };
        let inner = ui::panel(cx, r, theme, None, false, cbg);
        if selected {
            for bx in r.x..r.right() {
                ui::put_str(cx, bx, r.y, 1, "━", Style::new().fg(color(border)).bg(cbg));
            }
        }
        ui::put(
            cx,
            inner.x.saturating_sub(1),
            inner.y,
            inner.width + 1,
            &Line::from_spans(vec![
                Span::styled("▎● ", theme.tone_text(tone).bg(cbg)),
                Span::styled(name.to_owned(), strong(theme).bg(cbg)),
            ]),
        );
        ui::put_str(
            cx,
            inner.x + 1,
            inner.y + 1,
            inner.width,
            if tone == Tone::Error {
                "1/2 ready · 14 restarts"
            } else {
                "routes to 2 pods"
            },
            theme.tone_text(tone).bg(cbg),
        );
    };
    card(cx, area.x + 1, "svc/web", Tone::Success, false);
    let edge_x = area.x + 1 + card_w;
    let gap = 4u16;
    ui::put_str(
        cx,
        edge_x,
        y + 2,
        gap,
        "──▸",
        Style::new().fg(color(theme.accent)).bg(bg),
    );
    card(cx, edge_x + gap, "deploy/web", Tone::Error, true);
    // Tones.
    let y = y + 5;
    if y < area.bottom() {
        ui::put(
            cx,
            area.x + 1,
            y,
            w.saturating_sub(1),
            &Line::from_spans(vec![
                Span::styled("✓ success  ", theme.tone_text(Tone::Success).bg(bg)),
                Span::styled("! warning  ", theme.tone_text(Tone::Warning).bg(bg)),
                Span::styled("✗ error  ", theme.tone_text(Tone::Error).bg(bg)),
                Span::styled("● info  ", theme.tone_text(Tone::Info).bg(bg)),
                Span::styled("◆ special", theme.tone_text(Tone::Special).bg(bg)),
            ]),
        );
    }
    if y + 1 < area.bottom() {
        // The sample's hints, with the keys as bound (not clickable: a still life).
        let hints: Vec<(String, &str)> = [
            (crate::keymap::Action::Describe, "describe"),
            (crate::keymap::Action::Palette, "commands"),
        ]
        .iter()
        .filter_map(|(a, label)| app.keymap.key(*a).map(|k| (k, *label)))
        .collect();
        let hints: Vec<(&str, &str)> = hints.iter().map(|(k, l)| (k.as_str(), *l)).collect();
        ui::key_hints(cx, Rect::new(area.x, y + 1, w, 1), &hints, theme, bg);
    }
}
