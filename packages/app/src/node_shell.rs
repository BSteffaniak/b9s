//! A shell on a node (`s` on a Node, k9s's node shell).
//!
//! A privileged pod scheduled on that node (`hostPID`, `hostNetwork`, `hostIPC`,
//! `privileged`) whose one container runs `nsenter -t 1 -m -u -i -n -p --
//! sh`, a root shell in the node's own namespaces, attached in b9s's
//! terminal pane.
//!
//! * Off unless the context turns it on (`[context.<name>] node_shell =
//!   true`, k9s's feature gate); without it, `s` says how.
//! * A write: the confirmation says it creates a privileged pod on the
//!   node and shows the pod as the server's dry run of the create returns
//!   it. Protected contexts need the name typed; read-only refuses it. The
//!   assistant has no tool for it.
//! * The image is `[ui] node_shell_image` (`busybox:1.36` by default), the
//!   namespace `[ui] node_shell_namespace` (`default`); neither is read
//!   from project files.
//! * The pod carries the label `b9s.dev/node-shell=true` (a leftover is
//!   found with `-l b9s.dev/node-shell=true`). It is deleted when its
//!   session ends or is closed, and (best effort, a few seconds at most)
//!   when b9s exits ([`cleanup`]).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use b9s_kube::models::Object;
use b9s_kube::{DeleteOptions, builtin};
use b9s_theme::Tone;
use bmux_tui_runtime::{Command, Update};
use serde_json::{Value, json};

use crate::actions::AppAction;
use crate::msg::Msg;
use crate::state::App;
use crate::writes::{KubeApi, LineTone, PreviewLine};

/// The label every node shell pod carries.
pub const LABEL: &str = "b9s.dev/node-shell";
/// The container's name.
pub const CONTAINER: &str = "shell";
/// How long the pod may take to start.
pub const START_TIMEOUT: Duration = Duration::from_secs(120);
/// How long b9s waits on exit for leftover pods to be deleted.
pub const EXIT_TIMEOUT: Duration = Duration::from_secs(4);

/// A node shell to start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeShellPlan {
    /// The node.
    pub node: String,
    /// The pod's namespace.
    pub namespace: String,
    /// The pod's name.
    pub pod: String,
    /// The image.
    pub image: String,
    /// The pod, as it is created.
    pub object: Value,
}

/// A node shell pod b9s created and has not deleted yet.
#[derive(Debug, Clone)]
pub struct Leftover {
    /// The requests to delete it with.
    pub api: Arc<dyn KubeApi>,
    /// Its namespace.
    pub namespace: String,
    /// Its name.
    pub pod: String,
}

/// The node shells b9s runs.
#[derive(Debug, Default)]
pub struct NodeShells {
    /// The pods not deleted yet (shared with the exit cleanup).
    pub leftovers: Arc<Mutex<Vec<Leftover>>>,
    /// Sessions that run in a node shell pod: session id → (namespace,
    /// pod, node).
    pub sessions: std::collections::BTreeMap<u64, (String, String, String)>,
}

/// The pod's name for `node`: `b9s-node-shell-<node>-<suffix>`, a valid
/// object name.
#[must_use]
pub fn pod_name(node: &str, suffix: u64) -> String {
    let mut clean: String = node
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    clean.truncate(40);
    let clean = clean.trim_matches('-');
    format!("b9s-node-shell-{clean}-{:05x}", suffix & 0xf_ffff)
}

/// The privileged pod that runs a shell on `node`.
#[must_use]
pub fn pod(node: &str, namespace: &str, name: &str, image: &str) -> Value {
    json!({
        "apiVersion": "v1",
        "kind": "Pod",
        "metadata": {
            "name": name,
            "namespace": namespace,
            "labels": {
                LABEL: "true",
                "app.kubernetes.io/managed-by": "b9s",
            },
            "annotations": {"b9s.dev/node": node},
        },
        "spec": {
            "nodeName": node,
            "hostPID": true,
            "hostNetwork": true,
            "hostIPC": true,
            "restartPolicy": "Never",
            "terminationGracePeriodSeconds": 0,
            "tolerations": [{"operator": "Exists"}],
            "containers": [{
                "name": CONTAINER,
                "image": image,
                "command": ["nsenter", "-t", "1", "-m", "-u", "-i", "-n", "-p", "--", "sh"],
                "stdin": true,
                "stdinOnce": true,
                "tty": true,
                "securityContext": {"privileged": true},
            }],
        },
    })
}

