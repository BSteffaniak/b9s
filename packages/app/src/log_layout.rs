//! How a log line is laid out in rows: the level gutter, its time and
//! source, its body (compact for JSON and logfmt, as written otherwise,
//! with ANSI colors), wrapped or cut, and its fields when expanded.
//!
//! Pure, and shared by drawing (styled, with highlights) and by scrolling
//! (which only counts rows). Each line's [`b9s_logs::Record`] was read when
//! it arrived; nothing here parses a line again.

use std::ops::Range;

use b9s_logs::Level;
use b9s_theme::{LogColors, LogLevel, Rgb, Theme, Tone, color};
use bmux_tui::style::{Color, Modifier, Style};
use bmux_tui::text_width::display_width;

use crate::ansi::Run;
use crate::logs::{LogEntry, LogsView};

/// The theme's styles for a logs pane (built once per frame).
#[derive(Debug, Clone)]
pub struct Styles {
    /// Body text.
    pub base: Style,
    /// Times, keys, `…`.
    pub muted: Style,
    /// A note from b9s that is a warning (a divider).
    pub note: Style,
    /// A note that is an error.
    pub note_error: Style,
    /// A match.
    pub hit: Style,
    /// The match `n`/`N` went to.
    pub current: Style,
    /// The line under the cursor (its background).
    pub cursor: Option<Color>,
    /// Source prefixes, by index.
    pub sources: Vec<Style>,
    /// Level colors.
    pub levels: Option<LogColors>,
    /// The error color (a fatal badge's fill).
    pub error: Color,
    /// The same, as the theme has it.
    pub error_rgb: Rgb,
    /// The theme's ANSI colors.
    pub palette: Option<[Color; 16]>,
}

impl Styles {
    /// The styles of `theme` on `bg`.
    #[must_use]
    pub fn new(theme: &Theme, bg: Color) -> Self {
        let source = [
            theme.accent,
            theme.success,
            theme.warning,
            theme.info,
            theme.special,
            theme.accent2,
            theme.error,
        ];
        Self {
            base: theme.text().bg(bg),
            muted: theme.muted().bg(bg),
            note: theme
                .tone_text(Tone::Warning)
                .bg(bg)
                .add_modifier(Modifier::ITALIC),
            note_error: theme
                .tone_text(Tone::Error)
                .bg(bg)
                .add_modifier(Modifier::ITALIC),
            hit: Style::new()
                .fg(color(theme.bg))
                .bg(color(theme.warning))
                .add_modifier(Modifier::BOLD),
            current: Style::new()
                .fg(color(theme.bg))
                .bg(color(theme.accent))
                .add_modifier(Modifier::BOLD),
            cursor: Some(color(theme.selection)),
            sources: source
                .iter()
                .map(|c| {
                    Style::new()
                        .fg(color(*c))
                        .bg(bg)
                        .add_modifier(Modifier::BOLD)
                })
                .collect(),
            levels: Some(theme.log_colors()),
            error: color(theme.error),
            error_rgb: theme.error,
            palette: Some(crate::ansi::theme_ansi(theme)),
        }
    }

    /// No styles: for counting rows.
    #[must_use]
    pub fn plain() -> Self {
        Self {
            base: Style::new(),
            muted: Style::new(),
            note: Style::new(),
            note_error: Style::new(),
            hit: Style::new(),
            current: Style::new(),
            cursor: None,
            sources: vec![Style::new()],
            levels: None,
            error: Color::Default,
            error_rgb: Rgb::new(0, 0, 0),
            palette: None,
        }
    }

    fn badge(&self, level: Level) -> Style {
        self.levels.map_or(self.base, |c| {
            let badge = c.badge(theme_level(level), self.error_rgb);
            match (level, self.base.bg) {
                (Level::Fatal, _) | (_, None) => badge,
                (_, Some(bg)) => badge.bg(bg),
            }
        })
    }

    /// The message style of a line at `level`.
    fn tinted(&self, level: Option<Level>) -> Style {
        let tint = level.and_then(|l| self.levels.and_then(|c| c.tint(theme_level(l))));
        tint.map_or(self.base, |t| self.base.patch(t))
    }
}

/// The theme's level for a record's.
#[must_use]
pub const fn theme_level(level: Level) -> LogLevel {
    match level {
        Level::Trace => LogLevel::Trace,
        Level::Debug => LogLevel::Debug,
        Level::Info => LogLevel::Info,
        Level::Warn => LogLevel::Warn,
        Level::Error => LogLevel::Error,
        Level::Fatal => LogLevel::Fatal,
    }
}

/// Cells of the level gutter (`ERR `).
pub const GUTTER: usize = 4;

/// A character's cells.
fn cell_width(c: char) -> usize {
    display_width(c.encode_utf8(&mut [0; 4]))
}

