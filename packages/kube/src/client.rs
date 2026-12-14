//! The API client for one kubeconfig context.

use std::{
    fmt::Write as _,
    sync::{Arc, Mutex},
    time::Duration,
};

use b9s_kube_models::{
    ApiResource, Object, ServerVersion, Table, TableRow, resource::encode_query,
    table::TABLE_ACCEPT,
};
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::{
    Error,
    auth::{Authenticator, file_or_data},
    discovery,
    kubeconfig::{Kubeconfig, ResolvedContext},
    tls::{self, Identity, TlsSettings},
};

/// The `User-Agent` sent with every request.
pub const USER_AGENT: &str = concat!("b9s/", env!("CARGO_PKG_VERSION"));
/// The largest response body read into memory.
pub const MAX_BODY: u64 = 512 * 1024 * 1024;
/// Items per page when listing.
pub const PAGE_SIZE: u32 = 500;
/// The default deadline for one request (connect, send, and the whole body).
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// A Kubernetes API client for one context. Cloning is cheap and shares connections and the
/// credential cache.
///
/// Requests run on the `switchy_async` runtime they are awaited on; exec credential plugins
/// run on its blocking pool.
///
/// # Watch
///
/// The HTTP client is built without a client-wide deadline; unary calls set a per-request
/// one ([`Client::with_timeout`]). [`Client::watch`] sends
/// `?watch=true&allowWatchBookmarks=true&timeoutSeconds=..&resourceVersion=..` with a
/// deadline just past the jittered server-side timeout, then reads
/// `switchy_http::native::Response::chunk` in a loop, splitting on `\n` (one JSON event per
/// line) into [`crate::models::WatchEvent`]s; an `ERROR` event with code 410 maps to
/// [`Error::Gone`]. The same `send_get` path handles credentials and the 401 retry before
/// the stream starts. [`crate::Reflector`] builds list-then-watch on it. Logs
/// ([`Client::logs`]) stream the same way without a deadline when following. Exec, attach
/// and port-forward ([`crate::channel`]) send the WebSocket handshake through the same path
/// and take the connection over with `Response::upgrade`. Writes ([`mod@crate::write`]) send
/// JSON bodies with `dryRun=All` for previews.
#[derive(Debug, Clone)]
pub struct Client {
    inner: Arc<Inner>,
    timeout: Duration,
}

#[derive(Debug)]
struct Inner {
    context: String,
    server: String,
    namespace: String,
    insecure: bool,
    tls: TlsSettings,
    proxy: Option<String>,
    http: switchy_http::native::Client,
    /// An HTTP client for the exec plugin's client certificate, rebuilt when it changes.
    exec_http: Mutex<Option<(Identity, switchy_http::native::Client)>>,
    auth: Authenticator,
}

impl Client {
    /// A client for `context` in `config`.
    ///
    /// # Errors
    ///
    /// * [`Error::Kubeconfig`] if the context, its cluster or its user is missing
    /// * [`Error::Tls`], [`Error::Auth`], [`Error::InvalidServer`], [`Error::InvalidProxy`]
    ///   for unusable settings
    pub fn from_kubeconfig(config: &Kubeconfig, context: &str) -> Result<Self, Error> {
        Self::from_context(config.resolve(Some(context))?)
    }

