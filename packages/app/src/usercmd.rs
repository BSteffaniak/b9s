//! Your commands (k9s's plugins): `[commands.<name>]` in the config.
//!
//! Each command is an [`Action::User`] the keymap registers (with its key,
//! when it has one), so it is in the palette, in help under "Your
//! commands", and in the right-click menus of the kinds it applies to.
//! Running one expands its arguments' variables
//! ([`b9s_config::commands::VARIABLES`]) from what is selected (the cursor's
//! object; `{selection}` is every marked row, as `plural[.group]/name`),
//! then goes through [`crate::actions`] like everything else that acts:
//!
//! | | unprotected context | protected context |
//! |---|---|---|
//! | `confirm = true` (the default) | yes/no, showing the argv | the context's name typed (`protected = "typed"`), or refused (`"deny"`) |
//! | `confirm = false` | runs at once | as above |
//!
//! A read-only context (or `--read-only`) runs only commands with
//! `confirm = false`: they are declared safe.
//!
//! The command runs without a shell (each argument is one argument), with
//! `KUBECONFIG` (the files b9s read, `--kubeconfig` included), `B9S_CONTEXT`
//! and `B9S_NAMESPACE` in its environment. `background` runs it without a
//! terminal and toasts how it ended with its first lines of output; its
//! output (stdout and stderr as they came, the last [`MAX_LINES`] lines) is
//! kept with the run in memory, and `alt+u` ("Command runs") lists the past
//! runs and shows each one's output in the pager, colors kept.
//! `foreground` lends it the terminal the way the editor gets it
//! ([`crate::program::TerminalControl`]), and b9s repaints when it exits.
//! `pane` runs it on a local pseudo-terminal in a tab of the Shell pane
//! ([`crate::local_pty`], drawn as shells are): the pane keeps its screen
//! and scrollback when it exits, with a status line, and `enter` runs it
//! again (asking again, as configured).

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::io::BufRead as _;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use b9s_config::{CommandMode, ProtectedPolicy, UserCommand};
use b9s_kube::models::{ApiResource, Timestamp};
use b9s_theme::Tone;
use bmux_tui_runtime::{Command, CommandKey, Update};

use crate::actions::AppAction;
use crate::keymap::Action;
use crate::msg::Msg;
use crate::shell::SessionSource;
use crate::state::{App, Modal, Screen};
use crate::writes::{LineTone, PreviewLine, Target};

/// Lines of output a background command's toast shows.
const TOAST_LINES: usize = 2;
/// Lines of output kept from a background command (the last ones).
pub const MAX_LINES: usize = 5_000;
/// Characters kept of one line of output.
const MAX_LINE: usize = 16 * 1024;
/// Past runs kept (the oldest go first).
const MAX_RUNS: usize = 50;

/// A command ready to run: its arguments expanded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandRun {
    /// Its name.
    pub name: String,
    /// What it does.
    pub description: String,
    /// The program and its arguments.
    pub argv: Vec<String>,
    /// Extra environment.
    pub env: Vec<(String, String)>,
    /// How it runs.
    pub mode: CommandMode,
    /// It asks first.
    pub asks: bool,
    /// What it acts on (`shop/deployment/web`), for the confirmation.
    pub targets: Vec<String>,
    /// The pane session it runs again (a rerun takes over its tab).
    pub rerun_of: Option<u64>,
}

impl CommandRun {
    /// Whether it takes the terminal.
    #[must_use]
    pub const fn foreground(&self) -> bool {
        matches!(self.mode, CommandMode::Foreground)
    }
}

/// How a command ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finished {
    /// Its name.
    pub name: String,
    /// It had the terminal.
    pub foreground: bool,
    /// Its exit code (`None`: killed by a signal, or it never started).
    pub code: Option<i32>,
    /// What it printed (stdout and stderr as they came), background only:
    /// the last [`MAX_LINES`] lines.
    pub output: String,
    /// Lines dropped before those.
    pub dropped: usize,
    /// Why it could not run.
    pub error: Option<String>,
    /// The program and its arguments.
    pub argv: Vec<String>,
    /// What it acted on.
    pub targets: Vec<String>,
    /// When it started.
    pub started: Timestamp,
    /// How long it ran.
    pub took: Duration,
}

