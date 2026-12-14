// Copied from bdag (packages/assistant/src/tools/mod.rs): the table, the
// descriptors, invoking and capping. The tools themselves are b9s's.
//! b9s's tools for Bcode sessions (`b9s.<tool>`).
//!
//! One table describes each tool once ([`specs`]); [`descriptors`] offers
//! them to Bcode and [`invoke`] answers calls. Reads go to the cluster
//! through the [`Cluster`] seam (the client, or a test's fake); writes go
//! through the app ([`HostQuery::Preview`] then [`HostQuery::Act`]), so they
//! share the UI's confirmation and code path and the assistant has no route
//! around either.
//!
//! Two guards sit here, before anything reaches the cluster or the app:
//!
//! * The context's access level ([`AssistantAccess`]): `off` refuses every
//!   tool, `read` every write. The app checks again before it acts.
//! * Redaction ([`redact`]): every result passes through it, so a Secret's
//!   values (and Helm's release payloads) never reach the model.

mod actions;
mod argo;
pub mod cluster;
mod kube;
pub mod redact;

use std::future::Future;
use std::sync::{Arc, RwLock};

use b9s_assistant_models::{AssistantEvent, HostQuery, HostRequest};
use b9s_config_models::AssistantAccess;
use b9s_kube::models::ApiResource;
use bcode_session_bridge::models::{ToolDescriptor, ToolOutcome, ToolPolicy};
use schemars::JsonSchema;
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::sync::{mpsc, oneshot};

pub use cluster::Cluster;

/// The namespace of b9s's tools in Bcode (`b9s.get`).
pub const TOOL_PREFIX: &str = "b9s.";
/// Longest a read may take.
const READ_DEADLINE_MS: u32 = 2 * 60 * 1000;
/// Longest a write may take (it waits for the user's confirmation).
const WRITE_DEADLINE_MS: u32 = 10 * 60 * 1000;
/// Most bytes of one tool result sent to the model.
pub const MAX_RESULT_BYTES: usize = 96 * 1024;

/// The context tools run against. Swapped whole when the user switches
/// context (or the cluster reconnects) in the app.
#[derive(Clone)]
pub struct EnvContext {
    /// The kubeconfig context's name.
    pub name: String,
    /// Writes need the context's name typed.
    pub protected: bool,
    /// Writes are refused (`--read-only`, the context's `read_only`).
    pub read_only: bool,
    /// What the assistant may do here.
    pub access: AssistantAccess,
    /// The namespace shown (`None`: every namespace).
    pub namespace: Option<String>,
    /// The cluster (`None`: not connected).
    pub cluster: Option<Arc<dyn Cluster>>,
    /// Discovery, as the app has it (empty: discovered on first use).
    pub resources: Arc<Vec<ApiResource>>,
    /// `[aliases]` from the config.
    pub aliases: std::collections::BTreeMap<String, String>,
    /// `[[logs.formats]]`, compiled.
    pub log_rules: Arc<b9s_logs::Rules>,
}

impl std::fmt::Debug for EnvContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EnvContext")
            .field("name", &self.name)
            .field("protected", &self.protected)
            .field("access", &self.access)
            .field("namespace", &self.namespace)
            .finish_non_exhaustive()
    }
}

impl EnvContext {
    /// A context with no cluster (tests, before connecting).
    #[must_use]
    pub fn new(name: &str, access: AssistantAccess) -> Self {
        Self {
            name: name.to_owned(),
            protected: false,
            read_only: false,
            access,
            namespace: None,
            cluster: None,
            resources: Arc::new(Vec::new()),
            aliases: std::collections::BTreeMap::new(),
            log_rules: Arc::new(b9s_logs::Rules::default()),
        }
    }
}

struct Shared {
    env: RwLock<Arc<EnvContext>>,
    /// The user's saved filters, label to filter (for `saved_filters`).
    filters: RwLock<std::collections::BTreeMap<String, String>>,
    events: mpsc::UnboundedSender<AssistantEvent>,
}

/// What every tool needs: the current context (swappable at runtime) and a
/// line to the app. Cloning shares it.
#[derive(Clone)]
pub struct ToolEnv {
    shared: Arc<Shared>,
}

impl std::fmt::Debug for ToolEnv {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolEnv")
            .field("env", &self.env().name)
            .finish_non_exhaustive()
    }
}

impl ToolEnv {
    /// Tools for `env`, asking the app through `events`.
    #[must_use]
    pub fn new(env: EnvContext, events: mpsc::UnboundedSender<AssistantEvent>) -> Self {
        Self {
            shared: Arc::new(Shared {
                env: RwLock::new(Arc::new(env)),
                filters: RwLock::new(std::collections::BTreeMap::new()),
                events,
            }),
        }
    }

