//! Port-forwards started from b9s: the dialog that starts one, and the
//! port-forwards screen (tab 3) that lists them.
//!
//! `f` on a pod, a Service or a workload (in the table or the graph) opens
//! a dialog: the remote port (the object's declared ports to pick from),
//! the local port (the same number by default, any free one when it is
//! taken), and the address to listen on (`127.0.0.1`). A Service forwards
//! to a ready pod it selects at the Service port's `targetPort`, a workload
//! to a ready pod of its own, as `kubectl port-forward` does.
//!
//! Forwards belong to the app, not a screen: they keep running while you
//! browse, and stop when the context changes (a toast says how many) and
//! when b9s quits. The screen shows each one's target, local address, pod,
//! connections, bytes in and out, errors and uptime; `x` stops one
//! (again: removes it), `R` starts it again (on a fresh pod), `y` copies
//! its URL and `o` opens it in the browser.
//!
//! In a protected context, starting a forward asks first with a plain
//! yes/no (a forward reads from the cluster and writes nothing, so typing
//! the context's name, as shells and writes need, is not asked).
//!
//! A pod or Service may declare its forwards in an annotation,
//! `k9scli.io/auto-port-forwards` (k9s's) or `b9s.io/port-forwards`:
//! `[container::][local:]remote`, comma-separated ([`annotated`]). `f`
//! then opens the dialog with the first one filled in (the toast lists the
//! rest), or, with `[ui] auto_port_forwards = true`, starts every one at
//! once and says which started (a protected context still asks, so there
//! the dialog opens instead).

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

use b9s_kube::models::{Object, Timestamp};
use b9s_kube::{PortForwardStats, TargetKind, TargetPort};
use b9s_theme::Tone;
use bmux_tui_components::uniform_list::UniformListState;
use bmux_tui_runtime::Update;

use crate::actions::AppAction;
use crate::field::TextField;
use crate::msg::Msg;
use crate::state::{App, Modal, Screen};
use crate::streams::{ForwardHandle, ForwardPlan, PortChoice, Started, StreamTarget};

/// Where a forward is.
#[derive(Debug, Clone)]
pub enum ForwardState {
    /// Resolving the target and binding the port.
    Starting,
    /// Listening.
    Active(Arc<dyn ForwardHandle>),
    /// It could not start.
    Failed(String),
    /// Stopped by hand.
    Stopped,
}

/// One forward.
#[derive(Debug, Clone)]
pub struct Forward {
    /// Its id.
    pub id: u64,
    /// What it forwards to.
    pub plan: ForwardPlan,
    /// `svc/web:80`.
    pub label: String,
    /// Where it is.
    pub state: ForwardState,
    /// The pod and port it reached.
    pub pod: Option<(String, u16)>,
    /// When it started listening.
    pub started: Option<Timestamp>,
}

impl Forward {
    /// The address it listens on (the asked-for one until it listens).
    #[must_use]
    pub fn local(&self) -> SocketAddr {
        match &self.state {
            ForwardState::Active(handle) => handle.local_addr(),
            _ => self.plan.local,
        }
    }

    /// Its URL (`http://127.0.0.1:8080`).
    #[must_use]
    pub fn url(&self) -> String {
        format!("http://{}", self.local())
    }

    /// Its traffic (zero until it listens).
    #[must_use]
    pub fn stats(&self) -> PortForwardStats {
        match &self.state {
            ForwardState::Active(handle) => handle.stats(),
            _ => PortForwardStats::default(),
        }
    }

    /// Stop it, if it runs.
    pub fn stop(&mut self) {
        if let ForwardState::Active(handle) = &self.state {
            handle.stop();
        }
        if matches!(self.state, ForwardState::Active(_) | ForwardState::Starting) {
            self.state = ForwardState::Stopped;
        }
    }

    /// `active`, `starting`, `failed: …`, `stopped`.
    #[must_use]
    pub fn state_text(&self) -> (String, Tone) {
        match &self.state {
            ForwardState::Starting => ("starting".to_owned(), Tone::Info),
            ForwardState::Active(h) if h.is_stopped() => ("stopped".to_owned(), Tone::Muted),
            ForwardState::Active(_) => ("active".to_owned(), Tone::Success),
            ForwardState::Failed(e) => (format!("failed: {e}"), Tone::Error),
            ForwardState::Stopped => ("stopped".to_owned(), Tone::Muted),
        }
    }
}