impl Finished {
    /// Nothing yet: `run` is starting.
    fn of(run: &CommandRun, foreground: bool) -> Self {
        Self {
            name: run.name.clone(),
            foreground,
            code: None,
            output: String::new(),
            dropped: 0,
            error: None,
            argv: run.argv.clone(),
            targets: run.targets.clone(),
            started: Timestamp::now(),
            took: Duration::ZERO,
        }
    }

    /// How it ended, in a word or two (`done`, `exited 3`).
    #[must_use]
    pub fn status(&self) -> String {
        if self.error.is_some() {
            return "failed".to_owned();
        }
        match self.code {
            Some(0) => "done".to_owned(),
            Some(code) => format!("exited {code}"),
            None => "killed".to_owned(),
        }
    }
}

/// A background command that ran: kept in memory for the runs list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PastRun {
    /// Its id (rows of the list).
    pub id: u64,
    /// How it ended, and its output.
    pub finished: Finished,
}

/// `took` for people: `0.4s`, `12s`, `3m 2s`, `1h 5m`.
#[must_use]
pub fn duration(took: Duration) -> String {
    let secs = took.as_secs();
    match secs {
        0..10 => format!("{:.1}s", took.as_secs_f64()),
        10..60 => format!("{secs}s"),
        60..3600 => format!("{}m {}s", secs / 60, secs % 60),
        _ => format!("{}h {}m", secs / 3600, secs % 3600 / 60),
    }
}

/// `hh:mm:ss` (UTC) of `t`.
fn clock(t: Timestamp) -> String {
    let text = t.to_rfc3339();
    text.get(11..19).unwrap_or(&text).to_owned()
}

/// Whether `entry` (from `kinds`) names `resource`: its plural, singular,
/// kind, a short name, `plural.group`, or an alias.
fn names(
    resource: &ApiResource,
    entry: &str,
    aliases: &std::collections::BTreeMap<String, String>,
) -> bool {
    let entry = entry.trim();
    resource.matches_name(entry)
        || aliases.get(entry).is_some_and(|target| {
            let target = target.rsplit('/').next().unwrap_or(target);
            resource.matches_name(target)
        })
}

/// Whether `command` applies to objects of `resource`.
#[must_use]
pub fn applies_to(
    command: &UserCommand,
    resource: &ApiResource,
    aliases: &std::collections::BTreeMap<String, String>,
) -> bool {
    command.any_kind() || command.kinds.iter().any(|k| names(resource, k, aliases))
}

/// Whether a command can run at all: a program, well-formed arguments and
/// only known variables (a broken one is warned about at load and never
/// offered).
#[must_use]
pub fn runnable(command: &UserCommand) -> bool {
    command.problems().iter().all(|p| p.starts_with("mode"))
}

/// `plural[.group]/name`, as kubectl takes it.
#[must_use]
pub fn kubectl_name(target: &Target) -> String {
    let r = &target.resource;
    if r.group.is_empty() {
        format!("{}/{}", r.plural, target.name)
    } else {
        format!("{}.{}/{}", r.plural, r.group, target.name)
    }
}

/// Expand `command`'s arguments with `lookup`; an argument that is exactly
/// `{selection}` becomes one argument per selected object.
///
/// # Errors
///
/// A malformed argument, or a variable without a value.
pub fn expand_argv(
    command: &UserCommand,
    selection: &[String],
    lookup: impl Fn(&str) -> Option<String>,
) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for arg in &command.command {
        let bare = arg
            .trim()
            .strip_prefix('{')
            .and_then(|a| a.strip_suffix('}'));
        if bare == Some("selection") {
            out.extend(selection.iter().cloned());
            continue;
        }
        out.push(b9s_config::commands::expand(arg, &lookup)?);
    }
    Ok(out)
}

/// The value of variable `var` for `primary` (the cursor's object).
#[must_use]
pub fn variable(
    var: &str,
    context: &str,
    namespace: &str,
    primary: Option<&Target>,
    selection: &[String],
) -> Option<String> {
    let target = primary;
    let r = target.map(|t| &t.resource);
    Some(match var {
        "context" => context.to_owned(),
        "namespace" => target
            .and_then(|t| t.namespace.clone())
            .unwrap_or_else(|| namespace.to_owned()),
        "name" => target?.name.clone(),
        "kind" => r?.kind.clone(),
        "group" => r?.group.clone(),
        "version" => r?.version.clone(),
        "resource" => r?.plural.clone(),
        "uid" => target?
            .object
            .as_ref()
            .and_then(|o| o.uid())
            .unwrap_or_default()
            .to_owned(),
        "selection" => selection.join(" "),
        _ => {
            let key = var.strip_prefix("labels.")?;
            target?
                .object
                .as_ref()
                .and_then(|o| o.labels().get(key).cloned())
                .unwrap_or_default()
        }
    })
}

