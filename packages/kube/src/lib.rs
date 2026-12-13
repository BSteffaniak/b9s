#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

//! The Kubernetes API client: kubeconfig, auth, discovery, list/watch, logs, exec.
//!
//! Everything is in-house over `switchy_http` and `rustls`:
//!
//! * [`kubeconfig`]: loading and merging kubeconfig files as kubectl does
//! * [`auth`]: tokens, token files, basic auth and exec credential plugins
//! * [`tls`]: CA bundles, client certificates, `tls-server-name`, insecure mode
//! * [`discovery`]: aggregated and legacy discovery documents
//! * [`Client`]: one context's API client (`version`, `discover`, `list`, `list_table`,
//!   `get`, `watch`)
//! * [`watch`]: streaming watches, one [`models::WatchEvent`] per line
//! * [`reflector`]: list-then-watch in the background, delivering coalesced snapshots
//! * [`backoff`]: exponential backoff with jitter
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

pub mod auth;
pub mod backoff;
pub mod client;
pub mod discovery;
pub mod error;
pub mod kubeconfig;
pub mod reflector;
pub mod tls;
pub mod watch;

pub use b9s_kube_models as models;
pub use client::Client;
pub use error::{ApiError, Error};
pub use kubeconfig::{Kubeconfig, KubeconfigError, ResolvedContext};
pub use reflector::{
    Reflector, ReflectorHandle, ReflectorParams, ReflectorStatus, ReflectorUpdate,
};
pub use watch::WatchStream;
