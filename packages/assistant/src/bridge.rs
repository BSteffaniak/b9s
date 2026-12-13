// Copied from bdag (packages/assistant/src/bridge.rs); keep in sync until a shared
// crate is extracted. b9s's ids, origin key (the context) and settings.
//! Conversations as Bcode sessions, through Bcode's session bridge.
//!
//! [`attach`] starts the bridge of the Bcode `[assistant] runtime` selects
//! (`bcode_session_bridge_runtime`): an installed Bcode's bridge process
//! (without the kubeconfig credentials b9s hides) or the Bcode embedded in
//! b9s. b9s then registers its tools and the `b9s.ops` agent profile,
//! creates, lists and observes its sessions, and answers the tool calls
//! Bcode sends ([`Attached::serve`]). Bcode decides every call's permission
//! before b9s sees it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use b9s_assistant_models::{ConversationSummary, ModelChoice};
use b9s_config_models::BcodeRuntime;
use bcode_session_bridge::models::{
    AgentProfile, BridgeEvent, BridgeRequest, BridgeResponse, ContextBlock, Hello,
    ModelChoice as BridgeModel, Origin, OriginFilter, SessionSummary, SessionView, ToolOutcome,
    VersionRange, bounded_text,
};
use bcode_session_bridge::{BridgeClient, BridgeEvents};
pub use bcode_session_bridge_runtime::{ActiveRuntime, AttachError, NamedExecutable};
use bcode_session_bridge_runtime::{AutoPreference, RuntimeMode, RuntimeOptions};
use tokio::sync::mpsc;

use crate::AssistantError;
use crate::tools::ToolEnv;

/// b9s's application id in Bcode: the origin of its sessions and the
/// namespace of its tools and agent profile.
pub const APP_ID: &str = "b9s";
/// The agent profile b9s's conversations use.
pub const PROFILE_ID: &str = "b9s.ops";
/// Origin context key naming the kubeconfig context a conversation started in.
pub const ENV_KEY: &str = "context";
/// Longest origin context value Bcode accepts.
const MAX_CONTEXT_VALUE: usize = 256;
/// Most transcript items in each observed snapshot.
const OBSERVED_ITEMS: u32 = 200;
/// Sessions listed per page.
const LIST_PAGE: u32 = 100;
/// How long [`Attached::close`] waits for the bridge to exit.
const CLOSE_WAIT: Duration = Duration::from_secs(5);
/// How users name an installed Bcode, for messages.
const NAMING_HINT: &str = "`--bcode`, BCODE_BIN, or `[assistant] bcode`";

/// How to start the session bridge.
#[derive(Debug, Clone)]
pub struct AttachOptions {
    /// The installed Bcode named by `--bcode` and by `[assistant] bcode`;
    /// `BCODE_BIN` ranks between them.
    pub named: NamedExecutable,
    /// Environment variables removed before the bridge starts (and so from
    /// a Bcode daemon it starts), and from commands an embedded Bcode runs.
    pub remove_env: BTreeSet<String>,
    /// Environment variables set for an installed Bcode's bridge.
    pub env: BTreeMap<String, String>,
    /// Bridge protocol versions to offer.
    pub versions: VersionRange,
    /// Working directory of an installed Bcode's bridge (Bcode reads project
    /// configuration from there); b9s's own when `None`.
    pub directory: Option<PathBuf>,
}

impl Default for AttachOptions {
    fn default() -> Self {
        Self {
            named: NamedExecutable::default(),
            remove_env: BTreeSet::new(),
            env: BTreeMap::new(),
            versions: VersionRange::supported(),
            directory: None,
        }
    }
}

