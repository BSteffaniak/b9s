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
//! * [`cluster`]: connecting to a context (client, version, discovery).
//! * [`source`]: the feeds behind the lists (the seam the reflector will
//!   replace).
//! * `browse`: applying the cluster's results: kinds, namespaces, contexts,
//!   filtering, sorting, the detail.
//! * [`filter`], [`suggest`], [`describe`]: the filter language, its
//!   suggestions, and `kubectl describe`.
//! * [`saved_filters`], [`favorites_ui`]: saved filters (`@label`), their
//!   panel and editor.
//! * `marks`: marking several rows of the resource table.
//! * [`graph_view`], `graph_input`: the resource graph (`V`): what it
//!   shows, its plane (camera, layout, paint state), keys and mouse.
//! * [`streams`]: what logs, shells and port-forwards act on, and their
//!   runtime work (the seam to the cluster, with traits tests fake).
//! * [`logs`], [`shell`], [`forwards`]: the logs pane, the shell pane, and
//!   port-forwards (their dialog and screen).
//! * [`actions`]: preview → confirm → execute for what acts on the
//!   cluster (typed confirmation in protected contexts).
//! * [`writes`], [`write_ui`]: writes: the requests behind them (the seam
//!   to the cluster, a trait tests fake), their dry runs and results, the
//!   editor round trip, following rollouts, revealing Secrets.
//! * [`usercmd`]: your commands (`[commands]`): expanding, confirming,
//!   running in the background or the foreground.
//! * `view`: pure rendering onto a bmux `PaintCx`.
//! * `program`: the runtime loop, terminal guard, input, tick.

pub mod actions;
mod ansi;
pub mod appearance;
mod browse;
pub mod cluster;
pub mod commands;
pub mod context;
pub mod describe;
mod dispatch;
pub mod favorites_ui;
pub mod field;
pub mod filter;
mod filter_help;
pub mod forwards;
mod graph_input;
pub mod graph_view;
pub mod helm;
pub mod keymap;
pub mod log_layout;
pub mod logs;
mod marks;
pub mod metrics;
mod mouse;
pub mod msg;
mod nav;
pub mod output;
pub mod outside;
pub mod overview;
pub mod panes;
mod program;
pub mod rbac_ui;
pub mod saved_filters;
pub mod session;
pub mod shell;
pub mod source;
pub mod state;
pub mod streams;
pub mod suggest;
pub mod synthetic;
mod tasks;
pub mod ui;
mod update;
pub mod usercmd;
mod view;
pub mod write_ui;
pub mod writes;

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
mod command_tests;
#[cfg(test)]
mod fixtures;
#[cfg(test)]
mod graph_tests;
#[cfg(test)]
mod live_preview;
#[cfg(test)]
mod overview_tests;
#[cfg(test)]
mod snapshots;
#[cfg(test)]
mod stream_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod write_tests;
