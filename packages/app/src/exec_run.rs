//! Running a command in a container without a terminal, for the
//! assistant's `exec_command` (confirmed like a shell: see
//! [`crate::actions`]). Its output (bounded) goes back to the assistant.

use b9s_assistant_models::Reply;
use b9s_kube::Client;
use bmux_tui_runtime::{Command, Update};
use serde_json::json;

use crate::msg::Msg;
use crate::state::App;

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
        Update::redraw().with_command(Command::concurrent(async move {
            let result = exec(&client, &run).await;
            for reply in replies {
                let _ = reply.send(result.clone().map(|(output, code)| {
                    json!({"ok": code == Some(0), "exit_code": code, "output": output})
                }));
            }
            Some(Msg::Executed {
                label,
                result: result.map(|(_, code)| code),
            })
        }))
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

/// Run `run` and collect its output (stdout and stderr, bounded) and exit
/// code.
async fn exec(client: &Client, run: &ExecRun) -> Result<(String, Option<i32>), String> {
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