/// Run `run` without a terminal: its exit and output (stdout and stderr
/// through one pipe, so they interleave as written; the last
/// [`MAX_LINES`] lines kept).
#[must_use]
pub fn run_captured(run: &CommandRun) -> Finished {
    let mut finished = Finished::of(run, false);
    let began = Instant::now();
    let Some((program, args)) = run.argv.split_first() else {
        finished.error = Some("no program".to_owned());
        return finished;
    };
    let spawned = std::io::pipe().and_then(|(reader, writer)| {
        let errors = writer.try_clone()?;
        // The command (and its copies of the pipe's writing end) is
        // dropped once started, so reading ends when the program's do.
        let child = std::process::Command::new(program)
            .args(args)
            .envs(run.env.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::null())
            .stdout(writer)
            .stderr(errors)
            .spawn()?;
        Ok((reader, child))
    });
    let (reader, mut child) = match spawned {
        Ok(started) => started,
        Err(e) => {
            finished.error = Some(format!("{program}: {e}"));
            return finished;
        }
    };
    let mut lines: VecDeque<String> = VecDeque::new();
    let mut reader = std::io::BufReader::new(reader);
    let mut line = Vec::new();
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                let text = String::from_utf8_lossy(&line);
                let text = text.strip_suffix('\n').unwrap_or(&text);
                let text = text.strip_suffix('\r').unwrap_or(text);
                lines.push_back(text.chars().take(MAX_LINE).collect());
                if lines.len() > MAX_LINES {
                    lines.pop_front();
                    finished.dropped += 1;
                }
            }
        }
    }
    match child.wait() {
        Ok(status) => finished.code = status.code(),
        Err(e) => finished.error = Some(format!("{program}: {e}")),
    }
    finished.took = began.elapsed();
    if !lines.is_empty() {
        finished.output = Vec::from(lines).join("\n") + "\n";
    }
    finished
}

/// Run `run` with the terminal (b9s has stepped aside).
fn run_attached(run: &CommandRun) -> Finished {
    let mut finished = Finished::of(run, true);
    let began = Instant::now();
    let Some((program, args)) = run.argv.split_first() else {
        finished.error = Some("no program".to_owned());
        return finished;
    };
    match std::process::Command::new(program)
        .args(args)
        .envs(run.env.iter().map(|(k, v)| (k, v)))
        .status()
    {
        Ok(status) => finished.code = status.code(),
        Err(e) => finished.error = Some(format!("{program}: {e}")),
    }
    finished.took = began.elapsed();
    finished
}

/// Run `run` in the foreground: lend the terminal (when b9s has one), run,
/// take it back.
async fn run_foreground(
    terminal: Option<Arc<crate::program::TerminalControl>>,
    run: CommandRun,
) -> Finished {
    let mut failed = Finished::of(&run, true);
    let Some(terminal) = terminal else {
        // No terminal to lend (tests): run it without one.
        failed.foreground = false;
        return switchy_async::task::spawn_blocking(move || run_captured(&run))
            .await
            .unwrap_or_else(|e| Finished {
                error: Some(e.to_string()),
                ..failed
            });
    };
    let suspended = terminal.suspend().await;
    let mut finished = match suspended {
        Ok(()) => {
            let failed = failed.clone();
            switchy_async::task::spawn_blocking(move || run_attached(&run))
                .await
                .unwrap_or_else(|e| Finished {
                    error: Some(e.to_string()),
                    ..failed
                })
        }
        Err(e) => Finished {
            error: Some(e.to_string()),
            ..failed
        },
    };
    // Always take the terminal back.
    if let Err(e) = terminal.resume() {
        finished.error.get_or_insert_with(|| e.to_string());
    }
    finished
}

/// The first lines of `output` worth a toast (without colors).
fn first_lines(output: &str) -> Vec<String> {
    output
        .lines()
        .map(|l| crate::ansi::strip(l).trim_end().to_owned())
        .filter(|l| !l.trim().is_empty())
        .take(TOAST_LINES)
        .collect()
}

impl App {
    /// Your command behind `action`, with its name.
    #[must_use]
    pub fn user_command(&self, action: Action) -> Option<(&String, &UserCommand)> {
        let Action::User(user) = action else {
            return None;
        };
        self.config.commands.iter().nth(usize::from(user.index))
    }

