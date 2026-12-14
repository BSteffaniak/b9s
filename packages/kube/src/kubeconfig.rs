//! Kubeconfig loading and merging, as kubectl does it.
//!
//! * `$KUBECONFIG` is a list of files (`:`-separated, `;` on Windows). Files that do not
//!   exist are skipped. For clusters, users and contexts the first file to define a name
//!   wins; `current-context` comes from the first file that sets one.
//! * Without `$KUBECONFIG`, `~/.kube/config` is read.
//! * Relative file paths (`certificate-authority`, `client-certificate`, `client-key`,
//!   `tokenFile`, and an exec `command` containing a path separator) resolve against the
//!   directory of the file that defines them.
//!
//! Files are YAML (JSON is YAML too) and parsed with `b9s_yaml`.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Deserializer};
use serde_json::Value;

/// Why a kubeconfig could not be loaded or a context resolved.
#[derive(Debug, thiserror::Error)]
pub enum KubeconfigError {
    /// A file could not be read.
    #[error("reading kubeconfig {path}: {source}")]
    Io {
        /// The file.
        path: PathBuf,
        /// The cause.
        source: std::io::Error,
    },
    /// A file is not valid YAML or not a kubeconfig.
    #[error("parsing kubeconfig {path}: {message}")]
    Parse {
        /// The file (or `<inline>`).
        path: PathBuf,
        /// What was wrong.
        message: String,
    },
    /// No kubeconfig file exists (neither `$KUBECONFIG` nor `~/.kube/config`).
    #[error("no kubeconfig found (looked in {0})")]
    NotFound(String),
    /// The named context is not defined.
    #[error("context `{0}` not found in kubeconfig")]
    ContextNotFound(String),
    /// No context was named and the kubeconfig has no `current-context`.
    #[error("no context given and kubeconfig has no current-context")]
    NoCurrentContext,
    /// The context names a cluster that is not defined.
    #[error("context `{context}` refers to unknown cluster `{cluster}`")]
    ClusterNotFound {
        /// The context.
        context: String,
        /// The missing cluster.
        cluster: String,
    },
    /// The context names a user that is not defined.
    #[error("context `{context}` refers to unknown user `{user}`")]
    UserNotFound {
        /// The context.
        context: String,
        /// The missing user.
        user: String,
    },
}

/// A merged kubeconfig.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Kubeconfig {
    /// Clusters by name.
    pub clusters: BTreeMap<String, Cluster>,
    /// Users (`AuthInfo`s) by name.
    pub users: BTreeMap<String, User>,
    /// Contexts by name.
    pub contexts: BTreeMap<String, Context>,
    /// The `current-context`, if any file set one.
    pub current_context: Option<String>,
    /// The files merged, in order.
    pub files: Vec<PathBuf>,
}

/// A cluster entry.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case", default)]
pub struct Cluster {
    /// The API server URL (`https://example.com:6443`).
    pub server: String,
    /// A PEM CA bundle file.
    pub certificate_authority: Option<PathBuf>,
    /// A base64 PEM CA bundle; takes precedence over the file.
    pub certificate_authority_data: Option<String>,
    /// Skip server certificate verification.
    #[serde(deserialize_with = "lenient_bool")]
    pub insecure_skip_tls_verify: bool,
    /// The name to verify the server certificate against instead of the URL host.
    pub tls_server_name: Option<String>,
    /// An HTTP proxy for this cluster.
    pub proxy_url: Option<String>,
}

/// A user (`AuthInfo`) entry.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case", default)]
pub struct User {
    /// A bearer token.
    pub token: Option<String>,
    /// A file holding a bearer token, re-read when it changes.
    #[serde(rename = "tokenFile")]
    pub token_file: Option<PathBuf>,
    /// A PEM client certificate file.
    pub client_certificate: Option<PathBuf>,
    /// A base64 PEM client certificate.
    pub client_certificate_data: Option<String>,
    /// A PEM client key file.
    pub client_key: Option<PathBuf>,
    /// A base64 PEM client key.
    pub client_key_data: Option<String>,
    /// A credential plugin.
    pub exec: Option<ExecConfig>,
    /// Basic-auth user name.
    pub username: Option<String>,
    /// Basic-auth password.
    pub password: Option<String>,
    /// A legacy auth provider (`gcp`, `oidc`, `azure`); not supported, kept to say so.
    pub auth_provider: Option<Value>,
}

