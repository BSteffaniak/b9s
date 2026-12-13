//! Log streaming against an in-process fake API server: plain HTTP/1.1 over a std
//! `TcpListener`, bodies sent with chunked encoding in pieces that split lines.

use std::{
    io::{BufRead as _, BufReader, Write as _},
    net::{TcpListener, TcpStream},
    sync::{Arc, Mutex},
    time::Duration,
};

use b9s_kube::{Client, Error, Kubeconfig, LogOptions, logs::MAX_LOG_LINE, merge_logs};
use serde_json::json;

enum Piece {
    Data(Vec<u8>),
    Sleep(u64),
}

fn data(bytes: impl AsRef<[u8]>) -> Piece {
    Piece::Data(bytes.as_ref().to_vec())
}

type Handler = dyn Fn(&str) -> Option<Vec<Piece>> + Send + Sync;

struct FakeServer {
    port: u16,
    paths: Arc<Mutex<Vec<String>>>,
}

impl FakeServer {
    /// `handler` maps a request target to the body pieces, or `None` for a 404.
    fn start(handler: impl Fn(&str) -> Option<Vec<Piece>> + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let paths = Arc::new(Mutex::new(Vec::new()));
        let handler: Arc<Handler> = Arc::new(handler);
        let log = Arc::clone(&paths);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { break };
                let handler = Arc::clone(&handler);
                let log = Arc::clone(&log);
                std::thread::spawn(move || serve(stream, &*handler, &log));
            }
        });
        Self { port, paths }
    }

    fn client(&self) -> Client {
        let doc = json!({
            "current-context": "dev",
            "clusters": [{"name": "dev", "cluster": {"server": format!("http://127.0.0.1:{}", self.port)}}],
            "users": [{"name": "dev", "user": {"token": "static"}}],
            "contexts": [{"name": "dev", "context": {"cluster": "dev", "user": "dev"}}]
        });
        Client::from_kubeconfig(
            &Kubeconfig::from_yaml(&doc.to_string(), None).unwrap(),
            "dev",
        )
        .unwrap()
    }
}

fn serve(stream: TcpStream, handler: &Handler, log: &Mutex<Vec<String>>) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    if reader.read_line(&mut line).unwrap_or(0) == 0 {
        return;
    }
    let path = line.split_whitespace().nth(1).unwrap_or("/").to_owned();
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).unwrap_or(0) == 0 || header.trim().is_empty() {
            break;
        }
    }
    log.lock().unwrap().push(path.clone());
    let mut stream = stream;
    let Some(pieces) = handler(&path) else {
        let body = json!({"kind": "Status", "status": "Failure", "reason": "NotFound",
                          "message": "pods \"gone\" not found", "code": 404})
        .to_string();
        let _ = write!(
            stream,
            "HTTP/1.1 404 Not Found\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        return;
    };
    let _ = write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
    );
    let _ = stream.flush();
    for piece in pieces {
        match piece {
            Piece::Data(bytes) => {
                let sent = write!(stream, "{:x}\r\n", bytes.len())
                    .and_then(|()| stream.write_all(&bytes))
                    .and_then(|()| stream.write_all(b"\r\n"))
                    .and_then(|()| stream.flush());
                if sent.is_err() {
                    return;
                }
            }
            Piece::Sleep(ms) => std::thread::sleep(Duration::from_millis(ms)),
        }
    }
    let _ = write!(stream, "0\r\n\r\n");
    let _ = stream.flush();
}

fn block_on<F: Future>(future: F) -> F::Output {
    switchy_async::Builder::new()
        .build()
        .unwrap()
        .block_on(future)
}

#[test]
fn streams_lines_split_across_chunks_with_timestamps() {
    let server = FakeServer::start(|_| {
        Some(vec![
            data("2024-01-02T03:04:05.000000001Z hel"),
            data(b"lo\n2024-01-02T03:04:06Z caf\xc3"),
            data(b"\xa9\r\n\n2024-01-02T03:0"),
            data(b"4:07Z bad \xff\npartial"),
        ])
    });
    let client = server.client();
    let options = LogOptions {
        container: Some("app".into()),
        timestamps: true,
        tail_lines: Some(5),
        ..LogOptions::default()
    };
    let lines = block_on(async {
        let mut stream = client.logs("shop", "web-0", &options).await.unwrap();
        let mut lines = Vec::new();
        while let Some(line) = stream.next().await {
            lines.push(line.unwrap());
        }
        lines
    });
    let texts: Vec<_> = lines.iter().map(|l| l.text.as_str()).collect();
    assert_eq!(texts, ["hello", "café", "", "bad \u{fffd}", "partial"]);
    let first = lines[0].timestamp.unwrap();
    assert_eq!(first.unix_seconds(), 1_704_164_645);
    assert_eq!(first.subsec_nanos(), 1);
    assert_eq!(lines[1].timestamp.unwrap().unix_seconds(), 1_704_164_646);
    assert!(lines[2].timestamp.is_none());
    assert_eq!(lines[3].timestamp.unwrap().unix_seconds(), 1_704_164_647);
    assert!(lines[4].timestamp.is_none());
    assert!(lines.iter().all(|l| !l.truncated));
    assert_eq!(
        server.paths.lock().unwrap()[0],
        "/api/v1/namespaces/shop/pods/web-0/log?container=app&timestamps=true&tailLines=5"
    );
}

