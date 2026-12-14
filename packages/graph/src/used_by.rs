//! What uses an object, and how.
//!
//! The pods, and the workloads whose pod templates reference it, with how
//! (env, envFrom, volumes, projected volumes,
//! image pull secrets, the service account, the priority class), and for
//! storage the claims and claim templates that name a class.
//!
//! The same references the graph's *uses* edges follow
//! ([`crate::relations::pod_spec_refs`]), read once more with the way each
//! is made, over plain objects (no graph needed).

use std::collections::BTreeMap;

use b9s_kube_models::Object;
use serde_json::Value;

/// One object that uses the target.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct User {
    /// Its kind (`Pod`, `Deployment`).
    pub kind: String,
    /// Its API group (`""`, `apps`).
    pub group: String,
    /// Its namespace (`None`: cluster-scoped).
    pub namespace: Option<String>,
    /// Its name.
    pub name: String,
    /// How it uses the target (`envFrom`, `volume`), each once.
    pub via: Vec<&'static str>,
}

impl User {
    /// `pod/web-1`.
    #[must_use]
    pub fn label(&self) -> String {
        format!("{}/{}", self.kind.to_ascii_lowercase(), self.name)
    }
}

/// The kinds "used by" applies to: `(group, kind)`.
pub const KINDS: [(&str, &str); 6] = [
    ("", "Secret"),
    ("", "ConfigMap"),
    ("", "PersistentVolumeClaim"),
    ("", "ServiceAccount"),
    ("scheduling.k8s.io", "PriorityClass"),
    ("storage.k8s.io", "StorageClass"),
];

/// Whether "used by" applies to `kind` of `group`.
#[must_use]
pub fn applies(group: &str, kind: &str) -> bool {
    KINDS.iter().any(|(g, k)| *g == group && *k == kind)
}

fn items(value: Option<&Value>) -> &[Value] {
    value.and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

fn text<'a>(value: &'a Value, pointer: &str) -> Option<&'a str> {
    value
        .pointer(pointer)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

/// What a pod spec refers to by name, with how: `(kind, name, via)`.
#[must_use]
pub fn pod_spec_uses(spec: &Value) -> Vec<(&'static str, String, &'static str)> {
    let mut out = Vec::new();
    let mut push = |kind: &'static str, name: Option<&str>, via: &'static str| {
        if let Some(name) = name {
            out.push((kind, name.to_owned(), via));
        }
    };
    for volume in items(spec.get("volumes")) {
        push("ConfigMap", text(volume, "/configMap/name"), "volume");
        push("Secret", text(volume, "/secret/secretName"), "volume");
        push(
            "PersistentVolumeClaim",
            text(volume, "/persistentVolumeClaim/claimName"),
            "volume",
        );
        for source in items(volume.pointer("/projected/sources")) {
            push(
                "ConfigMap",
                text(source, "/configMap/name"),
                "projected volume",
            );
            push("Secret", text(source, "/secret/name"), "projected volume");
        }
    }
    for list in ["initContainers", "containers", "ephemeralContainers"] {
        for container in items(spec.get(list)) {
            for from in items(container.get("envFrom")) {
                push("ConfigMap", text(from, "/configMapRef/name"), "envFrom");
                push("Secret", text(from, "/secretRef/name"), "envFrom");
            }
            for env in items(container.get("env")) {
                push(
                    "ConfigMap",
                    text(env, "/valueFrom/configMapKeyRef/name"),
                    "env",
                );
                push("Secret", text(env, "/valueFrom/secretKeyRef/name"), "env");
            }
        }
    }
    for secret in items(spec.get("imagePullSecrets")) {
        push("Secret", text(secret, "/name"), "imagePullSecrets");
    }
    // A pod without a service account runs as `default`.
    let account = text(spec, "/serviceAccountName").or_else(|| text(spec, "/serviceAccount"));
    push(
        "ServiceAccount",
        Some(account.unwrap_or("default")),
        "serviceAccountName",
    );
    push(
        "PriorityClass",
        text(spec, "/priorityClassName"),
        "priorityClassName",
    );
    out
}

/// Where a kind keeps its pod spec (`None`: it has none).
fn pod_spec_pointer(kind: &str) -> Option<&'static str> {
    match kind {
        "Pod" => Some("/spec"),
        "Deployment"
        | "StatefulSet"
        | "DaemonSet"
        | "ReplicaSet"
        | "ReplicationController"
        | "Job" => Some("/spec/template/spec"),
        "CronJob" => Some("/spec/jobTemplate/spec/template/spec"),
        _ => None,
    }
}

