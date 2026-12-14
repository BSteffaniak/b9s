//! Credentials: static tokens, token files, basic auth, and exec credential plugins
//! (`aws eks get-token`, `gke-gcloud-auth-plugin`, `kubelogin`, ...).
//!
//! Exec plugins run on the async runtime's blocking pool. Their credential is cached until
//! 30 seconds before `expirationTimestamp` (forever without one); the client calls
//! [`Authenticator::invalidate`] after a 401 and retries once.
//!
//! A plugin whose sign-in expired ([`AuthError::SignInRequired`], see [`crate::sign_in`]) is
//! not run again until [`Authenticator::invalidate`] (after signing in): every request gets
//! the same error at once, so reflectors backing off do not start the plugin each time.

use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use b9s_kube_models::{Timestamp, base64};
use serde::Deserialize;
use serde_json::{Value, json};
use switchy_async::sync::Mutex;

use crate::{
    kubeconfig::{Cluster, ExecConfig, User},
    sign_in::SignInRequired,
    tls::Identity,
};

/// How long before expiry a cached exec credential is renewed.
pub const EXPIRY_MARGIN_SECONDS: i64 = 30;
/// How long a token file's contents are trusted before it is read again.
const TOKEN_FILE_TTL: Duration = Duration::from_secs(60);

/// Why credentials could not be obtained.
#[derive(Debug, thiserror::Error)]
pub enum AuthError {
    /// The exec plugin's command is not installed.
    #[error("exec plugin `{command}` not found in PATH{}", hint.as_deref().map_or_default(|h| format!("\n{h}")))]
    ExecNotFound {
        /// The command.
        command: String,
        /// The kubeconfig's `installHint`.
        hint: Option<String>,
    },
    /// The exec plugin could not be started.
    #[error("running exec plugin `{command}`: {source}")]
    ExecSpawn {
        /// The command.
        command: String,
        /// The cause.
        source: std::io::Error,
    },
    /// The exec plugin exited unsuccessfully.
    #[error("exec plugin `{command}` failed ({status}): {stderr}")]
    ExecFailed {
        /// The command.
        command: String,
        /// The exit status.
        status: String,
        /// Its standard error, trimmed.
        stderr: String,
    },
    /// The exec plugin printed something that is not a usable `ExecCredential`.
    #[error("exec plugin `{command}` returned an invalid credential: {message}")]
    ExecInvalid {
        /// The command.
        command: String,
        /// What was wrong.
        message: String,
    },
    /// The plugin requires an interactive terminal, which b9s cannot lend it.
    #[error("exec plugin `{0}` requires interactiveMode Always; run it once in a terminal first")]
    ExecInteractive(String),
    /// A token file could not be read.
    #[error("reading token file {path}: {source}")]
    TokenFile {
        /// The file.
        path: PathBuf,
        /// The cause.
        source: std::io::Error,
    },
    /// The blocking task running the plugin was lost.
    #[error("exec plugin task failed: {0}")]
    Join(String),
    /// A legacy `auth-provider` is configured; these were removed from client-go.
    #[error("auth-provider `{0}` is not supported; configure an exec plugin instead")]
    UnsupportedAuthProvider(String),
    /// The exec plugin's sign-in expired: run the command, then retry.
    #[error("{}; sign in again with `{}`", .0.message, .0.command_line())]
    SignInRequired(Box<SignInRequired>),
}

/// An `ExecCredential` as printed by a plugin.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecCredential {
    /// `client.authentication.k8s.io/v1` or `v1beta1`.
    #[serde(default)]
    pub api_version: String,
    /// `ExecCredential`.
    #[serde(default)]
    pub kind: String,
    /// The credential.
    #[serde(default)]
    pub status: Option<ExecCredentialStatus>,
}

