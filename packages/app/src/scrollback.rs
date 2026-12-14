//! Scroll mode for terminal sessions (pod shells, your commands' panes,
//! the assistant's execs): the history bmux's terminal keeps
//! (`[ui] shell_scrollback` rows), scrolled, searched and copied.
//!
//! The terminal state already keeps the history and a scroll position
//! (bmux's `TerminalState` is a `ScrollSource`); scroll mode only stops
//! keys going to the program, moves that position, and searches the rows.
//! Rows are counted from the oldest kept, as the terminal view counts them,
//! so a match's row is where the view paints it.

use b9s_theme::Tone;
use bmux_tui_components::scroll_view::ScrollSource;
use bmux_tui_runtime::Update;

use crate::keymap::Action;
use crate::msg::Msg;
use crate::shell::{Found, Scrollback, ShellSession};
use crate::state::{App, Modal};
use crate::write_ui::PromptFor;

impl ShellSession {
    /// Rows of content: the history and the screen.
    #[must_use]
    pub fn content_rows(&self) -> usize {
        let grid = self.terminal.grid();
        grid.max_scrollback_offset() + grid.height()
    }

    /// Rows on view (the terminal is sized to its view).
    #[must_use]
    pub fn view_rows(&self) -> usize {
        usize::from(self.terminal.size().1.max(1))
    }

    /// The first row on view.
    #[must_use]
    pub fn first_row(&self) -> usize {
        let last = self.content_rows().saturating_sub(self.view_rows());
        let state = self.terminal.scroll_state();
        if state.follows_bottom() {
            last
        } else {
            usize::try_from(state.vertical_offset())
                .unwrap_or(usize::MAX)
                .min(last)
        }
    }

    /// Scroll so `row` is the first on view (clamped); the view stops
    /// following new output.
    pub fn scroll_to(&self, row: usize) {
        let last = self.content_rows().saturating_sub(self.view_rows());
        let mut state = self.terminal.scroll_state();
        state.set_vertical_offset(u64::try_from(row.min(last)).unwrap_or(u64::MAX));
        self.terminal.set_scroll_state(state);
    }

    /// Rows `from..from + count` as text, each with the cell of every
    /// character.
    fn row_texts(&self, from: usize, count: usize) -> Vec<(String, Vec<usize>)> {
        let grid = self.terminal.grid();
        let total = self.content_rows();
        let count = count.min(total.saturating_sub(from));
        if count == 0 {
            return Vec::new();
        }
        // `display_rows` counts back from the live bottom and returns at
        // least a screen: keep the last `count`.
        let from_bottom = total.saturating_sub(from + count);
        let mut rows = grid.display_rows(from_bottom, count);
        let extra = rows.len().saturating_sub(count);
        rows.drain(..extra);
        rows.iter()
            .map(|row| {
                let mut text = String::new();
                let mut cells = Vec::new();
                for (i, cell) in row.cells().iter().enumerate() {
                    for c in cell.text().chars() {
                        text.push(c);
                        cells.push(i);
                    }
                }
                (text, cells)
            })
            .collect()
    }

    /// Every match of `query` in the history and screen, oldest first
    /// (case-insensitive unless the query has a capital).
    #[must_use]
    pub fn search(&self, query: &str) -> Vec<Found> {
        if query.is_empty() {
            return Vec::new();
        }
        let exact = query.chars().any(char::is_uppercase);
        let fold = |s: &str| -> Vec<char> {
            if exact {
                s.chars().collect()
            } else {
                s.chars().flat_map(char::to_lowercase).collect()
            }
        };
        let needle = fold(query);
        let mut out = Vec::new();
        for (row, (text, cells)) in self.row_texts(0, self.content_rows()).iter().enumerate() {
            let chars: Vec<char> = text.chars().collect();
            // Folding can change lengths only for rare characters: search
            // the row as is when it does.
            let hay = fold(text);
            if hay.len() != chars.len() {
                continue;
            }
            let mut at = 0;
            while at + needle.len() <= hay.len() {
                if hay[at..at + needle.len()] == needle[..] {
                    out.push(Found {
                        row,
                        start: cells.get(at).copied().unwrap_or(at),
                        text: chars[at..at + needle.len()].iter().collect(),
                    });
                    at += needle.len().max(1);
                } else {
                    at += 1;
                }
            }
        }
        out
    }

    /// The rows on view as text (trailing blanks dropped).
    #[must_use]
    pub fn visible_text(&self) -> String {
        let mut lines: Vec<String> = self
            .row_texts(self.first_row(), self.view_rows())
            .into_iter()
            .map(|(t, _)| t.trim_end().to_owned())
            .collect();
        while lines.last().is_some_and(String::is_empty) {
            lines.pop();
        }
        lines.join("\n")
    }
}

impl App {
    fn scrolling_session(&self) -> Option<&ShellSession> {
        let index = self.focused_session()?;
        self.shell.as_ref()?.sessions.get(index)
    }

