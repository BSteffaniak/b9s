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
    /// The selected object, fetched whole (keyed by its uid).
    Object {
        /// Which object.
        key: String,
        /// It, or why not.
        result: Result<Box<Object>, String>,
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
}