    /// A client for a resolved context.
    ///
    /// # Errors
    ///
    /// * As [`Self::from_kubeconfig`]
    pub fn from_context(context: ResolvedContext) -> Result<Self, Error> {
        let cluster = &context.cluster;
        let user = &context.user;
        let server = cluster.server.trim().trim_end_matches('/').to_owned();
        if !(server.starts_with("https://") || server.starts_with("http://"))
            || server
                .split_once("://")
                .is_none_or(|(_, rest)| rest.is_empty())
        {
            return Err(Error::InvalidServer(cluster.server.clone()));
        }
        let ca_pem = file_or_data(
            cluster.certificate_authority_data.as_deref(),
            cluster.certificate_authority.as_deref(),
            "certificate-authority-data",
        )?;
        let cert = file_or_data(
            user.client_certificate_data.as_deref(),
            user.client_certificate.as_deref(),
            "client-certificate-data",
        )?;
        let key = file_or_data(
            user.client_key_data.as_deref(),
            user.client_key.as_deref(),
            "client-key-data",
        )?;
        let identity = match (cert, key) {
            (Some(cert_pem), Some(key_pem)) => Some(Identity { cert_pem, key_pem }),
            (None, None) => None,
            _ => return Err(tls::TlsError::IncompleteIdentity.into()),
        };
        let insecure = cluster.insecure_skip_tls_verify;
        if insecure {
            log::warn!(
                "context `{}`: insecure-skip-tls-verify is set; the server certificate is not verified",
                context.name
            );
        }
        let tls = TlsSettings {
            // client-go refuses a CA together with insecure; the CA is simply unused here.
            ca_pem: if insecure { None } else { ca_pem },
            insecure,
            server_name: cluster.tls_server_name.clone().filter(|n| !n.is_empty()),
            identity,
        };
        let proxy = cluster.proxy_url.clone().filter(|p| !p.is_empty());
        let http = build_http(&tls, proxy.as_deref())?;
        let auth = Authenticator::new(user, cluster)?;
        Ok(Self {
            inner: Arc::new(Inner {
                context: context.name,
                server,
                namespace: context.namespace,
                insecure,
                tls,
                proxy,
                http,
                exec_http: Mutex::new(None),
                auth,
            }),
            timeout: DEFAULT_TIMEOUT,
        })
    }

