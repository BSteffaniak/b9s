//! The tools' seam to the cluster: the reads they make, through
//! [`b9s_kube::Client`] or a test's fake.
//!
//! Only reads: discovery, lists, gets, logs, metrics, and access reviews
//! (`SelfSubjectAccessReview`, a `create` the server answers without storing
//! anything). Writes never come through here; they go through the app's
//! confirmation.

use std::future::Future;
use std::pin::Pin;

use b9s_kube::models::{ApiResource, Object, Table};
use b9s_kube::{Client, LogOptions};
use serde_json::Value;

use super::{ToolError, tool_error};

/// A boxed read.
pub type ClusterFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, ToolError>> + Send + 'a>>;

/// The reads the tools make.
pub trait Cluster: Send + Sync {
    /// Every resource the server serves.
    fn discover(&self) -> ClusterFuture<'_, Vec<ApiResource>>;
    /// List objects (whole).
    fn list<'a>(
        &'a self,
        resource: &'a ApiResource,
        namespace: Option<&'a str>,
        label_selector: Option<&'a str>,
        field_selector: Option<&'a str>,
    ) -> ClusterFuture<'a, Vec<Object>>;
    /// List objects' metadata only (Secrets' data never fetched).
    fn list_metadata<'a>(
        &'a self,
        resource: &'a ApiResource,
        namespace: Option<&'a str>,
        label_selector: Option<&'a str>,
    ) -> ClusterFuture<'a, Vec<Object>>;
    /// The server's table of objects (`kubectl get`'s columns), without the
    /// objects.
    fn list_table<'a>(
        &'a self,
        resource: &'a ApiResource,
        namespace: Option<&'a str>,
        label_selector: Option<&'a str>,
        field_selector: Option<&'a str>,
    ) -> ClusterFuture<'a, Table>;
    /// Get one object.
    fn get<'a>(
        &'a self,
        resource: &'a ApiResource,
        namespace: Option<&'a str>,
        name: &'a str,
    ) -> ClusterFuture<'a, Object>;
    /// A container's log lines (not following).
    fn logs<'a>(
        &'a self,
        namespace: &'a str,
        pod: &'a str,
        options: &'a LogOptions,
    ) -> ClusterFuture<'a, Vec<String>>;
    /// Pod usage (`None`: no metrics API).
    fn pod_metrics<'a>(
        &'a self,
        namespace: Option<&'a str>,
    ) -> ClusterFuture<'a, Option<Vec<Value>>>;
    /// Node usage (`None`: no metrics API).
    fn node_metrics(&self) -> ClusterFuture<'_, Option<Vec<Value>>>;
    /// Ask the server whether the user may do something
    /// (`SelfSubjectAccessReview`; nothing is stored).
    fn access_review<'a>(&'a self, spec: &'a Value) -> ClusterFuture<'a, Value>;
}

/// A client error as a [`ToolError`].
#[must_use]
#[allow(clippy::needless_pass_by_value)] // Used as `map_err(kube_error)`.
pub fn kube_error(error: b9s_kube::Error) -> ToolError {
    if let Some(sign_in) = error.sign_in() {
        return tool_error(
            "SIGN_IN_REQUIRED",
            format!(
                "The context's sign-in expired (an AWS SSO session). b9s asks the user to sign \
                 in again with `{}`; retry once they have. Do not run it yourself.",
                sign_in.command_line()
            ),
        );
    }
    let code = match &error {
        b9s_kube::Error::NotFound(_) => "NOT_FOUND",
        b9s_kube::Error::Forbidden(_) | b9s_kube::Error::Unauthorized(_) => "FORBIDDEN",
        b9s_kube::Error::Transport { .. } => "UNREACHABLE",
        _ => "KUBERNETES",
    };
    tool_error(code, error.to_string())
}

/// Most bytes of one container's log read for a tool.
const LOG_BYTES: i64 = 2 * 1024 * 1024;