/// The objects among `objects` that use `kind`/`name` (in `namespace`, for
/// a namespaced kind; anywhere for a `PriorityClass` or `StorageClass`),
/// pods first, then the rest by kind and name.
#[must_use]
pub fn used_by(kind: &str, namespace: Option<&str>, name: &str, objects: &[Object]) -> Vec<User> {
    let cluster_scoped = matches!(kind, "PriorityClass" | "StorageClass");
    let mut found: BTreeMap<(u8, String, Option<String>, String), User> = BTreeMap::new();
    for object in objects {
        let Some(object_kind) = object.kind() else {
            continue;
        };
        if !cluster_scoped && object.namespace() != namespace {
            continue;
        }
        let mut via: Vec<&'static str> = Vec::new();
        if let Some(pointer) = pod_spec_pointer(object_kind)
            && let Some(spec) = object.pointer(pointer)
        {
            for (k, n, how) in pod_spec_uses(spec) {
                if k == kind && n == name && !via.contains(&how) {
                    via.push(how);
                }
            }
        }
        let value = object.value();
        match (kind, object_kind) {
            // A StatefulSet's claims come from its templates
            // (`<template>-<set>-<ordinal>`), and name their class.
            ("PersistentVolumeClaim", "StatefulSet") => {
                for template in items(value.pointer("/spec/volumeClaimTemplates")) {
                    let prefix = format!(
                        "{}-{}-",
                        text(template, "/metadata/name").unwrap_or_default(),
                        object.name()
                    );
                    if name
                        .strip_prefix(&prefix)
                        .is_some_and(|n| n.parse::<u32>().is_ok())
                    {
                        via.push("volumeClaimTemplates");
                    }
                }
            }
            ("StorageClass", "StatefulSet") => {
                for template in items(value.pointer("/spec/volumeClaimTemplates")) {
                    if text(template, "/spec/storageClassName") == Some(name)
                        && !via.contains(&"volumeClaimTemplates")
                    {
                        via.push("volumeClaimTemplates");
                    }
                }
            }
            ("StorageClass", "PersistentVolumeClaim" | "PersistentVolume")
                if text(value, "/spec/storageClassName") == Some(name) =>
            {
                via.push("storageClassName");
            }
            _ => {}
        }
        if via.is_empty() {
            continue;
        }
        let group = object
            .api_version()
            .and_then(|v| v.split_once('/'))
            .map_or("", |(g, _)| g)
            .to_owned();
        let order = u8::from(object_kind != "Pod");
        let key = (
            order,
            object_kind.to_owned(),
            object.namespace().map(str::to_owned),
            object.name().to_owned(),
        );
        found.insert(
            key,
            User {
                kind: object_kind.to_owned(),
                group,
                namespace: object.namespace().map(str::to_owned),
                name: object.name().to_owned(),
                via,
            },
        );
    }
    found.into_values().collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn objects() -> Vec<Object> {
        let template = |spec: Value| json!({"template": {"spec": spec}});
        vec![
            Object(json!({"apiVersion": "v1", "kind": "Pod",
            "metadata": {"name": "web-1", "namespace": "shop"},
            "spec": {
                "serviceAccountName": "web",
                "priorityClassName": "high",
                "imagePullSecrets": [{"name": "registry"}],
                "volumes": [
                    {"name": "tls", "secret": {"secretName": "web-tls"}},
                    {"name": "all", "projected": {"sources": [{"configMap": {"name": "web-config"}}, {"secret": {"name": "web-tls"}}]}},
                    {"name": "data", "persistentVolumeClaim": {"claimName": "data-web"}}
                ],
                "containers": [{"name": "web",
                    "envFrom": [{"configMapRef": {"name": "web-config"}}],
                    "env": [{"name": "DB", "valueFrom": {"secretKeyRef": {"name": "db", "key": "url"}}}]}]
            }})),
            Object(json!({"apiVersion": "apps/v1", "kind": "Deployment",
                "metadata": {"name": "web", "namespace": "shop"},
                "spec": template(json!({"serviceAccountName": "web", "containers": [{"name": "web",
                    "envFrom": [{"secretRef": {"name": "web-tls"}}]}]}))})),
            Object(json!({"apiVersion": "batch/v1", "kind": "CronJob",
                "metadata": {"name": "report", "namespace": "shop"},
                "spec": {"jobTemplate": {"spec": template(json!({"containers": [{"name": "r",
                    "env": [{"name": "DB", "valueFrom": {"secretKeyRef": {"name": "db", "key": "url"}}}]}]}))}}})),
            Object(json!({"apiVersion": "apps/v1", "kind": "StatefulSet",
                "metadata": {"name": "pg", "namespace": "shop"},
                "spec": {"template": {"spec": {"containers": [{"name": "pg"}], "priorityClassName": "high"}},
                         "volumeClaimTemplates": [{"metadata": {"name": "data"}, "spec": {"storageClassName": "fast"}}]}})),
            Object(json!({"apiVersion": "v1", "kind": "PersistentVolumeClaim",
                "metadata": {"name": "data-pg-0", "namespace": "shop"},
                "spec": {"storageClassName": "fast"}})),
            // Another namespace's pod using a Secret of the same name.
            Object(json!({"apiVersion": "v1", "kind": "Pod",
                "metadata": {"name": "other", "namespace": "payments"},
                "spec": {"containers": [{"name": "x", "envFrom": [{"secretRef": {"name": "web-tls"}}]}],
                         "priorityClassName": "high"}})),
        ]
    }

    fn users(kind: &str, ns: Option<&str>, name: &str) -> Vec<(String, Vec<&'static str>)> {
        used_by(kind, ns, name, &objects())
            .into_iter()
            .map(|u| (u.label(), u.via))
            .collect()
    }

    #[test]
    fn secrets_by_every_way_a_pod_spec_names_them() {
        assert_eq!(
            users("Secret", Some("shop"), "web-tls"),
            [
                ("pod/web-1".to_owned(), vec!["volume", "projected volume"]),
                ("deployment/web".to_owned(), vec!["envFrom"]),
            ]
        );
        assert_eq!(
            users("Secret", Some("shop"), "db"),
            [
                ("pod/web-1".to_owned(), vec!["env"]),
                ("cronjob/report".to_owned(), vec!["env"]),
            ]
        );
        assert_eq!(
            users("Secret", Some("shop"), "registry"),
            [("pod/web-1".to_owned(), vec!["imagePullSecrets"])]
        );
        assert_eq!(users("Secret", Some("shop"), "unused").len(), 0);
    }

    #[test]
    fn config_maps_accounts_and_claims() {
        assert_eq!(
            users("ConfigMap", Some("shop"), "web-config"),
            [("pod/web-1".to_owned(), vec!["projected volume", "envFrom"])]
        );
        assert_eq!(
            users("ServiceAccount", Some("shop"), "web"),
            [
                ("pod/web-1".to_owned(), vec!["serviceAccountName"]),
                ("deployment/web".to_owned(), vec!["serviceAccountName"]),
            ]
        );
        // Templates without an account run as `default`.
        let default = users("ServiceAccount", Some("shop"), "default");
        assert!(
            default.iter().any(|(l, _)| l == "cronjob/report"),
            "{default:?}"
        );
        assert_eq!(
            users("PersistentVolumeClaim", Some("shop"), "data-web"),
            [("pod/web-1".to_owned(), vec!["volume"])]
        );
        assert_eq!(
            users("PersistentVolumeClaim", Some("shop"), "data-pg-0"),
            [("statefulset/pg".to_owned(), vec!["volumeClaimTemplates"])]
        );
    }

    #[test]
    fn classes_are_found_in_every_namespace() {
        assert_eq!(
            users("PriorityClass", None, "high"),
            [
                ("pod/other".to_owned(), vec!["priorityClassName"]),
                ("pod/web-1".to_owned(), vec!["priorityClassName"]),
                ("statefulset/pg".to_owned(), vec!["priorityClassName"]),
            ]
        );
        assert_eq!(
            users("StorageClass", None, "fast"),
            [
                (
                    "persistentvolumeclaim/data-pg-0".to_owned(),
                    vec!["storageClassName"]
                ),
                ("statefulset/pg".to_owned(), vec!["volumeClaimTemplates"]),
            ]
        );
        assert!(applies("storage.k8s.io", "StorageClass"));
        assert!(!applies("", "Pod"));
    }
}
