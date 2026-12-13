//! Port-forwarding, and [`resolve_target`] to forward to a Service or workload.
//!
//! A local TCP listener gives every connection its own
//! `pods/portforward` WebSocket (`v4.channel.k8s.io`: data on channel 0, errors on
//! channel 1, each channel's first frame from the server carrying the port as two
//! little-endian bytes).

use std::{
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use b9s_kube_models::Object;
use serde_json::Value;
use switchy_async::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    net::{TcpListener, TcpStream},
    util::CancellationToken,
};
use switchy_http::ws::Message;

use crate::{
    Client, Error, builtin,
    channel::{ChannelProtocol, Socket, frame},
};

const DATA: u8 = 0;
const ERROR: u8 = 1;
const READ_CHUNK: usize = 32 * 1024;

/// Traffic counters of a forward.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PortForwardStats {
    /// Local connections accepted.
    pub connections: u64,
    /// Local connections open now.
    pub active: u64,
    /// Bytes from the pod to local clients.
    pub bytes_in: u64,
    /// Bytes from local clients to the pod.
    pub bytes_out: u64,
    /// Connections that failed (the WebSocket could not be opened, the pod reported an
    /// error, or a socket broke).
    pub errors: u64,
    /// The latest error.
    pub last_error: Option<String>,
}

#[derive(Debug, Default)]
struct Counters {
    connections: AtomicU64,
    active: AtomicU64,
    bytes_in: AtomicU64,
    bytes_out: AtomicU64,
    errors: AtomicU64,
    last_error: Mutex<Option<String>>,
}

impl Counters {
    fn error(&self, message: String) {
        log::warn!("port-forward: {message}");
        self.errors.fetch_add(1, Ordering::Relaxed);
        *self
            .last_error
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(message);
    }
}

/// A running forward. Dropping it stops the forward, as [`PortForwardHandle::stop`] does.
#[derive(Debug)]
pub struct PortForwardHandle {
    local_addr: SocketAddr,
    remote_port: u16,
    counters: Arc<Counters>,
    stop: CancellationToken,
}

impl PortForwardHandle {
    /// The address the listener is bound to (with the picked port when asked for port 0).
    #[must_use]
    pub const fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// The pod port forwarded to.
    #[must_use]
    pub const fn remote_port(&self) -> u16 {
        self.remote_port
    }

    /// The traffic so far.
    #[must_use]
    pub fn stats(&self) -> PortForwardStats {
        let c = &self.counters;
        PortForwardStats {
            connections: c.connections.load(Ordering::Relaxed),
            active: c.active.load(Ordering::Relaxed),
            bytes_in: c.bytes_in.load(Ordering::Relaxed),
            bytes_out: c.bytes_out.load(Ordering::Relaxed),
            errors: c.errors.load(Ordering::Relaxed),
            last_error: c
                .last_error
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone(),
        }
    }

    /// Stop listening and close every forwarded connection.
    pub fn stop(&self) {
        self.stop.cancel();
    }

    /// Whether the forward has been stopped.
    #[must_use]
    pub fn is_stopped(&self) -> bool {
        self.stop.is_cancelled()
    }
}

