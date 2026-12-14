//! What b9s knows about built-in kinds without asking the cluster.
//!
//! Their plural and short names (for `kind:` terms), the short prefix shown
//! in node labels (`deploy/web`), and the order they read in from left to
//! right.

/// One built-in kind.
struct Known {
    kind: &'static str,
    plural: &'static str,
    /// kubectl's short names.
    short: &'static [&'static str],
    /// The label prefix (`deploy` in `deploy/web`).
    label: &'static str,
}

const fn known(
    kind: &'static str,
    plural: &'static str,
    short: &'static [&'static str],
    label: &'static str,
) -> Known {
    Known {
        kind,
        plural,
        short,
        label,
    }
}

/// In reading order: what routes traffic, what runs, what it uses, where it
/// runs.
const KNOWN: &[Known] = &[
    known("Namespace", "namespaces", &["ns"], "ns"),
    known("Release", "releases", &["helm"], "helm"),
    // Argo CD: what deploys (`argoproj.io`; the CRDs' short names).
    known(
        "ApplicationSet",
        "applicationsets",
        &["appset", "appsets"],
        "appset",
    ),
    known("Application", "applications", &["app", "apps"], "app"),
    known(
        "AppProject",
        "appprojects",
        &["appproj", "appprojs"],
        "appproj",
    ),
    known("GatewayClass", "gatewayclasses", &["gc"], "gatewayclass"),
    known("Gateway", "gateways", &["gtw"], "gtw"),
    known("Ingress", "ingresses", &["ing"], "ing"),
    known("HTTPRoute", "httproutes", &[], "httproute"),
    known("GRPCRoute", "grpcroutes", &[], "grpcroute"),
    known("TLSRoute", "tlsroutes", &[], "tlsroute"),
    known("TCPRoute", "tcproutes", &[], "tcproute"),
    known("UDPRoute", "udproutes", &[], "udproute"),
    known("Service", "services", &["svc"], "svc"),
    known("EndpointSlice", "endpointslices", &[], "eps"),
    known("Endpoints", "endpoints", &["ep"], "ep"),
    known(
        "HorizontalPodAutoscaler",
        "horizontalpodautoscalers",
        &["hpa"],
        "hpa",
    ),
    known(
        "PodDisruptionBudget",
        "poddisruptionbudgets",
        &["pdb"],
        "pdb",
    ),
    known("NetworkPolicy", "networkpolicies", &["netpol"], "netpol"),
    known("CronJob", "cronjobs", &["cj"], "cj"),
    known("Job", "jobs", &[], "job"),
    known("Rollout", "rollouts", &["ro"], "ro"),
    known("Deployment", "deployments", &["deploy"], "deploy"),
    known("StatefulSet", "statefulsets", &["sts"], "sts"),
    known("DaemonSet", "daemonsets", &["ds"], "ds"),
    known("ReplicaSet", "replicasets", &["rs"], "rs"),
    known("AnalysisRun", "analysisruns", &["ar"], "ar"),
    known("Experiment", "experiments", &["exp"], "exp"),
    known(
        "ReplicationController",
        "replicationcontrollers",
        &["rc"],
        "rc",
    ),
    known("Pod", "pods", &["po"], "pod"),
    known("ServiceAccount", "serviceaccounts", &["sa"], "sa"),
    known("ConfigMap", "configmaps", &["cm"], "cm"),
    known("AnalysisTemplate", "analysistemplates", &["at"], "at"),
    known(
        "ClusterAnalysisTemplate",
        "clusteranalysistemplates",
        &["cat"],
        "cat",
    ),
    known("Secret", "secrets", &[], "secret"),
    known(
        "PersistentVolumeClaim",
        "persistentvolumeclaims",
        &["pvc"],
        "pvc",
    ),
    known("PersistentVolume", "persistentvolumes", &["pv"], "pv"),
    known("StorageClass", "storageclasses", &["sc"], "sc"),
    known("Node", "nodes", &["no"], "node"),
    known("Event", "events", &["ev"], "ev"),
    known("ResourceQuota", "resourcequotas", &["quota"], "quota"),
    known("LimitRange", "limitranges", &["limits"], "limits"),
    known("PriorityClass", "priorityclasses", &["pc"], "pc"),
    known("IngressClass", "ingressclasses", &[], "ingressclass"),
    known("Role", "roles", &[], "role"),
    known("RoleBinding", "rolebindings", &[], "rolebinding"),
    known("ClusterRole", "clusterroles", &[], "clusterrole"),
    known(
        "ClusterRoleBinding",
        "clusterrolebindings",
        &[],
        "clusterrolebinding",
    ),
    known(
        "CustomResourceDefinition",
        "customresourcedefinitions",
        &["crd", "crds"],
        "crd",
    ),
];

/// The built-in kind an alias names: the kind itself, its plural, a kubectl
/// short name or its label prefix, ignoring case (`po`, `pods`, `Pod` →
/// `Pod`; `eps` → `EndpointSlice`).
#[must_use]
pub fn builtin_kind(alias: &str) -> Option<&'static str> {
    let alias = alias.to_ascii_lowercase();
    KNOWN
        .iter()
        .find(|k| {
            k.kind.eq_ignore_ascii_case(&alias)
                || k.plural == alias
                || k.short.contains(&alias.as_str())
                || k.label == alias
        })
        .map(|k| k.kind)
}

/// The prefix of a node label: kubectl's short name for built-in kinds
/// (`deploy`), the lowercase kind otherwise.
#[must_use]
pub fn short_kind(kind: &str) -> String {
    KNOWN
        .iter()
        .find(|k| k.kind == kind)
        .map_or_else(|| kind.to_ascii_lowercase(), |k| k.label.to_owned())
}

/// Where a kind sorts when nothing else decides: built-in kinds in reading
/// order, then every other kind.
#[must_use]
pub fn kind_rank(kind: &str) -> usize {
    KNOWN
        .iter()
        .position(|k| k.kind == kind)
        .unwrap_or(KNOWN.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aliases_resolve() {
        assert_eq!(builtin_kind("po"), Some("Pod"));
        assert_eq!(builtin_kind("Deployments"), Some("Deployment"));
        assert_eq!(builtin_kind("deploy"), Some("Deployment"));
        assert_eq!(builtin_kind("statefulset"), Some("StatefulSet"));
        assert_eq!(builtin_kind("widgets"), None);
        assert_eq!(builtin_kind("eps"), Some("EndpointSlice"));
        assert_eq!(short_kind("Deployment"), "deploy");
        assert_eq!(short_kind("Widget"), "widget");
        assert!(kind_rank("Ingress") < kind_rank("Pod"));
        assert_eq!(kind_rank("Widget"), KNOWN.len());
    }
}
