//! Watches and the reflector against an in-process fake API server: plain HTTP/1.1 over a std
//! `TcpListener`, one request per connection, watches streamed with chunked encoding.

use std::{
    io::{BufRead as _, BufReader, Write as _},
    net::{TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use b9s_kube::{
    Client, Error, Kubeconfig, Reflector, ReflectorParams, ReflectorStatus, ReflectorUpdate,
    models::{ApiResource, WatchEvent},
};
use serde_json::{Value, json};

#[derive(Debug, Clone)]
struct Request {
    path: String,
    headers: Vec<(String, String)>,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    fn is_watch(&self) -> bool {
        self.path.contains("watch=true")
    }
}

/// One piece of a streamed body.
enum Piece {
    /// Sent as one HTTP chunk, then flushed.
    Data(String),
    /// A pause.
    Sleep(u64),
}

enum Reply {
    Json(u16, Value),
    Stream(Vec<Piece>),
}

type Handler = dyn Fn(&Request) -> Reply + Send + Sync;

struct FakeServer {
    port: u16,
    requests: Arc<Mutex<Vec<Request>>>,
}

impl FakeServer {
    fn start(handler: impl Fn(&Request) -> Reply + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let handler: Arc<Handler> = Arc::new(handler);
        let log = Arc::clone(&requests);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { break };
                let handler = Arc::clone(&handler);
                let log = Arc::clone(&log);
                std::thread::spawn(move || serve(stream, &*handler, &log));
            }
        });
        Self { port, requests }
    }

    fn requests(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }

    fn client(&self) -> Client {
        client(self.port, &json!({"token": "static"}))
    }
}

fn serve(stream: TcpStream, handler: &Handler, log: &Mutex<Vec<Request>>) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    if reader.read_line(&mut line).unwrap_or(0) == 0 {
        return;
    }
    let path = line.split_whitespace().nth(1).unwrap_or("/").to_owned();
    let mut headers = Vec::new();
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).unwrap_or(0) == 0 || header.trim().is_empty() {
            break;
        }
        if let Some((name, value)) = header.trim_end().split_once(':') {
            headers.push((name.trim().to_owned(), value.trim().to_owned()));
        }
    }
    let request = Request { path, headers };
    log.lock().unwrap().push(request.clone());
    let mut stream = stream;
    match handler(&request) {
        Reply::Json(status, body) => {
            let body = body.to_string();
            let _ = write!(
                stream,
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
        Reply::Stream(pieces) => {
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
            );
            let _ = stream.flush();
            for piece in pieces {
                match piece {
                    Piece::Data(data) => {
                        let sent = write!(stream, "{:x}\r\n{data}\r\n", data.len())
                            .and_then(|()| stream.flush());
                        if sent.is_err() {
                            return;
                        }
                    }
                    Piece::Sleep(ms) => std::thread::sleep(Duration::from_millis(ms)),
                }
            }
            let _ = write!(stream, "0\r\n\r\n");
        }
    }
    let _ = stream.flush();
}

fn client(port: u16, user: &Value) -> Client {
    let doc = json!({
        "current-context": "dev",
        "clusters": [{"name": "dev", "cluster": {"server": format!("http://127.0.0.1:{port}/")}}],
        "users": [{"name": "dev", "user": user}],
        "contexts": [{"name": "dev", "context": {"cluster": "dev", "user": "dev", "namespace": "shop"}}]
    });
    let config = Kubeconfig::from_yaml(&doc.to_string(), None).unwrap();
    Client::from_kubeconfig(&config, "dev").unwrap()
}

fn block_on<F: Future>(future: F) -> F::Output {
    switchy_async::Builder::new()
        .build()
        .unwrap()
        .block_on(future)
}

fn pods() -> ApiResource {
    ApiResource {
        version: "v1".into(),
        kind: "Pod".into(),
        plural: "pods".into(),
        namespaced: true,
        ..ApiResource::default()
    }
}

fn status(code: u16, reason: &str) -> Reply {
    Reply::Json(
        code,
        json!({"kind": "Status", "apiVersion": "v1", "status": "Failure",
               "reason": reason, "message": reason, "code": code}),
    )
}

fn pod(name: &str, rv: &str) -> Value {
    json!({"metadata": {"name": name, "namespace": "shop", "resourceVersion": rv},
           "status": {"phase": "Running"}})
}

const COLUMNS: &str = r#"[{"name": "Name", "type": "string", "format": "name"}, {"name": "Status", "type": "string"}]"#;

