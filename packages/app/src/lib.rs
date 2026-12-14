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
//! * [`argo`], [`argo_writes`]: Argo CD and Argo Rollouts where their CRDs
//!   are served: the Applications index and the `ARGO` column, their
//!   tables, detail tabs and writes.
//! * [`writes`], [`write_ui`]: writes: the requests behind them (the seam
//!   to the cluster, a trait tests fake), their dry runs and results, the
//!   editor round trip, following rollouts, revealing Secrets.
//! * [`sign_in`]: signing in again when the context's AWS SSO session expired (the
//!   question, the sign-in's terminal pane, reconnecting), and warning before it does.
//! * [`usercmd`]: your commands (`[commands]`): expanding, confirming,
//!   running in the background or the foreground.
//! * [`assistant`], `assistant_backend`, [`assistant_pick`],
//!   `assistant_host`: the assistant's dock (Bcode conversations with b9s's
//!   tools, feature `assistant`): its state, what the screen says, the
//!   model and conversation pickers, and the writes it asks for (through
//!   [`actions`], with the reply).
//! * `view`: pure rendering onto a bmux `PaintCx`.
//! * `program`: the runtime loop, terminal guard, input, tick.

pub mod actions;
mod ansi;
pub mod appearance;
pub mod argo;
pub mod argo_writes;
pub mod assistant;
mod assistant_backend;
#[cfg(feature = "assistant")]
pub mod assistant_host;
pub mod assistant_pick;
mod browse;
pub mod cluster;
pub mod commands;
pub mod containers;
pub mod context;
pub mod describe;
mod dispatch;
mod exec_run;
pub mod favorites_ui;
pub mod field;
pub mod filter;
mod filter_help;
pub mod forwards;
mod graph_input;
pub mod graph_view;
pub mod helm;
pub mod hotkeys;
pub mod keymap;
pub mod local_pty;
pub mod log_layout;
pub mod logs;
mod marks;
pub mod metrics;
mod mouse;
pub mod msg;
mod nav;
pub mod node_shell;
pub mod output;
pub mod outside;
pub mod overview;
pub mod panes;
mod program;
pub mod rbac_ui;
pub mod saved_files;
pub mod saved_filters;
mod scrollback;
pub mod session;
pub mod shell;
pub mod sign_in;
pub mod source;
pub mod state;
pub mod streams;
pub mod suggest;
pub mod synthetic;
mod tasks;
pub mod ui;
mod update;
pub mod used_by_ui;
pub mod usercmd;
mod view;
pub mod views;
pub mod workloads;
pub mod write_ui;
pub mod writes;

pub use program::{TuiError, run};
pub use state::{App, Launch};

/// Stop the in-process Bcode daemon, if one was started (call after the TUI
/// exits).
#[cfg(feature = "assistant")]
pub async fn shutdown() {
    b9s_assistant::shutdown_embedded(std::time::Duration::from_secs(3)).await;
}

/// Nothing to stop without the assistant.
#[cfg(not(feature = "assistant"))]
#[allow(clippy::unused_async)] // same signature as the assistant build
pub async fn shutdown() {}

/// Which Bcode the assistant would use (for `b9s doctor`): `installed
/// (<path>) (why)` or `embedded (why)`; or why there is none.
///
/// # Errors
///
/// * Why the assistant has no Bcode (off, not built in, none installed)
pub fn assistant_bcode(
    config: &b9s_config::AssistantConfig,
    flag: Option<&str>,
) -> Result<String, String> {
    if config.disabled {
        return Err("off ([assistant] disabled = true)".to_owned());
    }
    #[cfg(feature = "assistant")]
    {
        b9s_assistant::which_bcode(
            config.runtime,
            b9s_assistant::NamedExecutable {
                flag: flag.map(b9s_assistant::expand_home),
                configured: config.bcode.as_deref().map(b9s_assistant::expand_home),
            },
        )
    }
    #[cfg(not(feature = "assistant"))]
    {
        let _ = flag;
        Err("this build has no assistant (feature `assistant`)".to_owned())
    }
}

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
mod argo_tests;
#[cfg(all(test, feature = "assistant"))]
mod assistant_tests;
#[cfg(test)]
mod command_tests;
#[cfg(test)]
mod containers_tests;
#[cfg(test)]
mod fixtures;
#[cfg(test)]
mod graph_tests;
#[cfg(test)]
mod live_preview;
#[cfg(test)]
mod node_shell_tests;
#[cfg(test)]
mod overview_tests;
#[cfg(test)]
mod pane_tests;
#[cfg(test)]
mod sign_in_tests;
#[cfg(test)]
mod snapshots;
#[cfg(test)]
mod stream_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod write_tests;
