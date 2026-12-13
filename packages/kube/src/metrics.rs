//! `metrics.k8s.io/v1beta1`: pod and node usage from `metrics-server`.

use b9s_kube_models::{NodeMetrics, PodMetrics, metrics::parse_list, resource::encode_segment};

use crate::{Client, Error};

/// The metrics API's root path.
pub const METRICS_API: &str = "/apis/metrics.k8s.io/v1beta1";

impl Client {
    /// Pod usage in `namespace` (`None`: all namespaces). `Ok(None)` when the cluster has
    /// no metrics API (404) or it is unavailable (503: `metrics-server` is down or still
    /// starting): show "metrics not available".
    ///
    /// # Errors
    ///
    /// * As [`Client::get_json`], but for 404 and 503
    pub async fn pod_metrics(
        &self,
        namespace: Option<&str>,
    ) -> Result<Option<Vec<PodMetrics>>, Error> {
        let path = namespace.map_or_else(
            || format!("{METRICS_API}/pods"),
            |ns| format!("{METRICS_API}/namespaces/{}/pods", encode_segment(ns)),
        );
        Ok(self
            .metrics_list(&path)
            .await?
            .map(|list| parse_list(&list, PodMetrics::from_value)))
    }

    /// Node usage. `Ok(None)` when metrics are not available, as for
    /// [`Client::pod_metrics`].
    ///
    /// # Errors
    ///
    /// * As [`Client::pod_metrics`]
    pub async fn node_metrics(&self) -> Result<Option<Vec<NodeMetrics>>, Error> {
        Ok(self
            .metrics_list(&format!("{METRICS_API}/nodes"))
            .await?
            .map(|list| parse_list(&list, NodeMetrics::from_value)))
    }

    async fn metrics_list(&self, path: &str) -> Result<Option<serde_json::Value>, Error> {
        match self.get_json(path).await {
            Ok(list) => Ok(Some(list)),
            Err(e) if e.is_not_found() || e.status_code() == Some(503) => {
                log::debug!("metrics not available: {e}");
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }
}