/// The credential in an [`ExecCredential`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ExecCredentialStatus {
    /// A bearer token.
    pub token: Option<String>,
    /// When the credential expires (RFC 3339).
    pub expiration_timestamp: Option<String>,
    /// A PEM client certificate.
    pub client_certificate_data: Option<String>,
    /// A PEM client key.
    pub client_key_data: Option<String>,
}

impl ExecCredential {
    /// Parse and validate a plugin's output against the configured `apiVersion`.
    ///
    /// # Errors
    ///
    /// * A message if it is not JSON, not an `ExecCredential`, of another `apiVersion`, or
    ///   carries neither a token nor a complete client certificate
    pub fn parse(output: &[u8], expected_api_version: &str) -> Result<Self, String> {
        let cred: Self = serde_json::from_slice(output).map_err(|e| e.to_string())?;
        if cred.kind != "ExecCredential" {
            return Err(format!("kind is `{}`, want ExecCredential", cred.kind));
        }
        if !expected_api_version.is_empty() && cred.api_version != expected_api_version {
            return Err(format!(
                "apiVersion is `{}`, want `{expected_api_version}`",
                cred.api_version
            ));
        }
        let Some(status) = &cred.status else {
            return Err("missing status".to_owned());
        };
        let has_cert = status.client_certificate_data.is_some();
        let has_key = status.client_key_data.is_some();
        if has_cert != has_key {
            return Err("clientCertificateData and clientKeyData must be given together".into());
        }
        if status.token.as_deref().is_none_or(str::is_empty) && !has_cert {
            return Err("status has neither a token nor a client certificate".to_owned());
        }
        if let Some(ts) = &status.expiration_timestamp {
            Timestamp::parse(ts).map_err(|e| e.to_string())?;
        }
        Ok(cred)
    }

    /// The expiry, if any.
    #[must_use]
    pub fn expiration(&self) -> Option<Timestamp> {
        Timestamp::parse(self.status.as_ref()?.expiration_timestamp.as_deref()?).ok()
    }
}

/// What a request authenticates with.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Credentials {
    /// The `Authorization` header value (`Bearer ...` or `Basic ...`).
    pub authorization: Option<String>,
    /// A client certificate from an exec plugin; static ones are part of the TLS config.
    pub identity: Option<Identity>,
}

#[derive(Debug, Clone)]
enum Source {
    None,
    Token(String),
    TokenFile(PathBuf),
    Basic(String),
    Exec {
        config: ExecConfig,
        cluster: Option<Value>,
    },
}

#[derive(Debug)]
struct Cached {
    credentials: Credentials,
    /// For exec credentials: the expiry; for token files: when to read again.
    renew_at: Option<Renew>,
}

#[derive(Debug, Clone, Copy)]
enum Renew {
    At(Timestamp),
    After(Instant),
}

/// Produces [`Credentials`] for a user, caching what is expensive to get.
#[derive(Debug)]
pub struct Authenticator {
    source: Source,
    cache: Mutex<Option<Cached>>,
    /// The plugin's sign-in expired: requests fail with this until [`Self::invalidate`].
    needs_sign_in: std::sync::Mutex<Option<SignInRequired>>,
    /// The sign-in command configured for this context (`[sign_in] command`).
    sign_in_command: std::sync::Mutex<Option<Vec<String>>>,
}