/// The confirmation's lines (before the dry run).
#[must_use]
pub fn preview_lines(plan: &NodeShellPlan) -> Vec<PreviewLine> {
    vec![
        PreviewLine::new(
            LineTone::Warning,
            format!("Creates a PRIVILEGED pod on node {}", plan.node),
        ),
        PreviewLine::new(
            LineTone::Warning,
            "hostPID, hostNetwork, hostIPC, privileged: nsenter -t 1 into the node as root",
        ),
        PreviewLine::text(format!("pod: {}/{}", plan.namespace, plan.pod)),
        PreviewLine::text(format!("image: {}", plan.image)),
        PreviewLine::text("Anything typed runs on the node as root."),
        PreviewLine::new(
            LineTone::Muted,
            "The pod is deleted when the shell ends or closes, and when b9s exits.",
        ),
        PreviewLine::new(
            LineTone::Muted,
            format!("Leftovers: kubectl get pods -A -l {LABEL}=true"),
        ),
    ]
}

/// Dry-run the create and show the pod as the server would store it.
pub async fn check(api: &dyn KubeApi, plan: &NodeShellPlan) -> crate::writes::Checked {
    match api
        .create(&builtin::pods(), Some(&plan.namespace), &plan.object, true)
        .await
    {
        Ok(created) => {
            let mut lines = Vec::new();
            let mut shown = b9s_kube::apply::comparable(&created);
            if let Some(object) = shown.as_object_mut() {
                object.remove("status");
            }
            lines.extend(
                b9s_yaml::to_string(&shown)
                    .lines()
                    .map(|l| PreviewLine::new(LineTone::Muted, format!("  {l}"))),
            );
            crate::writes::Checked {
                lines,
                blocked: None,
            }
        }
        Err(error) => crate::writes::Checked {
            lines: vec![PreviewLine::new(
                LineTone::Error,
                format!("✗ pod/{}: {error}", plan.pod),
            )],
            blocked: Some("the server refused it in the dry run".to_owned()),
        },
    }
}

/// Wait until the pod's shell runs: `Ok` once its container runs.
///
/// # Errors
///
/// * Why not: it failed, ended, or took longer than [`START_TIMEOUT`]
pub async fn wait_running(api: &dyn KubeApi, namespace: &str, pod: &str) -> Result<(), String> {
    let started = std::time::Instant::now();
    loop {
        let object = api
            .get(&builtin::pods(), Some(namespace), pod)
            .await
            .map_err(|e| e.to_string())?;
        match running(&object) {
            Some(Ok(())) => return Ok(()),
            Some(Err(why)) => return Err(why),
            None => {}
        }
        if started.elapsed() > START_TIMEOUT {
            return Err(format!(
                "pod/{pod} did not start within {}s",
                START_TIMEOUT.as_secs()
            ));
        }
        switchy_async::time::sleep(Duration::from_millis(750)).await;
    }
}

/// Whether the pod's shell runs (`Some(Ok)`), cannot (`Some(Err)`), or not
/// yet (`None`).
#[must_use]
pub fn running(pod: &Object) -> Option<Result<(), String>> {
    if let Some(phase @ ("Failed" | "Succeeded")) = pod.str_at("/status/phase") {
        return Some(Err(format!("pod/{} ended ({phase})", pod.name())));
    }
    let status = pod
        .pointer("/status/containerStatuses")
        .and_then(Value::as_array)
        .and_then(|s| s.first())?;
    if status.pointer("/state/running").is_some() {
        return Some(Ok(()));
    }
    let reason = status
        .pointer("/state/waiting/reason")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if matches!(
        reason,
        "ErrImagePull" | "ImagePullBackOff" | "InvalidImageName" | "CreateContainerError"
    ) {
        return Some(Err(format!("pod/{}: {reason}", pod.name())));
    }
    None
}

