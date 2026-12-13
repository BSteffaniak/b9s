//! `exec` and `attach`: a command's (or a container's) stdin, stdout and stderr over the
//! channel WebSocket ([`crate::channel`]).
//!
//! One task owns the WebSocket. Input goes to it through [`ExecInput`] (cloneable, never
//! blocks: a TUI calls it from its key handler); output and the exit status come out of
//! [`ExecOutput`].

use b9s_kube_models::Status;
use serde_json::{Value, json};
use switchy_async::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use switchy_http::ws::Message;

use crate::{
    Client, Error, builtin,
    channel::{ChannelProtocol, Socket, frame},
    logs::query_string,
};

/// Channel ids.
const STDIN: u8 = 0;
const STDOUT: u8 = 1;
const STDERR: u8 = 2;
const ERROR: u8 = 3;
const RESIZE: u8 = 4;
const CLOSE: u8 = 255;

/// What to run (`kubectl exec` flags).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExecOptions {
    /// The container (required when the pod has more than one).
    pub container: Option<String>,
    /// The command and its arguments.
    pub command: Vec<String>,
    /// Allocate a terminal (stderr is then merged into stdout).
    pub tty: bool,
    /// Connect stdin.
    pub stdin: bool,
}

/// What to attach to (`kubectl attach` flags).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AttachOptions {
    /// The container (required when the pod has more than one).
    pub container: Option<String>,
    /// The container has a terminal.
    pub tty: bool,
    /// Connect stdin.
    pub stdin: bool,
}

/// How the command ended.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ExitStatus {
    /// The exit code: `Some(0)` on success, the code for `NonZeroExitCode`, `None` when the
    /// server reported another failure.
    pub code: Option<i32>,
    /// The server's message (empty on success).
    pub message: String,
}

impl ExitStatus {
    /// Whether the command exited with 0.
    #[must_use]
    pub const fn success(&self) -> bool {
        matches!(self.code, Some(0))
    }

    /// Parse what the server sent on the error channel: a `Status` (v4 and later) or plain
    /// text (`channel.k8s.io`).
    #[must_use]
    pub fn parse(data: &[u8], protocol: ChannelProtocol) -> Self {
        let text = String::from_utf8_lossy(data).trim().to_owned();
        if protocol == ChannelProtocol::V1 {
            return Self {
                code: text.is_empty().then_some(0),
                message: text,
            };
        }
        let Ok(status) = serde_json::from_slice::<Status>(data) else {
            return Self {
                code: None,
                message: text,
            };
        };
        if status.status == "Success" {
            return Self {
                code: Some(0),
                message: status.message,
            };
        }
        let code = (status.reason == "NonZeroExitCode")
            .then(|| {
                status
                    .details
                    .as_ref()?
                    .get("causes")?
                    .as_array()?
                    .iter()
                    .find(|c| c.get("reason").and_then(Value::as_str) == Some("ExitCode"))?
                    .get("message")?
                    .as_str()?
                    .trim()
                    .parse()
                    .ok()
            })
            .flatten();
        Self {
            code,
            message: status.message,
        }
    }
}

/// Output of a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExecEvent {
    /// Bytes on stdout (everything, with a terminal).
    Stdout(Vec<u8>),
    /// Bytes on stderr.
    Stderr(Vec<u8>),
    /// The command ended; the session closes after this.
    Exit(ExitStatus),
}

#[derive(Debug)]
enum Command {
    Stdin(Vec<u8>),
    Resize { cols: u16, rows: u16 },
    CloseStdin,
    Close,
}

/// The input half of a session: stdin and terminal size. Cloneable; every call returns at
/// once (the bytes are queued for the session's task).
#[derive(Debug, Clone)]
pub struct ExecInput {
    commands: UnboundedSender<Command>,
    protocol: ChannelProtocol,
}

impl ExecInput {
    fn send(&self, command: Command) -> Result<(), Error> {
        self.commands.send(command).map_err(|_| Error::Closed)
    }

    /// Queue bytes for the command's stdin.
    ///
    /// # Errors
    ///
    /// * [`Error::Closed`] once the session has ended
    pub fn write_stdin(&self, data: &[u8]) -> Result<(), Error> {
        if data.is_empty() {
            return Ok(());
        }
        self.send(Command::Stdin(data.to_vec()))
    }

    /// Tell the terminal its new size (ignored by `channel.k8s.io`).
    ///
    /// # Errors
    ///
    /// * [`Error::Closed`] once the session has ended
    pub fn resize(&self, cols: u16, rows: u16) -> Result<(), Error> {
        self.send(Command::Resize { cols, rows })
    }

    /// Close stdin, so the command reads end-of-file.
    ///
    /// # Errors
    ///
    /// * [`Error::Unsupported`] unless the server speaks `v5.channel.k8s.io`
    /// * [`Error::Closed`] once the session has ended
    pub fn close_stdin(&self) -> Result<(), Error> {
        if self.protocol < ChannelProtocol::V5 {
            return Err(Error::Unsupported(format!(
                "closing stdin needs v5.channel.k8s.io; the server speaks {}",
                self.protocol.name()
            )));
        }
        self.send(Command::CloseStdin)
    }