/// A Table list of `names` at `rv`.
fn table_list(rv: &str, names: &[&str]) -> Reply {
    let rows: Vec<Value> = names
        .iter()
        .map(|name| json!({"cells": [name, "Running"], "object": pod(name, "1")}))
        .collect();
    Reply::Json(
        200,
        json!({"kind": "Table", "apiVersion": "meta.k8s.io/v1",
               "metadata": {"resourceVersion": rv},
               "columnDefinitions": serde_json::from_str::<Value>(COLUMNS).unwrap(),
               "rows": rows}),
    )
}

/// One watch event line whose object is a one-row Table.
fn table_event(type_: &str, name: &str, rv: &str, phase: &str) -> String {
    format!(
        "{}\n",
        json!({"type": type_, "object": {
            "kind": "Table", "apiVersion": "meta.k8s.io/v1", "metadata": {"resourceVersion": rv},
            "columnDefinitions": serde_json::from_str::<Value>(COLUMNS).unwrap(),
            "rows": [{"cells": [name, phase], "object": pod(name, rv)}]}})
    )
}

fn bookmark(rv: &str) -> String {
    format!(
        "{}\n",
        json!({"type": "BOOKMARK", "object": {"kind": "Pod", "apiVersion": "v1",
               "metadata": {"resourceVersion": rv}}})
    )
}

fn expired() -> String {
    format!(
        "{}\n",
        json!({"type": "ERROR", "object": {"kind": "Status", "apiVersion": "v1", "status": "Failure",
               "reason": "Expired", "message": "too old resource version: 1 (20)", "code": 410}})
    )
}

/// Split `text` into pieces of `size` bytes with a pause between, so JSON lines straddle
/// reads.
fn split(text: &str, size: usize, pause: u64) -> Vec<Piece> {
    text.as_bytes()
        .chunks(size)
        .flat_map(|chunk| {
            [
                Piece::Data(String::from_utf8(chunk.to_vec()).unwrap()),
                Piece::Sleep(pause),
            ]
        })
        .collect()
}

fn names(update: &ReflectorUpdate) -> Vec<String> {
    update
        .rows
        .iter()
        .map(|row| row.name().unwrap_or_default().to_owned())
        .collect()
}

/// Collects every update a reflector delivers.
#[derive(Clone, Default)]
struct Updates(Arc<Mutex<Vec<ReflectorUpdate>>>);