/// An exec credential plugin (`users[].user.exec`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ExecConfig {
    /// The `ExecCredential` API version the plugin speaks.
    pub api_version: String,
    /// The program; looked up in `PATH` unless it contains a path separator.
    pub command: String,
    /// Arguments.
    #[serde(deserialize_with = "null_default")]
    pub args: Vec<String>,
    /// Extra environment variables.
    #[serde(deserialize_with = "null_default")]
    pub env: Vec<ExecEnvVar>,
    /// Shown when the command cannot be found.
    pub install_hint: Option<String>,
    /// Pass the cluster in `KUBERNETES_EXEC_INFO`.
    #[serde(deserialize_with = "lenient_bool")]
    pub provide_cluster_info: bool,
    /// `Never`, `IfAvailable` or `Always`.
    pub interactive_mode: Option<String>,
}

/// An environment variable for an exec plugin.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct ExecEnvVar {
    /// The name.
    pub name: String,
    /// The value.
    pub value: String,
}

/// A context entry.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Context {
    /// The cluster name.
    pub cluster: String,
    /// The user name.
    pub user: String,
    /// The default namespace.
    pub namespace: Option<String>,
}

/// A context with its cluster and user looked up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedContext {
    /// The context name.
    pub name: String,
    /// The cluster name.
    pub cluster_name: String,
    /// The cluster.
    pub cluster: Cluster,
    /// The user name.
    pub user_name: String,
    /// The user (default when the context names none).
    pub user: User,
    /// The namespace, `default` when unset.
    pub namespace: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "kebab-case", default)]
struct RawFile {
    #[serde(deserialize_with = "null_default")]
    clusters: Vec<Named<Cluster>>,
    #[serde(deserialize_with = "null_default")]
    users: Vec<NamedUser>,
    #[serde(deserialize_with = "null_default")]
    contexts: Vec<Named<Context>>,
    current_context: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(bound = "T: Deserialize<'de> + Default")]
struct Named<T> {
    name: String,
    #[serde(alias = "cluster", alias = "context", default)]
    #[serde(deserialize_with = "null_default")]
    cluster_or_context: T,
}

#[derive(Debug, Deserialize)]
struct NamedUser {
    name: String,
    #[serde(default, deserialize_with = "null_default")]
    user: User,
}

fn null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

/// A bool that may also be written as the string `"true"`.
fn lenient_bool<'de, D: Deserializer<'de>>(deserializer: D) -> Result<bool, D::Error> {
    Ok(match Option::<Value>::deserialize(deserializer)? {
        Some(Value::Bool(b)) => b,
        Some(Value::String(s)) => s.eq_ignore_ascii_case("true"),
        _ => false,
    })
}

impl Kubeconfig {
    /// Load from `$KUBECONFIG`, else `~/.kube/config`.
    ///
    /// # Errors
    ///
    /// * [`KubeconfigError::NotFound`] if no file exists
    /// * [`KubeconfigError::Io`] / [`KubeconfigError::Parse`] for an unreadable file
    pub fn load() -> Result<Self, KubeconfigError> {
        let paths = default_paths();
        if paths.is_empty() {
            return Err(KubeconfigError::NotFound(
                "$KUBECONFIG and ~/.kube/config (HOME is not set)".to_owned(),
            ));
        }
        Self::from_paths(&paths)
    }