impl Authenticator {
    /// The authenticator for a kubeconfig user talking to `cluster`.
    ///
    /// Precedence follows client-go: exec, then token, then token file, then basic auth.
    ///
    /// # Errors
    ///
    /// * [`AuthError::UnsupportedAuthProvider`] for a legacy auth provider
    /// * [`AuthError::ExecInteractive`] for a plugin that needs a terminal
    pub fn new(user: &User, cluster: &Cluster) -> Result<Self, AuthError> {
        let source = if let Some(exec) = &user.exec {
            if exec.interactive_mode.as_deref() == Some("Always") {
                return Err(AuthError::ExecInteractive(exec.command.clone()));
            }
            Source::Exec {
                config: exec.clone(),
                cluster: exec
                    .provide_cluster_info
                    .then(|| exec_cluster_info(cluster)),
            }
        } else if let Some(token) = user.token.as_ref().filter(|t| !t.is_empty()) {
            Source::Token(token.clone())
        } else if let Some(path) = &user.token_file {
            Source::TokenFile(path.clone())
        } else if let Some(name) = &user.username {
            let pair = format!("{name}:{}", user.password.as_deref().unwrap_or_default());
            Source::Basic(format!("Basic {}", base64::encode(pair)))
        } else if let Some(provider) = &user.auth_provider {
            let name = provider
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            return Err(AuthError::UnsupportedAuthProvider(name.to_owned()));
        } else {
            Source::None
        };
        Ok(Self {
            source,
            cache: Mutex::new(None),
            needs_sign_in: std::sync::Mutex::new(None),
            sign_in_command: std::sync::Mutex::new(None),
        })
    }

    /// Use `command` to sign in when the exec plugin fails (see
    /// [`crate::sign_in::sign_in_command`]); `None`: only the AWS CLI's own.
    pub fn set_sign_in_command(&self, command: Option<Vec<String>>) {
        *lock(&self.sign_in_command) = command;
    }

    /// Signed in again: the next request runs the plugin (a credential still cached is
    /// used until it expires or is rejected).
    pub fn signed_in(&self) {
        *lock(&self.needs_sign_in) = None;
    }

    /// The sign-in the plugin is waiting for, if its sign-in expired.
    #[must_use]
    pub fn needs_sign_in(&self) -> Option<SignInRequired> {
        lock(&self.needs_sign_in).clone()
    }

    /// The exec plugin, when credentials come from one.
    #[must_use]
    pub const fn exec(&self) -> Option<&ExecConfig> {
        match &self.source {
            Source::Exec { config, .. } => Some(config),
            _ => None,
        }
    }

    /// Whether credentials can change, so a 401 is worth a retry after [`Self::invalidate`].
    #[must_use]
    pub const fn is_refreshable(&self) -> bool {
        matches!(self.source, Source::Exec { .. } | Source::TokenFile(_))
    }

    /// Forget the cached credential so the next request fetches a new one (and runs a
    /// plugin whose sign-in had expired again).
    pub async fn invalidate(&self) {
        *self.cache.lock().await = None;
        *lock(&self.needs_sign_in) = None;
    }