    /// What your commands act on: the cursor's object, and every object
    /// selected (the marked rows, else the cursor's).
    #[must_use]
    pub fn command_targets(&self) -> (Option<Target>, Vec<Target>) {
        match self.tab {
            Screen::Resources => {
                let targets = self.write_targets();
                let cursor = self.cursor_target();
                let primary = cursor.or_else(|| targets.first().cloned());
                (primary, targets)
            }
            Screen::Overview => {
                let target = self.overview_target();
                (target.clone(), target.into_iter().collect())
            }
            Screen::Events | Screen::PortForwards => (None, Vec::new()),
        }
    }

    /// The object under the cursor (the table's row, the graph's
    /// selection), whole as the app has it.
    fn cursor_target(&self) -> Option<Target> {
        if self.graph_active() {
            let node = self.selected_node()?;
            let gk = &node.key.group_kind;
            let resource = self
                .cluster
                .resources
                .iter()
                .find(|r| r.group == gk.group && r.kind == gk.kind)?
                .clone();
            return Some(Target {
                resource,
                namespace: node.namespace().map(str::to_owned),
                name: node.name().to_owned(),
                object: Some(node.object.clone()),
            });
        }
        let row = self.selected_row()?;
        let name = self.selected_row_name()?;
        Some(Target {
            resource: self.resources.resource.clone()?,
            namespace: row.namespace().map(str::to_owned),
            name,
            object: row.object.clone(),
        })
    }

    /// The kind on screen (the table's), for commands that need no object.
    fn command_kind(&self) -> Option<&ApiResource> {
        (self.tab == Screen::Resources)
            .then_some(self.resources.resource.as_ref())
            .flatten()
    }

    /// Whether your command `action` does something right now.
    #[must_use]
    pub fn user_command_available(&self, action: Action) -> bool {
        let Some((_, command)) = self.user_command(action) else {
            return false;
        };
        if !runnable(command) {
            return false;
        }
        let aliases = &self.config.aliases;
        if command.needs_object() {
            let (_, targets) = self.command_targets();
            return targets
                .iter()
                .any(|t| applies_to(command, &t.resource, aliases));
        }
        command.any_kind()
            || self
                .command_kind()
                .is_some_and(|r| applies_to(command, r, aliases))
    }

    /// Your commands that do something right now (palette, menus).
    #[must_use]
    pub fn user_commands_here(&self) -> Vec<Action> {
        self.keymap
            .user_actions()
            .iter()
            .map(|u| u.action)
            .filter(|a| self.user_command_available(*a))
            .collect()
    }

    /// Expand your command `action` for what is selected.
    ///
    /// # Errors
    ///
    /// Why it cannot run here.
    pub fn plan_user_command(&self, action: Action) -> Result<CommandRun, String> {
        let (name, command) = self
            .user_command(action)
            .ok_or_else(|| "no such command".to_owned())?;
        let aliases = &self.config.aliases;
        let (primary, targets) = self.command_targets();
        let targets: Vec<Target> = targets
            .into_iter()
            .filter(|t| applies_to(command, &t.resource, aliases))
            .collect();
        let primary = primary
            .filter(|t| applies_to(command, &t.resource, aliases))
            .or_else(|| targets.first().cloned());
        if command.needs_object() && primary.is_none() {
            return Err(format!("{name}: nothing it applies to is selected"));
        }
        let selection: Vec<String> = targets.iter().map(kubectl_name).collect();
        let context = self.context_name.clone().unwrap_or_default();
        let namespace = self
            .namespace
            .clone()
            .unwrap_or_else(|| "default".to_owned());
        let argv = expand_argv(command, &selection, |var| {
            variable(var, &context, &namespace, primary.as_ref(), &selection)
        })
        .map_err(|e| format!("{name}: {e}"))?;
        Ok(CommandRun {
            name: name.clone(),
            description: self.keymap.label(action),
            argv,
            env: self.command_env(),
            mode: command.mode,
            asks: command.asks(),
            targets: if targets.is_empty() {
                primary.iter().map(Target::long_label).collect()
            } else {
                targets.iter().map(Target::long_label).collect()
            },
            rerun_of: None,
        })
    }