    /// End the session: close the WebSocket.
    pub fn close(&self) {
        let _ = self.send(Command::Close);
    }

    /// The negotiated subprotocol.
    #[must_use]
    pub const fn protocol(&self) -> ChannelProtocol {
        self.protocol
    }
}

/// The output half of a session. Dropping it ends the session.
#[derive(Debug)]
pub struct ExecOutput {
    events: UnboundedReceiver<Result<ExecEvent, Error>>,
    close: UnboundedSender<Command>,
}

impl ExecOutput {
    /// The next output, `None` once the session has ended (after [`ExecEvent::Exit`], a
    /// transport error, or the server closing the connection). Cancel-safe.
    pub async fn next(&mut self) -> Option<Result<ExecEvent, Error>> {
        self.events.recv().await
    }
}

impl Drop for ExecOutput {
    fn drop(&mut self) {
        let _ = self.close.send(Command::Close);
    }
}

/// A running exec or attach session. Use it directly, or [`ExecSession::split`] it to hand
/// [`ExecInput`] to the key handler and poll [`ExecOutput`] elsewhere.
#[derive(Debug)]
pub struct ExecSession {
    input: ExecInput,
    output: ExecOutput,
}

impl ExecSession {
    /// The input and output halves.
    #[must_use]
    pub fn split(self) -> (ExecInput, ExecOutput) {
        (self.input, self.output)
    }

    /// A handle for stdin and resizing.
    #[must_use]
    pub fn input(&self) -> ExecInput {
        self.input.clone()
    }

    /// The negotiated subprotocol.
    #[must_use]
    pub const fn protocol(&self) -> ChannelProtocol {
        self.input.protocol
    }

    /// As [`ExecInput::write_stdin`].
    ///
    /// # Errors
    ///
    /// * As [`ExecInput::write_stdin`]
    pub fn write_stdin(&self, data: &[u8]) -> Result<(), Error> {
        self.input.write_stdin(data)
    }

    /// As [`ExecInput::resize`].
    ///
    /// # Errors
    ///
    /// * As [`ExecInput::resize`]
    pub fn resize(&self, cols: u16, rows: u16) -> Result<(), Error> {
        self.input.resize(cols, rows)
    }

    /// As [`ExecInput::close_stdin`].
    ///
    /// # Errors
    ///
    /// * As [`ExecInput::close_stdin`]
    pub fn close_stdin(&self) -> Result<(), Error> {
        self.input.close_stdin()
    }

    /// As [`ExecOutput::next`].
    pub async fn next(&mut self) -> Option<Result<ExecEvent, Error>> {
        self.output.next().await
    }
}

/// The subprotocols offered, most capable first.
const PROTOCOLS: [ChannelProtocol; 3] = [
    ChannelProtocol::V5,
    ChannelProtocol::V4,
    ChannelProtocol::V1,
];

/// The exec URL path with its query.
#[must_use]
pub fn exec_path(namespace: &str, pod: &str, options: &ExecOptions) -> String {
    let mut params: Vec<(&str, String)> = options
        .command
        .iter()
        .map(|arg| ("command", arg.clone()))
        .collect();
    if let Some(container) = options.container.as_deref().filter(|c| !c.is_empty()) {
        params.push(("container", container.to_owned()));
    }
    push_streams(&mut params, options.stdin, options.tty);
    format!(
        "{}/exec{}",
        builtin::pods().object_path(Some(namespace), pod),
        query_string(&params)
    )
}

/// The attach URL path with its query.
#[must_use]
pub fn attach_path(namespace: &str, pod: &str, options: &AttachOptions) -> String {
    let mut params: Vec<(&str, String)> = Vec::new();
    if let Some(container) = options.container.as_deref().filter(|c| !c.is_empty()) {
        params.push(("container", container.to_owned()));
    }
    push_streams(&mut params, options.stdin, options.tty);
    format!(
        "{}/attach{}",
        builtin::pods().object_path(Some(namespace), pod),
        query_string(&params)
    )
}

fn push_streams(params: &mut Vec<(&str, String)>, stdin: bool, tty: bool) {
    if stdin {
        params.push(("stdin", "true".to_owned()));
    }
    params.push(("stdout", "true".to_owned()));
    // A terminal merges stderr into stdout; the server refuses both.
    if !tty {
        params.push(("stderr", "true".to_owned()));
    }
    if tty {
        params.push(("tty", "true".to_owned()));
    }
}

impl Client {
    /// Run a command in a container (`kubectl exec`), offering `v5.channel.k8s.io`, then
    /// `v4.channel.k8s.io` and `channel.k8s.io`.
    ///
    /// # Errors
    ///
    /// * As [`Client::request`] for the handshake (403 when RBAC denies `pods/exec`, 400 for
    ///   a missing container), [`Error::WebSocket`] for a bad upgrade
    pub async fn exec(
        &self,
        namespace: &str,
        pod: &str,
        options: &ExecOptions,
    ) -> Result<ExecSession, Error> {
        self.session(&exec_path(namespace, pod, options)).await
    }

