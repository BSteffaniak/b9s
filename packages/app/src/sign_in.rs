//! Signing in again when the context's exec plugin says its sign-in expired (an AWS SSO
//! session behind `aws eks get-token`), and warning before it does.
//!
//! The auth layer recognizes the failure ([`b9s_kube::sign_in`]) and stops running the
//! plugin until b9s has signed in. Whatever meets it first (connecting, a feed) calls
//! [`App::note_sign_in`], which records it once per expiry in
//! [`crate::cluster::Cluster::sign_in`] and, as `[sign_in] when` says, asks ("Sign in
//! again?"), starts signing in, or only says how (`never`: no state, the error names the
//! command). The header shows `⚠ sign in` until it is done; [`Action::SignIn`] opens the
//! question from anywhere.
//!
//! Signing in is not a cluster write: it runs a local command (an argv, no shell) on a
//! terminal in the Shell pane ([`crate::shell::SessionSource::SignIn`]), with the user's
//! environment plus the exec plugin's `env`, so the device code, the URL and any prompt
//! are visible. It is allowed read-only and in protected contexts, without a typed name.
//! When it exits 0 the client runs the plugin again, b9s reconnects (or restarts its
//! feeds), and the tab closes after 2 s unless it is being scrolled; otherwise the tab
//! keeps its status line and the badge stays.
//!
//! Before it expires: once a minute while connected, b9s reads when the AWS SSO sign-in
//! behind the plugin expires ([`b9s_kube::aws_sso`]); within `[sign_in] warn_before` the
//! header says `⚠ SSO expires in 12m`, and past it signing in is needed before the plugin
//! fails. Sessions that renew themselves (a refresh token) have no known end: nothing is
//! shown for them.
//!
//! Adapted from bdata (`packages/app/src/app.rs`: `sign_in_for`, `start_sign_in`,
//! `on_signed_in`; `overlay.rs`: `ConfirmKind::SignIn`).

use std::time::Duration;

use b9s_config::{SignIn, SignInWhen};
use b9s_kube::SignInRequired;
use b9s_kube::aws_sso::{AwsFiles, SsoExpiry};
use b9s_kube::models::Timestamp;
use b9s_theme::Tone;
use bmux_tui_runtime::{Subscription, SubscriptionKey, Update};

use crate::keymap::Action;
use crate::msg::Msg;
use crate::shell::SessionSource;
use crate::state::{App, Modal};
use crate::writes::{LineTone, PreviewLine};

/// The SSO expiry subscription's key.
pub const SSO_EXPIRY: &str = "sso-expiry";
/// How often the SSO expiry is read while connected.
pub const SSO_EVERY: Duration = Duration::from_mins(1);
/// How long a finished sign-in's tab stays.
pub const CLOSE_AFTER: Duration = Duration::from_secs(2);

/// A sign-in the context needs (once per expiry).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignInNeeded {
    /// The context.
    pub context: String,
    /// What to run, and why.
    pub sign_in: SignInRequired,
    /// When it was first seen.
    pub since: Timestamp,
    /// Asked (or, with `auto`, started) for this expiry.
    pub handled: bool,
    /// The sign-in session running, if any.
    pub running: Option<u64>,
}

/// A sign-in running in a terminal pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignInRun {
    /// The context it signs in for.
    pub context: String,
    /// The program and its arguments.
    pub argv: Vec<String>,
    /// The exec plugin's `env`, added to the user's environment.
    pub env: Vec<(String, String)>,
}

impl SignInRun {
    /// The tab's label (`⟲ sign in · dev · aws sso login --profile dev`).
    #[must_use]
    pub fn label(&self) -> String {
        format!(
            "⟲ sign in · {} · {}",
            self.context,
            b9s_kube::sign_in::command_line(&self.argv)
        )
    }
}

impl App {
    /// How this context signs in again (`[sign_in]` and the context's own).
    #[must_use]
    pub fn sign_in_settings(&self) -> SignIn {
        self.config.sign_in(&self.context)
    }

    /// `sign_in` with the configured command, if one is set.
    fn configured(&self, mut sign_in: SignInRequired) -> SignInRequired {
        if let Some(command) = self.sign_in_settings().command {
            sign_in.command = command;
        }
        sign_in
    }