/// Split runs so that `ranges` (characters of their text) take `hit` (or
/// `current`) over theirs.
#[must_use]
pub fn highlight(
    runs: Vec<Run>,
    ranges: &[Range<usize>],
    hit: Style,
    current: Option<Style>,
) -> Vec<Run> {
    if ranges.is_empty() {
        return runs;
    }
    let mut out: Vec<Run> = Vec::new();
    let mut pos = 0;
    for (text, style) in runs {
        let mut piece = String::new();
        let mut piece_style: Option<Style> = None;
        for c in text.chars() {
            let style = if ranges.iter().any(|r| r.contains(&pos)) {
                current.unwrap_or(hit)
            } else {
                style
            };
            if piece_style != Some(style) && !piece.is_empty() {
                out.push((std::mem::take(&mut piece), piece_style.unwrap_or(style)));
            }
            piece_style = Some(style);
            piece.push(c);
            pos += 1;
        }
        if !piece.is_empty() {
            out.push((piece, piece_style.unwrap_or(style)));
        }
    }
    out
}

/// A field value as shown after `key=`: quoted when it has spaces or
/// quotes, or is empty.
fn shown_value(value: &str) -> String {
    if value.is_empty() || value.contains([' ', '"', '\t']) {
        format!("\"{}\"", value.replace('"', "\\\""))
    } else {
        value.to_owned()
    }
}

/// A structured line, compact: `[time] message key=value …`.
fn compact(entry: &LogEntry, styles: &Styles, tint: Style) -> Vec<Run> {
    let record = &entry.record;
    let mut runs: Vec<Run> = Vec::new();
    if let Some(time) = &record.time {
        runs.push((format!("{time} "), styles.muted));
    }
    let message = record.message.as_deref().unwrap_or("");
    if !message.is_empty() {
        runs.push((message.to_owned(), tint));
    }
    for (i, field) in record.fields.iter().enumerate() {
        let space = if i == 0 && message.is_empty() {
            ""
        } else {
            " "
        };
        runs.push((format!("{space}{}=", field.key), styles.muted));
        let value = if field.json.is_some() {
            field.value.clone()
        } else {
            shown_value(&field.value)
        };
        runs.push((value, styles.base));
    }
    runs
}

/// klog's time (`1213 10:00:00.000001`) as `12-13 10:00:00.000001 `.
fn klog_time(time: &str) -> String {
    let mut out = String::with_capacity(time.len() + 2);
    match (time.get(..2), time.get(2..)) {
        (Some(month), Some(rest)) if rest.len() > 2 => {
            out.push_str(month);
            out.push('-');
            out.push_str(rest);
        }
        _ => out.push_str(time),
    }
    out.push(' ');
    out
}

/// A klog line, compact like a JSON one: `time message key=value …`, its
/// `file:line` last and dim (the level is the gutter's).
fn compact_klog(entry: &LogEntry, styles: &Styles, tint: Style) -> Vec<Run> {
    let record = &entry.record;
    let mut runs: Vec<Run> = Vec::with_capacity(2 + record.fields.len() * 2);
    if let Some(time) = &record.time {
        runs.push((klog_time(time), styles.muted));
    }
    runs.push((record.message.clone().unwrap_or_default(), tint));
    let mut source = None;
    for field in &record.fields {
        if field.key == "source" && source.is_none() {
            source = Some(field.value.as_str());
            continue;
        }
        runs.push((format!(" {}=", field.key), styles.muted));
        runs.push((shown_value(&field.value), styles.base));
    }
    if let Some(source) = source {
        let mut text = String::with_capacity(source.len() + 1);
        text.push(' ');
        text.push_str(source);
        runs.push((text, styles.muted.add_modifier(Modifier::DIM)));
    }
    runs
}

/// The body of a line (without gutter, time and source).
fn body(view: &LogsView, entry: &LogEntry, styles: &Styles) -> Vec<Run> {
    let tint = styles.tinted(entry.record.level);
    if entry.record.format == Some(b9s_logs::Format::Klog) && !view.raw {
        return compact_klog(entry, styles, tint);
    }
    let structured = entry
        .record
        .format
        .is_some_and(b9s_logs::Format::is_structured);
    if structured && !view.raw {
        return compact(entry, styles, tint);
    }
    match (&entry.raw, styles.palette.as_ref()) {
        (Some(raw), Some(palette)) => crate::ansi::runs(raw, tint, Some(palette)),
        _ => vec![(entry.text.clone(), tint)],
    }
}

