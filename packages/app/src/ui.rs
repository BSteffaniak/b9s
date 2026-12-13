// Copied from bdag (packages/app/src/ui.rs); keep in sync until the shared shell is extracted.
//! Drawing primitives shared by every view.

use b9s_theme::{Theme, color};
use bmux_tui::geometry::Rect;
use bmux_tui::paint::{LocalRect, PaintCx};
use bmux_tui::style::{Color, Modifier, Style};
use bmux_tui::text::{Line, Span};
use bmux_tui::text_width::display_width;

/// Braille spinner frames.
const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

/// The spinner frame for a tick.
#[must_use]
pub const fn spinner(tick: u64) -> &'static str {
    #[allow(clippy::cast_possible_truncation)] // modulo keeps it tiny
    SPINNER[(tick % SPINNER.len() as u64) as usize]
}

/// Fill a rectangle.
pub fn fill(cx: &mut PaintCx<'_, '_>, rect: Rect, style: Style) {
    if rect.width > 0 && rect.height > 0 {
        cx.fill(LocalRect::terminal(rect), " ", style);
    }
}

/// Write a line at `(x, y)` clipped to `width`.
pub fn put(cx: &mut PaintCx<'_, '_>, x: u16, y: u16, width: u16, line: &Line) {
    if width > 0 {
        cx.write_line(LocalRect::terminal(Rect::new(x, y, width, 1)), line);
    }
}

/// Write styled text.
pub fn put_str(cx: &mut PaintCx<'_, '_>, x: u16, y: u16, width: u16, text: &str, style: Style) {
    put(
        cx,
        x,
        y,
        width,
        &Line::from_spans(vec![Span::styled(text.to_owned(), style)]),
    );
}

/// A text field's spans: its text with the cursor bar where the cursor is
/// (`bar: None` hides the bar), and where the text was drawn, for clicks.
#[must_use]
pub fn field_spans(
    field: &crate::field::TextField,
    style: Style,
    bar: Option<Style>,
) -> (Vec<Span>, Option<u16>) {
    let Some(bar) = bar else {
        return (vec![Span::styled(field.display(), style)], None);
    };
    let (before, after) = field.split_at_cursor();
    let at = width_of(&before);
    (
        vec![
            Span::styled(before, style),
            Span::styled("▏", bar),
            Span::styled(after, style),
        ],
        Some(at),
    )
}

/// Record where a text box's text starts, so a click can move its cursor.
pub fn field_region(
    regions: &std::cell::RefCell<crate::state::Regions>,
    x: u16,
    y: u16,
    width: u16,
    bar: Option<u16>,
) {
    regions.borrow_mut().field = Some(crate::state::FieldRegion { x, y, width, bar });
}

/// A field's spans, or its placeholder after the bar when empty.
#[must_use]
pub fn field_or_placeholder(
    field: &crate::field::TextField,
    style: Style,
    placeholder: Style,
    bar: Style,
) -> (Vec<Span>, Option<u16>) {
    if field.is_empty() {
        (
            vec![
                Span::styled("▏", bar),
                Span::styled(field.placeholder.clone(), placeholder),
            ],
            Some(0),
        )
    } else {
        field_spans(field, style, Some(bar))
    }
}

/// Display width as `u16`.
#[must_use]
pub fn width_of(text: &str) -> u16 {
    u16::try_from(display_width(text)).unwrap_or(u16::MAX)
}

/// Width of a line.
#[must_use]
pub fn line_width(line: &Line) -> u16 {
    u16::try_from(line.width()).unwrap_or(u16::MAX)
}

/// Truncate to a display width, adding `…` when cut.
#[must_use]
pub fn ellipsize(text: &str, width: usize) -> String {
    if display_width(text) <= width {
        return text.to_owned();
    }
    if width == 0 {
        return String::new();
    }
    let mut out = take_width(text, width.saturating_sub(1));
    out.push('…');
    out
}

/// The longest prefix of `text` that fits in `width` columns (no ellipsis).
#[must_use]
pub fn take_width(text: &str, width: usize) -> String {
    let mut out = String::new();
    let mut used = 0;
    for c in text.chars() {
        let w = display_width(c.encode_utf8(&mut [0u8; 4]));
        if used + w > width {
            break;
        }
        used += w;
        out.push(c);
    }
    out
}