    /// Load and merge `paths` in order, skipping files that do not exist.
    ///
    /// # Errors
    ///
    /// * [`KubeconfigError::NotFound`] if none of them exists
    /// * [`KubeconfigError::Io`] / [`KubeconfigError::Parse`] for an unreadable file
    pub fn from_paths(paths: &[PathBuf]) -> Result<Self, KubeconfigError> {
        let mut config = Self::default();
        for path in paths {
            let text = match std::fs::read_to_string(path) {
                Ok(text) => text,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    log::debug!("kubeconfig {} does not exist; skipping", path.display());
                    continue;
                }
                Err(source) => {
                    return Err(KubeconfigError::Io {
                        path: path.clone(),
                        source,
                    });
                }
            };
            let dir = path.parent().unwrap_or_else(|| Path::new("."));
            config.merge_text(&text, path, Some(dir))?;
            config.files.push(path.clone());
        }
        if config.files.is_empty() {
            let looked = paths
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", ");
            return Err(KubeconfigError::NotFound(looked));
        }
        Ok(config)
    }

    /// Parse one kubeconfig document. Relative paths resolve against `dir` when given.
    ///
    /// # Errors
    ///
    /// * [`KubeconfigError::Parse`] if it is not a kubeconfig
    pub fn from_yaml(text: &str, dir: Option<&Path>) -> Result<Self, KubeconfigError> {
        let mut config = Self::default();
        config.merge_text(text, Path::new("<inline>"), dir)?;
        Ok(config)
    }

    /// Merge a parsed document into `self` under kubectl's rules: existing names win.
    ///
    /// # Errors
    ///
    /// * [`KubeconfigError::Parse`] if it is not a kubeconfig
    pub fn merge_value(
        &mut self,
        value: Value,
        source: &Path,
        dir: Option<&Path>,
    ) -> Result<(), KubeconfigError> {
        let raw: RawFile = match value {
            // An empty file is an empty config.
            Value::Null => RawFile::default(),
            value => serde_json::from_value(value).map_err(|e| KubeconfigError::Parse {
                path: source.to_path_buf(),
                message: e.to_string(),
            })?,
        };
        for Named {
            name,
            cluster_or_context: mut cluster,
        } in raw.clusters
        {
            if let Some(dir) = dir {
                resolve(&mut cluster.certificate_authority, dir);
            }
            self.clusters.entry(name).or_insert(cluster);
        }
        for NamedUser { name, mut user } in raw.users {
            if let Some(dir) = dir {
                resolve(&mut user.client_certificate, dir);
                resolve(&mut user.client_key, dir);
                resolve(&mut user.token_file, dir);
                if let Some(exec) = &mut user.exec
                    && exec.command.contains(['/', std::path::MAIN_SEPARATOR])
                    && Path::new(&exec.command).is_relative()
                {
                    exec.command = dir.join(&exec.command).display().to_string();
                }
            }
            self.users.entry(name).or_insert(user);
        }
        for Named {
            name,
            cluster_or_context: context,
        } in raw.contexts
        {
            self.contexts.entry(name).or_insert(context);
        }
        if self.current_context.is_none() {
            self.current_context = raw.current_context.filter(|c| !c.is_empty());
        }
        Ok(())
    }

    fn merge_text(
        &mut self,
        text: &str,
        source: &Path,
        dir: Option<&Path>,
    ) -> Result<(), KubeconfigError> {
        let value = b9s_yaml::from_str(text).map_err(|e| KubeconfigError::Parse {
            path: source.to_path_buf(),
            message: e.to_string(),
        })?;
        self.merge_value(value, source, dir)
    }

    /// Context names, sorted.
    #[must_use]
    pub fn context_names(&self) -> Vec<&str> {
        self.contexts.keys().map(String::as_str).collect()
    }

    /// Look up a context (or the current one) with its cluster and user.
    ///
    /// # Errors
    ///
    /// * [`KubeconfigError::ContextNotFound`], [`KubeconfigError::NoCurrentContext`],
    ///   [`KubeconfigError::ClusterNotFound`] or [`KubeconfigError::UserNotFound`]
    pub fn resolve(&self, context: Option<&str>) -> Result<ResolvedContext, KubeconfigError> {
        self.resolve_with(context, &overrides())
    }

    /// [`Self::resolve`] with `overrides`' cluster and user in place of the
    /// context's (kubectl's `--cluster` and `--user`).
    ///
    /// # Errors
    ///
    /// * As [`Self::resolve`]; an overriding cluster or user that is not in
    ///   the kubeconfig is [`KubeconfigError::ClusterNotFound`] or
    ///   [`KubeconfigError::UserNotFound`]
    pub fn resolve_with(
        &self,
        context: Option<&str>,
        overrides: &Overrides,
    ) -> Result<ResolvedContext, KubeconfigError> {
        let mut resolved = self.resolve_plain(context)?;
        if let Some(cluster) = overrides.cluster.as_deref().filter(|c| !c.is_empty()) {
            resolved.cluster = self.clusters.get(cluster).cloned().ok_or_else(|| {
                KubeconfigError::ClusterNotFound {
                    context: format!("{} (--cluster)", resolved.name),
                    cluster: cluster.to_owned(),
                }
            })?;
            cluster.clone_into(&mut resolved.cluster_name);
        }
        if let Some(user) = overrides.user.as_deref().filter(|u| !u.is_empty()) {
            resolved.user =
                self.users
                    .get(user)
                    .cloned()
                    .ok_or_else(|| KubeconfigError::UserNotFound {
                        context: format!("{} (--user)", resolved.name),
                        user: user.to_owned(),
                    })?;
            user.clone_into(&mut resolved.user_name);
        }
        Ok(resolved)
    }

    fn resolve_plain(&self, context: Option<&str>) -> Result<ResolvedContext, KubeconfigError> {
        let name = context
            .or(self.current_context.as_deref())
            .ok_or(KubeconfigError::NoCurrentContext)?;
        let ctx = self
            .contexts
            .get(name)
            .ok_or_else(|| KubeconfigError::ContextNotFound(name.to_owned()))?;
        let cluster = self.clusters.get(&ctx.cluster).cloned().ok_or_else(|| {
            KubeconfigError::ClusterNotFound {
                context: name.to_owned(),
                cluster: ctx.cluster.clone(),
            }
        })?;
        let user = if ctx.user.is_empty() {
            User::default()
        } else {
            self.users
                .get(&ctx.user)
                .cloned()
                .ok_or_else(|| KubeconfigError::UserNotFound {
                    context: name.to_owned(),
                    user: ctx.user.clone(),
                })?
        };
        Ok(ResolvedContext {
            name: name.to_owned(),
            cluster_name: ctx.cluster.clone(),
            cluster,
            user_name: ctx.user.clone(),
            user,
            namespace: ctx
                .namespace
                .clone()
                .filter(|ns| !ns.is_empty())
                .unwrap_or_else(|| "default".to_owned()),
        })
    }
}