impl Cluster for Client {
    fn discover(&self) -> ClusterFuture<'_, Vec<ApiResource>> {
        Box::pin(async move { Self::discover(self).await.map_err(kube_error) })
    }

    fn list<'a>(
        &'a self,
        resource: &'a ApiResource,
        namespace: Option<&'a str>,
        label_selector: Option<&'a str>,
        field_selector: Option<&'a str>,
    ) -> ClusterFuture<'a, Vec<Object>> {
        Box::pin(async move {
            Self::list(self, resource, namespace, label_selector, field_selector)
                .await
                .map_err(kube_error)
        })
    }

    fn list_metadata<'a>(
        &'a self,
        resource: &'a ApiResource,
        namespace: Option<&'a str>,
        label_selector: Option<&'a str>,
    ) -> ClusterFuture<'a, Vec<Object>> {
        Box::pin(async move {
            self.list_metadata_with_version(resource, namespace, label_selector, None)
                .await
                .map(|(objects, _)| objects)
                .map_err(kube_error)
        })
    }

    fn list_table<'a>(
        &'a self,
        resource: &'a ApiResource,
        namespace: Option<&'a str>,
        label_selector: Option<&'a str>,
        field_selector: Option<&'a str>,
    ) -> ClusterFuture<'a, Table> {
        Box::pin(async move {
            Self::list_table(self, resource, namespace, label_selector, field_selector)
                .await
                .map_err(kube_error)
        })
    }

    fn get<'a>(
        &'a self,
        resource: &'a ApiResource,
        namespace: Option<&'a str>,
        name: &'a str,
    ) -> ClusterFuture<'a, Object> {
        Box::pin(async move {
            Self::get(self, resource, namespace, name)
                .await
                .map_err(kube_error)
        })
    }

    fn logs<'a>(
        &'a self,
        namespace: &'a str,
        pod: &'a str,
        options: &'a LogOptions,
    ) -> ClusterFuture<'a, Vec<String>> {
        Box::pin(async move {
            let options = LogOptions {
                follow: false,
                limit_bytes: Some(options.limit_bytes.unwrap_or(LOG_BYTES).min(LOG_BYTES)),
                ..options.clone()
            };
            let mut stream = Self::logs(self, namespace, pod, &options)
                .await
                .map_err(kube_error)?;
            let mut lines = Vec::new();
            while let Some(line) = stream.next().await {
                lines.push(line.map_err(kube_error)?.text);
            }
            Ok(lines)
        })
    }

    fn pod_metrics<'a>(
        &'a self,
        namespace: Option<&'a str>,
    ) -> ClusterFuture<'a, Option<Vec<Value>>> {
        Box::pin(async move {
            let metrics = Self::pod_metrics(self, namespace)
                .await
                .map_err(kube_error)?;
            Ok(metrics.map(|pods| {
                pods.iter()
                    .map(|p| {
                        serde_json::json!({
                            "namespace": p.namespace,
                            "name": p.name,
                            "cpu": b9s_kube::models::quantity::format_millicores(p.cpu()),
                            "memory": b9s_kube::models::quantity::format_mebibytes(p.memory()),
                        })
                    })
                    .collect()
            }))
        })
    }

    fn node_metrics(&self) -> ClusterFuture<'_, Option<Vec<Value>>> {
        Box::pin(async move {
            let metrics = Self::node_metrics(self).await.map_err(kube_error)?;
            Ok(metrics.map(|nodes| {
                nodes
                    .iter()
                    .map(|n| {
                        serde_json::json!({
                            "name": n.name,
                            "cpu": b9s_kube::models::quantity::format_millicores(n.cpu),
                            "memory": b9s_kube::models::quantity::format_mebibytes(n.memory),
                        })
                    })
                    .collect()
            }))
        })
    }

    fn access_review<'a>(&'a self, spec: &'a Value) -> ClusterFuture<'a, Value> {
        Box::pin(async move {
            let resource = ApiResource {
                group: "authorization.k8s.io".to_owned(),
                version: "v1".to_owned(),
                kind: "SelfSubjectAccessReview".to_owned(),
                plural: "selfsubjectaccessreviews".to_owned(),
                singular: "selfsubjectaccessreview".to_owned(),
                short_names: Vec::new(),
                namespaced: false,
                verbs: vec!["create".to_owned()],
                categories: Vec::new(),
            };
            let body = serde_json::json!({
                "apiVersion": "authorization.k8s.io/v1",
                "kind": "SelfSubjectAccessReview",
                "spec": spec,
            });
            self.create(&resource, None, &body, false)
                .await
                .map_err(kube_error)
        })
    }
}