#[test]
fn caps_long_lines() {
    let long = "x".repeat(MAX_LOG_LINE + 1000);
    let server = FakeServer::start(move |_| {
        Some(vec![
            data(&long[..1000]),
            data(&long[1000..]),
            data("\nnext\n"),
            data("y".repeat(MAX_LOG_LINE * 2)),
        ])
    });
    let client = server.client();
    let lines = block_on(async {
        let mut stream = client
            .logs("shop", "web-0", &LogOptions::default())
            .await
            .unwrap();
        let mut lines = Vec::new();
        while let Some(line) = stream.next().await {
            lines.push(line.unwrap());
        }
        lines
    });
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0].text.len(), MAX_LOG_LINE);
    assert!(lines[0].truncated);
    assert_eq!(lines[1].text, "next");
    assert!(!lines[1].truncated);
    assert_eq!(lines[2].text.len(), MAX_LOG_LINE);
    assert!(lines[2].truncated);
}

#[test]
fn follow_has_no_client_deadline() {
    let server = FakeServer::start(|_| Some(vec![data("one\n"), Piece::Sleep(600), data("two\n")]));
    // A deadline shorter than the pause: unary requests would time out.
    let client = server.client().with_timeout(Duration::from_millis(200));
    let options = LogOptions {
        follow: true,
        ..LogOptions::default()
    };
    let texts = block_on(async {
        let mut stream = client.logs("shop", "web-0", &options).await.unwrap();
        let mut texts = Vec::new();
        while let Some(line) = stream.next().await {
            texts.push(line.unwrap().text);
        }
        texts
    });
    assert_eq!(texts, ["one", "two"]);
    assert!(server.paths.lock().unwrap()[0].ends_with("/log?follow=true"));
}

#[test]
fn missing_pod_is_not_found() {
    let server = FakeServer::start(|_| None);
    let client = server.client();
    let err = block_on(client.logs("shop", "gone", &LogOptions::default())).unwrap_err();
    assert!(matches!(err, Error::NotFound(_)), "{err}");
}

#[test]
fn merges_pods_by_timestamp() {
    let server = FakeServer::start(|path| {
        Some(if path.contains("/pods/web-a/") {
            vec![
                data("2024-01-02T03:04:01Z a1\n2024-01-02T03:04:03Z a3\n"),
                data("2024-01-02T03:04:05Z a5\n"),
            ]
        } else {
            vec![
                Piece::Sleep(20),
                data("2024-01-02T03:04:02Z b2\n2024-01-02T03:04:04Z b4\n"),
            ]
        })
    });
    let client = server.client();
    let options = LogOptions {
        timestamps: true,
        ..LogOptions::default()
    };
    let merged = block_on(async {
        let a = client.logs("shop", "web-a", &options).await.unwrap();
        let b = client.logs("shop", "web-b", &options).await.unwrap();
        let mut merged = merge_logs(vec![("web-a".into(), a), ("web-b".into(), b)]);
        let mut out = Vec::new();
        while let Some((label, line)) = merged.next().await {
            out.push(format!("{label}:{}", line.unwrap().text));
        }
        out
    });
    assert_eq!(
        merged,
        ["web-a:a1", "web-b:b2", "web-a:a3", "web-b:b4", "web-a:a5"]
    );
}

#[test]
fn merged_streams_report_each_end_and_take_a_reopened_source() {
    let server = FakeServer::start(|path| {
        Some(
            if path.contains("/pods/web-a/") && path.contains("sinceSeconds") {
                // web-a again, after its container restarted.
                vec![data("2024-01-02T03:04:09Z a9\n")]
            } else if path.contains("/pods/web-a/") {
                vec![data("2024-01-02T03:04:01Z a1\n")]
            } else {
                vec![
                    Piece::Sleep(300),
                    data("2024-01-02T03:04:05Z b5\n"),
                    Piece::Sleep(300),
                    data("2024-01-02T03:04:10Z b10\n"),
                ]
            },
        )
    });
    let client = server.client();
    let options = LogOptions {
        timestamps: true,
        follow: true,
        ..LogOptions::default()
    };
    let events = block_on(async {
        let a = client.logs("shop", "web-a", &options).await.unwrap();
        let b = client.logs("shop", "web-b", &options).await.unwrap();
        let mut merged = b9s_kube::logs::merge_logs_with_window(
            vec![("a".into(), a), ("b".into(), b)],
            Duration::ZERO,
        );
        let mut out = Vec::new();
        while let Some(event) = merged.next_event().await {
            match event {
                b9s_kube::MergedEvent::Line(label, line) => {
                    out.push(format!("{label}:{}", line.unwrap().text));
                }
                b9s_kube::MergedEvent::Ended(label) => {
                    out.push(format!("{label} ended"));
                    if label == "a" && !out.iter().any(|e| e == "a:a9") {
                        let again = LogOptions {
                            since_seconds: Some(5),
                            ..options.clone()
                        };
                        let a = client.logs("shop", "web-a", &again).await.unwrap();
                        merged.add("a".into(), a);
                    }
                }
            }
        }
        out
    });
    assert_eq!(
        events,
        [
            "a:a1", "a ended", "a:a9", "a ended", "b:b5", "b:b10", "b ended"
        ],
        "web-a ends and is reopened alone while web-b goes on"
    );
}