    /// The credentials for the next request.
    ///
    /// # Errors
    ///
    /// * [`AuthError`] if a token file cannot be read or an exec plugin fails
    pub async fn credentials(&self) -> Result<Credentials, AuthError> {
        match &self.source {
            Source::None => Ok(Credentials::default()),
            Source::Token(token) => Ok(Credentials {
                authorization: Some(format!("Bearer {token}")),
                identity: None,
            }),
            Source::Basic(header) => Ok(Credentials {
                authorization: Some(header.clone()),
                identity: None,
            }),
            Source::TokenFile(path) => {
                let mut cache = self.cache.lock().await;
                if let Some(cached) = cache.as_ref().filter(|c| is_fresh(c.renew_at)) {
                    return Ok(cached.credentials.clone());
                }
                let token =
                    std::fs::read_to_string(path).map_err(|source| AuthError::TokenFile {
                        path: path.clone(),
                        source,
                    })?;
                let credentials = Credentials {
                    authorization: Some(format!("Bearer {}", token.trim())),
                    identity: None,
                };
                *cache = Some(Cached {
                    credentials: credentials.clone(),
                    renew_at: Some(Renew::After(Instant::now() + TOKEN_FILE_TTL)),
                });
                drop(cache);
                Ok(credentials)
            }
            Source::Exec { config, cluster } => {
                // Held across the plugin run so concurrent requests share one invocation.
                let mut cache = self.cache.lock().await;
                if let Some(cached) = cache.as_ref().filter(|c| is_fresh(c.renew_at)) {
                    return Ok(cached.credentials.clone());
                }
                if let Some(sign_in) = self.needs_sign_in() {
                    return Err(AuthError::SignInRequired(Box::new(sign_in)));
                }
                let config_owned = config.clone();
                let cluster = cluster.clone();
                let ran = switchy_async::task::spawn_blocking(move || {
                    run_exec(&config_owned, cluster.as_ref())
                })
                .await
                .map_err(|e| AuthError::Join(e.to_string()))?;
                let credential = match ran {
                    Ok(credential) => credential,
                    Err(error) => {
                        let configured = lock(&self.sign_in_command).clone();
                        let error = crate::sign_in::classify(config, error, configured.as_deref());
                        if let AuthError::SignInRequired(sign_in) = &error {
                            log::info!(
                                "exec plugin `{}`: signing in again is needed (`{}`)",
                                config.command,
                                sign_in.command_line()
                            );
                            *lock(&self.needs_sign_in) = Some(sign_in.as_ref().clone());
                        }
                        return Err(error);
                    }
                };
                let renew_at = credential.expiration().map(Renew::At);
                let status = credential.status.unwrap_or_default();
                let identity = match (status.client_certificate_data, status.client_key_data) {
                    (Some(cert), Some(key)) => Some(Identity {
                        cert_pem: cert.into_bytes(),
                        key_pem: key.into_bytes(),
                    }),
                    _ => None,
                };
                let credentials = Credentials {
                    authorization: status
                        .token
                        .filter(|t| !t.is_empty())
                        .map(|t| format!("Bearer {t}")),
                    identity,
                };
                log::debug!(
                    "exec plugin `{}` returned a credential{}",
                    config.command,
                    renew_at.map_or_else(String::new, |r| match r {
                        Renew::At(ts) => format!(" expiring {ts}"),
                        Renew::After(_) => String::new(),
                    })
                );
                *cache = Some(Cached {
                    credentials: credentials.clone(),
                    renew_at,
                });
                drop(cache);
                Ok(credentials)
            }
        }
    }
}

fn lock<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn is_fresh(renew: Option<Renew>) -> bool {
    match renew {
        None => true,
        Some(Renew::After(at)) => Instant::now() < at,
        Some(Renew::At(expiry)) => {
            Timestamp::now().unix_seconds() < expiry.unix_seconds() - EXPIRY_MARGIN_SECONDS
        }
    }
}

/// The `spec.cluster` passed to plugins with `provideClusterInfo`.
fn exec_cluster_info(cluster: &Cluster) -> Value {
    let mut info = serde_json::Map::new();
    info.insert("server".into(), json!(cluster.server));
    if let Some(name) = &cluster.tls_server_name {
        info.insert("tls-server-name".into(), json!(name));
    }
    if cluster.insecure_skip_tls_verify {
        info.insert("insecure-skip-tls-verify".into(), json!(true));
    }
    // `certificate-authority-data` is []byte in Go: base64 in JSON.
    let ca = cluster.certificate_authority_data.clone().or_else(|| {
        cluster
            .certificate_authority
            .as_deref()
            .and_then(|path| std::fs::read(path).ok())
            .map(base64::encode)
    });
    if let Some(ca) = ca {
        info.insert("certificate-authority-data".into(), json!(ca));
    }
    if let Some(proxy) = &cluster.proxy_url {
        info.insert("proxy-url".into(), json!(proxy));
    }
    Value::Object(info)
}

/// The `KUBERNETES_EXEC_INFO` environment value.
#[must_use]
pub fn exec_info(api_version: &str, cluster: Option<&Value>) -> Value {
    let mut spec = json!({ "interactive": false });
    if let Some(cluster) = cluster {
        spec["cluster"] = cluster.clone();
    }
    json!({
        "apiVersion": api_version,
        "kind": "ExecCredential",
        "spec": spec,
    })
}

