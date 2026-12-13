//! Built-in resources the client's helpers address without discovery (their group, version
//! and plural are fixed by Kubernetes).

use b9s_kube_models::ApiResource;

fn resource(group: &str, version: &str, kind: &str, plural: &str, namespaced: bool) -> ApiResource {
    ApiResource {
        group: group.to_owned(),
        version: version.to_owned(),
        kind: kind.to_owned(),
        plural: plural.to_owned(),
        singular: kind.to_ascii_lowercase(),
        namespaced,
        ..ApiResource::default()
    }
}

/// `v1` pods.
#[must_use]
pub fn pods() -> ApiResource {
    resource("", "v1", "Pod", "pods", true)
}

/// `v1` services.
#[must_use]
pub fn services() -> ApiResource {
    resource("", "v1", "Service", "services", true)
}

/// `v1` nodes.
#[must_use]
pub fn nodes() -> ApiResource {
    resource("", "v1", "Node", "nodes", false)
}

/// `apps/v1` deployments.
#[must_use]
pub fn deployments() -> ApiResource {
    resource("apps", "v1", "Deployment", "deployments", true)
}

/// `apps/v1` statefulsets.
#[must_use]
pub fn stateful_sets() -> ApiResource {
    resource("apps", "v1", "StatefulSet", "statefulsets", true)
}

/// `apps/v1` daemonsets.
#[must_use]
pub fn daemon_sets() -> ApiResource {
    resource("apps", "v1", "DaemonSet", "daemonsets", true)
}

/// `apps/v1` replicasets.
#[must_use]
pub fn replica_sets() -> ApiResource {
    resource("apps", "v1", "ReplicaSet", "replicasets", true)
}

/// `batch/v1` jobs.
#[must_use]
pub fn jobs() -> ApiResource {
    resource("batch", "v1", "Job", "jobs", true)
}

/// `batch/v1` cronjobs.
#[must_use]
pub fn cron_jobs() -> ApiResource {
    resource("batch", "v1", "CronJob", "cronjobs", true)
}
