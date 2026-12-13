// Copied from bdag (packages/app/src/assistant.rs): the panel's state, events and
// toggling. What the screen says, navigation and the access level are b9s's.
//! The assistant panel: state, answering tool requests, and screen context.
//!
//! The Bcode side lives in `b9s_assistant` (behind the `assistant`
//! feature). This module owns what only the app knows: what is on screen,
//! navigation, and the confirm-before-write path for the assistant's
//! writes (`assistant_host`). The context's access level
//! (`[context.<name>] assistant`) is enforced here too, whatever the tools
//! already checked: `off` answers nothing, `read` refuses every write.

use std::fmt::Write as _;

use b9s_assistant_models::{
    AssistantEvent, HostQuery, HostRequest, ModelChoice, ScreenSummary, Target, Transcript,
    TurnContext,
};
use b9s_config::{AssistantAccess, Config};
use b9s_theme::Tone;
use bmux_tui_runtime::Update;

use crate::field::TextField;
use crate::msg::Msg;
use crate::state::{App, DetailTab, Focus, Screen};

/// Most lines of "recently in b9s" kept for the assistant.
const MAX_ACTIVITY: usize = 8;

/// Where the assistant connection stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    /// Turned off in config or not built in.
    Off(String),
    /// Not started yet (starts when the panel first opens).
    Idle,
    /// Attaching to Bcode.
    Connecting,
    /// Ready, with the runtime description.
    Ready(String),
    /// Attaching failed.
    Unavailable(String),
}

/// Panel state.
#[derive(Debug)]
pub struct Panel {
    /// Shown.
    pub open: bool,
    /// Width in columns.
    pub width: u16,
    /// Connection.
    pub status: Status,
    /// The current conversation.
    pub transcript: Option<Transcript>,
    /// The message being typed.
    pub composer: TextField,
    /// Lines scrolled up from the bottom.
    pub scroll: usize,
    /// Models offered.
    pub models: Vec<ModelChoice>,
    /// Chosen model (None = Bcode's default).
    pub model: Option<usize>,
    /// Chosen reasoning effort (None = the model's default).
    pub effort: Option<String>,
    /// The model and effort remembered from earlier runs.
    pub remembered: crate::assistant_pick::Remembered,
    /// Saved conversations, as last listed.
    pub conversations: Vec<b9s_assistant_models::ConversationSummary>,
    /// The conversation a second delete press removes.
    pub delete_armed: Option<String>,
    /// Reasoning blocks unfolded (transcript item index).
    pub reasoning_open: std::collections::BTreeSet<usize>,
    /// Every reasoning block unfolded.
    pub show_reasoning: bool,
    /// The Bcode backend.
    #[cfg(feature = "assistant")]
    pub backend: Option<b9s_assistant::Assistant>,
}

impl Panel {
    /// A closed panel; `Off` when disabled in config or not built in.
    #[must_use]
    pub fn new(config: &Config) -> Self {
        let status = if config.assistant.disabled {
            Status::Off("disabled in config ([assistant] disabled = true)".to_owned())
        } else if cfg!(feature = "assistant") {
            Status::Idle
        } else {
            Status::Off("this build has no assistant (feature `assistant`)".to_owned())
        };
        Self {
            open: false,
            width: 64,
            status,
            transcript: None,
            composer: TextField::new("ask about what you see…"),
            scroll: 0,
            models: Vec::new(),
            model: None,
            effort: None,
            remembered: crate::assistant_pick::Remembered::default(),
            conversations: Vec::new(),
            delete_armed: None,
            reasoning_open: std::collections::BTreeSet::new(),
            show_reasoning: false,
            #[cfg(feature = "assistant")]
            backend: None,
        }
    }

    /// The chosen model.
    #[must_use]
    pub fn model_choice(&self) -> Option<ModelChoice> {
        self.model.and_then(|i| self.models.get(i)).cloned()
    }

    /// Whether a turn is running.
    #[must_use]
    pub fn busy(&self) -> bool {
        self.transcript.as_ref().is_some_and(|t| t.turn_active)
    }

    /// The first pending permission request.
    #[must_use]
    pub fn pending_permission(&self) -> Option<String> {
        self.transcript
            .as_ref()
            .and_then(|t| t.pending_permissions.first().cloned())
    }
}

