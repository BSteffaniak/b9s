//! Exec and attach against a fake API server speaking the channel WebSocket protocol.

// Each test binary uses part of the shared fake server.
#[allow(dead_code)]
mod support;

use std::sync::{Arc, Mutex};

use b9s_kube::{AttachOptions, ChannelProtocol, Error, ExecEvent, ExecOptions, models::Status};
use serde_json::json;
use support::{Answer, FakeServer, Session, Socket, block_on, status};
use switchy_http::ws::Message;

/// A session that writes stdout and stderr, records the next `expect` client frames, then
/// reports exit code 3 on the error channel.
fn session(frames: Arc<Mutex<Vec<Vec<u8>>>>, expect: usize) -> Session {
    Arc::new(move |mut socket: Socket| {
        let frames = Arc::clone(&frames);
        Box::pin(async move {
            socket.send_binary(b"\x01hello ").await.unwrap();
            socket.send_binary(b"\x02oops").await.unwrap();
            socket.send_binary(b"\x01world").await.unwrap();
            for _ in 0..expect {
                match socket.next().await {
                    Some(Ok(Message::Binary(data))) => frames.lock().unwrap().push(data),
                    other => panic!("unexpected {other:?}"),
                }
            }
            let exit = json!({"metadata": {}, "status": "Failure",
                "message": "command terminated with non-zero exit code: exit code 3",
                "reason": "NonZeroExitCode",
                "details": {"causes": [{"reason": "ExitCode", "message": "3"}]}});
            let mut frame = vec![3];
            frame.extend_from_slice(exit.to_string().as_bytes());
            socket.send_binary(&frame).await.unwrap();
            let _ = socket.close(None).await;
        })
    })
}

async fn collect(
    session: &mut b9s_kube::ExecSession,
) -> (Vec<u8>, Vec<u8>, Option<b9s_kube::ExitStatus>) {
    let (mut stdout, mut stderr, mut exit) = (Vec::new(), Vec::new(), None);
    while let Some(event) = session.next().await {
        match event.unwrap() {
            ExecEvent::Stdout(data) => stdout.extend(data),
            ExecEvent::Stderr(data) => stderr.extend(data),
            ExecEvent::Exit(status) => exit = Some(status),
        }
    }
    (stdout, stderr, exit)
}

#[test]
fn exec_v5_streams_and_exit_code() {
    let frames = Arc::new(Mutex::new(Vec::new()));
    let server_frames = Arc::clone(&frames);
    let server = FakeServer::start(move |_| Answer::WebSocket {
        protocols: vec!["v5.channel.k8s.io", "v4.channel.k8s.io"],
        session: session(Arc::clone(&server_frames), 3),
    });
    let client = server.client();
    block_on(async {
        let options = ExecOptions {
            container: Some("app".into()),
            command: vec!["sh".into(), "-c".into(), "exit 3".into()],
            tty: true,
            stdin: true,
        };
        let mut session = client.exec("shop", "web-0", &options).await.unwrap();
        assert_eq!(session.protocol(), ChannelProtocol::V5);
        // The input half is cloneable and usable from elsewhere.
        let input = session.input();
        input.write_stdin(b"ls\n").unwrap();
        session.resize(80, 24).unwrap();
        session.close_stdin().unwrap();
        let (stdout, stderr, exit) = collect(&mut session).await;
        assert_eq!(stdout, b"hello world");
        assert_eq!(stderr, b"oops");
        let exit = exit.unwrap();
        assert_eq!(exit.code, Some(3));
        assert!(!exit.success());
        assert!(exit.message.contains("exit code 3"));
        assert!(matches!(input.write_stdin(b"x"), Err(Error::Closed)));
    });
    let frames = frames.lock().unwrap().clone();
    assert_eq!(frames[0], b"\x00ls\n");
    assert_eq!(frames[1][0], 4);
    let size: serde_json::Value = serde_json::from_slice(&frames[1][1..]).unwrap();
    assert_eq!(size, json!({"Width": 80, "Height": 24}));
    assert_eq!(frames[2], [255, 0]);

    let request = &server.requests()[0];
    assert_eq!(request.method, "GET");
    assert_eq!(
        request.target,
        "/api/v1/namespaces/shop/pods/web-0/exec?command=sh&command=-c&command=exit%203&container=app&stdin=true&stdout=true&tty=true"
    );
    assert_eq!(request.header("authorization"), Some("Bearer static"));
    assert_eq!(
        request.header("sec-websocket-protocol"),
        Some("v5.channel.k8s.io, v4.channel.k8s.io, channel.k8s.io")
    );
    assert_eq!(request.header("upgrade"), Some("websocket"));
}