    /// Something failed because the context's sign-in expired: remember it (once per
    /// expiry) and ask, start signing in, or only say how, as `[sign_in] when` says.
    pub fn note_sign_in(&mut self, sign_in: &SignInRequired) -> Update<Msg> {
        let Some(context) = self.context_name.clone() else {
            return Update::none();
        };
        let settings = self.sign_in_settings();
        if settings.when == SignInWhen::Never {
            return Update::none();
        }
        if let Some(needed) = &mut self.cluster.sign_in {
            // The same expiry, seen again (another feed, a retry).
            needed.sign_in.message.clone_from(&sign_in.message);
            return Update::none();
        }
        log::info!(
            "{context}: signing in again is needed (`{}`)",
            sign_in.command_line()
        );
        self.cluster.sign_in = Some(SignInNeeded {
            context,
            sign_in: self.configured(sign_in.clone()),
            since: self.now(),
            handled: false,
            running: None,
        });
        self.handle_sign_in().merge(Update::redraw())
    }

    /// Ask, or start, for a sign-in not handled yet (a modal already open waits).
    fn handle_sign_in(&mut self) -> Update<Msg> {
        let Some(needed) = self.cluster.sign_in.as_ref().filter(|n| !n.handled) else {
            return Update::none();
        };
        let sign_in = needed.sign_in.clone();
        match self.sign_in_settings().when {
            SignInWhen::Auto => {
                self.mark_handled();
                self.start_sign_in(&sign_in, None)
            }
            SignInWhen::Ask if self.modal.is_none() => {
                self.mark_handled();
                self.modal = Some(Modal::SignIn(Box::new(sign_in)));
                Update::redraw()
            }
            SignInWhen::Ask | SignInWhen::Never => Update::none(),
        }
    }

    const fn mark_handled(&mut self) {
        if let Some(needed) = &mut self.cluster.sign_in {
            needed.handled = true;
        }
    }

    /// Each tick: ask about a sign-in that waited for another modal to close.
    pub(crate) fn sign_in_tick(&mut self) -> Update<Msg> {
        if self.modal.is_none() && self.cluster.sign_in.as_ref().is_some_and(|n| !n.handled) {
            return self.handle_sign_in();
        }
        Update::none()
    }

    /// What signing in now would run: the sign-in needed, else the plugin's own (before
    /// it fails, or asked for by hand).
    #[must_use]
    pub fn sign_in_now(&self) -> Option<SignInRequired> {
        if let Some(needed) = &self.cluster.sign_in {
            return Some(needed.sign_in.clone());
        }
        let exec = self.cluster.client.as_ref()?.exec_config()?;
        let message = self.cluster.sso.as_ref().map_or_else(
            || {
                format!(
                    "Signing in again renews {}'s credentials.",
                    self.context_label()
                )
            },
            |sso| sso_message(sso, self.now()),
        );
        b9s_kube::sign_in::for_plugin(exec, self.sign_in_settings().command.as_deref(), &message)
    }

    /// Whether [`Action::SignIn`] does something.
    #[must_use]
    pub fn sign_in_available(&self) -> bool {
        self.cluster
            .sign_in
            .as_ref()
            .is_none_or(|n| n.running.is_none())
            && self.sign_in_now().is_some()
    }

    /// [`Action::SignIn`]: ask "Sign in again?" (a sign-in running is shown instead).
    pub fn sign_in_action(&mut self) -> Update<Msg> {
        if let Some(id) = self.cluster.sign_in.as_ref().and_then(|n| n.running) {
            return self.show_session(id);
        }
        let Some(sign_in) = self.sign_in_now() else {
            self.toast(
                Tone::Warning,
                format!(
                    "{} has no sign-in b9s can run: its credentials don't come from an AWS \
                     exec plugin, and [sign_in] command is not set",
                    self.context_label()
                ),
            );
            return Update::redraw();
        };
        self.mark_handled();
        self.modal = Some(Modal::SignIn(Box::new(sign_in)));
        Update::redraw()
    }

    /// The modal's answer: sign in (`always`: and say how not to be asked).
    pub fn sign_in_confirm(&mut self, always: bool) -> Update<Msg> {
        let Some(Modal::SignIn(sign_in)) = self.modal.take() else {
            return Update::none();
        };
        if always {
            let context = self.context_label().to_owned();
            self.toast(
                Tone::Info,
                format!(
                    "To sign in without asking, set when = \"auto\" under [context.{context}.sign_in] \
                     (or [sign_in]) in config.toml"
                ),
            );
        }
        self.start_sign_in(&sign_in, None)
    }

    /// The modal's "not now": the badge stays.
    pub fn sign_in_later(&mut self) -> Update<Msg> {
        self.modal = None;
        if self.cluster.sign_in.is_some() {
            let key = self
                .keymap
                .key(Action::SignIn)
                .map_or_default(|k| format!(" ({k})"));
            self.toast(
                Tone::Info,
                format!("Not signed in: ⚠ sign in in the header signs in later{key}"),
            );
        }
        Update::redraw()
    }

