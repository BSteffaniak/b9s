//! The client against an in-process fake API server: plain HTTP/1.1 over a std
//! `TcpListener`, one request per connection.

use std::{
    io::{BufRead as _, BufReader, Write as _},
    net::{TcpListener, TcpStream},
    sync::{Arc, Mutex},
};

use b9s_kube::{Client, Error, Kubeconfig};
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
}

type Handler = dyn Fn(&Request) -> (u16, Value) + Send + Sync;

struct FakeServer {
    port: u16,
    requests: Arc<Mutex<Vec<Request>>>,
}

impl FakeServer {
    fn start(handler: impl Fn(&Request) -> (u16, Value) + Send + Sync + 'static) -> Self {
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
    let (status, body) = handler(&request);
    let body = body.to_string();
    let mut stream = stream;
    let _ = write!(
        stream,
        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.flush();
}

fn kubeconfig(port: u16, user: &Value) -> Kubeconfig {
    let doc = json!({
        "current-context": "dev",
        "clusters": [{"name": "dev", "cluster": {"server": format!("http://127.0.0.1:{port}/")}}],
        "users": [{"name": "dev", "user": user}],
        "contexts": [{"name": "dev", "context": {"cluster": "dev", "user": "dev", "namespace": "apps"}}]
    });
    Kubeconfig::from_yaml(&doc.to_string(), None).unwrap()
}

fn block_on<F: Future>(future: F) -> F::Output {
    switchy_async::Builder::new()
        .build()
        .unwrap()
        .block_on(future)
}

fn status(code: u16, reason: &str, message: &str) -> (u16, Value) {
    (
        code,
        json!({"kind": "Status", "apiVersion": "v1", "status": "Failure",
               "reason": reason, "message": message, "code": code}),
    )
}

fn legacy_api(request: &Request) -> (u16, Value) {
    match request.path.split('?').next().unwrap() {
        "/version" => (
            200,
            json!({"major": "1", "minor": "30", "gitVersion": "v1.30.0"}),
        ),
        "/api" => (200, json!({"kind": "APIVersions", "versions": ["v1"]})),
        "/apis" => (
            200,
            json!({"kind": "APIGroupList", "groups": [
                {"name": "apps", "versions": [{"groupVersion": "apps/v1", "version": "v1"}],
                 "preferredVersion": {"groupVersion": "apps/v1", "version": "v1"}},
                {"name": "metrics.k8s.io", "versions": [{"groupVersion": "metrics.k8s.io/v1beta1", "version": "v1beta1"}],
                 "preferredVersion": {"groupVersion": "metrics.k8s.io/v1beta1", "version": "v1beta1"}}
            ]}),
        ),
        "/api/v1" => (
            200,
            json!({"kind": "APIResourceList", "groupVersion": "v1", "resources": [
                {"name": "pods", "singularName": "pod", "namespaced": true, "kind": "Pod",
                 "verbs": ["get", "list", "watch"], "shortNames": ["po"]},
                {"name": "pods/log", "namespaced": true, "kind": "Pod", "verbs": ["get"]},
                {"name": "nodes", "singularName": "node", "namespaced": false, "kind": "Node", "verbs": ["list"]}
            ]}),
        ),
        "/apis/apps/v1" => (
            200,
            json!({"kind": "APIResourceList", "groupVersion": "apps/v1", "resources": [
                {"name": "deployments", "singularName": "deployment", "namespaced": true,
                 "kind": "Deployment", "verbs": ["list"], "shortNames": ["deploy"]}
            ]}),
        ),
        "/apis/metrics.k8s.io/v1beta1" => status(
            503,
            "ServiceUnavailable",
            "the server is currently unable to handle the request",
        ),
        "/api/v1/pods" => {
            let page2 = request.path.contains("continue=page2");
            let pod = if page2 { "web-1" } else { "web-0" };
            let cont = if page2 { "" } else { "page2" };
            if request
                .header("accept")
                .is_some_and(|a| a.contains("as=Table"))
            {
                (
                    200,
                    json!({"kind": "Table", "apiVersion": "meta.k8s.io/v1",
                           "metadata": {"continue": cont},
                           "columnDefinitions": [{"name": "Name", "type": "string", "format": "name"},
                                                 {"name": "Status", "type": "string"}],
                           "rows": [{"cells": [pod, "Running"],
                                     "object": {"metadata": {"name": pod, "namespace": "apps"}}}]}),
                )
            } else {
                (
                    200,
                    json!({"kind": "PodList", "apiVersion": "v1", "metadata": {"continue": cont},
                           "items": [{"metadata": {"name": pod, "namespace": "apps"}}]}),
                )
            }
        }
        "/api/v1/namespaces/apps/pods/web-0" => (
            200,
            json!({"kind": "Pod", "apiVersion": "v1", "metadata": {"name": "web-0", "namespace": "apps"}}),
        ),
        "/api/v1/namespaces/apps/pods/forbidden" => {
            status(403, "Forbidden", "pods \"forbidden\" is forbidden")
        }
        _ => status(
            404,
            "NotFound",
            "the server could not find the requested resource",
        ),
    }
}

#[test]
fn legacy_discovery_list_table_get() {
    let server = FakeServer::start(legacy_api);
    let config = kubeconfig(server.port, &json!({"token": "static"}));
    let client = Client::from_kubeconfig(&config, "dev").unwrap();
    assert_eq!(client.default_namespace(), "apps");
    assert!(!client.insecure());
    block_on(async {
        assert_eq!(client.version().await.unwrap().git_version, "v1.30.0");

        let mut resources = client.discover().await.unwrap();
        resources.sort_by(|a, b| a.plural.cmp(&b.plural));
        let names: Vec<_> = resources.iter().map(|r| r.plural.as_str()).collect();
        assert_eq!(names, ["deployments", "nodes", "pods"]);
        let pods = resources.iter().find(|r| r.matches_name("po")).unwrap();

        let objects = client
            .list(pods, None, Some("app=web"), None)
            .await
            .unwrap();
        assert_eq!(objects.len(), 2);
        assert_eq!(objects[1].name(), "web-1");
        assert_eq!(objects[0].kind(), Some("Pod"));
        assert_eq!(objects[0].api_version(), Some("v1"));

        let table = client.list_table(pods, None, None, None).await.unwrap();
        assert_eq!(table.column_definitions.len(), 2);
        assert_eq!(table.rows.len(), 2);
        assert_eq!(table.rows[1].cell_text(0), "web-1");
        assert_eq!(table.rows[0].namespace(), Some("apps"));

        let pod = client.get(pods, Some("apps"), "web-0").await.unwrap();
        assert_eq!(pod.name(), "web-0");

        let err = client.get(pods, Some("apps"), "missing").await.unwrap_err();
        assert!(matches!(err, Error::NotFound(_)), "{err}");
        let err = client
            .get(pods, Some("apps"), "forbidden")
            .await
            .unwrap_err();
        let Error::Forbidden(api) = &err else {
            panic!("{err}")
        };
        assert_eq!(api.status.reason, "Forbidden");
        assert_eq!(api.status.message, "pods \"forbidden\" is forbidden");
    });
    let requests = server.requests();
    assert!(
        requests
            .iter()
            .all(|r| r.header("authorization") == Some("Bearer static"))
    );
    assert!(
        requests
            .iter()
            .any(|r| r.path == "/api/v1/pods?limit=500&labelSelector=app%3Dweb")
    );
    assert!(
        requests
            .iter()
            .any(|r| r.path == "/api/v1/pods?limit=500&continue=page2")
    );
    let discovery = requests.iter().find(|r| r.path == "/apis").unwrap();
    assert!(
        discovery
            .header("accept")
            .unwrap()
            .contains("as=APIGroupDiscoveryList")
    );
}

#[test]
fn aggregated_discovery() {
    let server = FakeServer::start(|request| match request.path.as_str() {
        "/api" => (
            200,
            json!({"kind": "APIGroupDiscoveryList", "apiVersion": "apidiscovery.k8s.io/v2", "items": [
                {"metadata": {}, "versions": [{"version": "v1", "resources": [
                    {"resource": "pods", "responseKind": {"kind": "Pod"}, "scope": "Namespaced",
                     "singularResource": "pod", "verbs": ["list"], "shortNames": ["po"]}
                ]}]}
            ]}),
        ),
        "/apis" => (
            200,
            json!({"kind": "APIGroupDiscoveryList", "apiVersion": "apidiscovery.k8s.io/v2", "items": [
                {"metadata": {"name": "apps"}, "versions": [{"version": "v1", "resources": [
                    {"resource": "deployments", "responseKind": {"kind": "Deployment"}, "scope": "Namespaced",
                     "verbs": ["list"]}
                ]}]}
            ]}),
        ),
        _ => status(404, "NotFound", "unexpected"),
    });
    let client = Client::from_kubeconfig(&kubeconfig(server.port, &json!({})), "dev").unwrap();
    let resources = block_on(client.discover()).unwrap();
    assert_eq!(resources.len(), 2);
    assert_eq!(resources[1].api_version(), "apps/v1");
    // No per-group requests and no credentials.
    assert_eq!(server.requests().len(), 2);
    assert!(server.requests()[0].header("authorization").is_none());
}

#[test]
fn refreshes_token_file_after_401() {
    let dir = std::env::temp_dir().join(format!("b9s-kube-it-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let token_file = dir.join("token");
    std::fs::write(&token_file, "old\n").unwrap();
    let path = token_file.clone();
    let server = FakeServer::start(move |request| {
        if request.header("authorization") == Some("Bearer new") {
            (200, json!({"major": "1", "minor": "30"}))
        } else {
            // The credential is rotated while the request is rejected.
            std::fs::write(&path, "new").unwrap();
            status(401, "Unauthorized", "Unauthorized")
        }
    });
    let config = kubeconfig(server.port, &json!({"tokenFile": token_file}));
    let client = Client::from_kubeconfig(&config, "dev").unwrap();
    assert_eq!(block_on(client.version()).unwrap().minor, "30");
    let auth: Vec<_> = server
        .requests()
        .iter()
        .map(|r| r.header("authorization").unwrap_or_default().to_owned())
        .collect();
    assert_eq!(auth, ["Bearer old", "Bearer new"]);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[cfg(unix)]
#[test]
fn exec_plugin_credential_is_cached_and_retried_once() {
    let dir = std::env::temp_dir().join(format!("b9s-kube-exec-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let counter = dir.join("count");
    // Each run prints token-N where N counts invocations.
    let script = format!(
        r#"n=$(($(cat {c} 2>/dev/null || echo 0)+1)); echo $n > {c}; printf '{{"kind":"ExecCredential","apiVersion":"client.authentication.k8s.io/v1beta1","status":{{"token":"token-%s","expirationTimestamp":"2999-01-01T00:00:00Z"}}}}' $n"#,
        c = counter.display()
    );
    let server = FakeServer::start(|request| {
        if request.header("authorization") == Some("Bearer token-1")
            && request.path == "/api/v1/nodes"
        {
            status(401, "Unauthorized", "expired")
        } else {
            (200, json!({"major": "1", "minor": "30", "items": []}))
        }
    });
    let user = json!({"exec": {
        "apiVersion": "client.authentication.k8s.io/v1beta1",
        "command": "sh",
        "args": ["-c", script],
        "provideClusterInfo": true
    }});
    let client = Client::from_kubeconfig(&kubeconfig(server.port, &user), "dev").unwrap();
    block_on(async {
        client.version().await.unwrap();
        client.version().await.unwrap();
        // token-1 is rejected here: refreshed to token-2 and retried.
        client.get_json("/api/v1/nodes").await.unwrap();
        client.version().await.unwrap();
    });
    let auth: Vec<_> = server
        .requests()
        .iter()
        .map(|r| r.header("authorization").unwrap_or_default().to_owned())
        .collect();
    assert_eq!(
        auth,
        [
            "Bearer token-1",
            "Bearer token-1",
            "Bearer token-1",
            "Bearer token-2",
            "Bearer token-2"
        ]
    );
    assert_eq!(std::fs::read_to_string(&counter).unwrap().trim(), "2");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A fake `aws` that fails as the AWS CLI does once the SSO session has expired, until
/// `signed-in` exists; it counts its runs.
#[cfg(unix)]
#[test]
fn expired_sign_in_stops_running_the_plugin_until_invalidated() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = b9s_test_support::TempDir::new();
    let counter = dir.path().join("count");
    let signed_in = dir.path().join("signed-in");
    let plugin = dir.path().join("aws");
    std::fs::write(
        &plugin,
        format!(
            r#"#!/bin/sh
n=$(($(cat {c} 2>/dev/null || echo 0)+1)); echo $n > {c}
if [ ! -e {s} ]; then
  echo "Error when retrieving token from sso: Token has expired and refresh failed" >&2
  exit 255
fi
printf '{{"kind":"ExecCredential","apiVersion":"client.authentication.k8s.io/v1beta1","status":{{"token":"token-%s"}}}}' $n
"#,
            c = counter.display(),
            s = signed_in.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&plugin, std::fs::Permissions::from_mode(0o755)).unwrap();
    let server = FakeServer::start(|_| (200, json!({"major": "1", "minor": "30"})));
    let user = json!({"exec": {
        "apiVersion": "client.authentication.k8s.io/v1beta1",
        "command": plugin.display().to_string(),
        "args": ["eks", "get-token", "--cluster-name", "web"],
        "env": [{"name": "AWS_PROFILE", "value": "shop-dev"}]
    }});
    let client = Client::from_kubeconfig(&kubeconfig(server.port, &user), "dev").unwrap();
    let runs = || std::fs::read_to_string(&counter).unwrap().trim().to_owned();
    block_on(async {
        let error = client.version().await.unwrap_err();
        let sign_in = error.sign_in().expect("sign-in required");
        assert_eq!(sign_in.command_line(), "aws sso login --profile shop-dev");
        assert_eq!(
            sign_in.env,
            vec![("AWS_PROFILE".to_owned(), "shop-dev".to_owned())]
        );
        assert!(
            error
                .to_string()
                .contains("sign in again with `aws sso login --profile shop-dev`"),
            "{error}"
        );
        // Later requests fail at once, without running the plugin again.
        for _ in 0..3 {
            assert!(client.version().await.unwrap_err().sign_in().is_some());
        }
        assert_eq!(runs(), "1");
        assert!(client.needs_sign_in().is_some());

        // Signed in: invalidated, the plugin runs again.
        std::fs::write(&signed_in, "").unwrap();
        client.invalidate_credentials().await;
        assert!(client.needs_sign_in().is_none());
        client.version().await.unwrap();
    });
    assert_eq!(runs(), "2");
    assert!(
        server
            .requests()
            .iter()
            .all(|r| r.header("authorization") == Some("Bearer token-2"))
    );
}

#[test]
fn static_token_401_is_not_retried() {
    let server = FakeServer::start(|_| status(401, "Unauthorized", "Unauthorized"));
    let config = kubeconfig(server.port, &json!({"token": "bad"}));
    let client = Client::from_kubeconfig(&config, "dev").unwrap();
    let err = block_on(client.version()).unwrap_err();
    assert!(matches!(err, Error::Unauthorized(_)), "{err}");
    assert_eq!(server.requests().len(), 1);
}
