//! The connection to one kubeconfig context: its client, server version,
//! discovered kinds, and how reachable it is.
//!
//! Connecting is a runtime command ([`connect`]): it loads the kubeconfig,
//! builds the client, asks for `/version` and runs discovery, then reports
//! with [`Msg::Connected`]. Every connection has a generation; anything that
//! arrives for an older one (after a context switch or a retry) is dropped.

use b9s_kube::models::ApiResource;
use b9s_kube::{Client, Kubeconfig};

use crate::msg::Msg;

/// How reachable the cluster is.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Reach {
    /// No context to connect to.
    #[default]
    Idle,
    /// Connecting (version and discovery in flight).
    Connecting,
    /// Connected.
    Live,
    /// Connecting failed.
    Error(ConnectError),
}

/// Why connecting failed, and what might fix it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ConnectError {
    /// What went wrong.
    pub message: String,
    /// What to try (empty when there is nothing specific).
    pub hint: String,
}

/// What a successful connection found.
#[derive(Debug, Clone)]
pub struct Connected {
    /// The client.
    pub client: Client,
    /// The server's version (`v1.30.4`).
    pub version: String,
    /// Every kind discovery found.
    pub resources: Vec<ApiResource>,
}

/// The cluster as the app knows it.
#[derive(Debug, Clone, Default)]
pub struct Cluster {
    /// Bumped on every connect; results for older ones are dropped.
    pub generation: u64,
    /// Reachability.
    pub reach: Reach,
    /// The client (once connected).
    pub client: Option<Client>,
    /// The server's version.
    pub version: Option<String>,
    /// Discovered kinds.
    pub resources: Vec<ApiResource>,
    /// Every context in the kubeconfig (for the context picker).
    pub contexts: Vec<String>,
}

impl Cluster {
    /// Whether the client is usable.
    #[must_use]
    pub const fn live(&self) -> bool {
        matches!(self.reach, Reach::Live)
    }

    /// Whether the connection skips TLS verification.
    #[must_use]
    pub fn insecure(&self) -> bool {
        self.client.as_ref().is_some_and(Client::insecure)
    }

    /// The kind `name` means (plural, singular, kind, short name, alias).
    #[must_use]
    pub fn find(
        &self,
        name: &str,
        aliases: &std::collections::BTreeMap<String, String>,
    ) -> Option<&ApiResource> {
        b9s_kube::discovery::find(&self.resources, name, aliases)
    }
}

/// Connect to `context`: kubeconfig, client, version, discovery.
pub async fn connect(context: String, generation: u64) -> Msg {
    let loaded = switchy_async::task::spawn_blocking(Kubeconfig::load).await;
    let config = match loaded {
        Ok(Ok(config)) => config,
        Ok(Err(e)) => {
            return Msg::Connected {
                generation,
                contexts: Vec::new(),
                result: Err(ConnectError {
                    message: format!("kubeconfig: {e}"),
                    hint: "Set $KUBECONFIG or create ~/.kube/config".to_owned(),
                }),
            };
        }
        Err(e) => {
            return Msg::Connected {
                generation,
                contexts: Vec::new(),
                result: Err(ConnectError {
                    message: e.to_string(),
                    hint: String::new(),
                }),
            };
        }
    };
    let contexts = config
        .context_names()
        .into_iter()
        .map(str::to_owned)
        .collect();
    let result = async {
        let client = Client::from_kubeconfig(&config, &context)?;
        let version = client.version().await?;
        let resources = client.discover().await?;
        Ok::<_, b9s_kube::Error>(Connected {
            client,
            version: version.git_version,
            resources,
        })
    }
    .await
    .map(Box::new)
    .map_err(|e| explain(&e));
    Msg::Connected {
        generation,
        contexts,
        result,
    }
}

/// A client error as the UI shows it: the message, and a hint.
#[must_use]
pub fn explain(error: &b9s_kube::Error) -> ConnectError {
    use b9s_kube::Error as E;
    let hint = match error {
        E::Auth(_) => {
            "Signing in failed: sign in again with your provider's tools (an expired SSO \
             session is the usual cause), then retry"
        }
        E::Unauthorized(_) => "The cluster rejected the credentials: sign in again, then retry",
        E::Forbidden(_) => "Your user is not allowed to do this: check its RBAC permissions",
        E::Transport { .. } => {
            "The server did not answer: check the network, VPN or proxy, then retry"
        }
        E::Tls(_) => "Check the cluster's certificate settings in the kubeconfig",
        E::Kubeconfig(_) | E::InvalidServer(_) | E::InvalidProxy(_) => {
            "Check the context, its cluster and its user in the kubeconfig"
        }
        _ => "",
    };
    ConnectError {
        message: error.to_string(),
        hint: hint.to_owned(),
    }
}