impl AttachOptions {
    /// The runtime crate's options for `runtime`. `auto` prefers the Bcode
    /// embedded in b9s: a `bcode` that merely happens to be on `PATH` is
    /// used only by a b9s built without one.
    fn runtime_options(self, runtime: BcodeRuntime) -> RuntimeOptions {
        RuntimeOptions {
            app: APP_ID.to_owned(),
            mode: match runtime {
                BcodeRuntime::Auto => RuntimeMode::Auto,
                BcodeRuntime::Installed => RuntimeMode::Installed,
                BcodeRuntime::Embedded => RuntimeMode::Embedded,
            },
            auto_preference: AutoPreference::Embedded,
            named: self.named,
            naming_hint: NAMING_HINT.to_owned(),
            private_env: self.remove_env,
            env: self.env,
            directory: self.directory,
            versions: self.versions,
            #[cfg(feature = "embedded-bcode")]
            embedded: Some(bcode_session_bridge_embedded::embedded()),
            #[cfg(not(feature = "embedded-bcode"))]
            embedded: None,
        }
    }
}

/// Something the bridge reported.
#[derive(Debug)]
pub enum Served {
    /// A complete snapshot of an observed session.
    Observation {
        /// The observation.
        observation_id: String,
        /// The snapshot.
        view: Box<SessionView>,
    },
    /// An observation ended; observe again to continue.
    ObservationEnded {
        /// The observation.
        observation_id: String,
        /// Why.
        reason: String,
    },
    /// The tools were lost (the daemon restarted) and registered again, or
    /// why that failed.
    Reattached(Result<(), String>),
    /// Another b9s claimed a session; its tool calls go there now.
    ClaimLost {
        /// The session.
        session_id: String,
    },
    /// The bridge closed.
    Closed,
}

/// A connection to Bcode. Cloning shares it.
#[derive(Debug, Clone)]
pub struct Attached {
    client: BridgeClient,
    claimed: Arc<Mutex<BTreeSet<String>>>,
    runtime: Arc<ActiveRuntime>,
    site: Option<Arc<str>>,
    /// Bcode's own tools the profile adds.
    bcode_tools: Arc<[String]>,
}

/// The origin of a conversation started in kubeconfig context `env`.
#[must_use]
pub fn origin(env: Option<&str>) -> Origin {
    Origin {
        app_id: APP_ID.to_owned(),
        display_name: Some(APP_ID.to_owned()),
        context: env
            .filter(|name| !name.is_empty())
            .map(|name| (ENV_KEY.to_owned(), bounded_text(name, MAX_CONTEXT_VALUE)))
            .into_iter()
            .collect(),
        background: false,
    }
}

/// The `b9s.ops` agent profile: Bcode's `build` agent with b9s's tools,
/// `bcode_tools` (Bcode's own, still subject to its permission policy) and
/// b9s's instructions.
#[must_use]
pub fn profile(site: Option<&str>, bcode_tools: &[String]) -> AgentProfile {
    AgentProfile {
        id: PROFILE_ID.to_owned(),
        name: "b9s ops".to_owned(),
        description: "b9s's Kubernetes operations assistant: investigates workloads, \
                      pods, logs, events and RBAC, and acts through b9s's confirmations"
            .to_owned(),
        base_agent: "build".to_owned(),
        instructions: crate::context::instructions(site, bcode_tools),
        tools: {
            // Bcode rejects a profile that names a tool twice.
            let mut tools: Vec<String> = crate::tools::descriptors()
                .into_iter()
                .map(|tool| tool.name)
                .collect();
            for tool in bcode_tools {
                if !tools.contains(tool) {
                    tools.push(tool.clone());
                }
            }
            tools
        },
    }
}

/// A Bcode session as the history list shows it.
#[must_use]
pub fn conversation_summary(session: &SessionSummary) -> ConversationSummary {
    #[allow(clippy::cast_precision_loss)] // Millisecond epochs fit f64's mantissa.
    let updated = session.updated_at_ms as f64 / 1000.0;
    ConversationSummary {
        session_id: session.id.clone(),
        title: session
            .title
            .clone()
            .filter(|title| !title.trim().is_empty())
            .unwrap_or_else(|| "New conversation".to_owned()),
        updated,
    }
}

