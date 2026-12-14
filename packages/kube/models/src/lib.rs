#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

//! Kubernetes objects, tables, quantities and status summaries. No I/O.
//!
//! * [`Object`]: any Kubernetes object as JSON, with typed metadata accessors
//! * [`ApiResource`] / [`GroupVersionKind`]: what discovery found
//! * [`Table`]: the server-side `meta.k8s.io/v1` Table used for list views
//! * [`Status`]: the `meta/v1` Status the API server returns with errors
//! * [`WatchEvent`]: one event of a watch stream
//! * [`quantity`]: CPU and memory quantities
//! * [`time`]: RFC 3339 timestamps and kubectl-style ages
//! * [`metrics`]: `metrics.k8s.io` pod and node usage
//! * [`base64`]: the standard alphabet, as kubeconfigs and Secrets embed it
//! * [`jsonpath`]: the `JSONPath` subset custom columns read
//! * [`argo`]: Argo CD Applications (summaries, tracking, the operations b9s writes)
//! * [`rollouts`]: Argo Rollouts (status, steps, analysis, the CLI's patches)
//! * [`helm`]: Helm 3 releases from Helm's storage objects (metadata, decoding, encoding)
//! * [`sha1`]: SHA-1, for the WebSocket handshake and the AWS CLI's SSO cache names

pub mod argo;
pub mod base64;
pub mod helm;
pub mod jsonpath;
pub mod metrics;
pub mod object;
pub mod quantity;
pub mod resource;
pub mod rollouts;
pub mod sha1;
pub mod status;
pub mod table;
pub mod time;
pub mod version;
pub mod watch;

pub use metrics::{ContainerMetrics, NodeMetrics, PodMetrics};
pub use object::{Object, OwnerReference};
pub use quantity::Quantity;
pub use resource::{ApiResource, GroupVersionKind};
pub use status::Status;
pub use table::{Table, TableColumn, TableRow};
pub use time::Timestamp;
pub use version::ServerVersion;
pub use watch::{WatchEvent, WatchEventError};