    /// The current context.
    #[must_use]
    pub fn env(&self) -> Arc<EnvContext> {
        Arc::clone(
            &self
                .shared
                .env
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }

    /// Point the tools at another context.
    pub fn set_env(&self, env: EnvContext) {
        *self
            .shared
            .env
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Arc::new(env);
    }

    /// Replace the user's saved filters (label to filter).
    pub fn set_filters(&self, filters: std::collections::BTreeMap<String, String>) {
        *self
            .shared
            .filters
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = filters;
    }

    /// The user's saved filters, label to filter.
    #[must_use]
    pub fn saved_filters(&self) -> std::collections::BTreeMap<String, String> {
        self.shared
            .filters
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// The cluster, when connected.
    ///
    /// # Errors
    ///
    /// * [`ToolError`] `UNAVAILABLE` when b9s is not connected
    pub fn cluster(&self) -> Result<Arc<dyn Cluster>, ToolError> {
        self.env().cluster.clone().ok_or_else(|| {
            tool_error(
                "UNAVAILABLE",
                "b9s is not connected to a cluster (the user can press r to retry)",
            )
        })
    }

    /// Ask the app and wait for its answer.
    ///
    /// # Errors
    ///
    /// * [`ToolError`] `UNAVAILABLE` when the app is gone or did not answer
    /// * [`ToolError`] `HOST` with the app's message when it refused
    pub async fn host(&self, query: HostQuery) -> Result<serde_json::Value, ToolError> {
        let (reply, answer) = oneshot::channel();
        self.shared
            .events
            .send(AssistantEvent::Host(HostRequest { query, reply }))
            .map_err(|_| tool_error("UNAVAILABLE", "b9s's UI is not running"))?;
        answer
            .await
            .map_err(|_| tool_error("UNAVAILABLE", "b9s's UI did not answer"))?
            .map_err(|message| tool_error("HOST", message))
    }
}

/// A tool failure the model reads: a stable code and a message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolError {
    /// Stable code (`NOT_FOUND`, `DECLINED`, …).
    pub code: String,
    /// What went wrong.
    pub message: String,
}

/// A [`ToolError`].
pub fn tool_error(code: &str, message: impl Into<String>) -> ToolError {
    ToolError {
        code: code.to_owned(),
        message: message.into(),
    }
}

/// One tool, described once.
pub struct ToolSpec {
    /// Name without the `b9s.` prefix.
    pub name: &'static str,
    /// What it does, for the model.
    pub description: &'static str,
    /// Only reads (Bcode's `read_only` class); others are host-confirmed.
    pub read_only: bool,
    /// Its input schema.
    pub schema: fn() -> serde_json::Value,
}

/// The JSON Schema of `T`.
#[must_use]
pub fn schema<T: JsonSchema>() -> serde_json::Value {
    serde_json::to_value(schemars::schema_for!(T))
        .unwrap_or_else(|_| serde_json::json!({ "type": "object" }))
}

/// Every tool.
pub fn specs() -> impl Iterator<Item = ToolSpec> {
    kube::SPECS
        .into_iter()
        .chain(argo::SPECS)
        .chain(actions::SPECS)
}

/// b9s's tools as Bcode app tools (`b9s.<tool>`).
#[must_use]
pub fn descriptors() -> Vec<ToolDescriptor> {
    descriptors_for(bcode_session_bridge::models::HOST_CONFIRMED_PROTOCOL_VERSION)
}

/// The tool descriptors for a bridge that negotiated `version`.
///
/// Writes are host-confirmed (b9s confirms every one in its own dialog, so
/// Bcode doesn't ask first) where the bridge knows that policy, else
/// mutating.
#[must_use]
pub fn descriptors_for(version: u32) -> Vec<ToolDescriptor> {
    let write = if version >= bcode_session_bridge::models::HOST_CONFIRMED_PROTOCOL_VERSION {
        ToolPolicy::HostConfirmed
    } else {
        ToolPolicy::Mutating
    };
    specs()
        .map(|spec| ToolDescriptor {
            name: format!("{TOOL_PREFIX}{}", spec.name),
            description: spec.description.to_owned(),
            input_schema: (spec.schema)(),
            policy: if spec.read_only {
                ToolPolicy::ReadOnly
            } else {
                write
            },
            max_duration_ms: if spec.read_only {
                READ_DEADLINE_MS
            } else {
                WRITE_DEADLINE_MS
            },
        })
        .collect()
}

/// Whether `name` (without the prefix) is a write.
fn is_write(name: &str) -> bool {
    specs().any(|spec| spec.name == name && !spec.read_only)
}

/// Why the context's access level refuses `name`, if it does.
fn refused(env: &EnvContext, name: &str) -> Option<ToolError> {
    match env.access {
        AssistantAccess::Off => Some(tool_error(
            "ACCESS_OFF",
            format!(
                "the assistant is off in context {} (assistant = \"off\"): b9s answers nothing here",
                env.name
            ),
        )),
        AssistantAccess::Read if is_write(name) => Some(tool_error(
            "READ_ONLY",
            format!(
                "context {} lets the assistant read only (assistant = \"read\"); say what to do and the user can do it in b9s",
                env.name
            ),
        )),
        _ => None,
    }
}

/// Answer one call of a b9s tool (`b9s.<tool>`). The call already passed
/// Bcode's permission policy; the context's access level is checked here.
pub async fn invoke(env: &ToolEnv, tool_name: &str, arguments_json: &str) -> ToolOutcome {
    let Some(name) = tool_name.strip_prefix(TOOL_PREFIX) else {
        return ToolOutcome::Failed {
            code: "UNKNOWN_TOOL".to_owned(),
            message: format!("{tool_name} is not a b9s tool"),
        };
    };
    if let Some(error) = refused(&env.env(), name) {
        return ToolOutcome::Failed {
            code: error.code,
            message: error.message,
        };
    }
    let arguments = if arguments_json.trim().is_empty() {
        Ok(serde_json::json!({}))
    } else {
        serde_json::from_str(arguments_json)
    };
    let result = match arguments {
        Ok(arguments) => call(env, name, arguments).await,
        Err(error) => Err(tool_error("INVALID_ARGUMENTS", error.to_string())),
    };
    match result {
        Ok(mut value) => {
            // Whatever a tool returns, Secret values never leave b9s.
            redact::redact(&mut value);
            let content =
                serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string());
            ToolOutcome::Completed {
                content: cap_result(content),
            }
        }
        Err(error) => ToolOutcome::Failed {
            code: error.code,
            message: error.message,
        },
    }
}