/// Attach to the Bcode `runtime` selects.
///
/// `auto` uses an installed Bcode named explicitly (`--bcode`, then
/// `BCODE_BIN`, then `[assistant] bcode`), which is then never replaced, and
/// otherwise the Bcode embedded in b9s.
///
/// # Errors
///
/// * [`AttachError::Unavailable`] when the selected Bcode does not exist
/// * [`AttachError::VersionMismatch`] when the Bcode shares no bridge
///   protocol version with b9s
/// * [`AttachError::Failed`] when the bridge cannot start or answer
pub async fn attach(
    options: AttachOptions,
    runtime: BcodeRuntime,
) -> Result<(Attached, BridgeEvents), AttachError> {
    let attached = bcode_session_bridge_runtime::attach(&options.runtime_options(runtime)).await?;
    log::info!(
        "b9s's assistant uses the {} ({})",
        attached.runtime().label(),
        attached.reason()
    );
    Ok(Attached::wrap(attached))
}

/// Stop the Bcode embedded in b9s, if it runs, waiting up to `wait` for it
/// to release its conversations and plugins.
pub async fn shutdown_embedded(wait: Duration) {
    #[cfg(feature = "embedded-bcode")]
    bcode_session_bridge_embedded::shutdown(wait).await;
    #[cfg(not(feature = "embedded-bcode"))]
    let _ = wait;
}

/// Which Bcode `attach` would use for `runtime` and `named` (for `b9s
/// doctor`): `installed (<path>)` or `embedded`, and why; or why none.
///
/// # Errors
///
/// * Why no Bcode is available
pub fn which_bcode(runtime: BcodeRuntime, named: NamedExecutable) -> Result<String, String> {
    let options = AttachOptions {
        named,
        ..AttachOptions::default()
    }
    .runtime_options(runtime);
    match bcode_session_bridge_runtime::resolve(
        options.mode,
        options.auto_preference,
        &options.named,
        embedded_available(),
        NAMING_HINT,
    ) {
        Ok(bcode_session_bridge_runtime::Selection::Installed { executable, reason }) => {
            Ok(format!("installed {} ({reason})", executable.display()))
        }
        Ok(bcode_session_bridge_runtime::Selection::Embedded { reason }) => {
            Ok(format!("embedded ({reason})"))
        }
        Err(error) => Err(error.to_string()),
    }
}

/// Whether this b9s was built with the embedded Bcode.
#[must_use]
pub const fn embedded_available() -> bool {
    cfg!(feature = "embedded-bcode")
}

impl Attached {
    /// Speak the bridge protocol over `reader` and `writer` (a bridge b9s
    /// did not start itself, or a scripted one in tests).
    ///
    /// # Errors
    ///
    /// * [`AttachError::VersionMismatch`] when the bridge shares no protocol
    ///   version with `versions`
    /// * [`AttachError::Failed`] when the transport fails
    pub async fn connect<R, W>(
        reader: R,
        writer: W,
        versions: VersionRange,
    ) -> Result<(Self, BridgeEvents), AttachError>
    where
        R: tokio::io::AsyncRead + Send + Unpin + 'static,
        W: tokio::io::AsyncWrite + Send + Unpin + 'static,
    {
        let attached =
            bcode_session_bridge_runtime::Attached::connect(reader, writer, APP_ID, versions)
                .await?;
        Ok(Self::wrap(attached))
    }

    fn wrap(attached: bcode_session_bridge_runtime::Attached) -> (Self, BridgeEvents) {
        let runtime = attached.runtime().clone();
        (
            Self {
                client: attached.client,
                claimed: Arc::new(Mutex::new(BTreeSet::new())),
                runtime: Arc::new(runtime),
                site: None,
                bcode_tools: Arc::from(Vec::new()),
            },
            attached.events,
        )
    }