#[cfg(test)]
pub(crate) mod fake {
    //! An in-memory cluster: namespace `shop`, deployment `web`, its pods,
    //! a Secret holding `hunter2`, a Helm release, events, RBAC and metrics.

    use std::sync::{Arc, Mutex};

    use b9s_kube::LogOptions;
    use b9s_kube::models::{ApiResource, Object, Table, TableColumn, TableRow};
    use serde_json::{Value, json};

    use super::{Cluster, ClusterFuture};
    use crate::tools::tool_error;

    /// Log lines by `namespace/pod/container`.
    type Logs = Vec<(String, Vec<String>)>;

    /// The fake: objects, log lines by `namespace/pod/container`, and every
    /// request made.
    #[derive(Debug, Clone, Default)]
    pub struct FakeCluster {
        objects: Arc<Mutex<Vec<Object>>>,
        logs: Arc<Mutex<Logs>>,
        requests: Arc<Mutex<Vec<String>>>,
    }

    fn resource(
        group: &str,
        kind: &str,
        plural: &str,
        short: &[&str],
        namespaced: bool,
    ) -> ApiResource {
        ApiResource {
            group: group.to_owned(),
            version: "v1".to_owned(),
            kind: kind.to_owned(),
            plural: plural.to_owned(),
            singular: kind.to_ascii_lowercase(),
            short_names: short.iter().map(|s| (*s).to_owned()).collect(),
            namespaced,
            verbs: [
                "get", "list", "watch", "create", "update", "patch", "delete",
            ]
            .iter()
            .map(|s| (*s).to_owned())
            .collect(),
            categories: Vec::new(),
        }
    }

    impl FakeCluster {
        /// The kinds the fake serves.
        pub fn resources() -> Vec<ApiResource> {
            vec![
                resource("", "Pod", "pods", &["po"], true),
                resource("", "Secret", "secrets", &[], true),
                resource("", "ConfigMap", "configmaps", &["cm"], true),
                resource("", "Event", "events", &["ev"], true),
                resource("", "Node", "nodes", &["no"], false),
                resource("", "Service", "services", &["svc"], true),
                resource("", "Namespace", "namespaces", &["ns"], false),
                resource("apps", "Deployment", "deployments", &["deploy"], true),
                resource("apps", "ReplicaSet", "replicasets", &["rs"], true),
                resource("batch", "CronJob", "cronjobs", &["cj"], true),
                resource("batch", "Job", "jobs", &["job"], true),
                resource("rbac.authorization.k8s.io", "Role", "roles", &[], true),
                resource(
                    "rbac.authorization.k8s.io",
                    "RoleBinding",
                    "rolebindings",
                    &[],
                    true,
                ),
                resource(
                    "rbac.authorization.k8s.io",
                    "ClusterRole",
                    "clusterroles",
                    &[],
                    false,
                ),
                resource(
                    "rbac.authorization.k8s.io",
                    "ClusterRoleBinding",
                    "clusterrolebindings",
                    &[],
                    false,
                ),
            ]
        }