/// Every forward.
#[derive(Debug, Default)]
pub struct Forwards {
    /// The forwards, oldest first.
    pub items: Vec<Forward>,
}

/// The dialog's fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForwardField {
    /// The remote port.
    Remote,
    /// The local port.
    Local,
    /// The address to listen on.
    Address,
}

/// The port-forward dialog.
#[derive(Debug)]
pub struct ForwardDialog {
    /// What it forwards to.
    pub target: StreamTarget,
    /// Its kind.
    pub kind: TargetKind,
    /// The ports it declares.
    pub ports: Vec<PortChoice>,
    /// The highlighted port.
    pub rows: UniformListState,
    /// The remote port (a number or a name).
    pub remote: TextField,
    /// The local port (`0`: any free one).
    pub local: TextField,
    /// The address to listen on.
    pub address: TextField,
    /// The field with the keyboard.
    pub field: ForwardField,
    /// The local port was typed (else it follows the remote one).
    pub local_typed: bool,
    /// Why it cannot start yet.
    pub error: Option<String>,
}

impl ForwardDialog {
    /// A dialog for `target` (whole in `object`).
    #[must_use]
    pub fn new(target: StreamTarget, kind: TargetKind, object: &Object) -> Self {
        let ports = crate::streams::ports(object);
        let first = ports
            .first()
            .map_or_else(String::new, |p| p.port.to_string());
        Self {
            target,
            kind,
            ports,
            rows: UniformListState::default(),
            remote: TextField::new("port number or name").with_value(&first),
            local: TextField::new("0 picks a free port").with_value(&first),
            address: TextField::new("address").with_value("127.0.0.1"),
            field: ForwardField::Remote,
            local_typed: false,
            error: None,
        }
    }

    /// Fill the ports in from an annotation's forward.
    pub fn prefill(&mut self, forward: &Annotated) {
        self.remote.set(&forward.remote);
        if let Some(local) = forward.local {
            self.local.set(&local.to_string());
            self.local_typed = true;
        } else {
            self.local_typed = false;
            self.local.set(if forward.remote.parse::<u16>().is_ok() {
                &forward.remote
            } else {
                "0"
            });
        }
        if let Some(at) = self
            .ports
            .iter()
            .position(|p| p.port.to_string() == forward.remote)
        {
            self.rows.selected = at;
        }
        self.error = None;
    }

    /// The field with the keyboard.
    pub const fn field_mut(&mut self) -> &mut TextField {
        match self.field {
            ForwardField::Remote => &mut self.remote,
            ForwardField::Local => &mut self.local,
            ForwardField::Address => &mut self.address,
        }
    }

    /// Move to the next (or previous) field.
    pub const fn step(&mut self, forward: bool) {
        self.field = match (self.field, forward) {
            (ForwardField::Remote, true) | (ForwardField::Address, false) => ForwardField::Local,
            (ForwardField::Local, true) | (ForwardField::Remote, false) => ForwardField::Address,
            (ForwardField::Address, true) | (ForwardField::Local, false) => ForwardField::Remote,
        };
    }

    /// Use the highlighted declared port.
    pub fn pick(&mut self, index: usize) {
        let Some(port) = self.ports.get(index) else {
            return;
        };
        self.rows.selected = index;
        let text = port.port.to_string();
        self.remote.set(&text);
        if !self.local_typed {
            self.local.set(&text);
        }
        self.error = None;
    }

    /// A field changed.
    pub fn edited(&mut self) {
        self.error = None;
        match self.field {
            ForwardField::Local => self.local_typed = true,
            ForwardField::Remote if !self.local_typed => {
                let remote = self.remote.value().trim().to_owned();
                if remote.parse::<u16>().is_ok() {
                    self.local.set(&remote);
                } else {
                    self.local.set("0");
                }
            }
            _ => {}
        }
    }

    /// The plan the fields describe.
    ///
    /// # Errors
    ///
    /// What is wrong with a field.
    pub fn plan(&self) -> Result<ForwardPlan, String> {
        let remote = self.remote.value().trim();
        if remote.is_empty() || remote == "0" {
            return Err("give the remote port".to_owned());
        }
        let remote = TargetPort::from(remote);
        let local_text = self.local.value().trim();
        let local: u16 = if local_text.is_empty() {
            0
        } else {
            local_text
                .parse()
                .map_err(|_| format!("`{local_text}` is not a port number"))?
        };
        let address: IpAddr = self
            .address
            .value()
            .trim()
            .parse()
            .map_err(|_| format!("`{}` is not an IP address", self.address.value()))?;
        Ok(ForwardPlan {
            kind: self.kind,
            namespace: self.target.namespace.clone(),
            name: self.target.name.clone(),
            remote,
            local: SocketAddr::new(address, local),
            local_auto: !self.local_typed,
        })
    }
}