    /// Which Bcode serves this connection.
    #[must_use]
    pub fn runtime(&self) -> &ActiveRuntime {
        &self.runtime
    }

    /// What the bridge negotiated.
    #[must_use]
    pub const fn hello(&self) -> &Hello {
        self.client.hello()
    }

    /// Add deployment-specific notes to the agent profile's instructions
    /// (applies at the next [`Attached::register`]).
    #[must_use]
    pub fn with_site_instructions(mut self, site: Option<String>) -> Self {
        self.site = site.filter(|s| !s.trim().is_empty()).map(Arc::from);
        self
    }

    /// Let the profile use these of Bcode's own tools (file, shell, web).
    #[must_use]
    pub fn with_bcode_tools(mut self, tools: Vec<String>) -> Self {
        self.bcode_tools = Arc::from(tools);
        self
    }

    /// Register b9s's tools and the `b9s.ops` profile.
    ///
    /// # Errors
    ///
    /// * [`AssistantError::Bcode`] when Bcode rejects the registration or
    ///   the bridge is gone
    pub async fn register(&self) -> Result<(), AssistantError> {
        self.client
            .register_tools(
                APP_ID,
                crate::tools::descriptors_for(self.client.hello().version),
                vec![profile(self.site.as_deref(), &self.bcode_tools)],
            )
            .await?;
        Ok(())
    }

    /// Create a conversation in `directory` (absolute), started in `env`.
    /// It is claimed for b9s's tools.
    ///
    /// # Errors
    ///
    /// * [`AssistantError::Bcode`] when Bcode rejects it or the bridge is gone
    pub async fn create_conversation(
        &self,
        env: Option<&str>,
        directory: &Path,
    ) -> Result<SessionSummary, AssistantError> {
        let session = self
            .client
            .create_session(
                None,
                directory.display().to_string(),
                Some(origin(env)),
                Some(PROFILE_ID.to_owned()),
                None,
            )
            .await?;
        lock(&self.claimed).insert(session.id.clone());
        Ok(session)
    }

    /// Offer b9s's tools in `session_id` from its next turn on.
    ///
    /// # Errors
    ///
    /// * [`AssistantError::Bcode`] when the session or the bridge is gone
    pub async fn claim(&self, session_id: &str) -> Result<(), AssistantError> {
        self.client.claim_session(session_id).await?;
        lock(&self.claimed).insert(session_id.to_owned());
        Ok(())
    }

    /// b9s's conversations, newest activity first.
    ///
    /// # Errors
    ///
    /// * [`AssistantError::Bcode`] when listing fails or the bridge is gone
    pub async fn list_conversations(&self) -> Result<Vec<ConversationSummary>, AssistantError> {
        let filter = OriginFilter {
            app_id: Some(APP_ID.to_owned()),
            context: BTreeMap::new(),
        };
        let page = self
            .client
            .list_sessions(Some(filter), None, None, LIST_PAGE)
            .await?;
        Ok(page.sessions.iter().map(conversation_summary).collect())
    }

    /// Observe a conversation; snapshots arrive as
    /// [`Served::Observation`] with the returned id.
    ///
    /// # Errors
    ///
    /// * [`AssistantError::Bcode`] when the session or the bridge is gone
    pub async fn observe(&self, session_id: &str) -> Result<String, AssistantError> {
        Ok(self.client.observe(session_id, OBSERVED_ITEMS).await?)
    }

    /// Stop an observation.
    ///
    /// # Errors
    ///
    /// * [`AssistantError::Bcode`] when the bridge is gone
    pub async fn stop_observing(&self, observation_id: &str) -> Result<(), AssistantError> {
        Ok(self.client.stop_observing(observation_id).await?)
    }

