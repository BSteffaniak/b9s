//! Runtime messages: results of background work and notifications.
//!
//! Adapted from bdag's `msg.rs`.

use b9s_kube::models::Object;

/// A message delivered to the program.
#[derive(Debug)]
pub enum Msg {
    /// Kick off initial work (the config watcher, connecting).
    Start,
    /// The appearance watcher has a new appearance.
    Appearance,
    /// Terminal input failed.
    InputError(std::io::Error),
    /// The config files changed and were loaded again.
    ConfigReloaded(Result<Box<b9s_config::Loaded>, String>),
    /// Connecting finished (for connection `generation`).
    Connected {
        /// The connection it is for.
        generation: u64,
        /// Every context in the kubeconfig.
        contexts: Vec<String>,
        /// What was found, or why not.
        result: Result<Box<crate::cluster::Connected>, crate::cluster::ConnectError>,
    },
    /// A feed has news.
    Feed(Box<crate::source::FeedUpdate>),
    /// When the AWS SSO sign-in behind the context's exec plugin expires (for
    /// connection `generation`; `None`: not known).
    SsoExpiry {
        /// The connection it is for.
        generation: u64,
        /// The expiry, as the AWS CLI's files say.
        expiry: Option<Box<b9s_kube::aws_sso::SsoExpiry>>,
    },
    /// A finished sign-in's tab may close now.
    SignInPaneDone {
        /// Its session.
        session: u64,
    },
    /// The selected object, fetched whole (keyed by its uid).
    Object {
        /// Which object.
        key: String,
        /// It, or why not.
        result: Result<Box<Object>, String>,
    },
    /// `argocd-cm`'s tracking settings (for connection `generation`).
    ArgoConfig {
        /// The connection it is for.
        generation: u64,
        /// The settings, or why not.
        result: Result<b9s_kube::models::argo::Tracking, String>,
    },
    /// What the detail lists beside its object (a `Rollout`'s
    /// `AnalysisRuns`, an `ApplicationSet`'s apps).
    Related {
        /// Which object.
        key: String,
        /// The objects, or why not.
        result: Result<Vec<Object>, String>,
    },
    /// A large graph laid out in the background.
    GraphLayout {
        /// The graph it was laid out from.
        graph: std::sync::Arc<b9s_graph::ResourceGraph>,
        /// The layout (keyed by its input: stale ones are dropped).
        layout: std::sync::Arc<b9s_graph::Layout>,
    },
    /// The selected object's events (keyed by its uid).
    ObjectEvents {
        /// Which object.
        key: String,
        /// Its events, or why not.
        result: Result<Vec<Object>, String>,
    },
    /// The pods of a logs pane were found (for stream `stream`).
    LogsResolved {
        /// The stream it is for.
        stream: u64,
        /// The pods, or why not.
        result: Result<Vec<crate::streams::PodInfo>, String>,
    },
    /// A logs stream has news.
    Logs {
        /// The stream it is for.
        stream: u64,
        /// What happened.
        event: crate::streams::LogEvent,
    },
    /// The selection settled: the Logs tab follows it.
    LogsFollow,
    /// Time to open a logs stream that ended again.
    LogsReconnect {
        /// The stream that ended.
        stream: u64,
    },
    /// A shell session has news.
    Shell {
        /// The session.
        session: u64,
        /// What happened.
        event: crate::streams::ShellEvent,
    },
    /// An object a shell or a forward needs arrived whole.
    Fetched {
        /// What it was fetched for.
        purpose: crate::streams::Fetch,
        /// What was asked for.
        target: Box<crate::streams::StreamTarget>,
        /// It, or why not.
        result: Result<Box<Object>, String>,
    },
    /// A port-forward started, or could not.
    ForwardStarted {
        /// The forward.
        id: u64,
        /// Its listener, or why not.
        result: Result<crate::streams::Started, String>,
    },
    /// A write's dry run finished (for confirmation `id`).
    Checked {
        /// The confirmation it is for.
        id: u64,
        /// What the server answered.
        checked: crate::writes::Checked,
    },
    /// The pager lent the terminal closed.
    Paged {
        /// How it went.
        result: Result<(), String>,
    },
    /// What uses an object (`U`) was found (or not).
    UsedBy {
        /// The object.
        target: Box<crate::writes::Target>,
        /// The users and the kinds not listed, or why not.
        result: Result<(Vec<b9s_graph::used_by::User>, Vec<String>), String>,
    },
    /// A node shell's pod was created (or not).
    NodeShellCreated {
        /// The node shell.
        plan: Box<crate::node_shell::NodeShellPlan>,
        /// Created, or why not.
        result: Result<(), String>,
    },
    /// A node shell's pod runs (or will not).
    NodeShellReady {
        /// The node shell.
        plan: Box<crate::node_shell::NodeShellPlan>,
        /// Running, or why not.
        result: Result<(), String>,
    },
    /// A node shell's pod was deleted (or not).
    NodeShellDeleted {
        /// Its namespace.
        namespace: String,
        /// The pod.
        pod: String,
        /// Deleted, or why not.
        result: Result<(), String>,
    },
    /// A write finished.
    Written {
        /// What was written.
        write: Box<crate::writes::Write>,
        /// How each target went.
        outcomes: Vec<crate::writes::Outcome>,
        /// The assistant's calls waiting for it.
        replies: Vec<b9s_assistant_models::Reply>,
    },
    /// A followed workload (or Job) as it is now (`None`: gone).
    Followed {
        /// The follow.
        id: u64,
        /// The object.
        object: Option<Box<Object>>,
    },
    /// An object a write needs arrived whole.
    WriteFetched {
        /// What it was fetched for.
        purpose: crate::write_ui::WriteFetch,
        /// What was asked for.
        target: Box<crate::writes::Target>,
        /// It, or why not.
        result: Result<Box<Object>, String>,
    },
    /// The editor closed.
    Edited {
        /// The edit.
        session: Box<crate::write_ui::EditSession>,
        /// The file's text, or why not.
        result: Result<String, String>,
    },
    /// One of your commands ended.
    CommandFinished(Box<crate::usercmd::Finished>),
    /// Metrics were polled.
    Metrics(Box<crate::metrics::MetricsUpdate>),
    /// A Helm release's revisions, decoded (keyed by the detail's key).
    Release {
        /// Which release.
        key: String,
        /// What it was fetched for.
        purpose: crate::helm::Purpose,
        /// It, or why not.
        result: Result<Box<crate::helm::ReleaseDetail>, String>,
    },
    /// Roles and bindings arrived for an RBAC question.
    Rbac {
        /// The question.
        question: Box<crate::rbac_ui::Question>,
        /// Every role and binding, or why not.
        result: Result<Vec<Object>, String>,
    },
    /// The server answered "can I".
    CanI {
        /// What was asked.
        asked: String,
        /// The access review and the rules review, or why not.
        result: Box<Result<(serde_json::Value, Option<serde_json::Value>), String>>,
    },
    /// Manifests to apply were read and planned.
    ApplyLoaded {
        /// What was asked for.
        path: String,
        /// The objects, or why not.
        result: Result<Vec<crate::writes::Target>, String>,
    },
    /// The assistant reported something.
    Assistant(b9s_assistant_models::AssistantEvent),
    /// Attaching the assistant finished.
    #[cfg(feature = "assistant")]
    AssistantAttached(Result<b9s_assistant::Assistant, String>),
    /// An action the assistant asked for is ready to preview or confirm.
    #[cfg(feature = "assistant")]
    AssistantPrepared {
        /// Perform it (else preview it).
        act: bool,
        /// b9s's action, or why not.
        prepared: Result<Box<crate::assistant_host::Prepared>, String>,
        /// Where the answer goes.
        reply: b9s_assistant_models::Reply,
    },
    /// A command the assistant ran in a container finished.
    Executed {
        /// What ran.
        label: String,
        /// Its exit code, or why it could not run.
        result: Result<Option<i32>, String>,
    },
}
