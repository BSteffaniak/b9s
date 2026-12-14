#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

//! The Kubernetes API client: kubeconfig, auth, discovery, list/watch, logs, exec,
//! port-forward, metrics and writes.
//!
//! Everything is in-house over `switchy_http` and `rustls`:
//!
//! * [`kubeconfig`]: loading and merging kubeconfig files as kubectl does
//! * [`auth`]: tokens, token files, basic auth and exec credential plugins
//! * [`sign_in`]: recognizing an exec plugin's expired sign-in, and the command to sign in
//! * [`aws_sso`]: when an AWS SSO session expires (read from the AWS CLI's files)
//! * [`tls`]: CA bundles, client certificates, `tls-server-name`, insecure mode
//! * [`discovery`]: aggregated and legacy discovery documents
//! * [`Client`]: one context's API client (`version`, `discover`, `list`, `list_table`,
//!   `get`, `watch`)
//! * [`watch`]: streaming watches, one [`models::WatchEvent`] per line
//! * [`reflector`]: list-then-watch in the background, delivering coalesced snapshots
//! * [`backoff`]: exponential backoff with jitter
//! * [`logs`]: container logs streamed line by line, and several pods' merged
//! * [`exec`]: exec and attach sessions over the channel WebSocket ([`channel`])
//! * [`portforward`]: local listeners forwarding to pod ports, and Service/workload resolution
//! * [`metrics`]: `metrics.k8s.io` pod and node usage
//! * [`mod@write`]: delete, patch, replace, create, scale, evict, cordon, rollout restart,
//!   set image, `CronJob` trigger and drain, each with server-side dry run
//! * [`builtin`]: the built-in resources those helpers address
//! * [`apply`]: manifests to apply (files, documents, resources, what an apply changes)
//!
//! ```no_run
//! # async fn demo() -> Result<(), b9s_kube::Error> {
//! let config = b9s_kube::Kubeconfig::load()?;
//! let client = b9s_kube::Client::from_kubeconfig(&config, "dev")?;
//! let resources = client.discover().await?;
//! let pods = resources.iter().find(|r| r.matches_name("pods")).unwrap();
//! let table = client.list_table(pods, None, None, None).await?;
//! # Ok(())
//! # }
//! ```

pub mod apply;
pub mod auth;
pub mod aws_sso;
pub mod backoff;
pub mod builtin;
pub mod channel;
pub mod client;
pub mod discovery;
pub mod error;
pub mod exec;
pub mod kubeconfig;
pub mod logs;
pub mod metrics;
pub mod portforward;
pub mod reflector;
pub mod sign_in;
pub mod tls;
pub mod watch;
pub mod write;

pub use b9s_kube_models as models;
pub use channel::ChannelProtocol;
pub use client::Client;
pub use error::{ApiError, Error};
pub use exec::{
    AttachOptions, ExecEvent, ExecInput, ExecOptions, ExecOutput, ExecSession, ExitStatus,
};
pub use kubeconfig::{Kubeconfig, KubeconfigError, ResolvedContext};
pub use logs::{LogLine, LogOptions, LogStream, MergedEvent, MergedLogs, merge_logs};
pub use portforward::{
    PortForward, PortForwardHandle, PortForwardStats, TargetKind, TargetPort, resolve_target,
};
pub use reflector::{
    Reflector, ReflectorHandle, ReflectorParams, ReflectorStatus, ReflectorUpdate,
};
pub use sign_in::SignInRequired;
pub use watch::WatchStream;
pub use write::{
    DeleteOptions, DrainOptions, DrainPlan, DrainPod, DrainReport, DrainSkip, PatchKind,
    Propagation,
};