/// Truncate in the middle (keeps both ends of links and paths).
#[must_use]
pub fn ellipsize_middle(text: &str, width: usize) -> String {
    let len = display_width(text);
    if len <= width || width < 5 {
        return ellipsize(text, width);
    }
    let keep = width - 1;
    let head = keep / 2;
    let tail = keep - head;
    let chars: Vec<char> = text.chars().collect();
    let start: String = chars.iter().take(head).collect();
    let end: String = chars[chars.len().saturating_sub(tail)..].iter().collect();
    format!("{start}…{end}")
}

/// Pad (or truncate) to an exact display width.
#[must_use]
pub fn pad(text: &str, width: usize) -> String {
    let cut = ellipsize(text, width);
    let fill = width.saturating_sub(display_width(&cut));
    format!("{cut}{}", " ".repeat(fill))
}

/// Word-wrap text to `width` columns.
#[must_use]
pub fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut out = Vec::new();
    for paragraph in text.split('\n') {
        let mut line = String::new();
        for word in paragraph.split(' ') {
            let candidate = if line.is_empty() {
                word.to_owned()
            } else {
                format!("{line} {word}")
            };
            if display_width(&candidate) <= width {
                line = candidate;
            } else {
                if !line.is_empty() {
                    out.push(std::mem::take(&mut line));
                }
                let mut rest = word.to_owned();
                while display_width(&rest) > width {
                    let head = take_width(&rest, width);
                    rest.replace_range(..head.len(), "");
                    out.push(head);
                }
                line = rest;
            }
        }
        out.push(line);
    }
    out
}

/// Center a `w × h` rectangle inside `area`.
#[must_use]
pub fn center(area: Rect, w: u16, h: u16) -> Rect {
    let w = w.min(area.width);
    let h = h.min(area.height);
    Rect::new(
        area.x + (area.width - w) / 2,
        area.y + (area.height - h) / 2,
        w,
        h,
    )
}

/// Shrink a rectangle by `dx` columns and `dy` rows on each side.
#[must_use]
pub const fn inset(r: Rect, dx: u16, dy: u16) -> Rect {
    Rect::new(
        r.x + dx,
        r.y + dy,
        r.width.saturating_sub(dx * 2),
        r.height.saturating_sub(dy * 2),
    )
}

/// One row of a rectangle.
#[must_use]
pub const fn row(r: Rect, y: u16) -> Rect {
    Rect::new(r.x, r.y + y, r.width, 1)
}

/// A rounded panel: background, border (gradient when focused), and an
/// optional title set into the top edge. Returns the inner rectangle.
pub fn panel(
    cx: &mut PaintCx<'_, '_>,
    rect: Rect,
    theme: &Theme,
    title: Option<&Line>,
    focused: bool,
    bg: Color,
) -> Rect {
    if rect.width < 2 || rect.height < 2 {
        return Rect::new(rect.x, rect.y, 0, 0);
    }
    fill(cx, rect, Style::new().bg(bg).fg(color(theme.text)));
    let w = rect.width;
    let perimeter = u64::from(w) * 2 + u64::from(rect.height) * 2;
    let border = |i: u64| -> Style {
        if focused {
            Style::new().fg(theme.gradient_at(i, perimeter)).bg(bg)
        } else {
            Style::new().fg(color(theme.border)).bg(bg)
        }
    };
    let (x0, y0, x1, y1) = (rect.x, rect.y, rect.x + w - 1, rect.y + rect.height - 1);
    for x in x0..=x1 {
        let i = u64::from(x - x0);
        let (top, bottom) = match x {
            _ if x == x0 => ("╭", "╰"),
            _ if x == x1 => ("╮", "╯"),
            _ => ("─", "─"),
        };
        put_str(cx, x, y0, 1, top, border(i));
        put_str(
            cx,
            x,
            y1,
            1,
            bottom,
            border(perimeter / 2 + u64::from(x1 - x)),
        );
    }
    for y in (y0 + 1)..y1 {
        let i = u64::from(y - y0);
        put_str(cx, x0, y, 1, "│", border(perimeter - i));
        put_str(cx, x1, y, 1, "│", border(u64::from(w) + i));
    }
    if let Some(title) = title {
        let max = w.saturating_sub(4);
        put_str(cx, x0 + 1, y0, 1, " ", Style::new().bg(bg));
        put(cx, x0 + 2, y0, max, title);
        let tw = line_width(title).min(max);
        put_str(cx, x0 + 2 + tw, y0, 1, " ", Style::new().bg(bg));
    }
    inset(rect, 2, 1)
}

