#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

//! The `b9s` full-screen terminal UI, built on bmux's TUI kit and runtime.
//!
//! The shell is bdag's (panes, the configurable keymap, the command palette,
//! the appearance picker), ported until a shared shell is extracted.
//!
//! Architecture:
//!
//! * [`state`]: pure application state ([`App`]).
//! * `update`: keys, paste, mouse, and messages → `Update<Msg>`.
//! * `dispatch`: keys to [`keymap::Action`]s to behavior.
//! * `nav`: navigation and history.
//! * `tasks`: background work as runtime commands and subscriptions; the
//!   UI never awaits I/O directly.
//! * `view`: pure rendering onto a bmux `PaintCx`.
//! * `program`: the runtime loop, terminal guard, input, tick.

pub mod appearance;
pub mod commands;
pub mod context;
mod dispatch;
pub mod field;
pub mod keymap;
mod mouse;
pub mod msg;
mod nav;
pub mod output;
pub mod outside;
pub mod panes;
mod program;
pub mod session;
pub mod state;
mod tasks;
pub mod ui;
mod update;
mod view;

pub use program::{TuiError, run};
pub use state::{App, Launch};

/// Render the app into a plain-text frame (headless; for tests and snapshots).
#[must_use]
pub fn render_to_text(app: &mut App, width: u16, height: u16) -> Vec<String> {
    use bmux_tui::buffer::Buffer;
    use bmux_tui::frame::Frame;
    use bmux_tui::geometry::Rect;
    use bmux_tui::paint::PaintCx;

    let mut buffer = Buffer::empty(Rect::new(0, 0, width, height));
    {
        let mut frame = Frame::new(&mut buffer);
        let mut cx = PaintCx::new(&mut frame);
        view::render(app, &mut cx);
    }
    if app.output.adapts(&app.theme) {
        app.output.adapt(&mut buffer, &app.theme);
    }
    (0..height)
        .map(|y| buffer.row_symbols(y).unwrap_or_default())
        .collect()
}

#[cfg(test)]
mod snapshots;
#[cfg(test)]
mod tests;