    /// Send a message with its context blocks, as the `b9s.ops` agent, with
    /// `choice`'s model (Bcode's default when `None`). Unclaimed
    /// conversations are claimed first. Returns the turn id.
    ///
    /// # Errors
    ///
    /// * [`AssistantError::Bcode`] when Bcode refuses the claim or the turn,
    ///   or the bridge is gone
    pub async fn submit(
        &self,
        session_id: &str,
        text: &str,
        context: Vec<ContextBlock>,
        choice: Option<&ModelChoice>,
        effort: Option<&str>,
    ) -> Result<String, AssistantError> {
        if !lock(&self.claimed).contains(session_id) {
            self.claim(session_id).await?;
        }
        let request = BridgeRequest::Submit {
            session_id: session_id.to_owned(),
            text: text.to_owned(),
            context,
            model: choice.map(|choice| BridgeModel {
                provider: Some(choice.provider.clone()).filter(|provider| !provider.is_empty()),
                model: choice.model.clone(),
            }),
            effort: effort.map(str::to_owned),
            agent: Some(PROFILE_ID.to_owned()),
        };
        match self.client.request(request).await? {
            BridgeResponse::Submitted { turn_id, .. } => Ok(turn_id),
            _ => Err(AssistantError::Bcode {
                code: "unexpected_response".to_owned(),
                message: "Bcode's session bridge sent an unexpected response".to_owned(),
            }),
        }
    }

    /// Cancel a conversation's running turn.
    ///
    /// # Errors
    ///
    /// * [`AssistantError::Bcode`] when Bcode refuses or the bridge is gone
    pub async fn cancel_turn(&self, session_id: &str) -> Result<(), AssistantError> {
        Ok(self.client.cancel_turn(session_id).await?)
    }

    /// Answer a Bcode permission request; `remember` stores the answer as a
    /// Bcode rule.
    ///
    /// # Errors
    ///
    /// * [`AssistantError::Bcode`] when it was already answered or the bridge
    ///   is gone
    pub async fn resolve_permission(
        &self,
        permission_id: &str,
        approve: bool,
        remember: bool,
    ) -> Result<(), AssistantError> {
        Ok(self
            .client
            .resolve_permission(permission_id, approve, remember)
            .await?)
    }

    /// The models Bcode offers.
    ///
    /// # Errors
    ///
    /// * [`AssistantError::Bcode`] when the bridge is gone
    pub async fn models(&self) -> Result<Vec<ModelChoice>, AssistantError> {
        Ok(self
            .client
            .list_models()
            .await?
            .into_iter()
            .map(|model| ModelChoice {
                label: model.display_name.unwrap_or_else(|| model.model.clone()),
                provider: model.provider,
                model: model.model,
                efforts: model.efforts,
                input_usd_per_million: model.input_usd_per_million,
                output_usd_per_million: model.output_usd_per_million,
            })
            .collect())
    }

    /// Delete a conversation.
    ///
    /// # Errors
    ///
    /// * [`AssistantError::Bcode`] when Bcode refuses or the bridge is gone
    pub async fn delete(&self, session_id: &str) -> Result<(), AssistantError> {
        self.client.delete(session_id).await?;
        lock(&self.claimed).remove(session_id);
        Ok(())
    }

    /// The command that opens a conversation in `bcode tui`.
    ///
    /// # Errors
    ///
    /// * [`AssistantError::Bcode`] when the bridge is gone
    pub async fn open_command(&self, session_id: &str) -> Result<Vec<String>, AssistantError> {
        Ok(self.client.open_command(session_id).await?)
    }

    /// Close the bridge (which drops b9s's tools; running turns go on) and
    /// wait briefly for it to exit.
    pub async fn close(&self) {
        let _ = tokio::time::timeout(CLOSE_WAIT, self.client.close()).await;
    }