impl Updates {
    fn sink(&self) -> impl FnMut(ReflectorUpdate) + Send + 'static {
        let updates = Arc::clone(&self.0);
        move |update| updates.lock().unwrap().push(update)
    }

    fn all(&self) -> Vec<ReflectorUpdate> {
        self.0.lock().unwrap().clone()
    }

    /// Wait (on the runtime) until `done` holds for the updates so far.
    async fn wait_for(&self, what: &str, done: impl Fn(&[ReflectorUpdate]) -> bool) {
        let started = Instant::now();
        while !done(&self.all()) {
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "timed out waiting for {what}; updates: {:#?}",
                self.all()
                    .iter()
                    .map(|u| (u.sequence, format!("{:?}", u.status), names(u)))
                    .collect::<Vec<_>>()
            );
            switchy_async::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

#[test]
fn watch_parses_events_split_across_chunks() {
    let mut body = String::new();
    body.push_str(&table_event("ADDED", "web-0", "11", "Pending"));
    body.push('\n'); // blank lines are skipped
    body.push_str(&table_event("MODIFIED", "web-0", "12", "Running"));
    body.push_str(&bookmark("15"));
    body.push_str(&table_event("DELETED", "web-0", "16", "Running"));
    body.push_str(&expired());
    let server = FakeServer::start(move |request| {
        if request.is_watch() {
            Reply::Stream(split(&body, 37, 5))
        } else {
            status(404, "NotFound")
        }
    });
    let client = server.client();
    let events = block_on(async {
        let mut stream = client
            .watch(
                &pods(),
                Some("shop"),
                Some("app=web"),
                None,
                Some("10"),
                true,
            )
            .await
            .unwrap();
        let mut events = Vec::new();
        while let Some(event) = stream.next().await {
            events.push(event);
        }
        events
    });
    assert_eq!(events.len(), 5, "{events:?}");
    let rows: Vec<_> = events[..4]
        .iter()
        .map(|event| match event.as_ref().unwrap() {
            WatchEvent::Added(o) => format!("added {}", o.str_at("/rows/0/cells/1").unwrap()),
            WatchEvent::Modified(o) => {
                format!("modified {}", o.str_at("/rows/0/cells/1").unwrap())
            }
            WatchEvent::Deleted(o) => {
                format!(
                    "deleted {}",
                    o.str_at("/rows/0/object/metadata/name").unwrap()
                )
            }
            WatchEvent::Bookmark { resource_version } => format!("bookmark {resource_version}"),
            WatchEvent::Error(status) => format!("error {}", status.code),
        })
        .collect();
    assert_eq!(
        rows,
        [
            "added Pending",
            "modified Running",
            "bookmark 15",
            "deleted web-0"
        ]
    );
    assert!(matches!(events[4], Err(Error::Gone(_))), "{:?}", events[4]);

    let request = &server.requests()[0];
    assert!(request.path.starts_with(
        "/api/v1/namespaces/shop/pods?watch=true&allowWatchBookmarks=true&timeoutSeconds="
    ));
    assert!(
        request
            .path
            .ends_with("&resourceVersion=10&labelSelector=app%3Dweb&includeObject=Object"),
        "{}",
        request.path
    );
    assert!(request.header("accept").unwrap().contains("as=Table"));
}

#[test]
fn watch_plain_objects_get_their_type() {
    let server = FakeServer::start(|request| {
        if request.is_watch() {
            Reply::Stream(vec![Piece::Data(format!(
                "{}\n{{\"type\":\"ADDED\"",
                json!({"type": "ADDED", "object": pod("web-0", "3")})
            ))])
        } else {
            status(404, "NotFound")
        }
    });
    let client = server.client();
    let events = block_on(async {
        let mut stream = client
            .watch(&pods(), None, None, None, None, false)
            .await
            .unwrap();
        let mut events = Vec::new();
        while let Some(event) = stream.next().await {
            events.push(event);
        }
        events
    });
    let Ok(WatchEvent::Added(object)) = &events[0] else {
        panic!("{events:?}")
    };
    assert_eq!(object.kind(), Some("Pod"));
    assert_eq!(object.api_version(), Some("v1"));
    // A truncated last line is a decode error, then the end.
    assert!(matches!(events[1], Err(Error::Decode { .. })), "{events:?}");
    assert_eq!(events.len(), 2);
    let request = &server.requests()[0];
    assert!(!request.path.contains("resourceVersion="));
    assert!(!request.path.contains("includeObject"));
    assert_eq!(request.header("accept"), Some("application/json"));
}

#[test]
fn watch_refreshes_credentials_after_401() {
    let dir = std::env::temp_dir().join(format!("b9s-kube-watch-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let token_file = dir.join("token");
    std::fs::write(&token_file, "old").unwrap();
    let path = token_file.clone();
    let server = FakeServer::start(move |request| {
        if request.header("authorization") == Some("Bearer new") {
            Reply::Stream(vec![Piece::Data(bookmark("5"))])
        } else {
            std::fs::write(&path, "new").unwrap();
            status(401, "Unauthorized")
        }
    });
    let client = client(server.port, &json!({"tokenFile": token_file}));
    let event = block_on(async {
        let mut stream = client
            .watch(&pods(), None, None, None, Some("1"), false)
            .await
            .unwrap();
        stream.next().await
    });
    assert!(matches!(
        event,
        Some(Ok(WatchEvent::Bookmark { resource_version })) if resource_version == "5"
    ));
    assert_eq!(server.requests().len(), 2);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn watch_connect_errors_are_classified() {
    let server = FakeServer::start(|request| {
        if request.path.contains("resourceVersion=old") {
            status(410, "Expired")
        } else {
            status(403, "Forbidden")
        }
    });
    let client = server.client();
    block_on(async {
        let gone = client
            .watch(&pods(), None, None, None, Some("old"), false)
            .await
            .unwrap_err();
        assert!(matches!(gone, Error::Gone(_)), "{gone}");
        let forbidden = client
            .watch(&pods(), None, None, None, None, false)
            .await
            .unwrap_err();
        assert!(matches!(forbidden, Error::Forbidden(_)), "{forbidden}");
    });
}

/// List, watch (add, delete, bookmark, normal close), re-watch from the bookmark, expire,
/// re-list, watch again.
#[test]
fn reflector_rewatches_and_relists() {
    let lists = Arc::new(AtomicUsize::new(0));
    let watches = Arc::new(AtomicUsize::new(0));
    let (l, w) = (Arc::clone(&lists), Arc::clone(&watches));
    let server = FakeServer::start(move |request| {
        if !request.is_watch() {
            return match l.fetch_add(1, Ordering::SeqCst) {
                0 => table_list("10", &["web-0", "web-1"]),
                _ => table_list("20", &["web-1", "web-3"]),
            };
        }
        match w.fetch_add(1, Ordering::SeqCst) {
            0 => {
                let mut body = table_event("ADDED", "web-2", "11", "Pending");
                body.push_str(&table_event("DELETED", "web-0", "12", "Running"));
                body.push_str(&bookmark("15"));
                Reply::Stream(split(&body, 50, 2))
            }
            1 => {
                // Columns in another order than the list's: matched by name.
                let event = json!({"type": "MODIFIED", "object": {
                    "kind": "Table", "apiVersion": "meta.k8s.io/v1", "metadata": {},
                    "columnDefinitions": [{"name": "Status", "type": "string"},
                                          {"name": "Name", "type": "string", "format": "name"}],
                    "rows": [{"cells": ["Failed", "web-1"], "object": pod("web-1", "16")}]}});
                Reply::Stream(vec![
                    Piece::Data(format!("{event}\n")),
                    Piece::Sleep(50),
                    Piece::Data(expired()),
                ])
            }
            _ => Reply::Stream(vec![Piece::Sleep(10_000)]),
        }
    });
    let updates = Updates::default();
    let mut params = ReflectorParams::new(pods());
    params.interval = Duration::ZERO;
    let handle = block_on(async {
        let handle = Reflector::spawn_with_callback(server.client(), params, updates.sink());
        updates
            .wait_for("the re-list", |all| {
                all.last()
                    .is_some_and(|u| u.resource_version == "20" && u.status.is_live())
            })
            .await;
        // Let the third watch start.
        let started = Instant::now();
        while watches.load(Ordering::SeqCst) < 3 && started.elapsed() < Duration::from_secs(5) {
            switchy_async::time::sleep(Duration::from_millis(10)).await;
        }
        handle
    });
    let all = updates.all();
    let first = &all[0];
    assert!(matches!(first.status, ReflectorStatus::Listing));
    assert!(!first.synced);
    assert!(first.rows.is_empty());
    assert_eq!(first.sequence, 1);
    assert!(all.windows(2).all(|w| w[1].sequence == w[0].sequence + 1));

    let listed = all.iter().find(|u| u.synced).unwrap();
    assert_eq!(names(listed), ["web-0", "web-1"]);
    assert_eq!(listed.resource_version, "10");
    assert_eq!(listed.columns.len(), 2);

    // The first watch's changes.
    assert!(all.iter().any(|u| names(u) == ["web-1", "web-2"]));
    // (A bookmark alone changes no rows, so it is not delivered; the re-watch below uses it.)
    // The second watch's modification, its cells in the list's column order.
    let modified = all
        .iter()
        .find(|u| u.resource_version == "16")
        .expect("modified");
    let web1 = modified
        .rows
        .iter()
        .find(|r| r.name() == Some("web-1"))
        .unwrap();
    assert_eq!(web1.cells, [json!("web-1"), json!("Failed")]);
    // Re-listing shows Listing again while keeping the old rows.
    let relisting = all
        .iter()
        .skip(1)
        .find(|u| matches!(u.status, ReflectorStatus::Listing))
        .expect("re-list");
    assert!(relisting.synced);
    assert!(!relisting.rows.is_empty());

    let last = all.last().unwrap();
    assert_eq!(names(last), ["web-1", "web-3"]);
    assert!(
        last.rows[0]
            .object
            .as_ref()
            .unwrap()
            .str_at("/status/phase")
            == Some("Running")
    );

    let paths: Vec<_> = server.requests().iter().map(|r| r.path.clone()).collect();
    let watch_paths: Vec<_> = paths.iter().filter(|p| p.contains("watch=true")).collect();
    assert!(watch_paths[0].contains("resourceVersion=10"), "{paths:?}");
    assert!(watch_paths[1].contains("resourceVersion=15"), "{paths:?}");
    assert!(watch_paths[2].contains("resourceVersion=20"), "{paths:?}");
    assert!(
        watch_paths
            .iter()
            .all(|p| p.contains("includeObject=Object"))
    );
    let list_paths: Vec<_> = paths.iter().filter(|p| !p.contains("watch=true")).collect();
    assert_eq!(list_paths.len(), 2);
    assert!(list_paths[0].contains("includeObject=Object"));
    drop(handle);
}

#[test]
fn reflector_coalesces_bursts() {
    let server = FakeServer::start(|request| {
        if !request.is_watch() {
            return table_list("1", &[]);
        }
        // 300 additions over about 300 ms, in 30 chunks.
        let mut pieces = Vec::new();
        for batch in 0..30 {
            let body: String = (0..10)
                .map(|i| {
                    let n = batch * 10 + i;
                    table_event(
                        "ADDED",
                        &format!("web-{n:03}"),
                        &(n + 2).to_string(),
                        "Running",
                    )
                })
                .collect();
            pieces.push(Piece::Data(body));
            pieces.push(Piece::Sleep(10));
        }
        pieces.push(Piece::Sleep(10_000));
        Reply::Stream(pieces)
    });
    let updates = Updates::default();
    let handle = block_on(async {
        let handle = Reflector::spawn_with_callback(
            server.client(),
            ReflectorParams::new(pods()),
            updates.sink(),
        );
        updates
            .wait_for("every row", |all| {
                all.last().is_some_and(|u| u.rows.len() == 300)
            })
            .await;
        // Nothing further arrives once the burst is delivered.
        switchy_async::time::sleep(Duration::from_millis(300)).await;
        handle
    });
    let all = updates.all();
    let last = all.last().unwrap();
    assert_eq!(last.rows.len(), 300);
    assert_eq!(last.resource_version, "301");
    assert_eq!(last.rows[0].name(), Some("web-000"));
    assert_eq!(last.rows[299].name(), Some("web-299"));
    // Listing, listed + live, then the burst in a handful of ~100 ms batches.
    let row_updates = all.iter().filter(|u| u.status.is_live()).count();
    assert!(
        (2..=8).contains(&row_updates),
        "{} updates: {:?}",
        all.len(),
        all.iter().map(|u| u.rows.len()).collect::<Vec<_>>()
    );
    drop(handle);
}

#[test]
fn reflector_backs_off_then_recovers_and_fails_on_404() {
    let lists = Arc::new(AtomicUsize::new(0));
    let l = Arc::clone(&lists);
    let server = FakeServer::start(move |request| {
        if request.is_watch() {
            return Reply::Stream(vec![Piece::Sleep(10_000)]);
        }
        match l.fetch_add(1, Ordering::SeqCst) {
            0 => status(500, "InternalError"),
            1 => status(401, "Unauthorized"),
            _ => table_list("7", &["web-0"]),
        }
    });
    let mut handle = None;
    let statuses = block_on(async {
        let mut reflector = Reflector::spawn(server.client(), ReflectorParams::new(pods()));
        let mut statuses = Vec::new();
        while let Some(update) = reflector.recv().await {
            let live = update.status.is_live();
            statuses.push(update.status);
            if live {
                break;
            }
        }
        assert_eq!(reflector.latest().unwrap().rows.len(), 1);
        handle = Some(reflector);
        statuses
    });
    let summary: Vec<_> = statuses
        .iter()
        .map(|s| match s {
            ReflectorStatus::Listing => "listing".to_owned(),
            ReflectorStatus::Live => "live".to_owned(),
            ReflectorStatus::Reconnecting {
                attempt,
                error,
                retry_in,
            } => format!(
                "reconnecting {attempt} {} {}",
                error.status_code().unwrap(),
                retry_in.as_millis() / 100 * 100
            ),
            ReflectorStatus::Failed(e) => format!("failed {e}"),
        })
        .collect();
    // The 500 waits 250-500 ms; the 401 at least the five-second auth floor (recv skips
    // the Listing in between when it is quickly replaced).
    assert_eq!(summary[0], "listing");
    assert!(summary[1].starts_with("reconnecting 1 500 "), "{summary:?}");
    assert!(
        summary.iter().any(|s| s == "reconnecting 2 401 5000"),
        "{summary:?}"
    );
    assert_eq!(summary.last().unwrap(), "live");
    drop(handle);

    let server = FakeServer::start(|_| status(404, "NotFound"));
    block_on(async {
        let mut reflector = Reflector::spawn(server.client(), ReflectorParams::new(pods()));
        let mut last = None;
        while let Some(update) = reflector.recv().await {
            last = Some(update);
        }
        let last = last.unwrap();
        let ReflectorStatus::Failed(error) = &last.status else {
            panic!("{:?}", last.status)
        };
        assert!(error.is_not_found());
        assert!(reflector.is_finished());
    });
}

#[test]
fn reflector_stops_when_dropped() {
    let server = FakeServer::start(|request| {
        if request.is_watch() {
            Reply::Stream(vec![Piece::Sleep(10_000)])
        } else {
            table_list("1", &["web-0"])
        }
    });
    let sentinel = Arc::new(());
    let held = Arc::clone(&sentinel);
    let updates = Updates::default();
    let mut sink = updates.sink();
    block_on(async {
        let handle = Reflector::spawn_with_callback(
            server.client(),
            ReflectorParams::new(pods()),
            move |update| {
                let _ = &held;
                sink(update);
            },
        );
        updates
            .wait_for("live", |all| all.iter().any(|u| u.status.is_live()))
            .await;
        // The watch is open.
        let started = Instant::now();
        while !server.requests().iter().any(Request::is_watch) {
            assert!(started.elapsed() < Duration::from_secs(5));
            switchy_async::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(Arc::strong_count(&sentinel), 2);
        drop(handle);
        // The task (and its callback) is dropped promptly.
        let started = Instant::now();
        while Arc::strong_count(&sentinel) > 1 {
            assert!(
                started.elapsed() < Duration::from_secs(2),
                "the reflector task is still alive"
            );
            switchy_async::time::sleep(Duration::from_millis(10)).await;
        }
    });
    let delivered = updates.all().len();
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(updates.all().len(), delivered);
}

#[test]
fn reflector_lists_and_watches_secrets_as_metadata_only() {
    let secrets = ApiResource {
        version: "v1".into(),
        kind: "Secret".into(),
        plural: "secrets".into(),
        namespaced: true,
        ..ApiResource::default()
    };
    let partial = |name: &str, rv: &str| {
        json!({"kind": "PartialObjectMetadata", "apiVersion": "meta.k8s.io/v1",
               "metadata": {"name": name, "namespace": "shop", "resourceVersion": rv,
                            "labels": {"app": "web"}}})
    };
    let server = FakeServer::start(move |request| {
        if request.is_watch() {
            // A server that ignores the Accept header and sends data anyway.
            let mut leaky = partial("web-tls", "6");
            leaky["data"] = json!({"tls.key": "c2VjcmV0"});
            Reply::Stream(vec![
                Piece::Data(format!(
                    "{}\n",
                    json!({"type": "ADDED", "object": leaky})
                )),
                Piece::Sleep(5_000),
            ])
        } else {
            Reply::Json(
                200,
                json!({"kind": "PartialObjectMetadataList", "apiVersion": "meta.k8s.io/v1",
                       "metadata": {"resourceVersion": "5"},
                       "items": [partial("web-config", "4")]}),
            )
        }
    });
    let client = server.client();
    let mut params = ReflectorParams::new(secrets);
    params.namespace = Some("shop".to_owned());
    params.as_table = false;
    params.metadata_only = true;
    let updates = Updates::default();
    block_on(async {
        let handle = Reflector::spawn_with_callback(client, params, updates.sink());
        updates
            .wait_for("both secrets", |all| {
                all.last().is_some_and(|u| names(u).len() == 2)
            })
            .await;
        drop(handle);
    });
    let last = updates.all().pop().unwrap();
    assert_eq!(names(&last), ["web-config", "web-tls"]);
    for row in last.rows.iter() {
        let object = row.object.as_ref().unwrap();
        assert_eq!(object.kind(), Some("Secret"));
        assert_eq!(object.api_version(), Some("v1"));
        assert_eq!(object.labels().get("app").map(String::as_str), Some("web"));
        assert!(object.pointer("/data").is_none(), "{object:?}");
    }
    let requests = server.requests();
    let list = requests.iter().find(|r| !r.is_watch()).unwrap();
    assert_eq!(
        list.header("accept"),
        Some("application/json;as=PartialObjectMetadataList;g=meta.k8s.io;v=v1")
    );
    let watch = requests.iter().find(|r| r.is_watch()).unwrap();
    assert_eq!(
        watch.header("accept"),
        Some("application/json;as=PartialObjectMetadata;g=meta.k8s.io;v=v1")
    );
    assert!(!watch.path.contains("includeObject"));
    assert!(watch.path.contains("resourceVersion=5"));
}