/// `svc/web:80`.
#[must_use]
pub fn forward_label(plan: &ForwardPlan) -> String {
    let kind = match plan.kind {
        TargetKind::Pod => "pod",
        TargetKind::Service => "svc",
        TargetKind::Deployment => "deploy",
        TargetKind::StatefulSet => "sts",
        TargetKind::DaemonSet => "ds",
        TargetKind::ReplicaSet => "rs",
        TargetKind::Job => "job",
    };
    let port = match &plan.remote {
        TargetPort::Number(n) => n.to_string(),
        TargetPort::Name(n) => n.clone(),
    };
    format!("{kind}/{}:{port}", plan.name)
}

/// `1.2 KiB`.
#[must_use]
pub fn bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    #[allow(clippy::cast_precision_loss)] // display only
    let mut value = n as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{n} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// A forward plan only asked how much confirming it needs.
const fn placeholder_plan() -> ForwardPlan {
    ForwardPlan {
        kind: TargetKind::Pod,
        namespace: String::new(),
        name: String::new(),
        remote: TargetPort::Number(1),
        local: SocketAddr::new(LOOPBACK, 0),
        local_auto: true,
    }
}

/// The annotations that declare port-forwards.
pub const FORWARD_ANNOTATIONS: [&str; 2] = ["k9scli.io/auto-port-forwards", "b9s.io/port-forwards"];

/// A port-forward an annotation declares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Annotated {
    /// The container (`None`: not named).
    pub container: Option<String>,
    /// The local port (`None`: the remote one, or any free one).
    pub local: Option<u16>,
    /// The remote port, by number or name.
    pub remote: String,
}

impl Annotated {
    /// `8080`, `9090→8080`, `http (web)`.
    #[must_use]
    pub fn label(&self) -> String {
        let mut out = self
            .local
            .map_or_else(|| self.remote.clone(), |l| format!("{l}→{}", self.remote));
        if let Some(c) = &self.container {
            out = format!("{out} ({c})");
        }
        out
    }
}

/// Parse `web::8080, proxy::9090:http, 5432` (k9s's
/// `[container::][local:]remote`, comma-separated). Entries that do not
/// parse are skipped.
#[must_use]
pub fn parse_annotation(text: &str) -> Vec<Annotated> {
    text.split(',')
        .map(str::trim)
        .filter(|e| !e.is_empty())
        .filter_map(|entry| {
            let (container, ports) = match entry.split_once("::") {
                Some((c, p)) => (Some(c.trim()).filter(|c| !c.is_empty()), p.trim()),
                None => (None, entry),
            };
            let (local, remote) = match ports.split_once(':') {
                Some((l, r)) => (Some(l.trim().parse::<u16>().ok()?), r.trim()),
                None => (None, ports),
            };
            let valid = !remote.is_empty()
                && remote != "0"
                && remote
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-');
            valid.then(|| Annotated {
                container: container.map(str::to_owned),
                local,
                remote: remote.to_owned(),
            })
        })
        .collect()
}

/// The port-forwards `object`'s annotations declare (the first annotation
/// that has any).
#[must_use]
pub fn annotated(object: &Object) -> Vec<Annotated> {
    let annotations = object.annotations();
    FORWARD_ANNOTATIONS
        .iter()
        .filter_map(|key| annotations.get(*key))
        .map(|text| parse_annotation(text))
        .find(|found| !found.is_empty())
        .unwrap_or_default()
}

/// The default listen address.
pub const LOOPBACK: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

impl App {
    /// Open the port-forward dialog for what is selected (`f`).
    pub fn open_forward(&mut self) -> Update<Msg> {
        let Some((target, kind)) = self.stream_targets().into_iter().find_map(|t| {
            let kind = crate::streams::forward_kind(&t.resource)?;
            Some((t, kind))
        }) else {
            self.toast(
                Tone::Info,
                "Forward to a pod, a service or a workload: select one",
            );
            return Update::redraw();
        };
        match target.object.clone() {
            Some(object) if object.pointer("/spec").is_some() => {
                self.forward_object(target, kind, &object)
            }
            _ => {
                let Some(client) = self.cluster.client.clone() else {
                    self.toast(Tone::Warning, "Not connected");
                    return Update::redraw();
                };
                Update::redraw().with_command(crate::streams::fetch(
                    client,
                    target,
                    crate::streams::Fetch::Forward,
                ))
            }
        }
    }