    /// Handle the bridge's events until it closes: snapshots go to `sink`,
    /// tool calls run concurrently against `tools` (each until it answers,
    /// its deadline passes, or Bcode cancels it), and after `tools_lost` the
    /// tools are registered again and the conversations claimed again.
    pub async fn serve(
        &self,
        mut events: BridgeEvents,
        tools: ToolEnv,
        sink: mpsc::UnboundedSender<Served>,
    ) {
        let mut running: BTreeMap<String, tokio::task::AbortHandle> = BTreeMap::new();
        while let Some(event) = events.recv().await {
            running.retain(|_, call| !call.is_finished());
            let forwarded = match event {
                BridgeEvent::Observation {
                    observation_id,
                    view,
                    ..
                } => sink.send(Served::Observation {
                    observation_id,
                    view,
                }),
                BridgeEvent::ObservationEnded {
                    observation_id,
                    reason,
                } => sink.send(Served::ObservationEnded {
                    observation_id,
                    reason,
                }),
                BridgeEvent::ToolInvoke(call) => {
                    let invocation_id = call.invocation_id.clone();
                    let task = tokio::spawn(answer_call(self.client.clone(), call, tools.clone()));
                    running.insert(invocation_id, task.abort_handle());
                    Ok(())
                }
                BridgeEvent::ToolCancel { invocation_id } => {
                    if let Some(call) = running.remove(&invocation_id) {
                        call.abort();
                    }
                    Ok(())
                }
                BridgeEvent::ClaimLost { session_id } => {
                    lock(&self.claimed).remove(&session_id);
                    sink.send(Served::ClaimLost { session_id })
                }
                BridgeEvent::ToolsLost { reason } => {
                    log::info!(
                        "assistant: Bcode dropped b9s's tools ({reason}); registering again"
                    );
                    // Registering waits for responses, which the bridge
                    // delivers only while its events keep being read.
                    let attached = self.clone();
                    let sink = sink.clone();
                    tokio::spawn(async move {
                        let _ = sink.send(Served::Reattached(attached.reattach().await));
                    });
                    Ok(())
                }
            };
            if forwarded.is_err() {
                break;
            }
        }
        for call in running.values() {
            call.abort();
        }
        let _ = sink.send(Served::Closed);
    }

    /// Register again and claim every conversation claimed before.
    async fn reattach(&self) -> Result<(), String> {
        self.register().await.map_err(|error| error.to_string())?;
        let claimed: Vec<String> = lock(&self.claimed).iter().cloned().collect();
        for session_id in claimed {
            if let Err(error) = self.client.claim_session(&session_id).await {
                log::warn!("assistant: could not claim {session_id} again: {error}");
                lock(&self.claimed).remove(&session_id);
            }
        }
        Ok(())
    }
}

/// Run one tool call and answer it.
async fn answer_call(
    client: BridgeClient,
    call: bcode_session_bridge::models::ToolInvocation,
    tools: ToolEnv,
) {
    let deadline = Duration::from_millis(u64::from(call.deadline_ms));
    let outcome = tokio::time::timeout(
        deadline,
        crate::tools::invoke(&tools, &call.tool_name, &call.arguments_json),
    )
    .await
    .unwrap_or_else(|_| ToolOutcome::Failed {
        code: "TIMEOUT".to_owned(),
        message: "b9s did not finish the call in time".to_owned(),
    });
    if let Err(error) = client.tool_result(&call.invocation_id, outcome).await {
        log::warn!("assistant: could not answer a tool call: {error}");
    }
}