/// Bound a string to `max` bytes on a char boundary.
fn bounded(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

/// The models' tab for the app's.
const fn model_screen(screen: Screen) -> b9s_assistant_models::Screen {
    match screen {
        Screen::Resources => b9s_assistant_models::Screen::Resources,
        Screen::Events => b9s_assistant_models::Screen::Events,
        Screen::PortForwards => b9s_assistant_models::Screen::PortForwards,
        Screen::Overview => b9s_assistant_models::Screen::Overview,
    }
}

impl App {
    /// What the assistant may do in this context.
    #[must_use]
    pub fn assistant_access(&self) -> AssistantAccess {
        self.context.assistant_access()
    }

    /// Remember something the user did, for the assistant's "recently in
    /// b9s" (newest first, a few kept).
    pub fn note_activity(&mut self, what: impl Into<String>) {
        let now = self.now();
        self.activity.push_front((now, what.into()));
        self.activity.truncate(MAX_ACTIVITY);
    }

    /// What is on screen, for the assistant. Never a Secret's values: the
    /// detail's content is not quoted, only what it is.
    #[must_use]
    #[allow(clippy::too_many_lines)] // one summary per tab reads best together
    pub fn screen_summary(&self) -> ScreenSummary {
        let now = self.now();
        let resources = self.tab == Screen::Resources;
        let graph = self.graph_active();
        let marked = if graph {
            self.graph_marked_names()
        } else if resources {
            self.marked_names()
        } else {
            Vec::new()
        };
        let mut summary = ScreenSummary {
            context: self.context_label().to_owned(),
            protected: self.context.protected,
            read_only: self.read_only(),
            access: self.assistant_access().as_str().to_owned(),
            namespace: self.namespace.clone(),
            screen: Some(model_screen(self.tab)),
            filter: self.list().filter.value().to_owned(),
            marked_total: marked.len(),
            marked: marked.into_iter().take(30).collect(),
            recent: self
                .activity
                .iter()
                .map(|(at, what)| format!("{}: {what}", crate::view::ago(*at, now)))
                .collect(),
            ..ScreenSummary::default()
        };
        match self.tab {
            Screen::Resources => {
                summary.kind = self.resources.resource.as_ref().map(|r| self.kind_name(r));
                summary.view = Some(if graph { "graph" } else { "table" }.to_owned());
                if let Some(target) = self.detail_target() {
                    summary.selected = Some(match &target.namespace {
                        Some(ns) => format!(
                            "{ns}/{}/{}",
                            target.resource.kind.to_ascii_lowercase(),
                            target.name
                        ),
                        None => format!(
                            "{}/{}",
                            target.resource.kind.to_ascii_lowercase(),
                            target.name
                        ),
                    });
                    if self.pane_open(crate::panes::PaneId::ResourceDetail) {
                        summary.detail = Some(self.detail_tab().label().to_lowercase());
                    }
                }
                if graph {
                    if let Some(node) = self.selected_node() {
                        summary.facts.push(format!(
                            "graph selection {}: {} ({})",
                            node.label(),
                            node.status_text,
                            node.health.name()
                        ));
                    }
                    summary.facts.push(format!(
                        "graph shows {} objects",
                        self.resources.graph.members.len()
                    ));
                } else if let Some(table) = &self.resources.table {
                    summary.visible = self
                        .resources
                        .visible
                        .iter()
                        .skip(self.resources.list.rows.offset())
                        .take(12)
                        .filter_map(|i| table.rows.get(*i))
                        .map(|row| {
                            (0..table.column_definitions.len().min(6))
                                .map(|c| row.cell_text(c))
                                .collect::<Vec<_>>()
                                .join("  ")
                        })
                        .collect();
                    summary.facts.push(format!(
                        "{} of {} rows shown",
                        self.resources.visible.len(),
                        table.rows.len()
                    ));
                }
                if let Some(row) = self.selected_row()
                    && !graph
                    && let Some(table) = &self.resources.table
                    && let Some(status) = table.column_index("Status")
                {
                    summary
                        .facts
                        .push(format!("selected row status: {}", row.cell_text(status)));
                }
                if self.detail_tab() == DetailTab::Logs
                    && let Some(view) = &self.logs
                {
                    let levels: Vec<String> = b9s_logs::Level::ALL
                        .iter()
                        .filter(|l| view.counts[**l as usize] > 0)
                        .map(|l| format!("{} {}", l.name(), view.counts[*l as usize]))
                        .collect();
                    summary.facts.push(format!(
                        "logs of {} ({} lines{}{})",
                        view.title,
                        view.lines.len(),
                        if levels.is_empty() {
                            String::new()
                        } else {
                            format!("; {}", levels.join(", "))
                        },
                        if view.previous {
                            "; previous container"
                        } else {
                            ""
                        }
                    ));
                    let query = view.search.value().trim();
                    if !query.is_empty() {
                        summary.facts.push(format!("logs query: {query}"));
                    }
                }
            }
            Screen::Events => {
                if let Some(event) = self.selected_event() {
                    summary.selected = Some(format!(
                        "event {} {} on {}/{}",
                        event.str_at("/type").unwrap_or_default(),
                        event.str_at("/reason").unwrap_or_default(),
                        event.str_at("/involvedObject/kind").unwrap_or_default(),
                        event.str_at("/involvedObject/name").unwrap_or_default()
                    ));
                }
            }
            Screen::Overview => {
                if let Some(problem) = self.selected_problem() {
                    summary.selected = Some(format!("{} ({})", problem.label(), problem.reason));
                }
                if let Some(s) = &self.overview.summary {
                    summary.facts.push(format!(
                        "{} problems, {} warning events, {} pods",
                        s.problems.len(),
                        s.warnings.len(),
                        s.pods.total()
                    ));
                }
            }
            Screen::PortForwards => {
                summary
                    .facts
                    .push(format!("{} port-forwards", self.forwards.items.len()));
            }
        }
        summary
    }

    /// Focused text for this turn: the log lines in view (never the
    /// detail's describe or YAML, which may show a revealed Secret).
    #[must_use]
    pub fn focus_text(&self) -> Option<String> {
        if self.tab != Screen::Resources || self.detail_tab() != DetailTab::Logs {
            return None;
        }
        let view = self.logs.as_ref()?;
        let rows = view.drawn.rows.max(20);
        let mut out = String::new();
        for entry in view
            .lines
            .iter()
            .rev()
            .take(rows)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
        {
            let level = entry.record.level.map_or("-", b9s_logs::Level::name);
            let _ = writeln!(out, "{level} {}", entry.text);
        }
        (!out.is_empty()).then(|| bounded(&out, 6 * 1024))
    }

    /// Context for a turn.
    #[must_use]
    pub fn turn_context(&self) -> TurnContext {
        TurnContext {
            screen: self.screen_summary(),
            focus: self.focus_text(),
        }
    }

    /// Answer a tool's request (after the context's access level allows
    /// it).
    pub fn answer_host(&mut self, request: HostRequest) -> Update<Msg> {
        let HostRequest { query, reply } = request;
        let access = self.assistant_access();
        let writes = matches!(query, HostQuery::Preview(_) | HostQuery::Act(_));
        let refused = match access {
            AssistantAccess::Off => Some(format!(
                "the assistant is off in context {} (assistant = \"off\")",
                self.context_label()
            )),
            AssistantAccess::Read if writes => Some(format!(
                "context {} lets the assistant read only (assistant = \"read\")",
                self.context_label()
            )),
            _ => None,
        };
        if let Some(why) = refused {
            let _ = reply.send(Err(why));
            return Update::none();
        }
        match query {
            HostQuery::Screen => {
                let value = serde_json::to_value(self.screen_summary()).map_err(|e| e.to_string());
                let _ = reply.send(value);
                Update::none()
            }
            HostQuery::Open(target) => {
                let described = describe(&target);
                let update = self.open_assistant_target(target);
                let _ = reply.send(Ok(serde_json::json!({ "opened": described })));
                update
            }
            HostQuery::Render(render) => self.render_for_assistant(render, reply),
            HostQuery::PortForwards => {
                let _ = reply.send(Ok(self.forwards_for_assistant()));
                Update::none()
            }
            HostQuery::Preview(action) => self.assistant_preview(action, reply),
            HostQuery::Act(action) => {
                // Make sure the user sees the confirm modal.
                self.assistant.open = true;
                self.assistant_act(action, reply)
            }
        }
    }

    /// Take the screen where the assistant asks (never another context).
    pub fn open_assistant_target(&mut self, target: Target) -> Update<Msg> {
        match target {
            Target::Kind {
                kind,
                namespace,
                filter,
            } => {
                let mut update = Update::none();
                if let Some(ns) = namespace {
                    update = update.merge(self.set_namespace(Some(ns).filter(|n| !n.is_empty())));
                }
                update = update.merge(self.show_kind(&kind));
                if self.resources.view == crate::graph_view::ResourceView::Graph {
                    update = update.merge(self.toggle_graph());
                }
                self.resources
                    .list
                    .filter
                    .set(filter.as_deref().unwrap_or_default());
                self.refilter_resources(false);
                update.merge(self.sync_detail()).merge(Update::redraw())
            }
            Target::Object {
                kind,
                namespace,
                name,
                tab,
            } => {
                let mut update = Update::none();
                if let Some(ns) = namespace.filter(|n| !n.is_empty()) {
                    update = update.merge(self.set_namespace(Some(ns)));
                }
                update = update.merge(self.show_kind(&kind));
                if self.resources.view == crate::graph_view::ResourceView::Graph {
                    update = update.merge(self.toggle_graph());
                }
                self.resources.list.filter.clear();
                self.resources.restore = Some(name);
                self.refilter_resources(true);
                let tab = match tab.as_deref() {
                    Some("yaml") => DetailTab::Yaml,
                    Some("events") => DetailTab::Events,
                    Some("logs") => DetailTab::Logs,
                    _ => DetailTab::Describe,
                };
                self.resources.detail.tab = tab;
                self.panes
                    .closed
                    .remove(&crate::panes::PaneId::ResourceDetail);
                update.merge(self.sync_detail()).merge(Update::redraw())
            }
            Target::Graph { selection } => {
                let mut update = self.open_target(crate::state::Target::Screen(Screen::Resources));
                self.resources
                    .list
                    .filter
                    .set(selection.as_deref().unwrap_or_default());
                if self.resources.view == crate::graph_view::ResourceView::Graph {
                    update = update.merge(self.sync_graph());
                } else {
                    update = update.merge(self.toggle_graph());
                }
                update.merge(Update::redraw())
            }
            Target::Screen { screen } => {
                let screen = match screen {
                    b9s_assistant_models::Screen::Resources => Screen::Resources,
                    b9s_assistant_models::Screen::Events => Screen::Events,
                    b9s_assistant_models::Screen::PortForwards => Screen::PortForwards,
                    b9s_assistant_models::Screen::Overview => Screen::Overview,
                };
                self.open_target(crate::state::Target::Screen(screen))
            }
        }
    }

    /// The port-forwards b9s started, for the assistant.
    #[must_use]
    pub fn forwards_for_assistant(&self) -> serde_json::Value {
        let forwards: Vec<serde_json::Value> = self
            .forwards
            .items
            .iter()
            .map(|f| {
                let (state, _) = f.state_text();
                let traffic = f.stats();
                serde_json::json!({
                    "id": f.id,
                    "target": f.label,
                    "namespace": f.plan.namespace,
                    "local": f.local().to_string(),
                    "state": state,
                    "connections": traffic.connections,
                    "bytes_in": traffic.bytes_in,
                    "bytes_out": traffic.bytes_out,
                })
            })
            .collect();
        serde_json::json!({ "forwards": forwards })
    }

    /// Toggle the panel (starting the assistant on first open).
    pub fn toggle_assistant(&mut self) -> Update<Msg> {
        self.assistant.open = !self.assistant.open;
        if self.assistant.open {
            self.focus = Focus::Assistant;
            self.start_assistant()
        } else {
            if self.focus == Focus::Assistant {
                self.focus = Focus::List;
            }
            Update::redraw()
        }
    }

    /// Handle an assistant event.
    pub fn on_assistant_event(&mut self, event: AssistantEvent) -> Update<Msg> {
        match event {
            AssistantEvent::Ready { runtime, models } => {
                self.assistant.status = Status::Ready(runtime);
                self.assistant.models = models;
                self.restore_model();
                Update::redraw()
            }
            AssistantEvent::Unavailable(reason) => {
                self.assistant.status = Status::Unavailable(reason);
                Update::redraw()
            }
            AssistantEvent::Transcript(transcript) => {
                let became_pending =
                    !transcript.pending_permissions.is_empty()
                        && self.assistant.transcript.as_ref().is_none_or(|t| {
                            t.pending_permissions != transcript.pending_permissions
                        });
                // Folds belong to one conversation.
                if self
                    .assistant
                    .transcript
                    .as_ref()
                    .is_none_or(|t| t.session_id != transcript.session_id)
                {
                    self.assistant.reasoning_open.clear();
                }
                self.assistant.transcript = Some(transcript);
                if became_pending {
                    self.assistant.open = true;
                    self.focus = Focus::Assistant;
                }
                Update::redraw()
            }
            AssistantEvent::Conversations(list) => self.conversations_arrived(list),
            AssistantEvent::Host(request) => self.answer_host(request),
            AssistantEvent::ClaimLost(id) => {
                self.toast(
                    Tone::Warning,
                    format!("Conversation {id} was taken by another window"),
                );
                Update::redraw()
            }
            AssistantEvent::Error(e) => {
                self.toast(Tone::Error, format!("Assistant: {e}"));
                Update::redraw()
            }
        }
    }
}

/// A short description of a target.
#[must_use]
pub fn describe(target: &Target) -> String {
    match target {
        Target::Kind {
            kind,
            namespace,
            filter,
        } => format!(
            "{kind}{}{}",
            namespace
                .as_ref()
                .map_or_else(String::new, |ns| format!(" in {ns}")),
            filter
                .as_ref()
                .map_or_else(String::new, |f| format!(" filtered to {f}"))
        ),
        Target::Object {
            kind, name, tab, ..
        } => format!(
            "{kind}/{name}{}",
            tab.as_ref().map_or_else(String::new, |t| format!(" ({t})"))
        ),
        Target::Graph { selection } => format!(
            "the graph{}",
            selection
                .as_ref()
                .map_or_else(String::new, |s| format!(" of {s}"))
        ),
        Target::Screen { screen } => format!("the {screen:?} tab"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_respects_char_boundaries() {
        assert_eq!(bounded("héllo", 2), "h…");
        assert_eq!(bounded("abc", 10), "abc");
    }
}
