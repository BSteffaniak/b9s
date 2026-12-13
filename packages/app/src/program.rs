//! Glue between [`App`] and `bmux_tui_runtime`.
//!
//! Adapted from bdag's `program.rs`: the tick is a bmux runtime timer that
//! re-arms itself (no Tokio interval), and the whole loop runs on the
//! switchy executor the caller's `block_on` provides.

use std::io::{Stdout, stdout};
use std::time::Duration;

use bmux_tui::geometry::Rect;
use bmux_tui::paint::PaintCx;
use bmux_tui::terminal::Terminal;
use bmux_tui::terminal_io::{TerminalGuard, terminal_size};
use bmux_tui_runtime::{
    Program, Runtime, RuntimeConfig, RuntimeError, RuntimeEvent, TerminalInput, TerminalPresenter,
    TimerId, Update,
};

use crate::msg::Msg;
use crate::state::App;
use crate::view::render;

/// The animation and housekeeping tick's timer.
pub const TICK_TIMER: &str = "tick";

/// Time between ticks ([`crate::update::TICKS_PER_SEC`] a second).
pub const TICK: Duration = Duration::from_millis(125);

/// Errors from running the TUI.
#[derive(Debug, thiserror::Error)]
pub enum TuiError {
    /// Terminal I/O failed.
    #[error("terminal I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// The [`Program`] driving an [`App`].
pub struct B9sProgram {
    /// Application state.
    pub app: App,
}

impl Program for B9sProgram {
    type Message = Msg;
    type Error = std::io::Error;

    fn update(&mut self, event: RuntimeEvent<Msg>) -> Result<Update<Msg>, std::io::Error> {
        Ok(match event {
            RuntimeEvent::Terminal(event) => self.app.on_event(&event).unwrap_or_else(Update::exit),
            RuntimeEvent::Message(Msg::InputError(error)) => return Err(error),
            RuntimeEvent::Message(msg) => self.app.on_message(msg),
            RuntimeEvent::Timer(id) if id.as_str() == TICK_TIMER => {
                // Re-arm first: a slow tick never builds a backlog.
                if let Some(handle) = self.app.hub.get() {
                    handle.schedule_timer_after(TimerId::new(TICK_TIMER), TICK);
                }
                self.app.on_tick()
            }
            RuntimeEvent::Timer(id) if id.as_str() == crate::graph_input::FRAME_TIMER => {
                self.app.on_graph_frame()
            }
            RuntimeEvent::Timer(_) => Update::none(),
        })
    }
}

fn render_program(program: &mut B9sProgram, cx: &mut PaintCx<'_, '_>) {
    let app = &mut program.app;
    if !app.output.adapts(&app.theme) {
        render(app, cx);
        return;
    }
    // Paint aside, adapt the cells, then copy them in (with the hit regions
    // painted, which the copy does not carry).
    let area = cx.clip();
    let mut buffer = bmux_tui::buffer::Buffer::empty(area);
    let hits = {
        let mut frame = bmux_tui::frame::Frame::new(&mut buffer);
        {
            let mut scratch = PaintCx::new(&mut frame);
            render(app, &mut scratch);
        }
        frame.hits().regions().to_vec()
    };
    app.output.adapt(&mut buffer, &app.theme);
    for y in 0..area.height {
        cx.copy_cells(&buffer, y, 0..area.width);
    }
    for hit in hits {
        cx.push_hit(hit);
    }
}

/// Run the TUI until the user quits. Takes over the terminal and always
/// restores it, including on errors. Call from inside a switchy runtime.
///
/// # Errors
///
/// * [`TuiError::Io`] if the terminal cannot be initialized, drawn, or restored
pub async fn run(app: App) -> Result<(), TuiError> {
    let mut guard = TerminalGuard::enter(stdout())?;
    // Focus reports tell b9s when the window is in the background.
    let _ = std::io::Write::write_all(&mut stdout(), b"\x1b[?1004h")
        .and_then(|()| std::io::Write::flush(&mut stdout()));
    let result = Box::pin(run_in_terminal(&mut guard, app)).await;
    let _ = std::io::Write::write_all(&mut stdout(), b"\x1b[?1004l");
    let restoration = guard.leave().map(|_: Stdout| ());
    match (result, restoration) {
        (Err(error), _) => Err(error),
        (Ok(()), Err(error)) => Err(error.into()),
        (Ok(()), Ok(())) => Ok(()),
    }
}

async fn run_in_terminal(guard: &mut TerminalGuard<Stdout>, app: App) -> Result<(), TuiError> {
    let writer = guard
        .writer_mut()
        .ok_or_else(|| std::io::Error::other("terminal guard does not own stdout"))?;
    let size = terminal_size()?;
    let mut terminal = Terminal::new(writer, Rect::new(0, 0, size.width, size.height));
    let mut app = app;
    app.output = crate::output::Output::detect(&app.config.ui);
    terminal.set_color_depth(app.output.depth);
    let presenter = TerminalPresenter::new(terminal, render_program);
    let hub = app.hub.clone();
    let appearance_hub = app.hub.clone();
    // Restyle when bcode's appearance inputs change (kept alive for the session).
    let _watcher = app.appearance.as_ref().map(|appearance| {
        appearance.watch(move || {
            if let Some(handle) = appearance_hub.get() {
                let _ = handle.try_send(Msg::Appearance);
            }
        })
    });
    let (runtime, handle) = Runtime::new(B9sProgram { app }, presenter, RuntimeConfig::default());
    let _ = hub.set(handle.clone());
    handle.schedule_timer_after(TimerId::new(TICK_TIMER), TICK);
    let _ = handle.try_send(Msg::Start);

    let mut input = TerminalInput::start::<B9sProgram>(handle, Msg::InputError);
    let result = Box::pin(runtime.run()).await;
    input.shutdown().await;

    match result {
        Ok(_) => Ok(()),
        Err(
            RuntimeError::Program {
                error,
                cleanup_error,
                ..
            }
            | RuntimeError::Presenter {
                error,
                cleanup_error,
                ..
            },
        ) => Err(match cleanup_error {
            Some(cleanup) => {
                std::io::Error::other(format!("{error}; restoration also failed: {cleanup}"))
            }
            None => error,
        }
        .into()),
    }
}
