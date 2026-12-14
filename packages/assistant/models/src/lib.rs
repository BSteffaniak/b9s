// Copied from bdag (packages/assistant/models/src/lib.rs); `Screen`, `Target`,
// `ScreenSummary`, `AppAction` and `HostQuery` rewritten for Kubernetes. Keep the rest
// in sync until a shared crate is extracted.
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

//! The contract between the `b9s` TUI (`b9s_app`) and its assistant
//! (`b9s_assistant`).
//!
//! * The assistant's tools ask the app for what only the app knows (what is
//!   on screen, its port-forwards, how it describes an object) and ask it to
//!   act (navigate, or run a write through the app's confirm modal) with
//!   [`HostRequest`]s.
//! * The app renders conversations from [`Transcript`]s, a display-friendly
//!   projection of Bcode's session snapshots, so the UI never depends on
//!   Bcode's wire types.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;

/// The app's tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Screen {
    /// Resource tables (any kind) and the graph.
    Resources,
    /// Cluster events.
    Events,
    /// Port-forwards started from b9s.
    PortForwards,
    /// The context at a glance: nodes, pods, problems.
    Overview,
}

/// Somewhere the assistant can take the user's screen. Never another
/// context: switching contexts is the user's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Target {
    /// A kind's table, optionally in a namespace and filtered.
    Kind {
        /// The kind (`pods`, `deploy`, `Deployment`, `ingresses.networking.k8s.io`).
        kind: String,
        /// The namespace (`None`: as shown now; `""`: every namespace).
        #[serde(default)]
        namespace: Option<String>,
        /// A b9s filter (`status:crashloop label:app=web`).
        #[serde(default)]
        filter: Option<String>,
    },
    /// One object, with a Detail tab.
    Object {
        /// Its kind.
        kind: String,
        /// Its namespace (`None` for cluster-scoped objects).
        #[serde(default)]
        namespace: Option<String>,
        /// Its name.
        name: String,
        /// `describe`, `yaml`, `events`, `logs` (default: `describe`).
        #[serde(default)]
        tab: Option<String>,
    },
    /// The graph, with a b9s graph selection (`+deploy/web+`).
    Graph {
        /// The selection (`None`: the whole graph).
        #[serde(default)]
        selection: Option<String>,
    },
    /// A tab.
    Screen {
        /// The tab.
        screen: Screen,
    },
}

/// What the user is looking at, for the assistant's context and its
/// `read_screen` tool.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenSummary {
    /// The kubeconfig context.
    pub context: String,
    /// Whether writes in this context need its name typed.
    pub protected: bool,
    /// Whether writes are refused (`--read-only`, the context's setting).
    pub read_only: bool,
    /// The assistant's access here: `off`, `read` or `full`.
    pub access: String,
    /// The namespace shown (`None`: every namespace).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    /// The active tab.
    pub screen: Option<Screen>,
    /// The kind on the Resources tab (`deployments.apps`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// Table or graph.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<String>,
    /// The tab's filter text.
    pub filter: String,
    /// The selected object (`shop/deployment/web`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected: Option<String>,
    /// The Detail tab shown for the selection (`describe`, `logs`, …).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// A few visible rows, one line each (for orientation, not data).
    pub visible: Vec<String>,
    /// Extra facts about the selection, the logs, the graph, one per line.
    pub facts: Vec<String>,
    /// The marked rows (capped; `marked_total` says how many there are).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub marked: Vec<String>,
    /// How many rows are marked.
    #[serde(default)]
    pub marked_total: usize,
    /// What the user did in b9s this session, newest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent: Vec<String>,
}

/// One object a write names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObjectRef {
    /// Its kind (`deployment`, `deploy`, `cronjobs.batch`).
    pub kind: String,
    /// Its namespace (`None`: cluster-scoped, or the namespace shown).
    #[serde(default)]
    pub namespace: Option<String>,
    /// Its name.
    pub name: String,
}