    /// The same client with another per-request deadline; connections and the credential
    /// cache are shared.
    #[must_use]
    pub fn with_timeout(&self, timeout: Duration) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
            timeout,
        }
    }

    /// The context name.
    #[must_use]
    pub fn context(&self) -> &str {
        &self.inner.context
    }

    /// The API server URL.
    #[must_use]
    pub fn server(&self) -> &str {
        &self.inner.server
    }

    /// The context's namespace (`default` when unset).
    #[must_use]
    pub fn default_namespace(&self) -> &str {
        &self.inner.namespace
    }

    /// Use `command` to sign in when the exec plugin fails (`[sign_in] command`); `None`:
    /// only the AWS CLI's own `aws sso login`. See [`crate::sign_in`].
    pub fn set_sign_in_command(&self, command: Option<Vec<String>>) {
        self.inner.auth.set_sign_in_command(command);
    }

    /// The sign-in the exec plugin is waiting for, once its sign-in expired.
    #[must_use]
    pub fn needs_sign_in(&self) -> Option<crate::SignInRequired> {
        self.inner.auth.needs_sign_in()
    }

    /// Signed in again: the exec plugin runs again on the next request that needs a
    /// credential (unlike [`Self::invalidate_credentials`], one still cached is kept).
    pub fn signed_in(&self) {
        self.inner.auth.signed_in();
    }

    /// Forget the cached credentials (after signing in again): the next request runs the
    /// exec plugin again.
    pub async fn invalidate_credentials(&self) {
        self.inner.auth.invalidate().await;
    }

    /// The exec credential plugin this context signs in with, if any.
    #[must_use]
    pub fn exec_config(&self) -> Option<&crate::kubeconfig::ExecConfig> {
        self.inner.auth.exec()
    }

    /// Whether `insecure-skip-tls-verify` is on: the UI should warn.
    #[must_use]
    pub fn insecure(&self) -> bool {
        self.inner.insecure
    }

    fn http_for(&self, identity: Option<&Identity>) -> Result<switchy_http::native::Client, Error> {
        let Some(identity) = identity else {
            return Ok(self.inner.http.clone());
        };
        let mut slot = self
            .inner
            .exec_http
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((cached, http)) = slot.as_ref()
            && cached == identity
        {
            return Ok(http.clone());
        }
        let settings = TlsSettings {
            identity: Some(identity.clone()),
            ..self.inner.tls.clone()
        };
        let http = build_http(&settings, self.inner.proxy.as_deref())?;
        *slot = Some((identity.clone(), http.clone()));
        drop(slot);
        Ok(http)
    }

    /// GET `path` (with query) and return the body. Retries once after a 401 when the
    /// credentials can be refreshed.
    ///
    /// # Errors
    ///
    /// * [`Error::Auth`], [`Error::Transport`], or the error status classified
    pub async fn request(&self, path: &str, accept: &str) -> Result<Vec<u8>, Error> {
        let response = self.send_get(path, accept, Some(self.timeout)).await?;
        let status = response.status();
        let body = response
            .bytes_limited(MAX_BODY)
            .await
            .map_err(|source| Error::Transport {
                path: path.to_owned(),
                source,
            })?;
        log::trace!("GET {path} -> {status} ({} bytes)", body.len());
        Ok(body)
    }

    /// Send a GET and return the response once its head says success; the body is left
    /// to the caller. Retries once after a 401 when the credentials can be refreshed.
    /// `timeout` bounds the whole exchange, body included (`None`: no deadline).
    pub(crate) async fn send_get(
        &self,
        path: &str,
        accept: &str,
        timeout: Option<Duration>,
    ) -> Result<switchy_http::native::Response, Error> {
        self.send(&Call {
            accept,
            timeout,
            ..Call::get(path)
        })
        .await
    }

    /// Send `call` and return the response once its head says success (2xx, or 101 for an
    /// upgrade); the body is left to the caller. Retries once after a 401 when the
    /// credentials can be refreshed (the server did nothing with the rejected request).
    pub(crate) async fn send(
        &self,
        call: &Call<'_>,
    ) -> Result<switchy_http::native::Response, Error> {
        let path = call.path;
        let method = call.method;
        let mut retried = false;
        loop {
            let credentials = self.inner.auth.credentials().await?;
            let http = self.http_for(credentials.identity.as_ref())?;
            let url = format!("{}{path}", self.inner.server);
            let mut request = http.request(method, &url).header("Accept", call.accept);
            if let Some(timeout) = call.timeout {
                request = request.timeout(timeout);
            }
            if let Some(authorization) = &credentials.authorization {
                request = request.header("Authorization", authorization);
            }
            for (name, value) in call.headers {
                request = request.header(name, value);
            }
            if let Some(body) = call.body {
                if let Some(content_type) = call.content_type {
                    request = request.header("Content-Type", content_type);
                }
                request = request.body(body.to_vec());
            }
            let transport = |source| Error::Transport {
                path: path.to_owned(),
                source,
            };
            let response = request.send().await.map_err(transport)?;
            let status = response.status();
            if (200..300).contains(&status) || (call.upgrade && status == 101) {
                return Ok(response);
            }
            let body = response.bytes_limited(MAX_BODY).await.map_err(transport)?;
            log::trace!("{method} {path} -> {status} ({} bytes)", body.len());
            if status == 401 && !retried && self.inner.auth.is_refreshable() {
                log::debug!("{method} {path}: 401; refreshing credentials and retrying");
                self.inner.auth.invalidate().await;
                retried = true;
                continue;
            }
            return Err(Error::from_status(status, path, &body));
        }
    }

    /// Send `call` and decode the response body as JSON.
    pub(crate) async fn send_json(&self, call: &Call<'_>) -> Result<Value, Error> {
        let response = self.send(call).await?;
        let status = response.status();
        let body = response
            .bytes_limited(MAX_BODY)
            .await
            .map_err(|source| Error::Transport {
                path: call.path.to_owned(),
                source,
            })?;
        log::trace!(
            "{} {} -> {status} ({} bytes)",
            call.method,
            call.path,
            body.len()
        );
        if body.trim_ascii().is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_slice(&body).map_err(|e| Error::Decode {
            path: call.path.to_owned(),
            message: e.to_string(),
        })
    }

    /// The per-request deadline of this client.
    pub(crate) const fn timeout(&self) -> Duration {
        self.timeout
    }

    async fn request_json<T: DeserializeOwned>(
        &self,
        path: &str,
        accept: &str,
    ) -> Result<T, Error> {
        let body = self.request(path, accept).await?;
        serde_json::from_slice(&body).map_err(|e| Error::Decode {
            path: path.to_owned(),
            message: e.to_string(),
        })
    }

    /// GET `path` as JSON.
    ///
    /// # Errors
    ///
    /// * As [`Self::request`], or [`Error::Decode`] if the body is not JSON
    pub async fn get_json(&self, path: &str) -> Result<Value, Error> {
        self.request_json(path, "application/json").await
    }

    /// `GET /version`.
    ///
    /// # Errors
    ///
    /// * As [`Self::get_json`]
    pub async fn version(&self) -> Result<ServerVersion, Error> {
        self.request_json("/version", "application/json").await
    }

    /// Every resource the server serves, in each group's preferred version. Uses aggregated
    /// discovery when the server has it, else the per-group documents (fetched concurrently;
    /// a group that fails, such as an unavailable aggregated API, is skipped with a warning).
    ///
    /// # Errors
    ///
    /// * As [`Self::get_json`] for `/api` and `/apis`
    pub async fn discover(&self) -> Result<Vec<ApiResource>, Error> {
        let core: Value = self
            .request_json("/api", discovery::AGGREGATED_ACCEPT)
            .await?;
        let groups: Value = self
            .request_json("/apis", discovery::AGGREGATED_ACCEPT)
            .await?;
        let mut resources = Vec::new();
        let mut group_versions = Vec::new();
        if discovery::is_aggregated(&core) {
            resources.extend(discovery::parse_aggregated(&core));
        } else {
            group_versions.push("v1".to_owned());
        }
        if discovery::is_aggregated(&groups) {
            resources.extend(discovery::parse_aggregated(&groups));
        } else {
            group_versions.extend(discovery::preferred_group_versions(&groups));
        }
        let handles: Vec<_> = group_versions
            .into_iter()
            .map(|gv| {
                let client = self.clone();
                let path = if gv.contains('/') {
                    format!("/apis/{gv}")
                } else {
                    format!("/api/{gv}")
                };
                switchy_async::task::spawn(async move {
                    let result = client.get_json(&path).await;
                    (path, result)
                })
            })
            .collect();
        for handle in handles {
            match handle.await {
                Ok((_, Ok(doc))) => resources.extend(discovery::parse_resource_list(&doc)),
                Ok((path, Err(e))) if path == "/api/v1" => return Err(e),
                Ok((path, Err(e))) => log::warn!("discovery of {path} failed: {e}"),
                Err(e) => log::warn!("discovery task failed: {e}"),
            }
        }
        Ok(resources)
    }

    /// The collection path with list query parameters.
    fn list_path(
        resource: &ApiResource,
        namespace: Option<&str>,
        label_selector: Option<&str>,
        field_selector: Option<&str>,
        continue_token: Option<&str>,
    ) -> String {
        let mut path = resource.collection_path(namespace);
        let _ = write!(path, "?limit={PAGE_SIZE}");
        push_query(
            &mut path,
            &[
                ("labelSelector", label_selector),
                ("fieldSelector", field_selector),
                ("continue", continue_token),
            ],
        );
        path
    }

    /// List objects, across all namespaces when `namespace` is `None` (or the resource is
    /// cluster-scoped), following `continue` tokens. Items get `apiVersion` and `kind`.
    ///
    /// # Errors
    ///
    /// * As [`Self::get_json`]; [`Error::Gone`] if a continue token expires mid-list
    pub async fn list(
        &self,
        resource: &ApiResource,
        namespace: Option<&str>,
        label_selector: Option<&str>,
        field_selector: Option<&str>,
    ) -> Result<Vec<Object>, Error> {
        self.list_with_version(resource, namespace, label_selector, field_selector)
            .await
            .map(|(objects, _)| objects)
    }

    /// As [`Self::list`], with the list's `resourceVersion` (to start a watch from).
    ///
    /// # Errors
    ///
    /// * As [`Self::list`]
    pub async fn list_with_version(
        &self,
        resource: &ApiResource,
        namespace: Option<&str>,
        label_selector: Option<&str>,
        field_selector: Option<&str>,
    ) -> Result<(Vec<Object>, String), Error> {
        self.list_objects(resource, namespace, label_selector, field_selector, false)
            .await
    }

    /// As [`Self::list_with_version`], asking for metadata only
    /// (`PartialObjectMetadataList`): each item keeps `apiVersion`, `kind` (the
    /// resource's) and `metadata`, and nothing else is kept even if the server sends it,
    /// so a Secret's data never reaches memory past the response.
    ///
    /// # Errors
    ///
    /// * As [`Self::list`]
    pub async fn list_metadata_with_version(
        &self,
        resource: &ApiResource,
        namespace: Option<&str>,
        label_selector: Option<&str>,
        field_selector: Option<&str>,
    ) -> Result<(Vec<Object>, String), Error> {
        self.list_objects(resource, namespace, label_selector, field_selector, true)
            .await
    }

    async fn list_objects(
        &self,
        resource: &ApiResource,
        namespace: Option<&str>,
        label_selector: Option<&str>,
        field_selector: Option<&str>,
        metadata_only: bool,
    ) -> Result<(Vec<Object>, String), Error> {
        let api_version = resource.api_version();
        let mut objects = Vec::new();
        let mut token: Option<String> = None;
        loop {
            let path = Self::list_path(
                resource,
                namespace,
                label_selector,
                field_selector,
                token.as_deref(),
            );
            let mut page: Value = if metadata_only {
                self.request_json(&path, crate::watch::METADATA_LIST_ACCEPT)
                    .await?
            } else {
                self.get_json(&path).await?
            };
            let items = match page.get_mut("items").map(Value::take) {
                Some(Value::Array(items)) => items,
                Some(Value::Null) | None => Vec::new(),
                Some(_) => {
                    return Err(Error::Decode {
                        path,
                        message: "items is not an array".to_owned(),
                    });
                }
            };
            objects.extend(items.into_iter().map(|item| {
                let mut object = Object(item);
                if metadata_only {
                    crate::watch::keep_metadata(&mut object, &api_version, &resource.kind);
                } else {
                    object.fill_type(&api_version, &resource.kind);
                }
                object
            }));
            token = continue_token(&page);
            if token.is_none() {
                let version = page
                    .pointer("/metadata/resourceVersion")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                return Ok((objects, version));
            }
        }
    }

    /// List as a server-side Table (the columns kubectl prints), following `continue`
    /// tokens. Rows carry each object's metadata only. Servers that cannot render a Table
    /// (some aggregated APIs) get a Name and Created At table built from the list.
    ///
    /// # Errors
    ///
    /// * As [`Self::list`]
    pub async fn list_table(
        &self,
        resource: &ApiResource,
        namespace: Option<&str>,
        label_selector: Option<&str>,
        field_selector: Option<&str>,
    ) -> Result<Table, Error> {
        self.list_table_inner(resource, namespace, label_selector, field_selector, false)
            .await
    }

    /// As [`Self::list_table`], with each row's whole object (`includeObject=Object`), as
    /// a watch with `as_table` sends them.
    ///
    /// # Errors
    ///
    /// * As [`Self::list`]
    pub async fn list_table_with_objects(
        &self,
        resource: &ApiResource,
        namespace: Option<&str>,
        label_selector: Option<&str>,
        field_selector: Option<&str>,
    ) -> Result<Table, Error> {
        self.list_table_inner(resource, namespace, label_selector, field_selector, true)
            .await
    }

    async fn list_table_inner(
        &self,
        resource: &ApiResource,
        namespace: Option<&str>,
        label_selector: Option<&str>,
        field_selector: Option<&str>,
        include_object: bool,
    ) -> Result<Table, Error> {
        let mut table: Option<Table> = None;
        let mut token: Option<String> = None;
        loop {
            let mut path = Self::list_path(
                resource,
                namespace,
                label_selector,
                field_selector,
                token.as_deref(),
            );
            if include_object {
                path.push_str("&includeObject=Object");
            }
            let page: Value = self.request_json(&path, TABLE_ACCEPT).await?;
            let page = if page.get("kind").and_then(Value::as_str) == Some("Table") {
                serde_json::from_value::<Table>(page).map_err(|e| Error::Decode {
                    path: path.clone(),
                    message: e.to_string(),
                })?
            } else {
                table_from_list(&page, &resource.api_version(), &resource.kind)
            };
            token = page.continue_token().map(str::to_owned);
            match &mut table {
                None => table = Some(page),
                Some(table) => {
                    table.rows.extend(page.rows);
                    table.metadata = page.metadata;
                }
            }
            if token.is_none() {
                return Ok(table.unwrap_or_default());
            }
        }
    }

    /// Get one object.
    ///
    /// # Errors
    ///
    /// * As [`Self::get_json`]; [`Error::NotFound`] if it does not exist
    pub async fn get(
        &self,
        resource: &ApiResource,
        namespace: Option<&str>,
        name: &str,
    ) -> Result<Object, Error> {
        let mut object = Object(
            self.get_json(&resource.object_path(namespace, name))
                .await?,
        );
        object.fill_type(&resource.api_version(), &resource.kind);
        Ok(object)
    }
}

