//! Port-forwarding through a fake API server whose WebSocket echoes data back upper-cased,
//! announcing the port on each channel's first frame as the kubelet does.

// Each test binary uses part of the shared fake server.
#[allow(dead_code)]
mod support;

use std::{net::SocketAddr, sync::Arc, time::Duration};

use b9s_kube::{PortForward, TargetKind, TargetPort, resolve_target};
use serde_json::json;
use support::{Answer, FakeServer, Socket, block_on, eventually, status};
use switchy_async::io::{AsyncReadExt as _, AsyncWriteExt as _};
use switchy_http::ws::Message;

fn echo_server() -> FakeServer {
    FakeServer::start(|request| {
        if request.query() != "ports=8080" {
            return status(400, "BadRequest", "wrong port");
        }
        Answer::WebSocket {
            protocols: vec!["v4.channel.k8s.io"],
            session: Arc::new(|mut socket: Socket| {
                Box::pin(async move {
                    let port = 8080u16.to_le_bytes();
                    socket.send_binary(&[0, port[0], port[1]]).await.unwrap();
                    socket.send_binary(&[1, port[0], port[1]]).await.unwrap();
                    while let Some(Ok(message)) = socket.next().await {
                        let Message::Binary(data) = message else {
                            break;
                        };
                        assert_eq!(data[0], 0, "client data goes on channel 0");
                        let mut reply = vec![0];
                        reply.extend(data[1..].to_ascii_uppercase());
                        socket.send_binary(&reply).await.unwrap();
                    }
                })
            }),
        }
    })
}

async fn round_trip(addr: SocketAddr, message: &[u8]) -> Vec<u8> {
    let mut stream = switchy_async::net::TcpStream::connect(addr).await.unwrap();
    stream.write_all(message).await.unwrap();
    let mut reply = vec![0; message.len()];
    switchy_async::time::timeout(Duration::from_secs(5), stream.read_exact(&mut reply))
        .await
        .expect("reply in time")
        .unwrap();
    reply
}

#[test]
fn forwards_each_connection_over_its_own_websocket() {
    let server = echo_server();
    let client = server.client();
    block_on(async {
        let handle = PortForward::start(
            &client,
            "shop",
            "web-0",
            8080,
            "127.0.0.1:0".parse().unwrap(),
        )
        .await
        .unwrap();
        let addr = handle.local_addr();
        assert_ne!(addr.port(), 0);
        assert_eq!(round_trip(addr, b"ping").await, b"PING");
        assert_eq!(round_trip(addr, b"hello there").await, b"HELLO THERE");
        assert!(
            eventually(|| {
                let stats = handle.stats();
                stats.bytes_in == 15 && stats.bytes_out == 15 && stats.active == 0
            })
            .await,
            "{:?}",
            handle.stats()
        );
        let stats = handle.stats();
        assert_eq!(stats.connections, 2);
        assert_eq!(stats.errors, 0, "{:?}", stats.last_error);

        drop(handle);
        switchy_async::time::sleep(Duration::from_millis(100)).await;
        assert!(
            switchy_async::net::TcpStream::connect(addr).await.is_err(),
            "the listener closes when the handle is dropped"
        );
    });
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    for request in requests {
        assert_eq!(
            request.target,
            "/api/v1/namespaces/shop/pods/web-0/portforward?ports=8080"
        );
        assert_eq!(
            request.header("sec-websocket-protocol"),
            Some("v4.channel.k8s.io")
        );
        assert_eq!(request.header("authorization"), Some("Bearer static"));
    }
}

#[test]
fn errors_from_the_pod_are_counted() {
    let server = FakeServer::start(|_| Answer::WebSocket {
        protocols: vec!["v4.channel.k8s.io"],
        session: Arc::new(|mut socket: Socket| {
            Box::pin(async move {
                let port = 9090u16.to_le_bytes();
                socket.send_binary(&[0, port[0], port[1]]).await.unwrap();
                socket.send_binary(&[1, port[0], port[1]]).await.unwrap();
                socket
                    .send_binary(b"\x01error forwarding port 9090: connection refused")
                    .await
                    .unwrap();
                let _ = socket.next().await;
            })
        }),
    });
    let client = server.client();
    block_on(async {
        let handle = PortForward::start(
            &client,
            "shop",
            "web-0",
            9090,
            "127.0.0.1:0".parse().unwrap(),
        )
        .await
        .unwrap();
        let mut stream = switchy_async::net::TcpStream::connect(handle.local_addr())
            .await
            .unwrap();
        // The forward closes the connection.
        let mut buf = [0; 8];
        let read = switchy_async::time::timeout(Duration::from_secs(5), stream.read(&mut buf))
            .await
            .unwrap()
            .unwrap_or(0);
        assert_eq!(read, 0);
        assert!(eventually(|| handle.stats().errors == 1).await);
        let stats = handle.stats();
        assert!(
            stats
                .last_error
                .as_deref()
                .unwrap()
                .contains("connection refused"),
            "{stats:?}"
        );
        handle.stop();
        assert!(handle.is_stopped());
    });
}

#[test]
fn resolves_services_and_workloads_to_ready_pods() {
    let pod = |name: &str, ready: bool| {
        json!({"metadata": {"name": name, "namespace": "shop", "labels": {"app": "web"}},
               "spec": {"containers": [{"name": "app", "ports": [{"name": "http", "containerPort": 8080}]}]},
               "status": {"phase": "Running", "conditions": [{"type": "Ready", "status": if ready { "True" } else { "False" }}]}})
    };
    let pods = json!({"kind": "PodList", "metadata": {}, "items": [pod("web-b", true), pod("web-a", false)]});
    let server = FakeServer::start(move |request| match request.path() {
        "/api/v1/namespaces/shop/services/web" => Answer::Json(
            200,
            json!({"metadata": {"name": "web"}, "spec": {"selector": {"app": "web"},
                   "ports": [{"name": "http", "port": 80, "targetPort": "http"}]}}),
        ),
        "/apis/apps/v1/namespaces/shop/deployments/web" => Answer::Json(
            200,
            json!({"metadata": {"name": "web"}, "spec": {"selector": {"matchLabels": {"app": "web"}}}}),
        ),
        "/api/v1/namespaces/shop/pods" => Answer::Json(200, pods.clone()),
        _ => status(404, "NotFound", "not found"),
    });
    let client = server.client();
    block_on(async {
        let target = resolve_target(&client, TargetKind::Service, "shop", "web", &80.into())
            .await
            .unwrap();
        assert_eq!(target, ("web-b".to_owned(), 8080));
        let target = resolve_target(
            &client,
            TargetKind::Deployment,
            "shop",
            "web",
            &TargetPort::from("http"),
        )
        .await
        .unwrap();
        assert_eq!(target, ("web-b".to_owned(), 8080));
        assert!(
            resolve_target(&client, TargetKind::Service, "shop", "web", &81.into())
                .await
                .is_err()
        );
    });
    let lists: Vec<_> = server
        .requests()
        .into_iter()
        .filter(|r| r.path() == "/api/v1/namespaces/shop/pods")
        .map(|r| r.query().to_owned())
        .collect();
    assert_eq!(lists[0], "limit=500&labelSelector=app%3Dweb");
}