/// A write the assistant asks the app to perform. The app previews it
/// (the server's dry run), shows its confirm modal, and runs it through the
/// same code path as its own keys; the user can always decline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum AppAction {
    /// Delete objects.
    Delete {
        /// What.
        objects: Vec<ObjectRef>,
        /// `background` (default), `foreground` or `orphan`.
        #[serde(default)]
        propagation: Option<String>,
        /// Seconds of grace (`0` forces).
        #[serde(default)]
        grace_seconds: Option<i64>,
    },
    /// Set the replicas of workloads.
    Scale {
        /// What.
        objects: Vec<ObjectRef>,
        /// The replica count.
        replicas: u32,
    },
    /// `kubectl rollout restart`.
    RolloutRestart {
        /// What.
        objects: Vec<ObjectRef>,
    },
    /// Point a container at an image.
    SetImage {
        /// What.
        object: ObjectRef,
        /// The container.
        container: String,
        /// The image.
        image: String,
    },
    /// Add, change or remove labels or annotations.
    Meta {
        /// What.
        objects: Vec<ObjectRef>,
        /// Annotations, not labels.
        annotations: bool,
        /// `key` → value (`None`: remove).
        changes: BTreeMap<String, Option<String>>,
    },
    /// A JSON merge patch, shown as a diff of the object.
    Patch {
        /// What.
        object: ObjectRef,
        /// The merge patch.
        patch: serde_json::Value,
    },
    /// Server-side apply manifests (YAML or JSON, several documents).
    Apply {
        /// The manifests' text.
        manifest: String,
        /// Take fields other managers hold.
        #[serde(default)]
        force: bool,
    },
    /// Run a `CronJob` now.
    TriggerCronJob {
        /// The `CronJob`.
        object: ObjectRef,
    },
    /// Suspend (or resume) `CronJobs` (a merge patch of `spec.suspend`).
    SuspendCronJob {
        /// The `CronJobs`.
        objects: Vec<ObjectRef>,
        /// Suspend (`true`) or resume.
        suspend: bool,
    },
    /// Cordon (or uncordon) nodes.
    Cordon {
        /// Node names.
        nodes: Vec<String>,
        /// Cordon (`true`) or uncordon.
        cordon: bool,
    },
    /// Drain a node.
    Drain {
        /// The node.
        node: String,
        /// Evict pods no controller manages.
        #[serde(default)]
        force: bool,
        /// Evict pods with `emptyDir` volumes (their data is lost).
        #[serde(default)]
        delete_empty_dir_data: bool,
    },
    /// Evict pods.
    Evict {
        /// The pods.
        pods: Vec<ObjectRef>,
    },
    /// Forward a local port.
    PortForward {
        /// A pod, service or workload.
        object: ObjectRef,
        /// The remote port, by number or name.
        port: String,
        /// The local port (`None`: any free one).
        #[serde(default)]
        local_port: Option<u16>,
    },
    /// Stop a port-forward b9s started.
    StopPortForward {
        /// Its id (from `port_forwards`).
        id: u64,
    },
    /// Refresh an Argo CD app (the refresh annotation).
    ArgoRefresh {
        /// The app (an `Application`).
        app: ObjectRef,
        /// A hard refresh (the manifests generated again).
        #[serde(default)]
        hard: bool,
    },
    /// Sync an Argo CD app (its `operation`, as Argo CD's API server sets
    /// it).
    ArgoSync {
        /// The app.
        app: ObjectRef,
        /// Prune what git no longer has.
        #[serde(default)]
        prune: bool,
        /// Argo CD's own dry run.
        #[serde(default)]
        dry_run: bool,
        /// The revision (`None`: the target revision).
        #[serde(default)]
        revision: Option<String>,
        /// Only these managed objects (`group/kind/namespace/name`; empty:
        /// every one).
        #[serde(default)]
        resources: Vec<String>,
    },
    /// Roll an Argo CD app back to a history entry (refused while
    /// automated sync is on).
    ArgoRollback {
        /// The app.
        app: ObjectRef,
        /// The history entry's id.
        id: i64,
        /// Prune.
        #[serde(default)]
        prune: bool,
        /// Argo CD's own dry run.
        #[serde(default)]
        dry_run: bool,
    },
    /// Change an Argo CD app's sync policy: one of `automated`,
    /// `self_heal`, `prune`, on or off.
    ArgoSyncPolicy {
        /// The app.
        app: ObjectRef,
        /// `automated`, `self_heal` or `prune`.
        setting: String,
        /// On or off.
        enabled: bool,
    },
    /// An Argo Rollouts command on rollouts: `promote`, `promote_full`,
    /// `abort`, `retry`, `pause`, `resume`.
    Rollout {
        /// The rollouts.
        rollouts: Vec<ObjectRef>,
        /// The command.
        command: String,
    },
    /// Roll a Helm release back.
    HelmRollback {
        /// The release's namespace.
        namespace: String,
        /// The release.
        release: String,
        /// The revision to go back to.
        revision: u32,
    },
    /// Uninstall a Helm release.
    HelmUninstall {
        /// The release's namespace.
        namespace: String,
        /// The release.
        release: String,
    },
    /// Run a command in a container, without a terminal, and return its
    /// output.
    Exec {
        /// The pod.
        pod: ObjectRef,
        /// The container (`None`: the pod's default).
        #[serde(default)]
        container: Option<String>,
        /// The argv.
        command: Vec<String>,
    },
}