/// A soft drop shadow to the right of and below `rect`.
pub fn shadow(cx: &mut PaintCx<'_, '_>, rect: Rect, theme: &Theme) {
    let shade = Style::new().bg(color(theme.bg)).fg(color(theme.border));
    let clip = cx.clip();
    if rect.right() < clip.right() {
        for y in (rect.y + 1)..=(rect.y + rect.height).min(clip.bottom().saturating_sub(1)) {
            put_str(cx, rect.right(), y, 1, "▐", shade);
        }
    }
    if rect.y + rect.height < clip.bottom() {
        let w = rect.width.min(clip.right().saturating_sub(rect.x + 1));
        put_str(
            cx,
            rect.x + 1,
            rect.y + rect.height,
            w,
            &"▀".repeat(usize::from(w)),
            shade,
        );
    }
}

/// A smooth progress bar with an accent gradient (eighth-block precision).
pub fn gradient_bar(cx: &mut PaintCx<'_, '_>, area: Rect, fraction: f64, theme: &Theme, bg: Color) {
    const PARTIAL: [&str; 8] = [" ", "▏", "▎", "▍", "▌", "▋", "▊", "▉"];
    let w = u64::from(area.width);
    if w == 0 {
        return;
    }
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss
    )]
    let eighths = (fraction.clamp(0.0, 1.0) * (w * 8) as f64).round() as u64;
    let full = eighths / 8;
    let rem = eighths % 8;
    for i in 0..w {
        #[allow(clippy::cast_possible_truncation)] // i < width (u16)
        let x = area.x + i as u16;
        let fg = theme.gradient_at(i, w);
        let (symbol, style) = if i < full {
            ("█", Style::new().fg(fg).bg(bg))
        } else if i == full && rem > 0 {
            #[allow(clippy::cast_possible_truncation)] // rem < 8
            (
                PARTIAL[rem as usize],
                Style::new().fg(fg).bg(color(theme.raised)),
            )
        } else {
            (" ", Style::new().bg(color(theme.raised)))
        };
        put_str(cx, x, area.y, 1, symbol, style);
    }
}

/// A pill badge span: ` TEXT `.
#[must_use]
pub fn badge(text: &str, style: Style) -> Span {
    Span::styled(format!(" {text} "), style)
}

/// Key hints: `key` caps followed by labels. Returns each drawn hint's
/// rectangle (cap and label), in order, for click routing.
pub fn key_hints(
    cx: &mut PaintCx<'_, '_>,
    area: Rect,
    hints: &[(&str, &str)],
    theme: &Theme,
    bg: Color,
) -> Vec<Rect> {
    fill(cx, area, Style::new().bg(bg));
    let mut spans = vec![Span::styled(" ", Style::new().bg(bg))];
    let mut used = 1usize;
    let mut rects = Vec::new();
    for (key, label) in hints {
        let cap = format!(" {key} ");
        let text = format!(" {label}  ");
        let need = display_width(&cap) + display_width(&text);
        if used + need > usize::from(area.width) {
            break;
        }
        rects.push(Rect::new(
            area.x + u16::try_from(used).unwrap_or(0),
            area.y,
            u16::try_from(need - 2).unwrap_or(0),
            1,
        ));
        used += need;
        spans.push(Span::styled(cap, theme.key()));
        spans.push(Span::styled(text, theme.muted().bg(bg)));
    }
    put(cx, area.x, area.y, area.width, &Line::from_spans(spans));
    rects
}

/// A labeled section header: `FILES (3) ─────`.
pub fn section(
    cx: &mut PaintCx<'_, '_>,
    x: u16,
    y: u16,
    width: u16,
    label: &str,
    theme: &Theme,
    bg: Color,
) {
    let head = format!("{label} ");
    let rule_w = usize::from(width).saturating_sub(display_width(&head));
    put(
        cx,
        x,
        y,
        width,
        &Line::from_spans(vec![
            Span::styled(head, theme.accent().bg(bg).add_modifier(Modifier::BOLD)),
            Span::styled("─".repeat(rule_w), theme.border().bg(bg)),
        ]),
    );
}

/// `1 line`, `3 lines`.
#[must_use]
pub fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_helpers() {
        assert_eq!(ellipsize("hello world", 5), "hell…");
        assert_eq!(ellipsize_middle("abcdefghij", 7), "abc…hij");
        assert_eq!(pad("ab", 4), "ab  ");
        assert_eq!(wrap("one two three", 7), vec!["one two", "three"]);
        assert_eq!(wrap("abcdefghij", 4), vec!["abcd", "efgh", "ij"]);
        let r = center(Rect::new(0, 0, 10, 10), 4, 2);
        assert_eq!((r.x, r.y, r.width, r.height), (3, 4, 4, 2));
    }
}