fn resolve(path: &mut Option<PathBuf>, dir: &Path) {
    if let Some(p) = path
        && !p.as_os_str().is_empty()
        && p.is_relative()
    {
        *p = dir.join(&*p);
    }
}

/// What the command line overrides, as kubectl's flags do: `--kubeconfig`
/// (in place of `$KUBECONFIG`), `--cluster` and `--user` (in place of the
/// context's).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Overrides {
    /// The kubeconfig file (`--kubeconfig`).
    pub kubeconfig: Option<PathBuf>,
    /// The cluster (`--cluster`).
    pub cluster: Option<String>,
    /// The user (`--user`).
    pub user: Option<String>,
}

impl Overrides {
    /// Whether nothing is overridden.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}

static OVERRIDES: std::sync::OnceLock<Overrides> = std::sync::OnceLock::new();

/// Set this process's overrides (the command line's, once, before
/// anything loads the kubeconfig; later calls are ignored).
pub fn set_overrides(overrides: Overrides) {
    let _ = OVERRIDES.set(overrides);
}

/// This process's overrides (none unless [`set_overrides`] was called).
#[must_use]
pub fn overrides() -> Overrides {
    OVERRIDES.get().cloned().unwrap_or_default()
}

/// The files `Kubeconfig::load` reads: `--kubeconfig`, else `$KUBECONFIG`'s
/// entries, else `~/.kube/config`.
#[must_use]
pub fn default_paths() -> Vec<PathBuf> {
    paths_with(&overrides())
}

/// [`default_paths`] with `overrides`.
#[must_use]
pub fn paths_with(overrides: &Overrides) -> Vec<PathBuf> {
    if let Some(path) = overrides
        .kubeconfig
        .as_ref()
        .filter(|p| !p.as_os_str().is_empty())
    {
        return vec![path.clone()];
    }
    if let Some(list) = std::env::var_os("KUBECONFIG")
        && !list.is_empty()
    {
        return std::env::split_paths(&list)
            .filter(|p| !p.as_os_str().is_empty())
            .collect();
    }
    home_dir().map_or_default(|home| vec![home.join(".kube").join("config")])
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn first() -> Value {
        json!({
            "apiVersion": "v1",
            "kind": "Config",
            "current-context": "dev",
            "clusters": [
                {"name": "dev", "cluster": {
                    "server": "https://dev.example.com",
                    "certificate-authority": "certs/ca.pem",
                    "tls-server-name": "api.example.com"
                }},
                {"name": "shared", "cluster": {"server": "https://first.example.com"}}
            ],
            "users": [
                {"name": "dev-user", "user": {
                    "client-certificate": "certs/client.pem",
                    "client-key": "/abs/key.pem",
                    "tokenFile": "token",
                    "exec": {
                        "apiVersion": "client.authentication.k8s.io/v1beta1",
                        "command": "./bin/get-token",
                        "args": ["--cluster", "dev"],
                        "env": [{"name": "AWS_PROFILE", "value": "dev"}],
                        "installHint": "install get-token",
                        "provideClusterInfo": true,
                        "interactiveMode": "Never"
                    }
                }}
            ],
            "contexts": [
                {"name": "dev", "context": {"cluster": "dev", "user": "dev-user", "namespace": "apps"}}
            ]
        })
    }

    fn second() -> Value {
        json!({
            "current-context": "other",
            "clusters": [
                {"name": "shared", "cluster": {"server": "https://second.example.com", "insecure-skip-tls-verify": true}},
                {"name": "other", "cluster": {"server": "http://127.0.0.1:8080"}}
            ],
            "users": [{"name": "other-user", "user": {"token": "abc", "exec": {"command": "aws", "args": null}}}],
            "contexts": [
                {"name": "dev", "context": {"cluster": "other", "user": "other-user"}},
                {"name": "other", "context": {"cluster": "shared", "user": "other-user"}}
            ]
        })
    }

    #[test]
    fn merge_first_wins() {
        let mut config = Kubeconfig::default();
        config
            .merge_value(first(), Path::new("a"), Some(Path::new("/home/me/.kube")))
            .unwrap();
        config
            .merge_value(second(), Path::new("b"), Some(Path::new("/etc/kube")))
            .unwrap();
        assert_eq!(config.current_context.as_deref(), Some("dev"));
        assert_eq!(config.context_names(), ["dev", "other"]);
        assert_eq!(config.contexts["dev"].cluster, "dev");
        assert_eq!(
            config.clusters["shared"].server,
            "https://first.example.com"
        );
        assert!(!config.clusters["shared"].insecure_skip_tls_verify);
        assert_eq!(config.clusters["other"].server, "http://127.0.0.1:8080");
        assert_eq!(config.users.len(), 2);
        assert_eq!(
            config.users["other-user"].exec.as_ref().unwrap().args,
            Vec::<String>::new()
        );
    }

    #[test]
    fn current_context_from_first_file_that_sets_it() {
        let mut config = Kubeconfig::default();
        config
            .merge_value(json!({"clusters": []}), Path::new("a"), None)
            .unwrap();
        config.merge_value(second(), Path::new("b"), None).unwrap();
        config.merge_value(first(), Path::new("c"), None).unwrap();
        assert_eq!(config.current_context.as_deref(), Some("other"));
    }

    #[test]
    fn relative_paths_resolve_against_file_dir() {
        let mut config = Kubeconfig::default();
        let dir = Path::new("/home/me/.kube");
        config
            .merge_value(first(), Path::new("a"), Some(dir))
            .unwrap();
        let cluster = &config.clusters["dev"];
        assert_eq!(
            cluster.certificate_authority.as_deref(),
            Some(dir.join("certs/ca.pem").as_path())
        );
        assert_eq!(cluster.tls_server_name.as_deref(), Some("api.example.com"));
        let user = &config.users["dev-user"];
        assert_eq!(
            user.client_certificate.as_deref(),
            Some(dir.join("certs/client.pem").as_path())
        );
        assert_eq!(user.client_key.as_deref(), Some(Path::new("/abs/key.pem")));
        assert_eq!(
            user.token_file.as_deref(),
            Some(dir.join("token").as_path())
        );
        let exec = user.exec.as_ref().unwrap();
        assert_eq!(
            Path::new(&exec.command),
            dir.join("./bin/get-token").as_path()
        );
        assert_eq!(exec.args, ["--cluster", "dev"]);
        assert_eq!(exec.env[0].name, "AWS_PROFILE");
        assert_eq!(exec.install_hint.as_deref(), Some("install get-token"));
        assert!(exec.provide_cluster_info);
        assert_eq!(exec.interactive_mode.as_deref(), Some("Never"));

        // A bare command is looked up in PATH, not resolved.
        let mut config = Kubeconfig::default();
        config
            .merge_value(second(), Path::new("b"), Some(dir))
            .unwrap();
        assert_eq!(
            config.users["other-user"].exec.as_ref().unwrap().command,
            "aws"
        );
    }

    #[test]
    fn resolve_context() {
        let mut config = Kubeconfig::default();
        config.merge_value(first(), Path::new("a"), None).unwrap();
        config.merge_value(second(), Path::new("b"), None).unwrap();
        let dev = config.resolve(None).unwrap();
        assert_eq!(dev.name, "dev");
        assert_eq!(dev.namespace, "apps");
        assert_eq!(dev.cluster.server, "https://dev.example.com");
        let other = config.resolve(Some("other")).unwrap();
        assert_eq!(other.namespace, "default");
        assert_eq!(other.user.token.as_deref(), Some("abc"));
        assert!(matches!(
            config.resolve(Some("nope")),
            Err(KubeconfigError::ContextNotFound(_))
        ));
        config.contexts.get_mut("other").unwrap().user = "ghost".into();
        assert!(matches!(
            config.resolve(Some("other")),
            Err(KubeconfigError::UserNotFound { .. })
        ));
    }

    #[test]
    fn empty_and_null_sections() {
        let mut config = Kubeconfig::default();
        config
            .merge_value(
                json!({"clusters": null, "users": null, "contexts": null, "current-context": ""}),
                Path::new("a"),
                None,
            )
            .unwrap();
        config
            .merge_value(Value::Null, Path::new("b"), None)
            .unwrap();
        assert!(config.contexts.is_empty());
        assert!(config.current_context.is_none());
        assert!(matches!(
            config.merge_value(json!({"clusters": "x"}), Path::new("c"), None),
            Err(KubeconfigError::Parse { .. })
        ));
    }

    #[test]
    fn loads_files_from_disk() {
        let dir = std::env::temp_dir().join(format!("b9s-kube-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let a = dir.join("a.json");
        let b = dir.join("b.json");
        std::fs::write(&a, first().to_string()).unwrap();
        std::fs::write(&b, second().to_string()).unwrap();
        let config = Kubeconfig::from_paths(&[a.clone(), dir.join("missing"), b.clone()]).unwrap();
        assert_eq!(config.files, [a, b]);
        assert_eq!(
            config.clusters["dev"].certificate_authority.as_deref(),
            Some(dir.join("certs/ca.pem").as_path())
        );
        assert!(matches!(
            Kubeconfig::from_paths(&[dir.join("missing")]),
            Err(KubeconfigError::NotFound(_))
        ));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn parses_yaml_text() {
        let text = "\
apiVersion: v1
kind: Config
current-context: dev
clusters:
- name: dev
  cluster:
    server: https://dev.example.com
    insecure-skip-tls-verify: true
users:
- name: dev
  user:
    exec:
      apiVersion: client.authentication.k8s.io/v1beta1
      command: aws
      args:
      - eks
      - get-token
      - --cluster-name
      - dev
      env:
      - name: AWS_PROFILE
        value: dev
contexts:
- name: dev
  context:
    cluster: dev
    user: dev
";
        let config = Kubeconfig::from_yaml(text, None).unwrap();
        let dev = config.resolve(None).unwrap();
        assert!(dev.cluster.insecure_skip_tls_verify);
        let exec = dev.user.exec.unwrap();
        assert_eq!(exec.args, ["eks", "get-token", "--cluster-name", "dev"]);
        assert_eq!(exec.env[0].value, "dev");
    }

    #[test]
    fn overrides_replace_the_file_cluster_and_user() {
        let config = Kubeconfig::from_yaml(
            "apiVersion: v1
kind: Config
current-context: dev
clusters:
- name: dev
  cluster: {server: https://dev.example.com}
- name: staging
  cluster: {server: https://staging.example.com}
users:
- name: dev
  user: {token: a}
- name: admin
  user: {token: b}
contexts:
- name: dev
  context: {cluster: dev, user: dev}
",
            None,
        )
        .unwrap();
        let none = config.resolve_with(None, &Overrides::default()).unwrap();
        assert_eq!(none.cluster.server, "https://dev.example.com");
        let both = config
            .resolve_with(
                Some("dev"),
                &Overrides {
                    cluster: Some("staging".to_owned()),
                    user: Some("admin".to_owned()),
                    ..Overrides::default()
                },
            )
            .unwrap();
        assert_eq!(both.cluster_name, "staging");
        assert_eq!(both.cluster.server, "https://staging.example.com");
        assert_eq!(both.user_name, "admin");
        assert_eq!(both.user.token.as_deref(), Some("b"));
        assert!(matches!(
            config.resolve_with(
                None,
                &Overrides {
                    cluster: Some("nope".to_owned()),
                    ..Overrides::default()
                }
            ),
            Err(KubeconfigError::ClusterNotFound { .. })
        ));
        assert!(matches!(
            config.resolve_with(
                None,
                &Overrides {
                    user: Some("nope".to_owned()),
                    ..Overrides::default()
                }
            ),
            Err(KubeconfigError::UserNotFound { .. })
        ));
        let path = PathBuf::from("/tmp/other-kubeconfig");
        assert_eq!(
            paths_with(&Overrides {
                kubeconfig: Some(path.clone()),
                ..Overrides::default()
            }),
            [path]
        );
    }
}