/// Run an exec plugin and parse what it prints. Blocks.
///
/// # Errors
///
/// * [`AuthError`] if the command is missing, fails, or prints an invalid credential
pub fn run_exec(config: &ExecConfig, cluster: Option<&Value>) -> Result<ExecCredential, AuthError> {
    let command = config.command.clone();
    let info = exec_info(&config.api_version, cluster);
    let output = Command::new(&config.command)
        .args(&config.args)
        .envs(config.env.iter().map(|e| (&e.name, &e.value)))
        .env("KUBERNETES_EXEC_INFO", info.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|source| {
            if source.kind() == std::io::ErrorKind::NotFound {
                AuthError::ExecNotFound {
                    command: command.clone(),
                    hint: config.install_hint.clone(),
                }
            } else {
                AuthError::ExecSpawn {
                    command: command.clone(),
                    source,
                }
            }
        })?;
    if !output.status.success() {
        return Err(AuthError::ExecFailed {
            command,
            status: output.status.to_string(),
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        });
    }
    ExecCredential::parse(&output.stdout, &config.api_version)
        .map_err(|message| AuthError::ExecInvalid { command, message })
}

/// Read a kubeconfig file field, or decode its `-data` twin (which wins).
///
/// # Errors
///
/// * [`crate::tls::TlsError`] for an unreadable file or invalid base64
pub fn file_or_data(
    data: Option<&str>,
    file: Option<&Path>,
    field: &'static str,
) -> Result<Option<Vec<u8>>, crate::tls::TlsError> {
    if let Some(data) = data.filter(|d| !d.trim().is_empty()) {
        return base64::decode(data)
            .map(Some)
            .map_err(|source| crate::tls::TlsError::Base64 { field, source });
    }
    file.filter(|f| !f.as_os_str().is_empty())
        .map_or(Ok(None), |path| {
            std::fs::read(path)
                .map(Some)
                .map_err(|source| crate::tls::TlsError::Io {
                    path: path.to_path_buf(),
                    source,
                })
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    const V1BETA1: &str = "client.authentication.k8s.io/v1beta1";

    #[test]
    fn parses_token_credential() {
        let out = br#"{"kind":"ExecCredential","apiVersion":"client.authentication.k8s.io/v1beta1","spec":{},"status":{"expirationTimestamp":"2024-01-02T03:18:05Z","token":"k8s-aws-v1.abc"}}"#;
        let cred = ExecCredential::parse(out, V1BETA1).unwrap();
        assert_eq!(
            cred.status.as_ref().unwrap().token.as_deref(),
            Some("k8s-aws-v1.abc")
        );
        assert_eq!(cred.expiration().unwrap().unix_seconds(), 1_704_165_485);
    }

    #[test]
    fn parses_v1_client_cert_credential() {
        let out = br#"{"kind":"ExecCredential","apiVersion":"client.authentication.k8s.io/v1","status":{"clientCertificateData":"-----BEGIN CERTIFICATE-----\nYQ==\n-----END CERTIFICATE-----","clientKeyData":"-----BEGIN PRIVATE KEY-----\nYQ==\n-----END PRIVATE KEY-----"}}"#;
        let cred = ExecCredential::parse(out, "client.authentication.k8s.io/v1").unwrap();
        assert!(cred.expiration().is_none());
        assert!(cred.status.unwrap().client_key_data.is_some());
    }

    #[test]
    fn rejects_bad_credentials() {
        let cases: [&[u8]; 6] = [
            b"not json",
            br#"{"kind":"Other","apiVersion":"client.authentication.k8s.io/v1beta1","status":{"token":"x"}}"#,
            br#"{"kind":"ExecCredential","apiVersion":"client.authentication.k8s.io/v1","status":{"token":"x"}}"#,
            br#"{"kind":"ExecCredential","apiVersion":"client.authentication.k8s.io/v1beta1"}"#,
            br#"{"kind":"ExecCredential","apiVersion":"client.authentication.k8s.io/v1beta1","status":{"clientCertificateData":"x"}}"#,
            br#"{"kind":"ExecCredential","apiVersion":"client.authentication.k8s.io/v1beta1","status":{"token":"x","expirationTimestamp":"soon"}}"#,
        ];
        for case in cases {
            assert!(
                ExecCredential::parse(case, V1BETA1).is_err(),
                "{}",
                String::from_utf8_lossy(case)
            );
        }
    }

    #[test]
    fn exec_info_includes_cluster() {
        let cluster = Cluster {
            server: "https://dev.example.com".into(),
            certificate_authority_data: Some("Q0E=".into()),
            ..Cluster::default()
        };
        let info = exec_info(V1BETA1, Some(&exec_cluster_info(&cluster)));
        assert_eq!(info["kind"], "ExecCredential");
        assert_eq!(info["spec"]["interactive"], false);
        assert_eq!(info["spec"]["cluster"]["server"], "https://dev.example.com");
        assert_eq!(
            info["spec"]["cluster"]["certificate-authority-data"],
            "Q0E="
        );
        assert!(exec_info(V1BETA1, None)["spec"].get("cluster").is_none());
    }

    #[test]
    fn missing_command_mentions_install_hint() {
        let config = ExecConfig {
            api_version: V1BETA1.into(),
            command: "b9s-definitely-not-installed-plugin".into(),
            install_hint: Some("Install it from example.com".into()),
            ..ExecConfig::default()
        };
        let err = run_exec(&config, None).unwrap_err();
        assert!(matches!(err, AuthError::ExecNotFound { .. }), "{err}");
        assert!(err.to_string().contains("Install it from example.com"));
    }

    #[cfg(unix)]
    #[test]
    fn runs_a_plugin() {
        let config = ExecConfig {
            api_version: V1BETA1.into(),
            command: "sh".into(),
            args: vec![
                "-c".into(),
                r#"test -n "$KUBERNETES_EXEC_INFO" && printf '{"kind":"ExecCredential","apiVersion":"client.authentication.k8s.io/v1beta1","status":{"token":"%s"}}' "$TOKEN""#.into(),
            ],
            env: vec![crate::kubeconfig::ExecEnvVar {
                name: "TOKEN".into(),
                value: "from-env".into(),
            }],
            ..ExecConfig::default()
        };
        let cred = run_exec(&config, None).unwrap();
        assert_eq!(cred.status.unwrap().token.as_deref(), Some("from-env"));

        let failing = ExecConfig {
            api_version: V1BETA1.into(),
            command: "sh".into(),
            args: vec!["-c".into(), "echo nope >&2; exit 3".into()],
            ..ExecConfig::default()
        };
        let err = run_exec(&failing, None).unwrap_err();
        assert!(
            matches!(&err, AuthError::ExecFailed { stderr, .. } if stderr == "nope"),
            "{err}"
        );
    }

    #[test]
    fn precedence_and_refreshability() {
        let cluster = Cluster::default();
        let user = User {
            token: Some("t".into()),
            token_file: Some("/nope".into()),
            ..User::default()
        };
        let auth = Authenticator::new(&user, &cluster).unwrap();
        assert!(!auth.is_refreshable());
        let user = User {
            username: Some("admin".into()),
            password: Some("secret".into()),
            ..User::default()
        };
        assert!(matches!(
            Authenticator::new(&user, &cluster).unwrap().source,
            Source::Basic(ref h) if h == "Basic YWRtaW46c2VjcmV0"
        ));
        let user = User {
            auth_provider: Some(json!({"name": "gcp"})),
            ..User::default()
        };
        assert!(matches!(
            Authenticator::new(&user, &cluster),
            Err(AuthError::UnsupportedAuthProvider(_))
        ));
    }
}