/// One request for [`Client::send`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct Call<'a> {
    pub(crate) method: &'a str,
    /// The path with its query.
    pub(crate) path: &'a str,
    pub(crate) accept: &'a str,
    pub(crate) content_type: Option<&'a str>,
    pub(crate) body: Option<&'a [u8]>,
    pub(crate) headers: &'a [(&'a str, &'a str)],
    /// The deadline for the whole exchange (`None`: none).
    pub(crate) timeout: Option<Duration>,
    /// Whether 101 Switching Protocols is the expected answer.
    pub(crate) upgrade: bool,
}

impl<'a> Call<'a> {
    /// A JSON GET of `path` with the default deadline left to the caller.
    pub(crate) const fn get(path: &'a str) -> Self {
        Self {
            method: "GET",
            path,
            accept: "application/json",
            content_type: None,
            body: None,
            headers: &[],
            timeout: None,
            upgrade: false,
        }
    }
}

fn continue_token(list: &Value) -> Option<String> {
    list.pointer("/metadata/continue")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
        .map(str::to_owned)
}

/// Append `&name=value` for each non-empty value, encoded.
pub(crate) fn push_query(path: &mut String, params: &[(&str, Option<&str>)]) {
    for (name, value) in params {
        if let Some(value) = value.filter(|v| !v.is_empty()) {
            path.push('&');
            path.push_str(name);
            path.push('=');
            path.push_str(&encode_query(value));
        }
    }
}

