//! Running a command in a container without a terminal, for the
//! assistant's `exec_command` (confirmed like a shell: see
//! [`crate::actions`]). Its output (bounded) goes back to the assistant.
//!
//! With `[assistant] show_exec` (the default), the run is also shown live
//! in a read-only tab of the Shell pane, titled with the pod, container and
//! command: the output is fed to it as it arrives, and it keeps the screen
//! and a status line when the command ends. That tab is display only:
//! closing it does not stop the exec (its stream has a key of its own),
//! and nothing about confirmation changes.

use b9s_assistant_models::Reply;
use b9s_kube::Client;
use bmux_tui_runtime::{Subscription, SubscriptionKey, Update};
use serde_json::json;

use crate::msg::Msg;
use crate::shell::SessionSource;
use crate::state::App;
use crate::streams::ShellEvent;

/// Most bytes of a command's output returned to the assistant.
const MAX_EXEC_OUTPUT: usize = 64 * 1024;

/// An exec the assistant asked for: a command in a container, without a
/// terminal, its output returned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecRun {
    /// The pod's namespace.
    pub namespace: String,
    /// The pod.
    pub pod: String,
    /// The container (`None`: the pod's default).
    pub container: Option<String>,
    /// The argv.
    pub command: Vec<String>,
}

impl ExecRun {
    /// `shop/web-1 (app): cat /etc/resolv.conf`.
    #[must_use]
    pub fn label(&self) -> String {
        format!(
            "{}/{}{}: {}",
            self.namespace,
            self.pod,
            self.container
                .as_ref()
                .map_or_else(String::new, |c| format!(" ({c})")),
            self.command.join(" ")
        )
    }
}

impl App {
    /// Run a confirmed exec: the command's output (bounded) goes back to
    /// the assistant.
    pub(crate) fn start_exec(&mut self, run: ExecRun, replies: Vec<Reply>) -> Update<Msg> {
        let Some(client) = self.cluster.client.clone() else {
            for reply in replies {
                let _ = reply.send(Err("not connected".to_owned()));
            }
            return Update::redraw();
        };
        let label = run.label();
        self.toast(b9s_theme::Tone::Info, format!("Running {label}…"));
        let id = self.next_stream();
        let mut update = Update::redraw();
        let display = self.config.assistant.show_exec.then_some(id);
        if display.is_some() {
            let session = self.new_session(id, SessionSource::Exec(run.clone()));
            update = self.add_popped_session(session, None, false);
        }
        update.with_subscription(Subscription::new(
            SubscriptionKey::new(format!("exec-run-{id}")),
            move |sender| async move {
                let show = |event: ShellEvent| {
                    let sender = sender.clone();
                    async move {
                        if let Some(session) = display {
                            let _ = sender.send(Msg::Shell { session, event }).await;
                        }
                    }
                };
                show(ShellEvent::Opened(std::sync::Arc::new(ReadOnly))).await;
                let result = exec(&client, &run, |bytes| {
                    show(ShellEvent::Output(crlf(&bytes)))
                })
                .await;
                show(match &result {
                    Ok((_, code)) => ShellEvent::Exited {
                        code: *code,
                        message: String::new(),
                    },
                    Err(e) => ShellEvent::Failed(e.clone()),
                })
                .await;
                for reply in replies {
                    let _ = reply.send(result.clone().map(|(output, code)| {
                        json!({"ok": code == Some(0), "exit_code": code, "output": output})
                    }));
                }
                let _ = sender
                    .send(Msg::Executed {
                        label,
                        result: result.map(|(_, code)| code),
                    })
                    .await;
            },
        ))
    }

    /// An exec finished.
    pub fn on_executed(&mut self, label: &str, result: Result<Option<i32>, String>) -> Update<Msg> {
        match result {
            Ok(Some(0)) => {
                self.note_activity(format!("ran {label}"));
                self.toast(b9s_theme::Tone::Success, format!("Ran {label}"));
            }
            Ok(code) => {
                let code = code.map_or_else(|| "?".to_owned(), |c| c.to_string());
                self.note_activity(format!("ran {label} (exit {code})"));
                self.toast(b9s_theme::Tone::Warning, format!("{label}: exit {code}"));
            }
            Err(e) => {
                self.toast(b9s_theme::Tone::Error, format!("{label}: {e}"));
            }
        }
        Update::redraw()
    }
}

/// Output without a terminal ends lines with `\n` alone: a terminal needs
/// `\r\n` to start the next line at its left edge.
#[must_use]
pub fn crlf(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len() + bytes.len() / 16);
    let mut previous = 0;
    for &b in bytes {
        if b == b'\n' && previous != b'\r' {
            out.push(b'\r');
        }
        out.push(b);
        previous = b;
    }
    out
}

/// The display tab's input: it takes none.
#[derive(Debug)]
struct ReadOnly;

impl crate::streams::ShellIo for ReadOnly {
    fn write(&self, _bytes: &[u8]) -> Result<(), String> {
        Err("the assistant's exec takes no input".to_owned())
    }

    fn resize(&self, _cols: u16, _rows: u16) {}

    fn close(&self) {}
}

/// Run `run` and collect its output (stdout and stderr, bounded) and exit
/// code; `shown` gets the output as it arrives.
async fn exec<F, Fut>(
    client: &Client,
    run: &ExecRun,
    shown: F,
) -> Result<(String, Option<i32>), String>
where
    F: Fn(Vec<u8>) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let options = b9s_kube::ExecOptions {
        container: run.container.clone(),
        command: run.command.clone(),
        tty: false,
        stdin: false,
    };
    let mut session = client
        .exec(&run.namespace, &run.pod, &options)
        .await
        .map_err(|e| e.to_string())?;
    let mut output = Vec::new();
    let mut code = None;
    while let Some(event) = session.next().await {
        match event.map_err(|e| e.to_string())? {
            b9s_kube::ExecEvent::Stdout(bytes) | b9s_kube::ExecEvent::Stderr(bytes) => {
                if output.len() < MAX_EXEC_OUTPUT {
                    output.extend_from_slice(&bytes);
                }
                shown(bytes).await;
            }
            b9s_kube::ExecEvent::Exit(status) => {
                code = status.code;
                break;
            }
        }
    }
    output.truncate(MAX_EXEC_OUTPUT);
    Ok((String::from_utf8_lossy(&output).into_owned(), code))
}