    /// Attach to a container's main process (`kubectl attach`).
    ///
    /// # Errors
    ///
    /// * As [`Client::exec`]
    pub async fn attach(
        &self,
        namespace: &str,
        pod: &str,
        options: &AttachOptions,
    ) -> Result<ExecSession, Error> {
        self.session(&attach_path(namespace, pod, options)).await
    }

    async fn session(&self, path: &str) -> Result<ExecSession, Error> {
        let (socket, protocol) = self.open_channel(path, &PROTOCOLS).await?;
        let (commands, command_rx) = unbounded_channel();
        let (event_tx, events) = unbounded_channel();
        switchy_async::task::spawn(drive(
            socket,
            protocol,
            command_rx,
            event_tx,
            path.to_owned(),
        ));
        Ok(ExecSession {
            input: ExecInput {
                commands: commands.clone(),
                protocol,
            },
            output: ExecOutput {
                events,
                close: commands,
            },
        })
    }
}

type EventSender = UnboundedSender<Result<ExecEvent, Error>>;

/// The session's task: frames from the server become events, commands become frames.
async fn drive(
    mut socket: Socket,
    protocol: ChannelProtocol,
    mut commands: UnboundedReceiver<Command>,
    events: EventSender,
    path: String,
) {
    let ws_error = |e: switchy_http::ws::Error| Error::WebSocket {
        path: path.clone(),
        message: e.to_string(),
    };
    loop {
        switchy_async::select! {
            message = socket.next() => {
                let message = match message {
                    None | Some(Ok(Message::Close(_))) => break,
                    Some(Err(e)) => {
                        let _ = events.send(Err(ws_error(e)));
                        break;
                    }
                    Some(Ok(message)) => message,
                };
                let data = match message {
                    Message::Binary(data) => data,
                    Message::Text(text) => text.into_bytes(),
                    Message::Ping(payload) => {
                        let _ = socket.send(Message::Pong(payload)).await;
                        continue;
                    }
                    Message::Pong(_) | Message::Close(_) => continue,
                };
                let Some((&channel, data)) = data.split_first() else {
                    continue;
                };
                let event = match channel {
                    STDOUT => ExecEvent::Stdout(data.to_vec()),
                    STDERR => ExecEvent::Stderr(data.to_vec()),
                    ERROR => ExecEvent::Exit(ExitStatus::parse(data, protocol)),
                    _ => continue,
                };
                let exit = matches!(event, ExecEvent::Exit(_));
                if events.send(Ok(event)).is_err() || exit {
                    break;
                }
            }
            command = commands.recv() => {
                let sent = match command {
                    None | Some(Command::Close) => break,
                    Some(Command::Stdin(data)) => socket.send_binary(&frame(STDIN, &data)).await,
                    Some(Command::Resize { cols, rows }) => {
                        if protocol < ChannelProtocol::V4 {
                            continue;
                        }
                        let size = json!({"Width": cols, "Height": rows}).to_string();
                        socket.send_binary(&frame(RESIZE, size.as_bytes())).await
                    }
                    Some(Command::CloseStdin) => socket.send_binary(&[CLOSE, STDIN]).await,
                };
                if let Err(e) = sent {
                    let _ = events.send(Err(ws_error(e)));
                    break;
                }
            }
        }
    }
    let _ = socket.close(None).await;
    log::debug!("closed {path}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths() {
        let options = ExecOptions {
            container: Some("app".into()),
            command: vec!["sh".into(), "-c".into(), "echo hi".into()],
            tty: false,
            stdin: true,
        };
        assert_eq!(
            exec_path("shop", "web-0", &options),
            "/api/v1/namespaces/shop/pods/web-0/exec?command=sh&command=-c&command=echo%20hi&container=app&stdin=true&stdout=true&stderr=true"
        );
        let options = AttachOptions {
            container: None,
            tty: true,
            stdin: true,
        };
        assert_eq!(
            attach_path("shop", "web-0", &options),
            "/api/v1/namespaces/shop/pods/web-0/attach?stdin=true&stdout=true&tty=true"
        );
    }

    #[test]
    fn exit_statuses() {
        let ok = ExitStatus::parse(
            br#"{"metadata":{},"status":"Success"}"#,
            ChannelProtocol::V5,
        );
        assert!(ok.success());
        let failed = ExitStatus::parse(
            br#"{"metadata":{},"status":"Failure","message":"command terminated with non-zero exit code: error executing command [sh -c exit 3], exit code 3","reason":"NonZeroExitCode","details":{"causes":[{"reason":"ExitCode","message":"3"}]}}"#,
            ChannelProtocol::V4,
        );
        assert_eq!(failed.code, Some(3));
        assert!(failed.message.contains("exit code 3"));
        let other = ExitStatus::parse(
            br#"{"status":"Failure","message":"container not found","reason":"InternalError"}"#,
            ChannelProtocol::V5,
        );
        assert_eq!(other.code, None);
        assert_eq!(other.message, "container not found");
        let v1 = ExitStatus::parse(b"boom", ChannelProtocol::V1);
        assert_eq!(v1.code, None);
        assert_eq!(v1.message, "boom");
    }
}
