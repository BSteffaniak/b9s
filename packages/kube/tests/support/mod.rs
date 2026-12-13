//! A fake API server on `switchy_http::server` (on its own thread and runtime) that records
//! every request and answers with JSON or accepts a WebSocket upgrade.

use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use b9s_kube::{Client, Kubeconfig};
use serde_json::{Value, json};
use switchy_http::{
    server::{self, Connection, Reply, Response, ServerConfig},
    ws::WebSocket,
};

/// A request as the server saw it.
#[derive(Debug, Clone)]
pub struct Recorded {
    pub method: String,
    /// The path with its query.
    pub target: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Recorded {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn path(&self) -> &str {
        self.target.split('?').next().unwrap_or_default()
    }

    pub fn query(&self) -> &str {
        self.target.split_once('?').map_or("", |(_, q)| q)
    }

    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }
}

pub type Socket = WebSocket<Connection>;
pub type Session = Arc<dyn Fn(Socket) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

/// What the handler answers.
pub enum Answer {
    Json(u16, Value),
    /// Accept the upgrade with the first offered protocol in `protocols`, then run `session`.
    WebSocket {
        protocols: Vec<&'static str>,
        session: Session,
    },
}

pub fn status(code: u16, reason: &str, message: &str) -> Answer {
    Answer::Json(
        code,
        json!({"kind": "Status", "apiVersion": "v1", "status": "Failure",
               "reason": reason, "message": message, "code": code}),
    )
}

pub struct FakeServer {
    pub port: u16,
    requests: Arc<Mutex<Vec<Recorded>>>,
}

impl FakeServer {
    pub fn start(handler: impl Fn(&Recorded) -> Answer + Send + Sync + 'static) -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        // Tokio (switchy's backend while the assistant is built in) refuses
        // a blocking socket; switchy's native backend takes either.
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&requests);
        let handler = Arc::new(handler);
        std::thread::spawn(move || {
            let runtime = switchy_async::Builder::new().build().unwrap();
            runtime.block_on(async move {
                let listener = switchy_async::net::TcpListener::from_std(listener).unwrap();
                let serve = server::serve(
                    listener,
                    ServerConfig::default(),
                    move |request: server::Request| {
                        let recorded = Recorded {
                            method: request.head.method.clone(),
                            target: request.head.target.clone(),
                            headers: request
                                .head
                                .headers
                                .iter()
                                .map(|(n, v)| {
                                    (n.to_owned(), String::from_utf8_lossy(v).into_owned())
                                })
                                .collect(),
                            body: request.body.clone(),
                        };
                        log.lock().unwrap().push(recorded.clone());
                        let answer = handler(&recorded);
                        async move {
                            match answer {
                                Answer::Json(code, body) => {
                                    Reply::Response(Response::json(code, &body))
                                }
                                Answer::WebSocket { protocols, session } => {
                                    let upgrade = match server::websocket_upgrade(&request) {
                                        Ok(upgrade) => upgrade,
                                        Err(response) => return Reply::Response(response),
                                    };
                                    let Some(protocol) = upgrade.select(&protocols) else {
                                        return Reply::Response(Response::status(400));
                                    };
                                    Reply::Upgrade {
                                        upgrade,
                                        protocol: Some(protocol),
                                        max_frame: 1 << 20,
                                        max_message: 1 << 20,
                                        on_upgrade: Box::new(move |socket| session(socket)),
                                    }
                                }
                            }
                        }
                    },
                    std::future::pending(),
                );
                let _ = serve.await;
            });
        });
        Self { port, requests }
    }

    pub fn requests(&self) -> Vec<Recorded> {
        self.requests.lock().unwrap().clone()
    }

    pub fn client(&self) -> Client {
        let doc = json!({
            "current-context": "dev",
            "clusters": [{"name": "dev", "cluster": {"server": format!("http://127.0.0.1:{}", self.port)}}],
            "users": [{"name": "dev", "user": {"token": "static"}}],
            "contexts": [{"name": "dev", "context": {"cluster": "dev", "user": "dev", "namespace": "shop"}}]
        });
        Client::from_kubeconfig(
            &Kubeconfig::from_yaml(&doc.to_string(), None).unwrap(),
            "dev",
        )
        .unwrap()
    }
}

pub fn block_on<F: Future>(future: F) -> F::Output {
    switchy_async::Builder::new()
        .build()
        .unwrap()
        .block_on(future)
}

/// Poll `check` until it holds or two seconds pass.
pub async fn eventually(mut check: impl FnMut() -> bool) -> bool {
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(2) {
        if check() {
            return true;
        }
        switchy_async::time::sleep(Duration::from_millis(10)).await;
    }
    check()
}