/// Rows of `width` cells: `prefix` then `body`, continuation rows indented
/// by `indent` cells; `wrap` none cuts with a `…` after skipping `hscroll`
/// cells of the body.
fn wrap(
    prefix: Vec<Run>,
    body: &[Run],
    width: usize,
    mode: b9s_config::WrapMode,
    hscroll: usize,
    styles: &Styles,
) -> Vec<Vec<Run>> {
    use b9s_config::WrapMode;
    let indent: usize = prefix.iter().map(|(t, _)| display_width(t)).sum();
    let indent = if width < indent + 12 { 0 } else { indent };
    let first = width.saturating_sub(indent).max(1);
    let cells: Vec<(char, Style)> = body
        .iter()
        .flat_map(|(t, s)| t.chars().map(move |c| (c, *s)))
        .collect();
    let collect = |range: Range<usize>| -> Vec<Run> {
        let mut out: Vec<Run> = Vec::new();
        for (c, s) in &cells[range] {
            match out.last_mut() {
                Some((text, style)) if style == s => text.push(*c),
                _ => out.push((c.to_string(), *s)),
            }
        }
        out
    };
    if mode == WrapMode::Off {
        let mut skipped = 0;
        let mut start = 0;
        while start < cells.len() && skipped < hscroll {
            skipped += cell_width(cells[start].0);
            start += 1;
        }
        let mut used = 0;
        let mut end = start;
        while end < cells.len() && used + cell_width(cells[end].0) <= first {
            used += cell_width(cells[end].0);
            end += 1;
        }
        let mut row = prefix;
        if end < cells.len() && end > start {
            row.extend(collect(start..end - 1));
            row.push(("…".to_owned(), styles.muted));
        } else {
            row.extend(collect(start..end));
        }
        return vec![row];
    }
    let mut ranges: Vec<Range<usize>> = Vec::new();
    let mut start = 0;
    while start < cells.len() {
        let mut used = 0;
        let mut end = start;
        let mut space = None;
        while end < cells.len() && used + cell_width(cells[end].0) <= first {
            if cells[end].0 == ' ' {
                space = Some(end);
            }
            used += cell_width(cells[end].0);
            end += 1;
        }
        if end == cells.len() {
            ranges.push(start..end);
            break;
        }
        if mode == WrapMode::Soft && cells[end].0 == ' ' {
            // The row ends just before a space: break there.
            space = Some(end);
        }
        match space {
            Some(at) if mode == WrapMode::Soft && at > start => {
                ranges.push(start..at);
                start = at + 1;
            }
            _ => {
                let end = end.max(start + 1);
                ranges.push(start..end);
                start = end;
            }
        }
    }
    let mut rows = Vec::with_capacity(ranges.len().max(1));
    let mut prefix = Some(prefix);
    for range in ranges {
        let mut row = prefix
            .take()
            .unwrap_or_else(|| vec![(" ".repeat(indent), styles.base)]);
        row.extend(collect(range));
        rows.push(row);
    }
    if let Some(prefix) = prefix {
        rows.push(prefix);
    }
    rows
}

/// The rows an expanded line adds: its time, message and fields, one per
/// line (objects and arrays pretty-printed), under the message.
fn expansion(entry: &LogEntry, indent: usize, width: usize, styles: &Styles) -> Vec<Vec<Run>> {
    let record = &entry.record;
    let pad = " ".repeat(indent + 2);
    let mut items: Vec<(&str, String)> = Vec::new();
    if let Some(time) = &record.time {
        items.push(("time", time.clone()));
    }
    if let Some(level) = record.level {
        items.push(("level", level.name().to_owned()));
    }
    if let Some(message) = &record.message
        && record.format.is_some_and(b9s_logs::Format::is_structured)
    {
        items.push(("msg", message.clone()));
    }
    for field in &record.fields {
        let value = field.json.as_ref().map_or_else(
            || field.value.clone(),
            |json| serde_json::to_string_pretty(json).unwrap_or_else(|_| field.value.clone()),
        );
        items.push((&field.key, value));
    }
    let mut rows = Vec::new();
    for (key, value) in items {
        for (i, line) in value.lines().enumerate() {
            let lead = if i == 0 {
                vec![
                    (pad.clone(), styles.base),
                    (format!("{key}: "), styles.muted),
                ]
            } else {
                vec![(
                    format!("{pad}{}", " ".repeat(key.chars().count() + 2)),
                    styles.base,
                )]
            };
            rows.extend(wrap(
                lead,
                &[(line.to_owned(), styles.base)],
                width,
                b9s_config::WrapMode::Soft,
                0,
                styles,
            ));
        }
    }
    rows
}

/// Whether expanding `entry` shows anything.
#[must_use]
pub const fn expandable(entry: &LogEntry) -> bool {
    let r = &entry.record;
    !r.fields.is_empty() || r.time.is_some() || r.message.is_some()
}