        /// Namespace `shop`: deployment `web` with pod `web-1` (crash
        /// looping), Secret `web-db` (`password: hunter2`), Helm release
        /// `web` (revisions 1 and 2), a warning event, RBAC, logs.
        pub fn shop() -> Self {
            let fake = Self::default();
            let helm_payload = b9s_kube::models::helm::encode_payload(&json!({
                "name": "web", "namespace": "shop", "version": 2,
                "info": {"status": "deployed", "description": "Upgrade complete"},
                "chart": {"metadata": {"name": "web", "version": "1.2.0", "appVersion": "2.0"}},
                "config": {"dbPassword": "hunter2"},
                "manifest": "kind: Secret\nstringData:\n  password: hunter2\n"
            }));
            let objects = vec![
                json!({"apiVersion": "v1", "kind": "Namespace", "metadata": {"name": "shop"}}),
                json!({"apiVersion": "apps/v1", "kind": "Deployment",
                    "metadata": {"name": "web", "namespace": "shop", "uid": "d1",
                        "labels": {"app": "web"},
                        "managedFields": [{"manager": "kubectl"}]},
                    "spec": {"replicas": 1, "selector": {"matchLabels": {"app": "web"}},
                        "template": {"metadata": {"labels": {"app": "web"}},
                            "spec": {"containers": [{"name": "app", "image": "web:1",
                                "env": [{"name": "DB_PASSWORD", "valueFrom": {"secretKeyRef": {"name": "web-db", "key": "password"}}}]}]}}},
                    "status": {"replicas": 1, "readyReplicas": 0, "updatedReplicas": 1}}),
                json!({"apiVersion": "v1", "kind": "Pod",
                    "metadata": {"name": "web-1", "namespace": "shop", "uid": "p1",
                        "labels": {"app": "web"},
                        "ownerReferences": [{"apiVersion": "apps/v1", "kind": "Deployment", "name": "web", "uid": "d1", "controller": true}]},
                    "spec": {"nodeName": "node-1", "containers": [{"name": "app", "image": "web:1"}]},
                    "status": {"phase": "Running", "containerStatuses": [{"name": "app", "ready": false, "restartCount": 7,
                        "state": {"waiting": {"reason": "CrashLoopBackOff"}}}]}}),
                json!({"apiVersion": "v1", "kind": "Secret", "type": "Opaque",
                    "metadata": {"name": "web-db", "namespace": "shop",
                        "annotations": {"kubectl.kubernetes.io/last-applied-configuration":
                            "{\"stringData\":{\"password\":\"hunter2\"}}"}},
                    "data": {"password": "aHVudGVyMg=="}}),
                json!({"apiVersion": "v1", "kind": "Secret", "type": "helm.sh/release.v1",
                    "metadata": {"name": "sh.helm.release.v1.web.v1", "namespace": "shop",
                        "labels": {"owner": "helm", "name": "web", "version": "1", "status": "superseded"}},
                    "data": {"release": b9s_kube::models::base64::encode(helm_payload.as_bytes())}}),
                json!({"apiVersion": "v1", "kind": "Secret", "type": "helm.sh/release.v1",
                    "metadata": {"name": "sh.helm.release.v1.web.v2", "namespace": "shop",
                        "labels": {"owner": "helm", "name": "web", "version": "2", "status": "deployed"}},
                    "data": {"release": b9s_kube::models::base64::encode(helm_payload.as_bytes())}}),
                json!({"apiVersion": "v1", "kind": "ConfigMap",
                    "metadata": {"name": "web-config", "namespace": "shop"},
                    "data": {"LOG_LEVEL": "debug"}}),
                json!({"apiVersion": "v1", "kind": "Event",
                    "metadata": {"name": "web-1.1", "namespace": "shop"},
                    "type": "Warning", "reason": "BackOff", "message": "Back-off restarting failed container app",
                    "count": 12, "lastTimestamp": "2026-12-01T10:00:00Z",
                    "involvedObject": {"kind": "Pod", "name": "web-1", "namespace": "shop"}}),
                json!({"apiVersion": "v1", "kind": "Event",
                    "metadata": {"name": "web-1.2", "namespace": "shop"},
                    "type": "Normal", "reason": "Pulled", "message": "Container image already present",
                    "count": 1, "lastTimestamp": "2026-12-01T09:00:00Z",
                    "involvedObject": {"kind": "Pod", "name": "web-1", "namespace": "shop"}}),
                json!({"apiVersion": "v1", "kind": "Node",
                    "metadata": {"name": "node-1", "uid": "n1"},
                    "status": {"conditions": [{"type": "Ready", "status": "True"}]}}),
                json!({"apiVersion": "rbac.authorization.k8s.io/v1", "kind": "Role",
                    "metadata": {"name": "deployer", "namespace": "shop"},
                    "rules": [{"apiGroups": ["apps"], "resources": ["deployments"], "verbs": ["get", "update", "patch"]}]}),
                json!({"apiVersion": "rbac.authorization.k8s.io/v1", "kind": "RoleBinding",
                    "metadata": {"name": "ci-deployer", "namespace": "shop"},
                    "roleRef": {"apiGroup": "rbac.authorization.k8s.io", "kind": "Role", "name": "deployer"},
                    "subjects": [{"kind": "ServiceAccount", "name": "ci", "namespace": "shop"}]}),
            ];
            fake.objects
                .lock()
                .unwrap()
                .extend(objects.into_iter().map(Object));
            fake.logs.lock().unwrap().push((
                "shop/web-1/app".to_owned(),
                vec![
                    r#"{"level":"info","msg":"starting","port":8080}"#.to_owned(),
                    r#"{"level":"error","msg":"cannot connect to db","status":500}"#.to_owned(),
                    "plain line".to_owned(),
                ],
            ));
            fake
        }