/// What the app renders for a tool (pure functions only the app has).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Render {
    /// `kubectl describe` of an object (Secret values never shown).
    Describe(Box<serde_json::Value>),
    /// The overview's summary and problems (nodes, pod counts, what is
    /// failing, warning events) of a namespace (`None`: every namespace).
    Problems {
        /// The namespace.
        namespace: Option<String>,
    },
}

/// A question an assistant tool asks the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostQuery {
    /// What is on screen.
    Screen,
    /// Navigate to a target (no confirmation; read-only).
    Open(Target),
    /// Render something only the app knows how to.
    Render(Render),
    /// The port-forwards b9s started.
    PortForwards,
    /// Preview a write without doing it (the server's dry run):
    /// `Ok(description)` or `Err(reason)`.
    Preview(AppAction),
    /// Perform a write after the user confirms in the app.
    Act(AppAction),
}

/// Where the app sends a [`HostQuery`]'s answer: JSON on success, or a
/// message the model can act on.
pub type Reply = oneshot::Sender<Result<serde_json::Value, String>>;

/// The other end of a [`Reply`]: the answer, once the app sends it.
pub type Answer = oneshot::Receiver<Result<serde_json::Value, String>>;

/// A reply channel (for tests and tools).
#[must_use]
pub fn reply_channel() -> (Reply, Answer) {
    oneshot::channel()
}

/// A [`HostQuery`] with its reply channel. The app always replies.
#[derive(Debug)]
pub struct HostRequest {
    /// The question.
    pub query: HostQuery,
    /// Where to send the answer.
    pub reply: Reply,
}

/// One display item of a conversation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TranscriptItem {
    /// The user's message.
    User {
        /// Text.
        text: String,
    },
    /// The assistant's reply (Markdown).
    Assistant {
        /// Text.
        text: String,
        /// Still streaming.
        streaming: bool,
    },
    /// Model reasoning (shown dimmed, collapsible).
    Reasoning {
        /// Text.
        text: String,
    },
    /// A tool call.
    Tool {
        /// Tool name (`b9s.get`, `filesystem.read`…).
        name: String,
        /// `running`, `done`, `error`, `denied`, `waiting`.
        status: String,
        /// One-line summary of the arguments.
        summary: String,
        /// Result excerpt (bounded).
        result: Option<String>,
    },
    /// A permission prompt waiting for the user.
    Permission {
        /// The request id to answer.
        request_id: String,
        /// Tool asking.
        tool: String,
        /// What it wants to do.
        summary: String,
    },
    /// A status note or error.
    Notice {
        /// Text.
        text: String,
        /// Whether it reports an error.
        error: bool,
    },
}