/// A minimal Table from a plain list, like the API server's default table convertor. Row
/// objects are the whole items, with `apiVersion` and `kind` filled in.
fn table_from_list(list: &Value, api_version: &str, kind: &str) -> Table {
    let rows = list
        .get("items")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|item| {
            let mut object = Object(item.clone());
            object.fill_type(api_version, kind);
            TableRow::fallback(object)
        })
        .collect();
    Table {
        column_definitions: Table::fallback_columns(),
        rows,
        metadata: list.get("metadata").cloned().unwrap_or(Value::Null),
    }
}

fn build_http(
    tls: &TlsSettings,
    proxy: Option<&str>,
) -> Result<switchy_http::native::Client, Error> {
    let config = tls::client_config(tls)?;
    let mut builder = switchy_http::native::Client::builder()
        .user_agent(USER_AGENT)
        .connect_timeout(CONNECT_TIMEOUT)
        .tls_config(Arc::new(config));
    if let Some(proxy) = proxy {
        builder = builder
            .proxy(proxy)
            .map_err(|_| Error::InvalidProxy(proxy.to_owned()))?;
    }
    builder.build().map_err(|source| Error::Transport {
        path: String::new(),
        source,
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn list_paths() {
        let pods = ApiResource {
            version: "v1".into(),
            kind: "Pod".into(),
            plural: "pods".into(),
            namespaced: true,
            ..ApiResource::default()
        };
        assert_eq!(
            Client::list_path(&pods, None, Some("app=web"), Some(""), None),
            "/api/v1/pods?limit=500&labelSelector=app%3Dweb"
        );
        assert_eq!(
            Client::list_path(
                &pods,
                Some("dev"),
                None,
                Some("status.phase=Running"),
                Some("tok/en")
            ),
            "/api/v1/namespaces/dev/pods?limit=500&fieldSelector=status.phase%3DRunning&continue=tok%2Fen"
        );
    }

    #[test]
    fn fallback_table() {
        let table = table_from_list(
            &json!({
                "metadata": {"continue": "next"},
                "items": [{"metadata": {"name": "a", "namespace": "x", "creationTimestamp": "2024-01-02T03:04:05Z"}}]
            }),
            "v1",
            "Pod",
        );
        assert_eq!(table.column_definitions[0].name, "Name");
        assert_eq!(table.rows[0].cell_text(0), "a");
        assert_eq!(table.rows[0].namespace(), Some("x"));
        assert_eq!(table.continue_token(), Some("next"));
    }
}