        /// The kinds the fake serves, with Argo CD's and Argo Rollouts'.
        pub fn argo_resources() -> Vec<ApiResource> {
            let mut out = Self::resources();
            for (kind, plural) in [
                ("Application", "applications"),
                ("ApplicationSet", "applicationsets"),
                ("AppProject", "appprojects"),
                ("Rollout", "rollouts"),
                ("AnalysisRun", "analysisruns"),
                ("AnalysisTemplate", "analysistemplates"),
            ] {
                let mut r = resource("argoproj.io", kind, plural, &[], true);
                "v1alpha1".clone_into(&mut r.version);
                out.push(r);
            }
            out
        }

        /// Add objects.
        pub fn add(&self, objects: Vec<Value>) {
            self.objects
                .lock()
                .unwrap()
                .extend(objects.into_iter().map(Object));
        }

        /// Every request, as `verb kind namespace name`.
        pub fn requests(&self) -> Vec<String> {
            self.requests.lock().unwrap().clone()
        }

        fn record(&self, what: String) {
            self.requests.lock().unwrap().push(what);
        }

        fn matching(
            &self,
            resource: &ApiResource,
            namespace: Option<&str>,
            label_selector: Option<&str>,
            field_selector: Option<&str>,
        ) -> Vec<Object> {
            let labels: Vec<(String, String)> = label_selector
                .unwrap_or_default()
                .split(',')
                .filter_map(|p| p.split_once('='))
                .map(|(k, v)| (k.to_owned(), v.to_owned()))
                .collect();
            let fields: Vec<(String, String)> = field_selector
                .unwrap_or_default()
                .split(',')
                .filter_map(|p| p.split_once('='))
                .map(|(k, v)| (k.to_owned(), v.to_owned()))
                .collect();
            self.objects
                .lock()
                .unwrap()
                .iter()
                .filter(|o| o.kind() == Some(resource.kind.as_str()))
                .filter(|o| namespace.is_none() || o.namespace() == namespace)
                .filter(|o| {
                    let have = o.labels();
                    labels.iter().all(|(k, v)| have.get(k) == Some(v))
                })
                .filter(|o| {
                    fields.iter().all(|(k, v)| {
                        let pointer = format!("/{}", k.replace('.', "/"));
                        o.str_at(&pointer) == Some(v.as_str())
                    })
                })
                .cloned()
                .collect()
        }
    }

    impl Cluster for FakeCluster {
        fn discover(&self) -> ClusterFuture<'_, Vec<ApiResource>> {
            self.record("discover".to_owned());
            Box::pin(async { Ok(Self::resources()) })
        }