/// `entry` as rows of `width` cells. `decorate`: with the query's
/// highlights and the cursor (drawing); without, only the shape (counting).
#[must_use]
pub fn rows(
    view: &LogsView,
    entry: &LogEntry,
    width: usize,
    styles: &Styles,
    decorate: bool,
) -> Vec<Vec<Run>> {
    let mut prefix: Vec<Run> = Vec::new();
    if view.gutter() {
        match entry.record.level {
            Some(level) => {
                prefix.push((level.badge().to_owned(), styles.badge(level)));
                prefix.push((" ".to_owned(), styles.base));
            }
            None => prefix.push((" ".repeat(GUTTER), styles.base)),
        }
    }
    if view.timestamps
        && let Some(t) = entry.timestamp
    {
        prefix.push((format!("{} ", t.to_rfc3339()), styles.muted));
    }
    let note = || {
        let style = if entry.text.starts_with('✗') {
            styles.note_error
        } else {
            styles.note
        };
        vec![(entry.text.clone(), style)]
    };
    let body = entry.source.map_or_else(note, |source| {
        if let Some(label) = view.sources.get(source) {
            let style = styles.sources[source % styles.sources.len()];
            prefix.push((format!("{label} "), style));
        }
        let body = body(view, entry, styles);
        if decorate && !view.query.is_empty() {
            let text: String = body.iter().map(|(t, _)| t.as_str()).collect();
            let ranges = view.query.highlights(&text);
            let current = (view.current == Some(entry.seq)).then_some(styles.current);
            highlight(body, &ranges, styles.hit, current)
        } else {
            body
        }
    });
    let indent: usize = prefix.iter().map(|(t, _)| display_width(t)).sum();
    let mut out = wrap(prefix, &body, width, view.wrap, view.hscroll, styles);
    if view.expanded.contains(&entry.seq) {
        out.extend(expansion(entry, indent, width, styles));
    }
    if decorate
        && view.cursor == Some(entry.seq)
        && let Some(bg) = styles.cursor
    {
        for row in &mut out {
            let used: usize = row.iter().map(|(t, _)| display_width(t)).sum();
            // Matches and a fatal badge keep their fill.
            for (_, style) in row.iter_mut() {
                if style.bg.is_none() || style.bg == styles.base.bg {
                    *style = style.bg(bg);
                }
            }
            if used < width {
                row.push((" ".repeat(width - used), styles.base.bg(bg)));
            }
        }
    }
    out
}

/// How many rows `entry` takes at `width` (one when nothing was drawn yet).
#[must_use]
pub fn count(view: &LogsView, entry: &LogEntry, width: usize) -> usize {
    if width == 0 {
        return 1;
    }
    thread_local! {
        static PLAIN: Styles = Styles::plain();
    }
    PLAIN.with(|styles| rows(view, entry, width, styles, false).len().max(1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use b9s_config::WrapMode;

    fn text(rows: &[Vec<Run>]) -> Vec<String> {
        rows.iter()
            .map(|r| r.iter().map(|(t, _)| t.as_str()).collect())
            .collect()
    }

    fn plain_body(s: &str) -> Vec<Run> {
        vec![(s.to_owned(), Style::new())]
    }

    #[test]
    fn soft_wraps_at_words_and_indents_continuations() {
        let rows = wrap(
            vec![("ERR ".to_owned(), Style::new())],
            &plain_body("connection reset by peer while reading"),
            20,
            WrapMode::Soft,
            0,
            &Styles::plain(),
        );
        assert_eq!(
            text(&rows),
            ["ERR connection reset", "    by peer while", "    reading"]
        );
    }

    #[test]
    fn hard_wraps_at_the_column() {
        let rows = wrap(
            vec![("ERR ".to_owned(), Style::new())],
            &plain_body("connection reset by peer"),
            20,
            WrapMode::Hard,
            0,
            &Styles::plain(),
        );
        assert_eq!(text(&rows), ["ERR connection reset", "     by peer"]);
    }

    #[test]
    fn off_cuts_with_a_marker_and_scrolls_sideways() {
        let line = plain_body("abcdefghijklmnopqrstuvwxyz");
        let rows = wrap(Vec::new(), &line, 10, WrapMode::Off, 0, &Styles::plain());
        assert_eq!(text(&rows), ["abcdefghi…"]);
        let rows = wrap(Vec::new(), &line, 10, WrapMode::Off, 20, &Styles::plain());
        assert_eq!(text(&rows), ["uvwxyz"]);
    }

    #[test]
    fn a_word_longer_than_the_row_breaks_inside() {
        let rows = wrap(
            Vec::new(),
            &plain_body("a supercalifragilistic b"),
            8,
            WrapMode::Soft,
            0,
            &Styles::plain(),
        );
        assert_eq!(text(&rows), ["a", "supercal", "ifragili", "stic b"]);
    }
}