    /// An object asked for by a shell or a forward arrived.
    pub fn on_fetched(
        &mut self,
        purpose: crate::streams::Fetch,
        target: StreamTarget,
        result: Result<Box<Object>, String>,
    ) -> Update<Msg> {
        let object = match result {
            Ok(object) => *object,
            Err(e) => {
                self.toast(Tone::Error, e);
                return Update::redraw();
            }
        };
        if self.modal.is_some() {
            return Update::none();
        }
        match purpose {
            crate::streams::Fetch::Session(kind) => self.session_for(kind, &object),
            crate::streams::Fetch::Forward => {
                let Some(kind) = crate::streams::forward_kind(&target.resource) else {
                    return Update::none();
                };
                self.forward_object(target, kind, &object)
            }
        }
    }

    /// The object to forward to is here: start what its annotations
    /// declare (`[ui] auto_port_forwards`), or open the dialog, filled in
    /// from them when they declare any.
    fn forward_object(
        &mut self,
        target: StreamTarget,
        kind: TargetKind,
        object: &Object,
    ) -> Update<Msg> {
        let declared = annotated(object);
        let mut dialog = ForwardDialog::new(target, kind, object);
        let Some(first) = declared.first() else {
            self.modal = Some(Modal::Forward(Box::new(dialog)));
            return Update::redraw();
        };
        let auto = self.config.ui.auto_port_forwards
            && AppAction::Forward(dialog.plan().unwrap_or_else(|_| placeholder_plan()))
                .confirmation(self.context.protected)
                == crate::actions::Confirmation::None;
        if auto {
            let mut update = Update::redraw();
            let mut started = Vec::new();
            for forward in &declared {
                dialog.prefill(forward);
                match dialog.plan() {
                    Ok(plan) => {
                        started.push(forward_label(&plan));
                        update = update.merge(self.request_action(AppAction::Forward(plan), None));
                    }
                    Err(e) => self.toast(Tone::Warning, format!("{}: {e}", forward.label())),
                }
            }
            if !started.is_empty() {
                self.toast(
                    Tone::Success,
                    format!(
                        "Started from the annotation: {} (port-forwards tab)",
                        started.join(", ")
                    ),
                );
            }
            return update;
        }
        dialog.prefill(first);
        if declared.len() > 1 {
            let rest: Vec<String> = declared[1..].iter().map(Annotated::label).collect();
            self.toast(
                Tone::Info,
                format!("The annotation also declares {}", rest.join(", ")),
            );
        }
        self.modal = Some(Modal::Forward(Box::new(dialog)));
        Update::redraw()
    }

    /// The dialog's start: check the fields, then ask (in protected
    /// contexts) and start.
    pub fn submit_forward(&mut self) -> Update<Msg> {
        let Some(Modal::Forward(dialog)) = self.modal.as_mut() else {
            return Update::none();
        };
        match dialog.plan() {
            Ok(plan) => {
                self.modal = None;
                self.request_action(AppAction::Forward(plan), None)
            }
            Err(e) => {
                dialog.error = Some(e);
                Update::redraw()
            }
        }
    }

    /// Start a forward (confirmed).
    pub fn start_forward(&mut self, plan: ForwardPlan) -> Update<Msg> {
        let id = self.next_stream();
        let forward = Forward {
            id,
            label: forward_label(&plan),
            plan,
            state: ForwardState::Starting,
            pod: None,
            started: None,
        };
        self.toast(Tone::Info, format!("Forwarding {}…", forward.label));
        let command = self.forward_command(&forward);
        self.forwards.items.push(forward);
        command.map_or_else(Update::redraw, |c| Update::redraw().with_command(c))
    }

    fn forward_command(&self, forward: &Forward) -> Option<bmux_tui_runtime::Command<Msg>> {
        let client = self.cluster.client.clone()?;
        Some(crate::streams::start_forward(
            forward.id,
            client,
            forward.plan.clone(),
        ))
    }