        fn list<'a>(
            &'a self,
            resource: &'a ApiResource,
            namespace: Option<&'a str>,
            label_selector: Option<&'a str>,
            field_selector: Option<&'a str>,
        ) -> ClusterFuture<'a, Vec<Object>> {
            self.record(format!(
                "list {} {}",
                resource.plural,
                namespace.unwrap_or("*")
            ));
            let out = self.matching(resource, namespace, label_selector, field_selector);
            Box::pin(async move { Ok(out) })
        }

        fn list_metadata<'a>(
            &'a self,
            resource: &'a ApiResource,
            namespace: Option<&'a str>,
            label_selector: Option<&'a str>,
        ) -> ClusterFuture<'a, Vec<Object>> {
            self.record(format!(
                "metadata {} {}",
                resource.plural,
                namespace.unwrap_or("*")
            ));
            let out = self
                .matching(resource, namespace, label_selector, None)
                .into_iter()
                .map(|o| {
                    Object(json!({
                        "apiVersion": o.api_version(),
                        "kind": o.kind(),
                        "metadata": o.pointer("/metadata").cloned().unwrap_or(Value::Null),
                    }))
                })
                .collect();
            Box::pin(async move { Ok(out) })
        }

        fn list_table<'a>(
            &'a self,
            resource: &'a ApiResource,
            namespace: Option<&'a str>,
            label_selector: Option<&'a str>,
            field_selector: Option<&'a str>,
        ) -> ClusterFuture<'a, Table> {
            self.record(format!(
                "table {} {}",
                resource.plural,
                namespace.unwrap_or("*")
            ));
            let objects = self.matching(resource, namespace, label_selector, field_selector);
            let column = |name: &str| TableColumn {
                name: name.to_owned(),
                type_: "string".to_owned(),
                format: String::new(),
                description: String::new(),
                priority: 0,
            };
            let table = Table {
                column_definitions: vec![column("Name"), column("Status")],
                rows: objects
                    .iter()
                    .map(|o| TableRow {
                        cells: vec![json!(o.name()), json!(b9s_graph::health::summarize(o).text)],
                        object: Some(Object(json!({"metadata": {
                            "name": o.name(), "namespace": o.namespace()
                        }}))),
                    })
                    .collect(),
                metadata: Value::Null,
            };
            Box::pin(async move { Ok(table) })
        }

        fn get<'a>(
            &'a self,
            resource: &'a ApiResource,
            namespace: Option<&'a str>,
            name: &'a str,
        ) -> ClusterFuture<'a, Object> {
            self.record(format!(
                "get {} {} {name}",
                resource.plural,
                namespace.unwrap_or("-")
            ));
            let found = self
                .matching(resource, namespace, None, None)
                .into_iter()
                .find(|o| o.name() == name);
            let what = format!("{} {name}", resource.plural);
            Box::pin(async move {
                found.ok_or_else(|| tool_error("NOT_FOUND", format!("{what} not found")))
            })
        }

        fn logs<'a>(
            &'a self,
            namespace: &'a str,
            pod: &'a str,
            options: &'a LogOptions,
        ) -> ClusterFuture<'a, Vec<String>> {
            let container = options.container.clone().unwrap_or_default();
            self.record(format!("logs {namespace}/{pod}/{container}"));
            let key = format!("{namespace}/{pod}/{container}");
            let lines = self
                .logs
                .lock()
                .unwrap()
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, lines)| lines.clone());
            Box::pin(async move {
                lines.ok_or_else(|| tool_error("NOT_FOUND", format!("no logs for {key}")))
            })
        }

        fn pod_metrics<'a>(
            &'a self,
            namespace: Option<&'a str>,
        ) -> ClusterFuture<'a, Option<Vec<Value>>> {
            self.record(format!("metrics pods {}", namespace.unwrap_or("*")));
            Box::pin(async {
                Ok(Some(vec![
                    json!({"namespace": "shop", "name": "web-1", "cpu": "250m", "memory": "300Mi"}),
                ]))
            })
        }

        fn node_metrics(&self) -> ClusterFuture<'_, Option<Vec<Value>>> {
            self.record("metrics nodes".to_owned());
            Box::pin(async {
                Ok(Some(vec![
                    json!({"name": "node-1", "cpu": "900m", "memory": "3000Mi"}),
                ]))
            })
        }

        fn access_review<'a>(&'a self, spec: &'a Value) -> ClusterFuture<'a, Value> {
            self.record(format!("review {spec}"));
            let allowed = spec.pointer("/resourceAttributes/verb") == Some(&json!("get"));
            Box::pin(async move { Ok(json!({"status": {"allowed": allowed}})) })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_expired_sign_in_says_so() {
        let error = b9s_kube::Error::Auth(b9s_kube::auth::AuthError::SignInRequired(Box::new(
            b9s_kube::SignInRequired {
                message: "Token has expired and refresh failed".to_owned(),
                command: ["aws", "sso", "login", "--profile", "shop-dev"]
                    .map(str::to_owned)
                    .to_vec(),
                profile: Some("shop-dev".to_owned()),
                env: vec![("AWS_PROFILE".to_owned(), "hunter2".to_owned())],
            },
        )));
        let tool = kube_error(error);
        assert_eq!(tool.code, "SIGN_IN_REQUIRED");
        assert!(tool.message.contains("aws sso login --profile shop-dev"));
        assert!(!tool.message.contains("hunter2"));
    }
}