impl Drop for PortForwardHandle {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

/// Starts port-forwards.
#[derive(Debug)]
pub struct PortForward;

impl PortForward {
    /// Listen on `local_addr` (port 0 picks a free port) and forward each connection to
    /// `remote_port` of `pod` over its own WebSocket. Runs until stopped or dropped.
    ///
    /// # Errors
    ///
    /// * [`Error::Io`] if the address cannot be bound
    pub async fn start(
        client: &Client,
        namespace: &str,
        pod: &str,
        remote_port: u16,
        local_addr: SocketAddr,
    ) -> Result<PortForwardHandle, Error> {
        let listener = TcpListener::bind(local_addr)
            .await
            .map_err(|source| Error::Io {
                context: format!("binding {local_addr}"),
                source,
            })?;
        let local_addr = listener.local_addr().map_err(|source| Error::Io {
            context: "reading the listener's address".to_owned(),
            source,
        })?;
        let counters = Arc::new(Counters::default());
        let stop = CancellationToken::new();
        let path = format!(
            "{}/portforward?ports={remote_port}",
            builtin::pods().object_path(Some(namespace), pod)
        );
        log::debug!("forwarding {local_addr} to {path}");
        switchy_async::task::spawn(accept_loop(
            listener,
            client.clone(),
            path,
            remote_port,
            Arc::clone(&counters),
            stop.clone(),
        ));
        Ok(PortForwardHandle {
            local_addr,
            remote_port,
            counters,
            stop,
        })
    }
}

/// Run `future` unless `stop` is cancelled first (`None` then), as
/// switchy's own backends' `CancellationToken::run_until_cancelled` does.
/// switchy's Tokio backend, which b9s runs on while the assistant is built
/// in, lacks that method; this works on every backend.
async fn until_cancelled<F: std::future::Future>(
    stop: &CancellationToken,
    future: F,
) -> Option<F::Output> {
    if stop.is_cancelled() {
        return None;
    }
    let mut future = std::pin::pin!(future);
    let mut cancelled = std::pin::pin!(stop.cancelled());
    std::future::poll_fn(move |cx| {
        if let std::task::Poll::Ready(output) = future.as_mut().poll(cx) {
            return std::task::Poll::Ready(Some(output));
        }
        cancelled.as_mut().poll(cx).map(|()| None)
    })
    .await
}

async fn accept_loop(
    listener: TcpListener,
    client: Client,
    path: String,
    port: u16,
    counters: Arc<Counters>,
    stop: CancellationToken,
) {
    loop {
        let Some(accepted) = until_cancelled(&stop, listener.accept()).await else {
            return;
        };
        let stream = match accepted {
            Ok((stream, _)) => stream,
            Err(e) => {
                counters.error(format!("accepting: {e}"));
                continue;
            }
        };
        let _ = stream.set_nodelay(true);
        counters.connections.fetch_add(1, Ordering::Relaxed);
        counters.active.fetch_add(1, Ordering::Relaxed);
        let client = client.clone();
        let path = path.clone();
        let counters = Arc::clone(&counters);
        let stop = stop.clone();
        switchy_async::task::spawn(async move {
            let result = until_cancelled(
                &stop,
                Box::pin(forward(&client, &path, port, stream, &counters)),
            )
            .await;
            if let Some(Err(message)) = result {
                counters.error(message);
            }
            counters.active.fetch_sub(1, Ordering::Relaxed);
        });
    }
}

/// Forward one local connection until either side closes.
async fn forward(
    client: &Client,
    path: &str,
    port: u16,
    mut stream: TcpStream,
    counters: &Counters,
) -> Result<(), String> {
    let (mut socket, _) = client
        .open_channel(path, &[ChannelProtocol::V4])
        .await
        .map_err(|e| e.to_string())?;
    let result = pump(&mut socket, &mut stream, port, counters).await;
    let _ = socket.close(None).await;
    let _ = stream.shutdown().await;
    result
}

async fn pump(
    socket: &mut Socket,
    stream: &mut TcpStream,
    port: u16,
    counters: &Counters,
) -> Result<(), String> {
    let mut prefixed = [false; 2];
    let mut buffer = vec![0u8; READ_CHUNK];
    loop {
        switchy_async::select! {
            message = socket.next() => {
                let data = match message {
                    None | Some(Ok(Message::Close(_))) => return Ok(()),
                    Some(Err(e)) => return Err(format!("websocket: {e}")),
                    Some(Ok(Message::Binary(data))) => data,
                    Some(Ok(Message::Text(text))) => text.into_bytes(),
                    Some(Ok(Message::Ping(payload))) => {
                        let _ = socket.send(Message::Pong(payload)).await;
                        continue;
                    }
                    Some(Ok(Message::Pong(_))) => continue,
                };
                let Some((&channel, mut data)) = data.split_first() else {
                    continue;
                };
                let index = usize::from(channel);
                if index < 2 && !prefixed[index] {
                    if data.len() < 2 {
                        return Err("the pod's first frame lacks the port".to_owned());
                    }
                    let announced = u16::from_le_bytes([data[0], data[1]]);
                    if announced != port {
                        log::debug!("port-forward: channel {channel} announced port {announced}, expected {port}");
                    }
                    prefixed[index] = true;
                    data = &data[2..];
                }
                match channel {
                    DATA if !data.is_empty() => {
                        stream
                            .write_all(data)
                            .await
                            .map_err(|e| format!("writing to the local connection: {e}"))?;
                        counters.bytes_in.fetch_add(data.len() as u64, Ordering::Relaxed);
                    }
                    ERROR if !data.is_empty() => {
                        return Err(format!(
                            "port {port}: {}",
                            String::from_utf8_lossy(data).trim()
                        ));
                    }
                    _ => {}
                }
            }
            read = stream.read(&mut buffer) => {
                let read = read.map_err(|e| format!("reading the local connection: {e}"))?;
                if read == 0 {
                    return Ok(());
                }
                socket
                    .send_binary(&frame(DATA, &buffer[..read]))
                    .await
                    .map_err(|e| format!("websocket: {e}"))?;
                counters.bytes_out.fetch_add(read as u64, Ordering::Relaxed);
            }
        }
    }
}

/// What to forward to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetKind {
    /// A pod by name.
    Pod,
    /// A Service: a ready pod its selector matches, at its `targetPort`.
    Service,
    /// A Deployment's ready pod.
    Deployment,
    /// A `StatefulSet`'s ready pod.
    StatefulSet,
    /// A `DaemonSet`'s ready pod.
    DaemonSet,
    /// A `ReplicaSet`'s ready pod.
    ReplicaSet,
    /// A Job's ready pod.
    Job,
}