/// Delete a node shell pod (grace 0; already gone is fine).
///
/// # Errors
///
/// * The server's refusal
pub async fn delete(api: &dyn KubeApi, namespace: &str, pod: &str) -> Result<(), String> {
    let options = DeleteOptions {
        propagation: None,
        grace_period_seconds: Some(0),
        precondition_uid: None,
        precondition_resource_version: None,
    };
    match api
        .delete(&builtin::pods(), Some(namespace), pod, &options, false)
        .await
    {
        Ok(_) => Ok(()),
        Err(e) if e.is_not_found() => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

/// Delete what node shells left (b9s is exiting), at most
/// [`EXIT_TIMEOUT`] in all; best effort.
pub async fn cleanup(leftovers: &Mutex<Vec<Leftover>>) {
    let pods = leftovers
        .lock()
        .map_or_else(|_| Vec::new(), |mut l| std::mem::take(&mut *l));
    if pods.is_empty() {
        return;
    }
    let deletes = pods
        .iter()
        .map(|p| delete(p.api.as_ref(), &p.namespace, &p.pod))
        .collect();
    let _ = switchy_async::time::timeout(EXIT_TIMEOUT, crate::writes::bounded(deletes, 8)).await;
}

impl App {
    /// The selected Node (the table's cursor or the graph's selection).
    #[must_use]
    pub fn selected_k8s_node(&self) -> Option<String> {
        self.write_targets()
            .into_iter()
            .find(|t| t.is("", "Node"))
            .map(|t| t.name)
    }

    /// `s` on a Node: ask to start a node shell (or say how to allow it).
    pub fn open_node_shell(&mut self, node: &str) -> Update<Msg> {
        if !self.context.node_shell {
            let context = self.context_label().to_owned();
            self.toast(
                Tone::Info,
                format!(
                    "The node shell is off for {context}: it runs a privileged pod on the node. Allow it with node_shell = true under [context.\"{context}\"] in config.toml"
                ),
            );
            return Update::redraw();
        }
        let namespace = self.config.ui.node_shell_namespace.clone();
        let image = self.config.ui.node_shell_image.clone();
        let suffix = self.next_stream() ^ u64::try_from(self.now().unix_seconds()).unwrap_or(0);
        let name = pod_name(node, suffix);
        let object = pod(node, &namespace, &name, &image);
        self.request_action(
            AppAction::NodeShell(Box::new(NodeShellPlan {
                node: node.to_owned(),
                namespace,
                pod: name,
                image,
                object,
            })),
            None,
        )
    }

    /// Create the pod (confirmed).
    pub(crate) fn start_node_shell(&mut self, plan: NodeShellPlan) -> Update<Msg> {
        let Some(api) = self.write_api() else {
            self.toast(Tone::Warning, "Not connected");
            return Update::redraw();
        };
        self.toast(
            Tone::Info,
            format!("Starting a shell on node {} (pod {})…", plan.node, plan.pod),
        );
        Update::redraw().with_command(Command::concurrent(async move {
            let result = api
                .create(&builtin::pods(), Some(&plan.namespace), &plan.object, false)
                .await
                .map(|_| ())
                .map_err(|e| e.to_string());
            Some(Msg::NodeShellCreated {
                plan: Box::new(plan),
                result,
            })
        }))
    }

    /// The pod was created (or not): wait for it to run.
    pub fn on_node_shell_created(
        &mut self,
        plan: NodeShellPlan,
        result: Result<(), String>,
    ) -> Update<Msg> {
        if let Err(e) = result {
            self.toast(Tone::Error, format!("Node shell on {}: {e}", plan.node));
            return Update::redraw();
        }
        let Some(api) = self.write_api() else {
            return Update::none();
        };
        if let Ok(mut leftovers) = self.node_shells.leftovers.lock() {
            leftovers.push(Leftover {
                api: Arc::clone(&api),
                namespace: plan.namespace.clone(),
                pod: plan.pod.clone(),
            });
        }
        Update::redraw().with_command(Command::concurrent(async move {
            let result = wait_running(api.as_ref(), &plan.namespace, &plan.pod).await;
            Some(Msg::NodeShellReady {
                plan: Box::new(plan),
                result,
            })
        }))
    }

    /// The pod runs (or will not): attach to its shell.
    pub fn on_node_shell_ready(
        &mut self,
        plan: NodeShellPlan,
        result: Result<(), String>,
    ) -> Update<Msg> {
        if let Err(e) = result {
            self.toast(Tone::Error, format!("Node shell on {}: {e}", plan.node));
            return self.delete_node_shell(&plan.namespace, &plan.pod);
        }
        let update = self.start_session(crate::streams::ExecPlan {
            kind: crate::streams::SessionKind::Attach,
            namespace: plan.namespace.clone(),
            pod: plan.pod.clone(),
            container: Some(CONTAINER.to_owned()),
            command: Vec::new(),
        });
        if let Some(session) = self.shell.as_ref().and_then(|p| p.sessions.last()) {
            self.node_shells
                .sessions
                .insert(session.id, (plan.namespace, plan.pod, plan.node));
        }
        update
    }

    /// A session ended or closed: delete its node shell pod, if it ran in
    /// one.
    pub(crate) fn node_shell_session_done(&mut self, id: u64) -> Update<Msg> {
        match self.node_shells.sessions.remove(&id) {
            Some((namespace, pod, _)) => self.delete_node_shell(&namespace, &pod),
            None => Update::none(),
        }
    }

    /// The node a session's pod shells into, if it is a node shell.
    #[must_use]
    pub fn node_of_session(&self, id: u64) -> Option<&str> {
        self.node_shells
            .sessions
            .get(&id)
            .map(|(_, _, node)| node.as_str())
    }

    /// Delete a node shell pod (in the background; reported only when it
    /// fails).
    fn delete_node_shell(&self, namespace: &str, pod: &str) -> Update<Msg> {
        let Some(api) = self.write_api() else {
            return Update::none();
        };
        let (namespace, pod) = (namespace.to_owned(), pod.to_owned());
        Update::none().with_command(Command::concurrent(async move {
            let result = delete(api.as_ref(), &namespace, &pod).await;
            Some(Msg::NodeShellDeleted {
                namespace,
                pod,
                result,
            })
        }))
    }

    /// A node shell pod was deleted (or not).
    pub fn on_node_shell_deleted(
        &mut self,
        namespace: &str,
        pod: &str,
        result: Result<(), String>,
    ) -> Update<Msg> {
        match result {
            Ok(()) => {
                if let Ok(mut leftovers) = self.node_shells.leftovers.lock() {
                    leftovers.retain(|l| !(l.namespace == namespace && l.pod == pod));
                }
                Update::none()
            }
            Err(e) => {
                self.toast(
                    Tone::Error,
                    format!(
                        "Could not delete node shell pod {namespace}/{pod}: {e} (kubectl delete pod -n {namespace} {pod})"
                    ),
                );
                Update::redraw()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pod_is_privileged_on_the_node_and_labelled() {
        let name = pod_name("Node-1.example.com", 0x1_2345);
        assert_eq!(name, "b9s-node-shell-node-1-example-com-12345");
        let pod = pod("node-1", "default", &name, "busybox:1.36");
        assert_eq!(pod["spec"]["nodeName"], "node-1");
        assert_eq!(pod["spec"]["hostPID"], true);
        assert_eq!(pod["spec"]["hostNetwork"], true);
        assert_eq!(pod["metadata"]["labels"][LABEL], "true");
        let container = &pod["spec"]["containers"][0];
        assert_eq!(container["securityContext"]["privileged"], true);
        assert_eq!(container["image"], "busybox:1.36");
        assert_eq!(container["command"][0], "nsenter");
        assert_eq!(container["stdinOnce"], true);
        let long = pod_name(&"n".repeat(300), 1);
        assert!(long.len() < 63, "{long}");
    }

    #[test]
    fn running_waits_for_the_container() {
        let pod = |status: Value| Object(json!({"metadata": {"name": "p"}, "status": status}));
        assert_eq!(running(&pod(json!({"phase": "Pending"}))), None);
        assert_eq!(
            running(&pod(
                json!({"phase": "Running", "containerStatuses": [{"state": {"running": {}}}]})
            )),
            Some(Ok(()))
        );
        assert!(matches!(
            running(&pod(json!({"phase": "Pending", "containerStatuses": [{"state": {"waiting": {"reason": "ImagePullBackOff"}}}]}))),
            Some(Err(e)) if e.contains("ImagePullBackOff")
        ));
        assert!(matches!(
            running(&pod(json!({"phase": "Succeeded"}))),
            Some(Err(_))
        ));
    }
}
