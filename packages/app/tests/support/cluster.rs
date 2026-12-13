//! A fake connection for the performance tests: a context `staging` whose
//! cluster is never talked to, with the kinds the graph relates.

use b9s_app::msg::Msg;
use b9s_app::{App, Launch};
use b9s_kube::models::{ApiResource, Timestamp};

/// Every namespace of context `staging` (its settings' namespace is
/// `shop`).
pub fn launch() -> Launch {
    let mut config = b9s_config::Config::default();
    config.context.insert(
        "staging".to_owned(),
        b9s_config::ContextSettings {
            namespace: Some("shop".to_owned()),
            ..b9s_config::ContextSettings::default()
        },
    );
    Launch {
        config,
        context: Some("staging".to_owned()),
        // Every namespace: the synthetic cluster spreads over twelve.
        namespace: None,
        ..Launch::default()
    }
}

/// A listable, watchable kind.
pub fn resource(group: &str, kind: &str, plural: &str, namespaced: bool) -> ApiResource {
    ApiResource {
        group: group.to_owned(),
        version: "v1".to_owned(),
        kind: kind.to_owned(),
        plural: plural.to_owned(),
        singular: kind.to_ascii_lowercase(),
        short_names: Vec::new(),
        namespaced,
        verbs: vec!["get".to_owned(), "list".to_owned(), "watch".to_owned()],
        categories: Vec::new(),
    }
}

/// Connect `app` to a cluster that is never talked to.
pub fn connect(app: &mut App) {
    let config = b9s_kube::Kubeconfig::from_yaml(
        "apiVersion: v1
kind: Config
clusters:
- name: example
  cluster:
    server: https://example.com
contexts:
- name: staging
  context:
    cluster: example
    user: example
users:
- name: example
  user:
    token: not-a-real-token
",
        None,
    )
    .expect("kubeconfig");
    let client = b9s_kube::Client::from_kubeconfig(&config, "staging").expect("client");
    app.clock = Some(Timestamp::parse("2026-12-01T12:00:00Z").expect("timestamp"));
    let _ = app.connect();
    let generation = app.cluster.generation;
    let _ = app.on_message(Msg::Connected {
        generation,
        contexts: vec!["staging".to_owned()],
        result: Ok(Box::new(b9s_app::cluster::Connected {
            client,
            version: "v1.31.2".to_owned(),
            resources: vec![
                resource("", "Pod", "pods", true),
                resource("", "Service", "services", true),
                resource("", "ConfigMap", "configmaps", true),
                resource("", "Secret", "secrets", true),
                resource("", "PersistentVolumeClaim", "persistentvolumeclaims", true),
                resource("", "PersistentVolume", "persistentvolumes", false),
                resource("", "Node", "nodes", false),
                resource("apps", "Deployment", "deployments", true),
                resource("apps", "ReplicaSet", "replicasets", true),
                resource("networking.k8s.io", "Ingress", "ingresses", true),
                resource("storage.k8s.io", "StorageClass", "storageclasses", false),
            ],
        })),
    });
}
