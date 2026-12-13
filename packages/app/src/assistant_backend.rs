// Copied from bdag (packages/app/src/assistant_backend.rs); keep in sync until the
// shared shell is extracted. The context the tools get is b9s's.
//! The calls into `b9s_assistant` (feature `assistant`); its keys are
//! actions (see `dispatch`).

#[cfg(not(feature = "assistant"))]
use b9s_theme::Tone;
#[cfg(not(feature = "assistant"))]
use bmux_tui_runtime::Update;

#[cfg(not(feature = "assistant"))]
use crate::msg::Msg;
#[cfg(not(feature = "assistant"))]
use crate::state::App;

#[cfg(not(feature = "assistant"))]
impl App {
    /// Start the assistant (no-op without the feature).
    pub const fn start_assistant(&mut self) -> Update<Msg> {
        Update::none()
    }

    /// The context changed (no-op without the feature).
    pub const fn assistant_env_changed(&mut self) {}

    /// Saved filters changed (no-op without the feature).
    pub const fn assistant_filters_changed(&self) {}

    fn unavailable(&mut self) -> Update<Msg> {
        if let crate::assistant::Status::Off(reason) = &self.assistant.status {
            let reason = reason.clone();
            self.toast(Tone::Warning, reason);
        }
        Update::redraw()
    }

    pub(crate) fn assistant_submit(&mut self, _text: String) -> Update<Msg> {
        self.unavailable()
    }

    pub(crate) fn assistant_cancel(&mut self) -> Update<Msg> {
        self.unavailable()
    }

    pub(crate) fn assistant_resolve(
        &mut self,
        _id: String,
        _approve: bool,
        _remember: bool,
    ) -> Update<Msg> {
        self.unavailable()
    }

    pub(crate) fn assistant_new(&mut self) -> Update<Msg> {
        self.unavailable()
    }

    pub(crate) fn assistant_history(&mut self) -> Update<Msg> {
        self.unavailable()
    }

    pub(crate) fn assistant_delete(&mut self, _id: String) -> Update<Msg> {
        self.unavailable()
    }

    pub(crate) fn assistant_open(&mut self, _id: String) -> Update<Msg> {
        self.unavailable()
    }

    /// Without the assistant nothing asks; any request is refused.
    #[allow(clippy::unused_self)] // the same signature as the assistant build's
    pub(crate) fn render_for_assistant(
        &self,
        _render: b9s_assistant_models::Render,
        reply: b9s_assistant_models::Reply,
    ) -> Update<Msg> {
        let _ = reply.send(Err("this build has no assistant".to_owned()));
        Update::none()
    }

    /// Without the assistant nothing asks; any request is refused.
    #[allow(clippy::unused_self)] // the same signature as the assistant build's
    pub(crate) fn assistant_preview(
        &self,
        _asked: b9s_assistant_models::AppAction,
        reply: b9s_assistant_models::Reply,
    ) -> Update<Msg> {
        let _ = reply.send(Err("this build has no assistant".to_owned()));
        Update::none()
    }

    /// Without the assistant nothing asks; any request is refused.
    #[allow(clippy::unused_self)] // the same signature as the assistant build's
    pub(crate) fn assistant_act(
        &self,
        _asked: b9s_assistant_models::AppAction,
        reply: b9s_assistant_models::Reply,
    ) -> Update<Msg> {
        let _ = reply.send(Err("this build has no assistant".to_owned()));
        Update::none()
    }
}

#[cfg(feature = "assistant")]
mod backend {
    use std::sync::Arc;

    use b9s_assistant::{Assistant, AssistantOptions, EnvContext};
    use b9s_assistant_models::AssistantEvent;
    use b9s_theme::Tone;
    use bmux_tui_runtime::{Command, CommandKey, Update};

    use crate::assistant::Status;
    use crate::msg::Msg;
    use crate::state::App;
    use crate::tasks::on_tokio;

    impl App {
        fn env_context(&self) -> EnvContext {
            let (rules, _) = b9s_logs::Rules::compile(&self.config.logs.formats);
            EnvContext {
                name: self.context_label().to_owned(),
                protected: self.context.protected,
                read_only: self.read_only(),
                access: self.assistant_access(),
                namespace: self.namespace.clone(),
                cluster: self
                    .cluster
                    .client
                    .clone()
                    .map(|c| Arc::new(c) as Arc<dyn b9s_assistant::tools::Cluster>),
                resources: Arc::new(self.cluster.resources.clone()),
                aliases: self.config.aliases.clone(),
                log_rules: Arc::new(rules),
            }
        }