#[test]
fn exec_falls_back_to_v4() {
    let frames = Arc::new(Mutex::new(Vec::new()));
    let server_frames = Arc::clone(&frames);
    let server = FakeServer::start(move |_| Answer::WebSocket {
        protocols: vec!["v4.channel.k8s.io"],
        session: session(Arc::clone(&server_frames), 2),
    });
    let client = server.client();
    block_on(async {
        let options = ExecOptions {
            command: vec!["cat".into()],
            stdin: true,
            ..ExecOptions::default()
        };
        let (input, mut output) = client
            .exec("shop", "web-0", &options)
            .await
            .unwrap()
            .split();
        assert_eq!(input.protocol(), ChannelProtocol::V4);
        assert!(matches!(input.close_stdin(), Err(Error::Unsupported(_))));
        input.write_stdin(b"abc").unwrap();
        input.resize(120, 40).unwrap();
        let mut exit = None;
        let mut stderr = Vec::new();
        while let Some(event) = output.next().await {
            match event.unwrap() {
                ExecEvent::Exit(status) => exit = Some(status),
                ExecEvent::Stderr(data) => stderr.extend(data),
                ExecEvent::Stdout(_) => {}
            }
        }
        assert_eq!(exit.unwrap().code, Some(3));
        assert_eq!(stderr, b"oops");
    });
    let frames = frames.lock().unwrap().clone();
    assert_eq!(frames[0], b"\x00abc");
    assert_eq!(frames[1][0], 4);
    let size: serde_json::Value = serde_json::from_slice(&frames[1][1..]).unwrap();
    assert_eq!(size, json!({"Width": 120, "Height": 40}));
    // No tty: stderr is asked for.
    assert!(
        server.requests()[0]
            .target
            .ends_with("command=cat&stdin=true&stdout=true&stderr=true")
    );
}

#[test]
fn attach_succeeds_and_reports_success() {
    let server = FakeServer::start(|_| Answer::WebSocket {
        protocols: vec!["v5.channel.k8s.io"],
        session: Arc::new(|mut socket: Socket| {
            Box::pin(async move {
                socket.send_binary(b"\x01ready\n").await.unwrap();
                let ok = serde_json::to_vec(&Status {
                    status: "Success".into(),
                    ..Status::default()
                })
                .unwrap();
                let mut frame = vec![3];
                frame.extend(ok);
                socket.send_binary(&frame).await.unwrap();
                let _ = socket.close(None).await;
            })
        }),
    });
    let client = server.client();
    block_on(async {
        let options = AttachOptions {
            container: Some("app".into()),
            tty: false,
            stdin: false,
        };
        let mut session = client.attach("shop", "web-0", &options).await.unwrap();
        let (stdout, _, exit) = collect(&mut session).await;
        assert_eq!(stdout, b"ready\n");
        assert!(exit.unwrap().success());
    });
    assert_eq!(
        server.requests()[0].target,
        "/api/v1/namespaces/shop/pods/web-0/attach?container=app&stdout=true&stderr=true"
    );
}

#[test]
fn exec_handshake_errors_are_classified() {
    let server = FakeServer::start(|_| {
        status(
            403,
            "Forbidden",
            "pods \"web-0\" is forbidden: cannot create pods/exec",
        )
    });
    let client = server.client();
    let err = block_on(client.exec("shop", "web-0", &ExecOptions::default())).unwrap_err();
    assert!(matches!(err, Error::Forbidden(_)), "{err}");
}