    /// A forward started, or could not.
    pub fn forward_started(&mut self, id: u64, result: Result<Started, String>) -> Update<Msg> {
        let now = self.now();
        let Some(forward) = self.forwards.items.iter_mut().find(|f| f.id == id) else {
            // Removed meanwhile: stop it.
            if let Ok(started) = result {
                started.handle.stop();
            }
            return Update::none();
        };
        if !matches!(forward.state, ForwardState::Starting) {
            if let Ok(started) = result {
                started.handle.stop();
            }
            return Update::none();
        }
        let replies = self.writes.forward_replies.remove(&id).unwrap_or_default();
        let toast = match result {
            Ok(started) => {
                forward.pod = Some((started.pod, started.pod_port));
                forward.state = ForwardState::Active(started.handle);
                forward.started = Some(now);
                for reply in replies {
                    let _ = reply.send(Ok(serde_json::json!({
                        "ok": true,
                        "id": id,
                        "url": forward.url(),
                        "result": format!("forwarding {} → {}", forward.url(), forward.label),
                    })));
                }
                (
                    Tone::Success,
                    format!("Forwarding {} → {}", forward.url(), forward.label),
                )
            }
            Err(e) => {
                let text = format!("{}: {e}", forward.label);
                for reply in replies {
                    let _ = reply.send(Err(text.clone()));
                }
                forward.state = ForwardState::Failed(e);
                (Tone::Error, text)
            }
        };
        self.note_activity(toast.1.clone());
        self.toast(toast.0, toast.1);
        Update::redraw()
    }

    /// The forwards the screen shows (indices), filtered.
    #[must_use]
    pub fn visible_forwards(&self) -> Vec<usize> {
        let filter = self.port_forwards.filter.value().to_lowercase();
        self.forwards
            .items
            .iter()
            .enumerate()
            .filter(|(_, f)| {
                filter.is_empty()
                    || f.label.to_lowercase().contains(&filter)
                    || f.local().to_string().contains(&filter)
            })
            .map(|(i, _)| i)
            .collect()
    }

    /// The forward under the screen's cursor.
    fn selected_forward(&self) -> Option<usize> {
        self.visible_forwards()
            .get(self.port_forwards.rows.selected)
            .copied()
    }

    /// Whether a forward is under the cursor (for the palette).
    #[must_use]
    pub fn has_selected_forward(&self) -> bool {
        self.tab == Screen::PortForwards && self.selected_forward().is_some()
    }

    /// The screen's actions.
    pub fn forward_action(&mut self, action: crate::keymap::Action) -> Update<Msg> {
        use crate::keymap::Action as A;
        let Some(index) = self.selected_forward() else {
            return Update::none();
        };
        match action {
            A::ForwardStop => {
                let forward = &mut self.forwards.items[index];
                if matches!(
                    forward.state,
                    ForwardState::Active(_) | ForwardState::Starting
                ) {
                    forward.stop();
                    let text = format!("Stopped {}", forward.label);
                    self.toast(Tone::Info, text);
                } else {
                    let removed = self.forwards.items.remove(index);
                    let len = self.visible_forwards().len();
                    self.port_forwards.rows.selected =
                        self.port_forwards.rows.selected.min(len.saturating_sub(1));
                    self.toast(Tone::Info, format!("Removed {}", removed.label));
                }
                Update::redraw()
            }
            A::ForwardRestart => {
                let forward = &mut self.forwards.items[index];
                forward.stop();
                forward.state = ForwardState::Starting;
                forward.pod = None;
                forward.started = None;
                let label = forward.label.clone();
                let forward = forward.clone();
                self.toast(Tone::Info, format!("Restarting {label}…"));
                self.forward_command(&forward)
                    .map_or_else(Update::redraw, |c| Update::redraw().with_command(c))
            }
            A::ForwardCopyUrl => {
                let url = self.forwards.items[index].url();
                match crate::outside::copy(&url) {
                    Ok(()) => self.toast(Tone::Success, format!("Copied {url}")),
                    Err(e) => self.toast(Tone::Error, format!("Clipboard: {e}")),
                }
                Update::redraw()
            }
            A::ForwardOpen => {
                let url = self.forwards.items[index].url();
                if let Err(e) = crate::outside::open_url(&url) {
                    self.toast(Tone::Error, format!("Browser: {e}"));
                }
                Update::redraw()
            }
            _ => Update::none(),
        }
    }

    /// Stop the forward `id` (the assistant's `stop_port_forward`).
    pub fn stop_forward_by_id(&mut self, id: u64) -> Update<Msg> {
        if let Some(forward) = self.forwards.items.iter_mut().find(|f| f.id == id) {
            forward.stop();
            let text = format!("Stopped {}", forward.label);
            self.toast(Tone::Info, text);
        }
        Update::redraw()
    }