/// A conversation as the panel shows it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Transcript {
    /// Session id.
    pub session_id: String,
    /// Title.
    pub title: Option<String>,
    /// Items, oldest first.
    pub items: Vec<TranscriptItem>,
    /// A turn is running.
    pub turn_active: bool,
    /// Reasoning streaming right now.
    pub thinking: Option<String>,
    /// Model in use.
    pub model: Option<String>,
    /// Pending permission request ids (also present as items).
    pub pending_permissions: Vec<String>,
    /// Cost so far, formatted (`$0.12`), when known.
    pub cost: Option<String>,
    /// Session-level error.
    pub error: Option<String>,
}

/// A saved conversation for the history picker.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConversationSummary {
    /// Session id.
    pub session_id: String,
    /// Title.
    pub title: String,
    /// Last update (epoch seconds).
    pub updated: f64,
}

/// A model the user can pick.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelChoice {
    /// Provider id.
    pub provider: String,
    /// Model id.
    pub model: String,
    /// Display label.
    pub label: String,
    /// Reasoning efforts it accepts (`low`, `medium`, `high`, …), if any.
    #[serde(default)]
    pub efforts: Vec<String>,
    /// US dollars per million input tokens, when priced.
    #[serde(default)]
    pub input_usd_per_million: Option<f64>,
    /// US dollars per million output tokens, when priced.
    #[serde(default)]
    pub output_usd_per_million: Option<f64>,
}

impl ModelChoice {
    /// `provider/model`, how a choice is remembered.
    #[must_use]
    pub fn id(&self) -> String {
        if self.provider.is_empty() {
            self.model.clone()
        } else {
            format!("{}/{}", self.provider, self.model)
        }
    }
}

/// What the assistant reports to the app.
#[derive(Debug)]
pub enum AssistantEvent {
    /// Connected to Bcode (installed or embedded); models available.
    Ready {
        /// `installed` or `embedded`, with the version when known.
        runtime: String,
        /// Models to choose from.
        models: Vec<ModelChoice>,
    },
    /// Attaching failed; the panel shows why.
    Unavailable(String),
    /// A conversation changed (full snapshot; replaces the previous one).
    Transcript(Transcript),
    /// Saved conversations.
    Conversations(Vec<ConversationSummary>),
    /// A tool needs the app.
    Host(HostRequest),
    /// Another b9s instance took the conversation.
    ClaimLost(String),
    /// A non-fatal error (submit failed, …).
    Error(String),
}

/// Context the app attaches to each turn.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnContext {
    /// The screen (stored with the message).
    pub screen: ScreenSummary,
    /// Focused text for this turn only: the visible log excerpt (bounded by
    /// the app to a few KiB).
    pub focus: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn actions_and_targets_read_as_json() {
        let action: AppAction = serde_json::from_value(serde_json::json!({
            "action": "scale",
            "objects": [{"kind": "deploy", "namespace": "shop", "name": "web"}],
            "replicas": 3
        }))
        .unwrap();
        assert!(matches!(action, AppAction::Scale { replicas: 3, .. }));
        let target: Target = serde_json::from_value(
            serde_json::json!({"type": "graph", "selection": "+deploy/web"}),
        )
        .unwrap();
        assert_eq!(
            target,
            Target::Graph {
                selection: Some("+deploy/web".to_owned())
            }
        );
        let choice = ModelChoice {
            provider: "openai".to_owned(),
            model: "m".to_owned(),
            label: "M".to_owned(),
            efforts: Vec::new(),
            input_usd_per_million: None,
            output_usd_per_million: None,
        };
        assert_eq!(choice.id(), "openai/m");
    }
}