        /// Attach to Bcode (once; the panel's first open).
        pub fn start_assistant(&mut self) -> Update<Msg> {
            if self.assistant.status != Status::Idle {
                return Update::redraw();
            }
            let env = self.env_context();
            self.assistant.status = Status::Connecting;
            let options = AssistantOptions::new(
                &self.config.assistant,
                self.launch_bcode.as_deref().map(b9s_assistant::expand_home),
                env,
            );
            let hub = self.hub.clone();
            Update::redraw().with_command(Command::start_if_idle(
                CommandKey::new("assistant-attach"),
                async move {
                    on_tokio(async move {
                        match Assistant::attach(options).await {
                            Ok((assistant, mut events)) => {
                                // Forward assistant events into the runtime.
                                tokio::spawn(async move {
                                    while let Some(event) = events.recv().await {
                                        let Some(handle) = hub.get() else { continue };
                                        if handle.try_send(Msg::Assistant(event)).is_err() {
                                            break;
                                        }
                                    }
                                });
                                Msg::AssistantAttached(Ok(assistant))
                            }
                            Err(e) => Msg::AssistantAttached(Err(e)),
                        }
                    })
                    .await
                },
            ))
        }

        /// Attaching finished.
        pub fn assistant_attached(&mut self, result: Result<Assistant, String>) -> Update<Msg> {
            match result {
                Ok(assistant) => {
                    if matches!(self.assistant.status, Status::Connecting) {
                        self.assistant.status = Status::Ready(assistant.runtime().to_owned());
                    }
                    self.assistant.backend = Some(assistant);
                    self.assistant_filters_changed();
                }
                Err(e) => self.assistant.status = Status::Unavailable(e),
            }
            Update::redraw()
        }

        /// The context, namespace or connection changed: point the tools
        /// at it.
        pub fn assistant_env_changed(&mut self) {
            if let Some(backend) = &self.assistant.backend {
                backend.set_env(self.env_context());
            }
            self.assistant_filters_changed();
        }

        /// Saved filters changed: tell the tools.
        pub fn assistant_filters_changed(&self) {
            if let Some(backend) = &self.assistant.backend {
                let filters = self
                    .favorites(b9s_config::FilterScreen::Resources)
                    .into_iter()
                    .map(|f| (f.label, f.filter))
                    .collect();
                backend.set_filters(filters);
            }
        }

        /// Run an assistant call; failures become an error toast.
        fn assistant_call<F, Fut>(&mut self, call: F) -> Update<Msg>
        where
            F: FnOnce(Assistant) -> Fut + Send + 'static,
            Fut: std::future::Future<Output = Result<Option<AssistantEvent>, String>>
                + Send
                + 'static,
        {
            let Some(backend) = self.assistant.backend.clone() else {
                let message = match &self.assistant.status {
                    Status::Unavailable(e) | Status::Off(e) => e.clone(),
                    _ => "the assistant is still connecting".to_owned(),
                };
                self.toast(Tone::Warning, message);
                return Update::redraw();
            };
            Update::redraw().with_command(Command::concurrent(async move {
                on_tokio(async move {
                    match call(backend).await {
                        Ok(Some(event)) => Some(Msg::Assistant(event)),
                        Ok(None) => None,
                        Err(e) => Some(Msg::Assistant(AssistantEvent::Error(e))),
                    }
                })
                .await
                .flatten()
            }))
        }

        pub(crate) fn assistant_submit(&mut self, text: String) -> Update<Msg> {
            let context = self.turn_context();
            let model = self.assistant.model_choice();
            let effort = self.assistant.effort.clone();
            self.assistant_call(move |a| async move {
                a.submit(&text, &context, model.as_ref(), effort.as_deref())
                    .await
                    .map(|_| None)
            })
        }

        pub(crate) fn assistant_cancel(&mut self) -> Update<Msg> {
            self.assistant_call(|a| async move { a.cancel_turn().await.map(|()| None) })
        }

        pub(crate) fn assistant_resolve(
            &mut self,
            id: String,
            approve: bool,
            remember: bool,
        ) -> Update<Msg> {
            self.assistant_call(move |a| async move {
                a.resolve_permission(&id, approve, remember)
                    .await
                    .map(|()| None)
            })
        }

        pub(crate) fn assistant_new(&mut self) -> Update<Msg> {
            self.assistant.transcript = None;
            self.assistant.scroll = 0;
            self.assistant_call(|a| async move { a.new_conversation().await.map(|_| None) })
        }

        /// Open the conversation picker; the list refreshes behind it
        /// (`list_conversations` emits `Conversations` itself).
        pub(crate) fn assistant_history(&mut self) -> Update<Msg> {
            let update = self.open_conversation_picker();
            update.merge(
                self.assistant_call(|a| async move { a.list_conversations().await.map(|_| None) }),
            )
        }

        pub(crate) fn assistant_delete(&mut self, id: String) -> Update<Msg> {
            self.assistant_call(
                move |a| async move { a.delete_conversation(&id).await.map(|()| None) },
            )
        }

        pub(crate) fn assistant_open(&mut self, id: String) -> Update<Msg> {
            if id.is_empty() {
                return self.open_conversation_picker();
            }
            self.assistant_call(move |a| async move {
                let list = a.list_conversations().await?;
                let session = list
                    .iter()
                    .find(|c| c.session_id.starts_with(&id))
                    .map(|c| c.session_id.clone())
                    .ok_or_else(|| format!("no conversation starts with {id}"))?;
                a.open_conversation(&session).await.map(|()| None)
            })
        }
    }
}