    /// Stop every forward and forget them (a context switch, quitting).
    /// Returns how many were running.
    pub fn stop_forwards(&mut self) -> usize {
        let running = self
            .forwards
            .items
            .iter()
            .filter(|f| matches!(f.state, ForwardState::Active(_) | ForwardState::Starting))
            .count();
        for forward in &mut self.forwards.items {
            forward.stop();
        }
        self.forwards.items.clear();
        self.port_forwards.rows.selected = 0;
        running
    }

    /// The dialog's actions: fields, the port list, start and close.
    pub fn forward_dialog_action(&mut self, action: crate::keymap::Action) -> Update<Msg> {
        use crate::keymap::Action as A;
        let Some(Modal::Forward(dialog)) = self.modal.as_mut() else {
            return Update::none();
        };
        match action {
            A::DialogNextField => dialog.step(true),
            A::DialogPreviousField => dialog.step(false),
            A::MenuUp | A::MenuDown | A::MenuPageUp | A::MenuPageDown => {
                let delta = match action {
                    A::MenuUp => -1,
                    A::MenuDown => 1,
                    A::MenuPageUp => -5,
                    _ => 5,
                };
                let len = dialog.ports.len();
                if len > 0 {
                    let mut i = dialog.rows.selected;
                    crate::update::step_cursor(&mut i, delta, len);
                    dialog.pick(i);
                }
            }
            A::MenuConfirm | A::InputSubmit => return self.submit_forward(),
            A::MenuClose | A::InputCancel => self.modal = None,
            _ => return Update::none(),
        }
        Update::redraw()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn target() -> StreamTarget {
        StreamTarget {
            resource: b9s_kube::builtin::services(),
            namespace: "shop".to_owned(),
            name: "web".to_owned(),
            object: None,
        }
    }

    #[test]
    fn the_dialog_prefills_and_checks_ports() {
        let svc = Object(json!({"kind": "Service", "spec": {"ports": [
            {"name": "http", "port": 80}, {"name": "admin", "port": 9000}
        ]}}));
        let mut dialog = ForwardDialog::new(target(), TargetKind::Service, &svc);
        assert_eq!(dialog.remote.value(), "80");
        assert_eq!(dialog.local.value(), "80");
        dialog.pick(1);
        assert_eq!(dialog.local.value(), "9000");
        let plan = dialog.plan().unwrap();
        assert_eq!(plan.remote, TargetPort::Number(9000));
        assert_eq!(plan.local, "127.0.0.1:9000".parse().unwrap());
        assert!(plan.local_auto);
        dialog.field = ForwardField::Local;
        dialog.local.set("x");
        dialog.edited();
        assert!(dialog.plan().unwrap_err().contains("not a port"));
        dialog.local.set("18080");
        assert!(!dialog.plan().unwrap().local_auto);
        assert_eq!(forward_label(&dialog.plan().unwrap()), "svc/web:9000");
    }

    #[test]
    fn annotations_declare_forwards_as_k9s_writes_them() {
        assert_eq!(
            parse_annotation("web::8080, proxy::9090:http,5432, bad::x:y, ::7000"),
            [
                Annotated {
                    container: Some("web".to_owned()),
                    local: None,
                    remote: "8080".to_owned()
                },
                Annotated {
                    container: Some("proxy".to_owned()),
                    local: Some(9090),
                    remote: "http".to_owned()
                },
                Annotated {
                    container: None,
                    local: None,
                    remote: "5432".to_owned()
                },
                Annotated {
                    container: None,
                    local: None,
                    remote: "7000".to_owned()
                },
            ]
        );
        let pod = Object(serde_json::json!({"metadata": {"annotations": {
            "b9s.io/port-forwards": "8443:443"}}}));
        assert_eq!(annotated(&pod)[0].label(), "8443→443");
        let k9s = Object(serde_json::json!({"metadata": {"annotations": {
            "k9scli.io/auto-port-forwards": "web::http"}}}));
        assert_eq!(annotated(&k9s)[0].label(), "http (web)");
        assert_eq!(annotated(&Object(serde_json::json!({}))), []);
    }

    #[test]
    fn bytes_are_human() {
        assert_eq!(bytes(12), "12 B");
        assert_eq!(bytes(2048), "2.0 KiB");
        assert_eq!(bytes(5 * 1024 * 1024), "5.0 MiB");
    }
}