impl TargetKind {
    /// The kind for a kind name, plural or short name (`svc`, `deploy`, `Deployment`).
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name.to_ascii_lowercase().as_str() {
            "pod" | "pods" | "po" => Self::Pod,
            "service" | "services" | "svc" => Self::Service,
            "deployment" | "deployments" | "deploy" => Self::Deployment,
            "statefulset" | "statefulsets" | "sts" => Self::StatefulSet,
            "daemonset" | "daemonsets" | "ds" => Self::DaemonSet,
            "replicaset" | "replicasets" | "rs" => Self::ReplicaSet,
            "job" | "jobs" => Self::Job,
            _ => return None,
        })
    }
}

/// A port by number or by name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TargetPort {
    /// A port number.
    Number(u16),
    /// A port name (a Service port's or a container port's).
    Name(String),
}

impl From<u16> for TargetPort {
    fn from(port: u16) -> Self {
        Self::Number(port)
    }
}

impl From<&str> for TargetPort {
    /// A number when it parses as one, else a name.
    fn from(port: &str) -> Self {
        port.parse()
            .map_or_else(|_| Self::Name(port.to_owned()), Self::Number)
    }
}

/// Resolve what to forward to into a pod name and a pod port.
///
/// As `kubectl port-forward svc/web 8080` does: a Service's selector picks a ready pod, and its port's
/// `targetPort` (a number, or a name looked up in the pod's container ports) is the port;
/// a workload's selector picks a ready pod, and a named port is looked up likewise.
///
/// # Errors
///
/// * As [`Client::get`] and [`Client::list`]
/// * [`Error::Invalid`] if the Service has no such port, the selector is empty, no pod is
///   ready, or a named port is not declared
pub async fn resolve_target(
    client: &Client,
    kind: TargetKind,
    namespace: &str,
    name: &str,
    port: &TargetPort,
) -> Result<(String, u16), Error> {
    let resource = match kind {
        TargetKind::Pod => {
            let pod = client.get(&builtin::pods(), Some(namespace), name).await?;
            return Ok((name.to_owned(), container_port(&pod, port)?));
        }
        TargetKind::Service => {
            let service = client
                .get(&builtin::services(), Some(namespace), name)
                .await?;
            let target = service_target_port(&service, port)?;
            let selector = map_selector(service.pointer("/spec/selector"));
            let pod = ready_pod(client, namespace, name, &selector).await?;
            let port = container_port(&pod, &target)?;
            return Ok((pod.name().to_owned(), port));
        }
        TargetKind::Deployment => builtin::deployments(),
        TargetKind::StatefulSet => builtin::stateful_sets(),
        TargetKind::DaemonSet => builtin::daemon_sets(),
        TargetKind::ReplicaSet => builtin::replica_sets(),
        TargetKind::Job => builtin::jobs(),
    };
    let workload = client.get(&resource, Some(namespace), name).await?;
    let selector = label_selector(workload.pointer("/spec/selector"));
    let pod = ready_pod(client, namespace, name, &selector).await?;
    let port = container_port(&pod, port)?;
    Ok((pod.name().to_owned(), port))
}

/// The pod-side port a Service port maps to.
fn service_target_port(service: &Object, port: &TargetPort) -> Result<TargetPort, Error> {
    let ports = service
        .pointer("/spec/ports")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    let entry = ports
        .iter()
        .find(|p| match port {
            TargetPort::Number(n) => p.get("port").and_then(Value::as_u64) == Some(u64::from(*n)),
            TargetPort::Name(name) => p.get("name").and_then(Value::as_str) == Some(name),
        })
        .ok_or_else(|| {
            Error::Invalid(format!(
                "service {} has no port {}",
                service.name(),
                match port {
                    TargetPort::Number(n) => n.to_string(),
                    TargetPort::Name(name) => name.clone(),
                }
            ))
        })?;
    Ok(match entry.get("targetPort") {
        Some(Value::String(name)) => TargetPort::from(name.as_str()),
        Some(Value::Number(n)) => n
            .as_u64()
            .and_then(|n| u16::try_from(n).ok())
            .map_or_else(|| TargetPort::Number(0), TargetPort::Number),
        // No targetPort: the same as port.
        _ => entry
            .get("port")
            .and_then(Value::as_u64)
            .and_then(|n| u16::try_from(n).ok())
            .map_or_else(|| port.clone(), TargetPort::Number),
    })
}