    /// The environment your commands get, whatever their mode:
    /// `B9S_CONTEXT`, `B9S_NAMESPACE`, and `KUBECONFIG` (the files b9s read:
    /// `--kubeconfig`, else `$KUBECONFIG`, else `~/.kube/config`).
    #[must_use]
    pub fn command_env(&self) -> Vec<(String, String)> {
        let mut env = vec![
            (
                "B9S_CONTEXT".to_owned(),
                self.context_name.clone().unwrap_or_default(),
            ),
            (
                "B9S_NAMESPACE".to_owned(),
                self.namespace.clone().unwrap_or_default(),
            ),
        ];
        let kubeconfig = b9s_kube::kubeconfig::default_paths();
        if let Ok(joined) = std::env::join_paths(&kubeconfig)
            && !kubeconfig.is_empty()
        {
            env.push((
                "KUBECONFIG".to_owned(),
                joined.to_string_lossy().into_owned(),
            ));
        }
        env
    }

    /// Run your command `action`: expand it, then confirm as configured.
    pub fn run_user_command(&mut self, action: Action) -> Update<Msg> {
        let protected = self
            .user_command(action)
            .map_or(ProtectedPolicy::Typed, |(_, c)| c.protected);
        let run = match self.plan_user_command(action) {
            Ok(run) => run,
            Err(e) => {
                self.toast(Tone::Warning, e);
                return Update::redraw();
            }
        };
        if self.context.protected && protected == ProtectedPolicy::Deny {
            self.toast(
                Tone::Warning,
                format!(
                    "{} does not run in protected contexts ({} is protected)",
                    run.name,
                    self.context_label()
                ),
            );
            return Update::redraw();
        }
        self.request_action(AppAction::Command(Box::new(run)), None)
    }

    /// The confirmation's lines for a command.
    #[must_use]
    pub fn command_preview(&self, run: &CommandRun) -> Vec<PreviewLine> {
        let mut lines = vec![if self.context.protected {
            PreviewLine::new(
                LineTone::Error,
                format!("context: {}  (PROTECTED)", self.context_label()),
            )
        } else {
            PreviewLine::text(format!("context: {}", self.context_label()))
        }];
        lines.push(PreviewLine::text(format!(
            "runs: {}",
            run.argv
                .iter()
                .map(|a| shell_quote(a))
                .collect::<Vec<_>>()
                .join(" ")
        )));
        lines.push(PreviewLine::new(
            LineTone::Muted,
            match run.mode {
                CommandMode::Background => "in the background; a toast says how it ended",
                CommandMode::Pane => "in a terminal pane inside b9s (the Shell pane)",
                CommandMode::Foreground => "in the foreground: b9s steps aside until it exits",
            },
        ));
        if !run.targets.is_empty() {
            lines.push(PreviewLine::new(
                LineTone::Heading,
                format!(
                    "on {}:",
                    crate::ui::plural(run.targets.len(), "object", "objects")
                ),
            ));
            for target in &run.targets {
                lines.push(PreviewLine::text(format!("  • {target}")));
            }
        }
        lines
    }

    /// Start a confirmed command.
    pub fn start_command(&mut self, mut run: CommandRun) -> Update<Msg> {
        let key = CommandKey::new(format!("command-{}", self.next_stream()));
        let started = self.now();
        match run.mode {
            CommandMode::Foreground => {
                let terminal = self.terminal.get().cloned();
                Update::redraw().with_command(Command::replace(key, async move {
                    let mut finished = run_foreground(terminal, run).await;
                    finished.started = started;
                    Some(Msg::CommandFinished(Box::new(finished)))
                }))
            }
            CommandMode::Pane => {
                let id = self.next_stream();
                let replaces = run.rerun_of.take();
                let (argv, env) = (run.argv.clone(), run.env.clone());
                let session = self.new_session(id, SessionSource::Command(Box::new(run)));
                let size = session.terminal.size();
                self.add_popped_session(session, replaces, true)
                    .with_subscription(crate::local_pty::subscription(id, argv, env, size))
            }
            CommandMode::Background => {
                self.toast(Tone::Info, format!("Running {}…", run.name));
                Update::redraw().with_command(Command::replace(key, async move {
                    let failed = Finished::of(&run, false);
                    let mut finished =
                        switchy_async::task::spawn_blocking(move || run_captured(&run))
                            .await
                            .unwrap_or_else(|e| Finished {
                                error: Some(e.to_string()),
                                ..failed
                            });
                    finished.started = started;
                    Some(Msg::CommandFinished(Box::new(finished)))
                }))
            }
        }
    }