    fn scrolling_session_mut(&mut self) -> Option<&mut ShellSession> {
        let index = self.focused_session()?;
        self.shell.as_mut()?.sessions.get_mut(index)
    }

    /// Enter scroll mode on session `index`: keys come back to b9s and
    /// the view holds still while output arrives.
    pub fn enter_scrollback(&mut self, index: usize) -> Update<Msg> {
        let Some(session) = self.shell.as_mut().and_then(|p| p.sessions.get_mut(index)) else {
            return Update::none();
        };
        if session.scrollback.is_none() {
            session.scrollback = Some(Scrollback::default());
            session.scroll_to(session.first_row());
        }
        Update::redraw()
    }

    /// Leave scroll mode: back to the live screen.
    fn leave_scrollback(&mut self) -> Update<Msg> {
        if let Some(session) = self.scrolling_session_mut() {
            session.scrollback = None;
            session.terminal.follow();
        }
        Update::redraw()
    }

    /// Keys in scroll mode: the pager's (scroll, copy, close) and the
    /// search's.
    pub fn shell_scroll_action(&mut self, action: Action) -> Update<Msg> {
        let Some(session) = self.scrolling_session() else {
            return Update::none();
        };
        let page = session.view_rows();
        let first = session.first_row();
        let row = match action {
            Action::ScrollUp => first.saturating_sub(1),
            Action::ScrollDown => first + 1,
            Action::ScrollPageUp => first.saturating_sub(page),
            Action::ScrollPageDown => first + page,
            Action::ScrollTop => 0,
            Action::ScrollBottom => usize::MAX,
            Action::PagerCopy => {
                let text = session.visible_text();
                match crate::outside::copy(&text) {
                    Ok(()) => self.toast(Tone::Success, "Copied the rows on screen"),
                    Err(e) => self.toast(Tone::Error, format!("Clipboard: {e}")),
                }
                return Update::redraw();
            }
            Action::PagerClose => return self.leave_scrollback(),
            Action::ShellScrollSearch => {
                let id = session.id;
                let query = session
                    .scrollback
                    .as_ref()
                    .map_or_default(|s| s.query.clone());
                self.modal = Some(Modal::Prompt {
                    title: "Search the scrollback".to_owned(),
                    field: crate::field::TextField::new("text to find").with_value(&query),
                    purpose: PromptFor::ShellSearch(id),
                });
                return Update::redraw();
            }
            Action::ShellScrollNext => return self.step_match(true),
            Action::ShellScrollPrevious => return self.step_match(false),
            _ => return Update::none(),
        };
        session.scroll_to(row);
        Update::redraw()
    }

    /// Search session `id`'s history for `query`: the newest match on or
    /// above the bottom of the view is shown.
    pub fn search_scrollback(&mut self, id: u64, query: &str) -> Update<Msg> {
        let Some(session) = self
            .shell
            .as_mut()
            .and_then(|p| p.sessions.iter_mut().find(|s| s.id == id))
        else {
            return Update::redraw();
        };
        let matches = session.search(query);
        let bottom = session.first_row() + session.view_rows();
        let current = matches
            .iter()
            .rposition(|m| m.row < bottom)
            .or_else(|| matches.len().checked_sub(1));
        if let Some(found) = current.and_then(|i| matches.get(i)) {
            session.scroll_to(found.row.saturating_sub(session.view_rows() / 2));
        }
        let none = matches.is_empty();
        session.scrollback = Some(Scrollback {
            query: query.to_owned(),
            matches,
            current,
        });
        if none && !query.is_empty() {
            self.toast(Tone::Info, format!("No “{query}” in the scrollback"));
        }
        Update::redraw()
    }

    /// The next match (down) or the previous (up), wrapping.
    fn step_match(&mut self, down: bool) -> Update<Msg> {
        let Some(session) = self.scrolling_session_mut() else {
            return Update::none();
        };
        let half = session.view_rows() / 2;
        let Some(scroll) = session.scrollback.as_mut() else {
            return Update::none();
        };
        let n = scroll.matches.len();
        if n == 0 {
            return Update::none();
        }
        let next = match (scroll.current, down) {
            (Some(at), true) => (at + 1) % n,
            (Some(at), false) => (at + n - 1) % n,
            (None, true) => 0,
            (None, false) => n - 1,
        };
        scroll.current = Some(next);
        let row = scroll.matches[next].row;
        session.scroll_to(row.saturating_sub(half));
        Update::redraw()
    }

    /// The mouse wheel over a session: scrolling up enters scroll mode.
    pub fn wheel_shell(&mut self, delta: isize) {
        let Some(index) = self.focused_session() else {
            return;
        };
        if delta < 0 {
            let _ = self.enter_scrollback(index);
        }
        let Some(session) = self.scrolling_session() else {
            return;
        };
        if session.scrollback.is_none() {
            return;
        }
        let first = session.first_row();
        session.scroll_to(first.saturating_add_signed(delta.clamp(-100_000, 100_000)));
    }
}