    /// Run `sign_in` in a terminal tab of the Shell pane (in place of session
    /// `replaces`, signing in again), shown and focused.
    pub fn start_sign_in(
        &mut self,
        sign_in: &SignInRequired,
        replaces: Option<u64>,
    ) -> Update<Msg> {
        let run = SignInRun {
            context: self.context_label().to_owned(),
            argv: sign_in.command.clone(),
            env: sign_in.env.clone(),
        };
        log::info!(
            "signing in to {} with `{}`",
            run.context,
            sign_in.command_line()
        );
        let id = self.next_stream();
        let (argv, env) = (run.argv.clone(), run.env.clone());
        let session = self.new_session(id, SessionSource::SignIn(Box::new(run)));
        let size = session.terminal.size();
        if let Some(needed) = &mut self.cluster.sign_in {
            needed.running = Some(id);
        }
        self.toast(
            Tone::Info,
            "Signing in: finish in the browser (the pane shows the code and the URL)",
        );
        self.add_popped_session(session, replaces, true)
            .with_subscription(crate::local_pty::subscription(id, argv, env, size))
    }

    /// Show session `id` in the Shell pane, focused.
    fn show_session(&mut self, id: u64) -> Update<Msg> {
        if let Some(pane) = self.shell.as_mut()
            && let Some(at) = pane.sessions.iter().position(|s| s.id == id)
        {
            pane.active = at;
            self.focus = crate::state::Focus::Shell;
        }
        Update::redraw()
    }

    /// A sign-in session ended (`code`: its exit code; `None` when it could not run or
    /// was killed).
    pub(crate) fn sign_in_ended(&mut self, id: u64, code: Option<i32>) -> Update<Msg> {
        let context = self
            .shell
            .as_ref()
            .and_then(|p| p.sessions.iter().find(|s| s.id == id))
            .and_then(|s| match &s.source {
                SessionSource::SignIn(run) => Some(run.context.clone()),
                _ => None,
            })
            .unwrap_or_default();
        if let Some(needed) = &mut self.cluster.sign_in
            && needed.running == Some(id)
        {
            needed.running = None;
        }
        if code != Some(0) {
            let how = code.map_or_else(
                || "did not finish".to_owned(),
                |c| format!("exited with {c}"),
            );
            self.toast(
                Tone::Warning,
                format!("Signing in {how}: ⚠ sign in in the header tries again"),
            );
            return Update::redraw();
        }
        log::info!("signed in to {context}");
        self.toast(Tone::Success, format!("Signed in to {context}"));
        let close = crate::streams::later(
            &format!("sign-in-close-{id}"),
            CLOSE_AFTER,
            Msg::SignInPaneDone { session: id },
        );
        if self.context_name.as_deref() != Some(context.as_str()) {
            return Update::redraw().with_command(close);
        }
        self.cluster.sign_in = None;
        self.cluster.sso = None;
        if let Some(client) = &self.cluster.client {
            client.signed_in();
        }
        if matches!(self.modal, Some(Modal::SignIn(_))) {
            self.modal = None;
        }
        self.refresh()
            .merge(self.watch_sso())
            .merge(Update::redraw())
            .with_command(close)
    }

    /// A successful sign-in's tab: close it, unless it is being scrolled or ran again.
    pub fn sign_in_pane_done(&mut self, id: u64) -> Update<Msg> {
        let Some(index) = self
            .shell
            .as_ref()
            .and_then(|p| p.sessions.iter().position(|s| s.id == id))
        else {
            return Update::none();
        };
        let Some(session) = self.shell.as_ref().map(|p| &p.sessions[index]) else {
            return Update::none();
        };
        let succeeded = matches!(
            session.state,
            crate::shell::SessionState::Exited { code: Some(0), .. }
        );
        if !succeeded || session.scrollback.is_some() {
            return Update::none();
        }
        self.close_session(index)
    }

