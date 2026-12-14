//! Glue between [`App`] and `bmux_tui_runtime`.
//!
//! Adapted from bdag's `program.rs`: the tick is a bmux runtime timer that
//! re-arms itself (no Tokio interval), and the whole loop runs on the
//! switchy executor the caller's `block_on` provides.

use std::io::{Stdout, stdout};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bmux_tui::geometry::Rect;
use bmux_tui::paint::PaintCx;
use bmux_tui::terminal::Terminal;
use bmux_tui::terminal_io::{TerminalGuard, terminal_size};
use bmux_tui_runtime::{
    Invalidation, Program, Runtime, RuntimeConfig, RuntimeError, RuntimeEvent, RuntimeHandle,
    TerminalInput, TerminalPresenter, TimerId, Update,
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

/// Focus reports on (the window going to the background and back).
const FOCUS_ON: &[u8] = b"\x1b[?1004h";
/// Focus reports off.
const FOCUS_OFF: &[u8] = b"\x1b[?1004l";

fn write_out(bytes: &[u8]) {
    let _ = std::io::Write::write_all(&mut stdout(), bytes)
        .and_then(|()| std::io::Write::flush(&mut stdout()));
}

/// Lends the terminal to another program (`$EDITOR`) and takes it back.
///
/// bmux's runtime has no suspend of its own (an upstream improvement:
/// `RuntimeHandle::suspend` pausing input and presentation around a
/// closure), so b9s does it here: while suspended, updates present nothing
/// ([`TerminalControl::suspended`]); the input reader is shut down so it
/// cannot take the editor's keys; the terminal modes are left (raw mode,
/// the alternate screen, mouse, bracketed paste, keyboard flags, focus
/// reports) through the [`TerminalGuard`], and entered again after. The
/// app then asks for [`Update::reset`], which repaints every cell.
pub struct TerminalControl {
    guard: Mutex<Option<TerminalGuard<Stdout>>>,
    input: Mutex<Option<TerminalInput>>,
    handle: RuntimeHandle<Msg>,
    suspended: AtomicBool,
}

impl std::fmt::Debug for TerminalControl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TerminalControl")
            .field("suspended", &self.suspended())
            .finish_non_exhaustive()
    }
}

impl TerminalControl {
    /// Whether another program has the terminal.
    #[must_use]
    pub fn suspended(&self) -> bool {
        self.suspended.load(Ordering::Acquire)
    }

    /// Stop drawing and reading input, and give the terminal back to the
    /// shell's modes.
    ///
    /// # Errors
    ///
    /// Leaving the terminal modes failed.
    pub async fn suspend(&self) -> std::io::Result<()> {
        self.suspended.store(true, Ordering::Release);
        // Let a frame being drawn finish.
        switchy_async::time::sleep(Duration::from_millis(40)).await;
        let input = self.input.lock().ok().and_then(|mut i| i.take());
        if let Some(mut input) = input {
            input.shutdown().await;
        }
        write_out(FOCUS_OFF);
        let guard = self.guard.lock().ok().and_then(|mut g| g.take());
        if let Some(guard) = guard {
            guard.leave()?;
        }
        // The frame hides the cursor; the editor needs it.
        write_out(b"\x1b[?25h");
        Ok(())
    }

    /// Take the terminal back: its modes, then input; drawing resumes (the
    /// caller asks for a full repaint).
    ///
    /// # Errors
    ///
    /// Entering the terminal modes failed.
    pub fn resume(&self) -> std::io::Result<()> {
        let mut result = Ok(());
        if let Ok(mut slot) = self.guard.lock()
            && slot.is_none()
        {
            match TerminalGuard::enter(stdout()) {
                Ok(guard) => *slot = Some(guard),
                Err(e) => result = Err(e),
            }
            write_out(FOCUS_ON);
        }
        if let Ok(mut slot) = self.input.lock()
            && slot.is_none()
        {
            *slot = Some(TerminalInput::start::<B9sProgram>(
                self.handle.clone(),
                Msg::InputError,
            ));
        }
        self.suspended.store(false, Ordering::Release);
        result
    }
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
        let mut update = self.step(event)?;
        // Another program has the terminal: draw nothing until it is back.
        if self.app.terminal.get().is_some_and(|t| t.suspended()) {
            update.invalidation = Invalidation::None;
        }
        Ok(update)
    }
}

impl B9sProgram {
    fn step(&mut self, event: RuntimeEvent<Msg>) -> Result<Update<Msg>, std::io::Error> {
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
    crate::tasks::capture_tokio();
    let guard = Arc::new(Mutex::new(Some(TerminalGuard::enter(stdout())?)));
    // Focus reports tell b9s when the window is in the background.
    write_out(FOCUS_ON);
    let leftovers = Arc::clone(&app.node_shells.leftovers);
    let result = Box::pin(run_in_terminal(Arc::clone(&guard), app)).await;
    // Node shell pods still there (b9s quit with a session open): delete
    // them, a few seconds at most.
    crate::node_shell::cleanup(&leftovers).await;
    write_out(FOCUS_OFF);
    let guard = guard.lock().ok().and_then(|mut g| g.take());
    let restoration = guard.map_or(Ok(()), |g| g.leave().map(|_: Stdout| ()));
    match (result, restoration) {
        (Err(error), _) => Err(error),
        (Ok(()), Err(error)) => Err(error.into()),
        (Ok(()), Ok(())) => Ok(()),
    }
}

async fn run_in_terminal(
    guard: Arc<Mutex<Option<TerminalGuard<Stdout>>>>,
    app: App,
) -> Result<(), TuiError> {
    let size = terminal_size()?;
    let mut terminal = Terminal::new(stdout(), Rect::new(0, 0, size.width, size.height));
    let mut app = app;
    app.output = crate::output::Output::detect(&app.config.ui);
    terminal.set_color_depth(app.output.depth);
    let presenter = TerminalPresenter::new(terminal, render_program);
    let hub = app.hub.clone();
    let terminal_slot = app.terminal.clone();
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

    let input = TerminalInput::start::<B9sProgram>(handle.clone(), Msg::InputError);
    let control = Arc::new(TerminalControl {
        guard: Mutex::new(None),
        input: Mutex::new(Some(input)),
        handle,
        suspended: AtomicBool::new(false),
    });
    // The control owns the guard while the runtime runs (an editor may
    // leave and enter the terminal), and hands it back after.
    if let Ok(mut slot) = control.guard.lock() {
        *slot = guard.lock().ok().and_then(|mut g| g.take());
    }
    let _ = terminal_slot.set(Arc::clone(&control));
    let result = Box::pin(runtime.run()).await;
    let input = control.input.lock().ok().and_then(|mut i| i.take());
    if let Some(mut input) = input {
        input.shutdown().await;
    }
    if let (Ok(mut from), Ok(mut to)) = (control.guard.lock(), guard.lock()) {
        *to = from.take();
    }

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