/// Lock `mutex`, ignoring poisoning (the data are plain values).
fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt as _, BufReader};

    #[test]
    fn auto_prefers_the_embedded_bcode_and_names_b9s_settings() {
        let options = AttachOptions::default().runtime_options(BcodeRuntime::Auto);
        assert_eq!(options.mode, RuntimeMode::Auto);
        assert_eq!(options.auto_preference, AutoPreference::Embedded);
        assert_eq!(options.app, APP_ID);
        assert!(options.naming_hint.contains("[assistant] bcode"));
    }

    #[tokio::test]
    async fn a_chosen_bcode_that_is_missing_is_not_replaced() {
        let dir = b9s_test_support::TempDir::new();
        let options = AttachOptions {
            named: NamedExecutable {
                flag: Some(dir.path().join("bcode")),
                configured: None,
            },
            ..AttachOptions::default()
        };
        let Err(AttachError::Unavailable(message)) = attach(options, BcodeRuntime::Installed).await
        else {
            panic!("expected not installed");
        };
        assert!(message.contains("no Bcode executable"), "{message}");
    }

    #[test]
    fn origins_name_b9s_and_the_context_within_bounds() {
        let plain = origin(None);
        assert_eq!(plain.app_id, APP_ID);
        assert!(plain.context.is_empty());
        let long = "x".repeat(1000);
        assert!(origin(Some(&long)).context[ENV_KEY].len() <= MAX_CONTEXT_VALUE);
        assert_eq!(origin(Some("prod")).context[ENV_KEY], "prod");
    }

    #[test]
    fn the_profile_builds_on_build_with_b9s_tools() {
        let profile = profile(
            Some("Namespaces ending in -canary take 5% of traffic."),
            &b9s_config_models::AssistantTools::default().names(),
        );
        assert!(profile.instructions.contains("5% of traffic"));
        assert_eq!(profile.id, PROFILE_ID);
        assert_eq!(profile.base_agent, "build");
        assert!(profile.tools.iter().any(|tool| tool == "b9s.get"));
        // Bcode's file reads and web tools by default; no shell, no edits.
        for tool in ["filesystem.read", "web.fetch"] {
            assert!(profile.tools.iter().any(|t| t == tool), "{tool}");
        }
        for tool in ["filesystem.edit", "shell.run"] {
            assert!(!profile.tools.iter().any(|t| t == tool), "{tool}");
        }
        let narrow = super::profile(
            None,
            &b9s_config_models::AssistantTools {
                shell: false,
                file_writes: false,
                extra: vec!["git.clone".to_owned(), "b9s.get".to_owned()],
                ..b9s_config_models::AssistantTools::default()
            }
            .names(),
        );
        assert!(
            !narrow
                .tools
                .iter()
                .any(|t| t == "shell.run" || t == "filesystem.edit")
        );
        assert!(narrow.tools.iter().any(|t| t == "git.clone"));
        assert!(narrow.tools.iter().any(|t| t == "filesystem.read"));
        let mut names = narrow.tools.clone();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), narrow.tools.len(), "no tool named twice");
        assert!(profile.instructions.contains("b9s.logs"));
    }

    #[test]
    fn summaries_have_a_title_and_seconds() {
        let session = SessionSummary {
            id: "s1".to_owned(),
            title: None,
            working_directory: "/w".to_owned(),
            created_at_ms: 1_000,
            updated_at_ms: 9_500,
            client_count: 0,
            origin: Some(origin(Some("dev"))),
        };
        let summary = conversation_summary(&session);
        assert_eq!(summary.title, "New conversation");
        assert!((summary.updated - 9.5).abs() < f64::EPSILON);
    }

    /// A scripted session bridge: it answers each request as Bcode would,
    /// records each request's `op`, and sends `before(op, n)` (for the n-th
    /// request with that op) ahead of that request's answer.
    pub async fn scripted(
        before: impl Fn(&str, usize) -> Vec<serde_json::Value> + Send + 'static,
    ) -> (Attached, BridgeEvents, Arc<Mutex<Vec<serde_json::Value>>>) {
        use tokio::io::AsyncWriteExt as _;
        let (app_side, bridge_side) = tokio::io::duplex(64 * 1024);
        let (read, write) = tokio::io::split(app_side);
        let (bridge_read, mut bridge_write) = tokio::io::split(bridge_side);
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&requests);
        tokio::spawn(async move {
            let mut lines = BufReader::new(bridge_read).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let frame: serde_json::Value = serde_json::from_str(&line).unwrap();
                let op = frame["request"]["op"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned();
                let seen = {
                    let mut all = lock(&recorded);
                    all.push(frame["request"].clone());
                    all.iter().filter(|r| r["op"] == op.as_str()).count()
                };
                let ok = match op.as_str() {
                    "hello" => serde_json::json!({
                        "kind": "hello",
                        "version": 1,
                        "bridge_versions": {"min": 1, "max": 1},
                        "bcode_version": "test"
                    }),
                    "submit" => serde_json::json!({
                        "kind": "submitted", "turn_id": "t", "queued": false
                    }),
                    "register_tools" => serde_json::json!({
                        "kind": "tools_registered", "tool_count": 1, "profile_count": 1
                    }),
                    "create_session" => serde_json::json!({
                        "kind": "session",
                        "session": {
                            "id": "new",
                            "working_directory": "/w",
                            "created_at_ms": 0,
                            "updated_at_ms": 0,
                            "client_count": 0
                        }
                    }),
                    "observe" => serde_json::json!({"kind": "observing", "observation_id": "o1"}),
                    "list_models" => serde_json::json!({"kind": "models", "models": [
                        {"provider": "openai", "model": "gpt-x", "display_name": "GPT X",
                         "efforts": []}
                    ]}),
                    "list_sessions" => serde_json::json!({
                        "kind": "sessions",
                        "sessions": [{
                            "id": "s1", "title": "Why is web crash-looping?",
                            "working_directory": "/w", "created_at_ms": 0,
                            "updated_at_ms": 2000, "client_count": 0
                        }],
                        "next_cursor": null
                    }),
                    _ => serde_json::json!({"kind": "done"}),
                };
                let mut out = before(&op, seen);
                out.push(serde_json::json!({"frame": "response", "id": frame["id"], "ok": ok}));
                for frame in out {
                    if bridge_write
                        .write_all(format!("{frame}\n").as_bytes())
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
            }
        });
        let (attached, events) = Attached::connect(read, write, VersionRange::supported())
            .await
            .unwrap();
        (attached, events, requests)
    }

    fn ops(requests: &Mutex<Vec<serde_json::Value>>) -> Vec<String> {
        lock(requests)
            .iter()
            .map(|r| r["op"].as_str().unwrap_or_default().to_owned())
            .collect()
    }

    #[tokio::test]
    async fn turns_claim_conversations_this_connection_has_not() {
        let (attached, _events, requests) = scripted(|_, _| Vec::new()).await;
        attached
            .submit("s1", "hi", Vec::new(), None, None)
            .await
            .unwrap();
        attached
            .submit("s1", "again", Vec::new(), None, None)
            .await
            .unwrap();
        let created = attached
            .create_conversation(Some("dev"), Path::new("/w"))
            .await
            .unwrap();
        attached
            .submit(&created.id, "new", Vec::new(), None, None)
            .await
            .unwrap();
        assert_eq!(
            ops(&requests),
            [
                "hello",
                "claim_session",
                "submit",
                "submit",
                "create_session",
                "submit"
            ]
        );
        let submit = lock(&requests)
            .iter()
            .find(|r| r["op"] == "submit")
            .cloned()
            .unwrap();
        assert_eq!(submit["agent"], PROFILE_ID);
    }

    #[tokio::test]
    async fn models_and_conversations_are_mapped() {
        let (attached, _events, _requests) = scripted(|_, _| Vec::new()).await;
        let models = attached.models().await.unwrap();
        assert_eq!(models[0].label, "GPT X");
        assert_eq!(models[0].model, "gpt-x");
        let listed = attached.list_conversations().await.unwrap();
        assert_eq!(listed[0].title, "Why is web crash-looping?");
        assert!((listed[0].updated - 2.0).abs() < f64::EPSILON);
    }
}
