//! A local pseudo-terminal (`bmux_pty`) as a terminal session's transport:
//! your commands with `mode = "pane"` run on one.
//!
//! The session sees the same [`ShellIo`] (input, resize, close) and
//! [`ShellEvent`]s (opened, output, exited) a pod shell's exec stream
//! gives, so [`crate::shell`] treats both alike. `bmux_pty` reads the
//! terminal on threads of its own; [`subscription`] waits for its events on
//! a blocking task (a short wait each time, so a cancelled subscription
//! lets go of the process soon), which works the same on switchy's native
//! and Tokio backends. Dropping the process kills it and what it started.

use std::sync::Arc;
use std::time::Duration;

use bmux_pty::{PtyCommand, PtyControl, PtyEvent, PtyProcess, PtySize, PtyWriter};
use bmux_tui_runtime::Subscription;

use crate::msg::Msg;
use crate::streams::{ShellEvent, ShellIo, shell_key};

/// How long one wait for output lasts.
const WAIT: Duration = Duration::from_millis(200);
/// Events taken at once after the first.
const BATCH: usize = 256;

/// A local terminal's input: keys typed, its size, ending it.
#[derive(Debug)]
pub struct PtyIo {
    control: PtyControl,
    writer: Option<PtyWriter>,
}

impl ShellIo for PtyIo {
    fn write(&self, bytes: &[u8]) -> Result<(), String> {
        let Some(writer) = &self.writer else {
            return Err("this terminal takes no input".to_owned());
        };
        writer.write(bytes.to_vec()).map_err(|e| e.to_string())
    }

    fn resize(&self, cols: u16, rows: u16) {
        let _ = self.control.resize(PtySize::new(cols.max(1), rows.max(1)));
    }

    fn close(&self) {
        let _ = self.control.kill();
    }
}

/// A program running on a local terminal: where its output is read.
#[derive(Debug)]
pub struct LocalTerminal {
    process: PtyProcess,
}

/// Start `argv` (no shell: each argument is one argument) with `env` added
/// to b9s's environment, on a terminal of `cols` by `rows`.
///
/// # Errors
///
/// No program, or it could not start.
pub fn spawn(
    argv: &[String],
    env: &[(String, String)],
    (cols, rows): (u16, u16),
) -> Result<(Arc<PtyIo>, LocalTerminal), String> {
    let Some((program, rest)) = argv.split_first() else {
        return Err("no program".to_owned());
    };
    let mut command = PtyCommand::new(program).args(rest);
    for (key, value) in env {
        command = command.env(key, value);
    }
    let process = command
        .spawn(PtySize::new(cols.max(1), rows.max(1)))
        .map_err(|e| format!("{program}: {e}"))?;
    let control = process.control();
    let writer = control.writer().ok();
    Ok((
        Arc::new(PtyIo { control, writer }),
        LocalTerminal { process },
    ))
}

impl LocalTerminal {
    /// What happened within `timeout`: its output (joined), then, last,
    /// how it ended. Empty when nothing did.
    pub fn next_events(&mut self, timeout: Duration) -> Vec<ShellEvent> {
        let mut out: Vec<ShellEvent> = Vec::new();
        let Some(first) = self.process.next_event_timeout(timeout) else {
            return out;
        };
        let rest = self.process.ready_events(BATCH);
        for event in std::iter::once(first).chain(rest) {
            match event {
                PtyEvent::Output(bytes) | PtyEvent::Stdout(bytes) => match out.last_mut() {
                    Some(ShellEvent::Output(joined)) => joined.extend_from_slice(&bytes),
                    _ => out.push(ShellEvent::Output(bytes)),
                },
                PtyEvent::Exited(exit) => out.push(ShellEvent::Exited {
                    code: exit.code(),
                    message: exit
                        .signal()
                        .map_or_else(String::new, |s| format!("killed by signal {s}")),
                }),
            }
        }
        out
    }

    /// Whether it has ended (its exit was returned).
    #[must_use]
    pub const fn ended(&self) -> bool {
        self.process.has_exited()
    }
}

/// Run `argv` on a local terminal as session `session` until it exits or
/// the subscription is cancelled (which kills it).
#[must_use]
pub fn subscription(
    session: u64,
    argv: Vec<String>,
    env: Vec<(String, String)>,
    size: (u16, u16),
) -> Subscription<Msg> {
    Subscription::new(shell_key(session), move |sender| async move {
        let send = |event: ShellEvent| {
            let sender = sender.clone();
            async move { sender.send(Msg::Shell { session, event }).await.is_ok() }
        };
        let (io, mut terminal) = match spawn(&argv, &env, size) {
            Ok(started) => started,
            Err(e) => {
                let _ = send(ShellEvent::Failed(e)).await;
                return;
            }
        };
        if !send(ShellEvent::Opened(io)).await {
            return;
        }
        loop {
            let waited = switchy_async::task::spawn_blocking(move || {
                let events = terminal.next_events(WAIT);
                (terminal, events)
            })
            .await;
            let events = match waited {
                Ok((back, events)) => {
                    terminal = back;
                    events
                }
                Err(e) => {
                    let _ = send(ShellEvent::Failed(e.to_string())).await;
                    return;
                }
            };
            for event in events {
                let end = matches!(event, ShellEvent::Exited { .. });
                if !send(event).await || end {
                    return;
                }
            }
            if terminal.ended() {
                return;
            }
        }
    })
}