    /// A command ended: say how (a foreground one also repaints); a
    /// background one joins the past runs.
    pub fn command_finished(&mut self, finished: &Finished) -> Update<Msg> {
        let update = if finished.foreground {
            Update::reset()
        } else {
            Update::redraw()
        };
        let name = &finished.name;
        if !finished.foreground {
            let id = self.next_stream();
            self.command_runs.push(PastRun {
                id,
                finished: finished.clone(),
            });
            if self.command_runs.len() > MAX_RUNS {
                self.command_runs.remove(0);
            }
        }
        if let Some(error) = &finished.error {
            self.toast(Tone::Error, format!("{name}: {error}"));
            return update;
        }
        let ok = finished.code == Some(0);
        let lines = first_lines(&finished.output);
        let mut text = format!("{name} {}", finished.status());
        if !lines.is_empty() {
            text.push_str(": ");
            text.push_str(&lines.join(" · "));
        }
        let more = finished
            .output
            .lines()
            .filter(|l| !l.trim().is_empty())
            .count();
        if !finished.foreground
            && more > lines.len()
            && let Some(key) = self.keymap.key(Action::CommandOutput)
        {
            let _ = write!(text, " ({key}: all of it)");
        }
        self.toast(if ok { Tone::Success } else { Tone::Error }, text);
        update
    }

    /// The past runs of your background commands, newest first: `enter`
    /// shows one's output.
    pub fn show_command_output(&mut self) -> Update<Msg> {
        if self.command_runs.is_empty() {
            self.toast(Tone::Info, "No command has run in the background yet");
            return Update::redraw();
        }
        let now = self.now();
        let runs: Vec<&PastRun> = self.command_runs.iter().rev().collect();
        let items = runs
            .iter()
            .map(|run| {
                let f = &run.finished;
                let on = match f.targets.as_slice() {
                    [] => String::new(),
                    [one] => format!(" · {one}"),
                    [one, rest @ ..] => format!(" · {one} +{}", rest.len()),
                };
                (
                    format!("{}{on}", f.name),
                    format!(
                        "{} · {} ago · {} · {}",
                        clock(f.started),
                        f.started.age_at(now),
                        duration(f.took),
                        f.status()
                    ),
                )
            })
            .collect();
        let ids = runs.iter().map(|r| r.id).collect();
        self.modal = Some(Modal::Choice(crate::logs::Choice {
            title: format!("Command runs · {}", self.command_runs.len()),
            items,
            rows: bmux_tui_components::uniform_list::UniformListState::default(),
            purpose: crate::logs::ChoicePurpose::CommandRuns(ids),
        }));
        Update::redraw()
    }

    /// Past run `id` in the pager: what ran, on what, when, how long, how
    /// it ended, and its output (colors kept).
    pub fn show_command_run(&mut self, id: u64) -> Update<Msg> {
        let Some(run) = self.command_runs.iter().find(|r| r.id == id) else {
            return Update::redraw();
        };
        let f = &run.finished;
        let mut lines = vec![format!(
            "$ {}",
            f.argv
                .iter()
                .map(|a| shell_quote(a))
                .collect::<Vec<_>>()
                .join(" ")
        )];
        if !f.targets.is_empty() {
            lines.push(format!("on {}", f.targets.join(", ")));
        }
        let mut how = format!(
            "started {} ({} ago) · took {} · {}",
            clock(f.started),
            f.started.age_at(self.now()),
            duration(f.took),
            f.status()
        );
        if let Some(error) = &f.error {
            let _ = write!(how, ": {error}");
        }
        lines.push(how);
        lines.push(String::new());
        if f.dropped > 0 {
            lines.push(format!(
                "… {} earlier lines dropped (the last {MAX_LINES} are kept)",
                f.dropped
            ));
        }
        if f.output.is_empty() {
            lines.push("(no output)".to_owned());
        } else {
            lines.extend(f.output.lines().map(str::to_owned));
        }
        self.modal = Some(Modal::Text {
            title: format!("{} · {}", f.name, f.status()),
            lines,
            scroll: 0,
        });
        Update::redraw()
    }
}

/// `arg` as a shell would need it quoted (for showing argv).
#[must_use]
pub fn shell_quote(arg: &str) -> String {
    let plain = !arg.is_empty()
        && arg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./=:,@%+".contains(c));
    if plain {
        arg.to_owned()
    } else {
        format!("'{}'", arg.replace('\'', r"'\''"))
    }
}