    /// Keep reading when the AWS SSO sign-in behind the context's plugin expires, once a
    /// minute, while connected (nothing for other plugins).
    pub(crate) fn watch_sso(&self) -> Update<Msg> {
        let Some(exec) = self
            .cluster
            .client
            .as_ref()
            .and_then(|c| c.exec_config())
            .cloned()
        else {
            return Update::none();
        };
        let Some(files) = self.aws_files.clone().or_else(AwsFiles::from_env) else {
            return Update::none();
        };
        let generation = self.cluster.generation;
        Update::none().with_subscription(Subscription::new(
            SubscriptionKey::new(SSO_EXPIRY),
            move |sender| async move {
                loop {
                    let (exec, files) = (exec.clone(), files.clone());
                    let expiry = switchy_async::task::spawn_blocking(move || {
                        b9s_kube::aws_sso::plugin_expiry(&exec, &files)
                    })
                    .await
                    .ok()
                    .flatten();
                    let msg = Msg::SsoExpiry {
                        generation,
                        expiry: expiry.map(Box::new),
                    };
                    if sender.send(msg).await.is_err() {
                        return;
                    }
                    switchy_async::time::sleep(SSO_EVERY).await;
                }
            },
        ))
    }

    /// The SSO expiry was read: past it, signing in is needed.
    pub fn on_sso_expiry(
        &mut self,
        generation: u64,
        expiry: Option<Box<SsoExpiry>>,
    ) -> Update<Msg> {
        if generation != self.cluster.generation {
            return Update::none();
        }
        let expiry = expiry.map(|e| *e);
        let changed = self.cluster.sso != expiry;
        self.cluster.sso = expiry;
        let now = self.now();
        if let Some(sso) = self.cluster.sso.clone().filter(|s| s.expired_at(now))
            && self.cluster.sign_in.is_none()
            && let Some(exec) = self.cluster.client.as_ref().and_then(|c| c.exec_config())
            && let Some(sign_in) = b9s_kube::sign_in::for_plugin(
                exec,
                self.sign_in_settings().command.as_deref(),
                &sso_message(&sso, now),
            )
        {
            return self.note_sign_in(&sign_in);
        }
        if changed {
            Update::redraw()
        } else {
            Update::none()
        }
    }

    /// The header's badge: `⚠ sign in` while a sign-in is needed (`⟲ signing in` while
    /// one runs), `⚠ SSO expires in 12m` within `warn_before`; and its tone.
    #[must_use]
    pub fn sign_in_badge(&self) -> Option<(String, Tone)> {
        if let Some(needed) = &self.cluster.sign_in {
            return Some(if needed.running.is_some() {
                ("⟲ signing in".to_owned(), Tone::Info)
            } else {
                ("⚠ sign in".to_owned(), Tone::Warning)
            });
        }
        let sso = self.cluster.sso.as_ref().filter(|s| !s.refreshes)?;
        let warn = i64::try_from(self.sign_in_settings().warn_before_secs).unwrap_or(i64::MAX);
        let left = sso.seconds_left(self.now());
        (warn > 0 && left > 0 && left <= warn).then(|| {
            (
                format!(
                    "⚠ SSO expires in {}",
                    b9s_kube::models::time::format_age(left)
                ),
                Tone::Warning,
            )
        })
    }
}

/// What the SSO expiry means, for the modal.
fn sso_message(sso: &SsoExpiry, now: Timestamp) -> String {
    let left = sso.seconds_left(now);
    let when = if left > 0 {
        format!("expires in {}", b9s_kube::models::time::format_age(left))
    } else {
        format!("expired {} ago", b9s_kube::models::time::format_age(-left))
    };
    format!(
        "The AWS SSO session `{}` (profile `{}`) {when}.",
        sso.session.label(),
        sso.profile
    )
}

/// The modal's lines: what expired, what signing in runs, and how not to be asked.
#[must_use]
pub fn prompt_lines(app: &App, sign_in: &SignInRequired) -> Vec<PreviewLine> {
    let context = app.context_label();
    let needed = app.cluster.sign_in.is_some();
    let why = match (&sign_in.profile, needed) {
        (Some(profile), true) => {
            format!("The AWS SSO session for `{profile}` has expired ({context}).")
        }
        (None, true) => format!("The sign-in for {context} has expired."),
        (Some(profile), false) => format!("Sign in to {context} again (AWS profile `{profile}`)."),
        (None, false) => format!("Sign in to {context} again."),
    };
    let mut lines = vec![PreviewLine::new(LineTone::Heading, why)];
    if !sign_in.message.is_empty() {
        lines.push(PreviewLine::new(LineTone::Muted, sign_in.message.clone()));
    }
    lines.push(PreviewLine::text(String::new()));
    lines.push(PreviewLine::text(format!(
        "Signing in runs `{}` in a terminal pane (it may open your browser and show a code), \
         then reconnects.",
        sign_in.command_line()
    )));
    lines.push(PreviewLine::new(
        LineTone::Muted,
        format!(
            "Set when = \"auto\" under [context.{context}.sign_in] (or [sign_in]) to sign in \
             without asking."
        ),
    ));
    lines
}