/// A port of the pod: a number as is, a name from its containers' ports.
fn container_port(pod: &Object, port: &TargetPort) -> Result<u16, Error> {
    match port {
        TargetPort::Number(n) => Ok(*n),
        TargetPort::Name(name) => pod
            .pointer("/spec/containers")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .flat_map(|c| {
                c.get("ports")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
            })
            .find(|p| p.get("name").and_then(Value::as_str) == Some(name))
            .and_then(|p| p.get("containerPort").and_then(Value::as_u64))
            .and_then(|n| u16::try_from(n).ok())
            .ok_or_else(|| {
                Error::Invalid(format!("pod {} declares no port named {name}", pod.name()))
            }),
    }
}

/// `k=v,k2=v2` from a plain label map (a Service's selector).
fn map_selector(map: Option<&Value>) -> String {
    map.and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(k, v)| v.as_str().map(|v| format!("{k}={v}")))
        .collect::<Vec<_>>()
        .join(",")
}

/// A label selector string from a `LabelSelector` (`matchLabels` and `matchExpressions`).
#[must_use]
pub fn label_selector(selector: Option<&Value>) -> String {
    let Some(selector) = selector else {
        return String::new();
    };
    let mut parts = Vec::new();
    let labels = map_selector(selector.get("matchLabels"));
    if !labels.is_empty() {
        parts.push(labels);
    }
    for expression in selector
        .get("matchExpressions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let key = expression
            .get("key")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let values = expression
            .get("values")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(",");
        match expression.get("operator").and_then(Value::as_str) {
            Some("In") => parts.push(format!("{key} in ({values})")),
            Some("NotIn") => parts.push(format!("{key} notin ({values})")),
            Some("Exists") => parts.push(key.to_owned()),
            Some("DoesNotExist") => parts.push(format!("!{key}")),
            _ => {}
        }
    }
    parts.join(",")
}

/// Whether a pod is running, ready and not being deleted.
#[must_use]
pub fn pod_is_ready(pod: &Object) -> bool {
    pod.deletion_timestamp().is_none()
        && pod.str_at("/status/phase") == Some("Running")
        && pod
            .pointer("/status/conditions")
            .and_then(Value::as_array)
            .is_some_and(|conditions| {
                conditions.iter().any(|c| {
                    c.get("type").and_then(Value::as_str) == Some("Ready")
                        && c.get("status").and_then(Value::as_str) == Some("True")
                })
            })
}

async fn ready_pod(
    client: &Client,
    namespace: &str,
    owner: &str,
    selector: &str,
) -> Result<Object, Error> {
    if selector.is_empty() {
        return Err(Error::Invalid(format!("{owner} has no pod selector")));
    }
    let mut pods = client
        .list(&builtin::pods(), Some(namespace), Some(selector), None)
        .await?;
    pods.sort_by(|a, b| a.name().cmp(b.name()));
    pods.into_iter()
        .find(pod_is_ready)
        .ok_or_else(|| Error::Invalid(format!("no ready pod for {owner} ({selector})")))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn selectors() {
        assert_eq!(
            label_selector(Some(&json!({
                "matchLabels": {"app": "web", "tier": "front"},
                "matchExpressions": [
                    {"key": "env", "operator": "In", "values": ["a", "b"]},
                    {"key": "x", "operator": "Exists"},
                    {"key": "y", "operator": "DoesNotExist"},
                    {"key": "z", "operator": "NotIn", "values": ["c"]}
                ]
            }))),
            "app=web,tier=front,env in (a,b),x,!y,z notin (c)"
        );
        assert_eq!(label_selector(None), "");
    }

    #[test]
    fn service_ports() {
        let service = Object(json!({"metadata": {"name": "web"}, "spec": {"ports": [
            {"name": "http", "port": 80, "targetPort": "web"},
            {"name": "metrics", "port": 9090, "targetPort": 9091},
            {"name": "grpc", "port": 50051}
        ]}}));
        assert_eq!(
            service_target_port(&service, &TargetPort::Number(80)).unwrap(),
            TargetPort::Name("web".into())
        );
        assert_eq!(
            service_target_port(&service, &"metrics".into()).unwrap(),
            TargetPort::Number(9091)
        );
        assert_eq!(
            service_target_port(&service, &TargetPort::Number(50051)).unwrap(),
            TargetPort::Number(50051)
        );
        assert!(matches!(
            service_target_port(&service, &TargetPort::Number(81)),
            Err(Error::Invalid(_))
        ));
        let pod = Object(
            json!({"metadata": {"name": "web-0"}, "spec": {"containers": [
                {"name": "app", "ports": [{"name": "web", "containerPort": 8080}]}
            ]}}),
        );
        assert_eq!(container_port(&pod, &"web".into()).unwrap(), 8080);
        assert_eq!(container_port(&pod, &"8081".into()).unwrap(), 8081);
        assert!(container_port(&pod, &"nope".into()).is_err());
        assert_eq!(TargetKind::from_name("svc"), Some(TargetKind::Service));
        assert_eq!(TargetKind::from_name("bogus"), None);
    }
}