/// Cut an over-long result, saying so.
fn cap_result(content: String) -> String {
    if content.len() <= MAX_RESULT_BYTES {
        return content;
    }
    let head = head_bytes(&content, MAX_RESULT_BYTES);
    format!("{head}\n… (result cut at {MAX_RESULT_BYTES} bytes; narrow the request)")
}

/// At most `max` bytes of the start of `text`, on a character boundary.
#[must_use]
pub fn head_bytes(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// At most `max` bytes of the end of `text`, on a character boundary.
#[must_use]
pub fn tail_bytes(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut start = text.len() - max;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

async fn call(
    env: &ToolEnv,
    name: &str,
    arguments: serde_json::Value,
) -> Result<serde_json::Value, ToolError> {
    if let Some(result) = kube::call(env, name, arguments.clone()).await {
        return result;
    }
    if let Some(result) = argo::call(env, name, arguments.clone()).await {
        return result;
    }
    if let Some(result) = actions::call(env, name, arguments).await {
        return result;
    }
    Err(tool_error(
        "UNKNOWN_TOOL",
        format!("{TOOL_PREFIX}{name} is not a b9s tool"),
    ))
}

/// Decode `arguments` as `I` (absent arguments are an empty object), run
/// `handler`, and encode its output.
///
/// # Errors
///
/// * [`ToolError`] `INVALID_ARGUMENTS` when the arguments do not decode
/// * the handler's error
/// * [`ToolError`] `OUTPUT` when the output does not encode
pub async fn run<I, O, F, Fut>(
    arguments: serde_json::Value,
    handler: F,
) -> Result<serde_json::Value, ToolError>
where
    I: DeserializeOwned,
    O: Serialize,
    F: FnOnce(I) -> Fut,
    Fut: Future<Output = Result<O, ToolError>>,
{
    let arguments = if arguments.is_null() {
        serde_json::json!({})
    } else {
        arguments
    };
    let input = serde_json::from_value(arguments)
        .map_err(|error| tool_error("INVALID_ARGUMENTS", error.to_string()))?;
    let output = handler(input).await?;
    serde_json::to_value(output).map_err(|error| tool_error("OUTPUT", error.to_string()))
}

pub use no_input::NoInput;

// serde's derive for a struct with no fields makes an empty field enum.
#[allow(clippy::empty_enums)]
mod no_input {
    /// Arguments of a tool that takes none.
    #[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
    #[serde(deny_unknown_fields)]
    pub struct NoInput {}
}

/// A clamp of an optional limit to `1..=max`, defaulting to `default`.
#[must_use]
pub fn limit(asked: Option<u32>, default: u32, max: u32) -> usize {
    asked.unwrap_or(default).clamp(1, max) as usize
}

#[cfg(test)]
pub(crate) mod tests {
    use b9s_assistant_models::AssistantEvent;

    use super::cluster::fake::FakeCluster;
    use super::*;

    /// A tool env over a fake cluster, with the app's side.
    pub fn env_with(
        fake: &FakeCluster,
        access: AssistantAccess,
    ) -> (ToolEnv, mpsc::UnboundedReceiver<AssistantEvent>) {
        let (events, rx) = mpsc::unbounded_channel();
        let mut context = EnvContext::new("dev", access);
        context.cluster = Some(Arc::new(fake.clone()));
        context.resources = Arc::new(FakeCluster::resources());
        context.namespace = Some("shop".to_owned());
        (ToolEnv::new(context, events), rx)
    }

    pub fn completed(outcome: ToolOutcome) -> serde_json::Value {
        match outcome {
            ToolOutcome::Completed { content } => serde_json::from_str(&content).unwrap(),
            ToolOutcome::Failed { code, message } => panic!("{code}: {message}"),
        }
    }

    pub fn completed_text(outcome: ToolOutcome) -> String {
        match outcome {
            ToolOutcome::Completed { content } => content,
            ToolOutcome::Failed { code, message } => panic!("{code}: {message}"),
        }
    }

    pub fn failed(outcome: ToolOutcome) -> (String, String) {
        match outcome {
            ToolOutcome::Failed { code, message } => (code, message),
            ToolOutcome::Completed { content } => panic!("completed: {content}"),
        }
    }

    #[test]
    fn every_tool_is_namespaced_and_classed() {
        let descriptors = descriptors();
        let class = |name: &str| {
            descriptors
                .iter()
                .find(|tool| tool.name == name)
                .map(|tool| tool.policy)
        };
        let mut names: Vec<&str> = descriptors.iter().map(|d| d.name.as_str()).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), descriptors.len(), "duplicate tool names");
        let reads = [
            "b9s.read_screen",
            "b9s.open",
            "b9s.list_kinds",
            "b9s.list",
            "b9s.get",
            "b9s.describe",
            "b9s.events",
            "b9s.logs",
            "b9s.related",
            "b9s.used_by",
            "b9s.problems",
            "b9s.metrics",
            "b9s.who_can",
            "b9s.what_can",
            "b9s.can_i",
            "b9s.helm_releases",
            "b9s.helm_history",
            "b9s.saved_filters",
            "b9s.port_forwards",
            "b9s.argo_apps",
            "b9s.argo_app",
            "b9s.rollouts",
        ];
        for read in reads {
            assert_eq!(class(read), Some(ToolPolicy::ReadOnly), "{read}");
        }
        let writes = [
            "b9s.delete",
            "b9s.scale",
            "b9s.rollout_restart",
            "b9s.set_image",
            "b9s.label",
            "b9s.annotate",
            "b9s.patch",
            "b9s.apply",
            "b9s.trigger_cronjob",
            "b9s.suspend_cronjob",
            "b9s.resume_cronjob",
            "b9s.cordon",
            "b9s.uncordon",
            "b9s.drain",
            "b9s.evict",
            "b9s.port_forward",
            "b9s.stop_port_forward",
            "b9s.helm_rollback",
            "b9s.helm_uninstall",
            "b9s.exec_command",
            "b9s.argo_refresh",
            "b9s.argo_sync",
            "b9s.argo_rollback",
            "b9s.argo_autosync",
            "b9s.rollout_promote",
            "b9s.rollout_abort",
            "b9s.rollout_retry",
            "b9s.rollout_pause",
            "b9s.rollout_resume",
        ];
        for write in writes {
            assert_eq!(class(write), Some(ToolPolicy::HostConfirmed), "{write}");
        }
        assert_eq!(descriptors.len(), reads.len() + writes.len());
    }

    /// b9s confirms every write itself, so a bridge that knows the policy
    /// doesn't prompt for them first; an older one still treats them as
    /// writes.
    #[test]
    fn writes_are_host_confirmed_where_the_bridge_knows_it() {
        let current = bcode_session_bridge::models::HOST_CONFIRMED_PROTOCOL_VERSION;
        let policy = |version: u32, name: &str| {
            descriptors_for(version)
                .into_iter()
                .find(|d| d.name == name)
                .map(|d| d.policy)
        };
        assert_eq!(
            policy(current, "b9s.delete"),
            Some(ToolPolicy::HostConfirmed)
        );
        assert_eq!(policy(current, "b9s.get"), Some(ToolPolicy::ReadOnly));
        assert_eq!(
            policy(current - 1, "b9s.delete"),
            Some(ToolPolicy::Mutating)
        );
    }

    /// Strict providers (`OpenAI`'s structured outputs) reject a turn whose
    /// tools have schemas Bcode can't make strict, such as `oneOf` unions of
    /// objects.
    #[test]
    fn every_tool_schema_passes_strict_providers() {
        let mut failures = Vec::new();
        for tool in descriptors() {
            match bcode_openai_responses::strict_schema(&tool.input_schema) {
                Ok(strict) => open_objects(&strict, "", &tool.name, &mut failures),
                Err(error) => failures.push(format!("{}: {error}", tool.name)),
            }
        }
        assert!(failures.is_empty(), "{failures:#?}");
    }

    /// Object schemas in `schema` that a strict provider refuses: every one
    /// must list its properties and allow no others.
    fn open_objects(schema: &serde_json::Value, path: &str, tool: &str, out: &mut Vec<String>) {
        match schema {
            serde_json::Value::Object(object) => {
                let is_object = match object.get("type") {
                    Some(serde_json::Value::String(kind)) => kind == "object",
                    Some(serde_json::Value::Array(kinds)) => {
                        kinds.iter().any(|kind| kind == "object")
                    }
                    _ => false,
                };
                if is_object
                    && (!object
                        .get("properties")
                        .is_some_and(serde_json::Value::is_object)
                        || object.get("additionalProperties")
                            != Some(&serde_json::Value::Bool(false)))
                {
                    out.push(format!("{tool}: open object at {path}"));
                }
                for (key, value) in object {
                    open_objects(value, &format!("{path}/{key}"), tool, out);
                }
            }
            serde_json::Value::Array(items) => {
                for (index, value) in items.iter().enumerate() {
                    open_objects(value, &format!("{path}/{index}"), tool, out);
                }
            }
            _ => {}
        }
    }

    #[tokio::test]
    async fn bad_calls_fail_with_a_code_the_model_reads() {
        let (env, _rx) = env_with(&FakeCluster::shop(), AssistantAccess::Full);
        assert_eq!(
            failed(invoke(&env, "b9s.get", r#"{"nope": 1}"#).await).0,
            "INVALID_ARGUMENTS"
        );
        assert_eq!(
            failed(invoke(&env, "b9s.no_such_tool", "{}").await).0,
            "UNKNOWN_TOOL"
        );
        assert_eq!(
            failed(invoke(&env, "web.search", "{}").await).0,
            "UNKNOWN_TOOL"
        );
        assert_eq!(
            failed(invoke(&env, "b9s.get", "not json").await).0,
            "INVALID_ARGUMENTS"
        );
    }

    #[tokio::test]
    async fn access_levels_refuse_before_anything_runs() {
        let fake = FakeCluster::shop();
        let (off, mut rx) = env_with(&fake, AssistantAccess::Off);
        for (tool, args) in [
            ("b9s.read_screen", "{}"),
            ("b9s.list", r#"{"kind": "pods"}"#),
            (
                "b9s.delete",
                r#"{"objects": [{"kind": "pod", "namespace": "shop", "name": "web-1"}]}"#,
            ),
        ] {
            assert_eq!(
                failed(invoke(&off, tool, args).await).0,
                "ACCESS_OFF",
                "{tool}"
            );
        }
        let (read, _rx2) = env_with(&fake, AssistantAccess::Read);
        let (code, message) = failed(
            invoke(
                &read,
                "b9s.scale",
                r#"{"objects": [{"kind": "deploy", "name": "web"}], "replicas": 2}"#,
            )
            .await,
        );
        assert_eq!(code, "READ_ONLY");
        assert!(message.contains("assistant = \"read\""), "{message}");
        // Reads still work at `read`.
        let pods = completed(invoke(&read, "b9s.list", r#"{"kind": "pods"}"#).await);
        assert_ne!(pods["rows"].as_array().unwrap().len(), 0);
        assert_eq!(
            fake.requests()
                .iter()
                .filter(|r| r.starts_with("table"))
                .count(),
            1
        );
        // Nothing reached the app.
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn long_results_are_cut() {
        let long = "x".repeat(MAX_RESULT_BYTES * 2);
        let cut = cap_result(long);
        assert!(cut.len() < MAX_RESULT_BYTES + 200);
        assert!(cut.ends_with("narrow the request)"));
        assert_eq!(head_bytes("héllo", 2), "h");
        assert_eq!(tail_bytes("héllo", 4), "llo");
    }
}
