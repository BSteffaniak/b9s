//! Used by (`U`): what uses an object.
//!
//! What uses the selected Secret, `ConfigMap`, claim,
//! `ServiceAccount`, `PriorityClass` or `StorageClass`: the pods, and the
//! workloads whose pod templates reference it, with how
//! ([`b9s_graph::used_by`]). The pods and workload kinds are listed once
//! (in the object's namespace; everywhere for a class), off the UI
//! thread; the answer is a menu whose first entry shows it in the graph
//! (`+secret/web-tls`: what uses it, and what owns that) and whose others
//! jump to each user's own table.

use b9s_graph::used_by::User;
use b9s_kube::models::{ApiResource, Object};
use b9s_theme::Tone;
use bmux_tui_components::uniform_list::UniformListState;
use bmux_tui_runtime::{Command, Update};

use crate::logs::{Choice, ChoicePurpose};
use crate::msg::Msg;
use crate::state::{App, Modal};
use crate::writes::{KubeApi, Target};

/// The kinds listed to find users: `(group, plural)`, and whether only a
/// `StorageClass` needs it.
const USER_KINDS: [(&str, &str, bool); 10] = [
    ("", "pods", false),
    ("apps", "deployments", false),
    ("apps", "statefulsets", false),
    ("apps", "daemonsets", false),
    ("apps", "replicasets", false),
    ("", "replicationcontrollers", false),
    ("batch", "jobs", false),
    ("batch", "cronjobs", false),
    ("", "persistentvolumeclaims", true),
    ("", "persistentvolumes", true),
];

/// What an answer jumps to: `(kind name for `:`, namespace, name)`.
pub type Jump = (String, Option<String>, String);

/// List what could use `target` and find what does.
pub(crate) async fn find(
    api: &dyn KubeApi,
    kinds: Vec<ApiResource>,
    target: &Target,
) -> Result<(Vec<User>, Vec<String>), String> {
    let mut objects: Vec<Object> = Vec::new();
    let mut hidden = Vec::new();
    for kind in kinds {
        let scope = target.namespace.as_deref().filter(|_| kind.namespaced);
        match api.list(&kind, scope, None).await {
            Ok(list) => objects.extend(list.into_iter().map(|mut o| {
                o.fill_type(&kind.api_version(), &kind.kind);
                o
            })),
            Err(e) if matches!(e.status_code(), Some(403 | 404)) => hidden.push(kind.plural),
            Err(e) => return Err(format!("{}: {e}", kind.plural)),
        }
    }
    let users = b9s_graph::used_by::used_by(
        &target.resource.kind,
        target.namespace.as_deref(),
        &target.name,
        &objects,
    );
    // A Deployment's ReplicaSets are the Deployment's.
    let users = users
        .into_iter()
        .filter(|u| {
            u.kind != "ReplicaSet"
                || !objects.iter().any(|o| {
                    o.kind() == Some("ReplicaSet")
                        && o.name() == u.name
                        && o.namespace() == u.namespace.as_deref()
                        && !o.owner_references().is_empty()
                })
        })
        .collect();
    Ok((users, hidden))
}

impl App {
    /// `U`: find what uses the selected object.
    pub fn used_by(&mut self) -> Update<Msg> {
        let target = self
            .write_targets()
            .into_iter()
            .find(|t| b9s_graph::used_by::applies(&t.resource.group, &t.resource.kind));
        let Some(target) = target else {
            self.toast(
                Tone::Info,
                "Used by works on Secrets, ConfigMaps, claims, ServiceAccounts, PriorityClasses and StorageClasses: select one",
            );
            return Update::redraw();
        };
        let Some(api) = self.write_api() else {
            self.toast(Tone::Warning, "Not connected");
            return Update::redraw();
        };
        let storage = target.resource.kind == "StorageClass";
        let kinds: Vec<ApiResource> = USER_KINDS
            .iter()
            .filter(|(_, _, only_storage)| storage || !only_storage)
            .filter_map(|(group, plural, _)| {
                self.cluster
                    .resources
                    .iter()
                    .find(|r| r.group == *group && r.plural == *plural && r.supports("list"))
                    .cloned()
            })
            .collect();
        self.toast(Tone::Info, format!("Finding what uses {}…", target.label()));
        Update::redraw().with_command(Command::concurrent(async move {
            let result = find(api.as_ref(), kinds, &target).await;
            Some(Msg::UsedBy {
                target: Box::new(target),
                result,
            })
        }))
    }

    /// What uses an object arrived: the menu.
    pub fn on_used_by(
        &mut self,
        target: &Target,
        result: Result<(Vec<User>, Vec<String>), String>,
    ) -> Update<Msg> {
        let (users, hidden) = match result {
            Ok(found) => found,
            Err(e) => {
                self.toast(Tone::Error, format!("Used by {}: {e}", target.label()));
                return Update::redraw();
            }
        };
        if self.modal.is_some() {
            return Update::none();
        }
        let what = format!(
            "{}/{}",
            target.resource.kind.to_ascii_lowercase(),
            target.name
        );
        let mut items = vec![(
            "⇢ Show in the graph".to_owned(),
            format!("+{what}: what uses it"),
        )];
        let mut jumps: Vec<Jump> = vec![(
            self.kind_name(&target.resource),
            target.namespace.clone(),
            format!("+{what}"),
        )];
        for user in &users {
            let label = match &user.namespace {
                Some(ns) if target.namespace.as_deref() != Some(ns.as_str()) => {
                    format!("{ns}/{}", user.label())
                }
                _ => user.label(),
            };
            items.push((label, user.via.join(", ")));
            let kind = self
                .cluster
                .resources
                .iter()
                .find(|r| r.group == user.group && r.kind == user.kind)
                .map_or_else(|| user.kind.to_ascii_lowercase(), |r| self.kind_name(r));
            jumps.push((kind, user.namespace.clone(), user.name.clone()));
        }
        let mut title = format!(
            "Used by {} · {}",
            target.label(),
            crate::ui::plural(users.len(), "user", "users")
        );
        if !hidden.is_empty() {
            title = format!("{title} (not listed: {})", hidden.join(", "));
        }
        self.modal = Some(Modal::Choice(Choice {
            title,
            items,
            rows: UniformListState {
                selected: usize::from(!users.is_empty()),
                ..UniformListState::default()
            },
            purpose: ChoicePurpose::UsedBy(jumps),
        }));
        Update::redraw()
    }

    /// A used-by entry was chosen: the graph (the first), or a user's
    /// table at it.
    pub(crate) fn used_by_jump(&mut self, index: usize, jumps: &[Jump]) -> Update<Msg> {
        let Some((kind, namespace, name)) = jumps.get(index).cloned() else {
            return Update::redraw();
        };
        let mut update = self.show_kind(&kind);
        if namespace.is_some() && self.namespace.is_some() && self.namespace != namespace {
            update = update.merge(self.set_namespace(namespace));
        }
        if index == 0 {
            self.resources.list.filter.set(&name);
            update = update.merge(self.after_field_change());
            if !self.graph_active() {
                update = update.merge(self.toggle_graph());
            }
            return update;
        }
        self.resources.restore = Some(name);
        update
    }
}

#[cfg(test)]
mod tests {
    use b9s_kube::models::Object;
    use bmux_keyboard::KeyCode;
    use serde_json::json;

    use super::*;
    use crate::tests::{ch, key};
    use crate::write_tests::{FakeApi, block_on, connected, list, select, toasts};

    fn users() -> Vec<Object> {
        vec![
            Object(json!({"apiVersion": "v1", "kind": "Pod",
                "metadata": {"name": "web-7d9f-abcde", "namespace": "shop"},
                "spec": {"volumes": [{"name": "tls", "secret": {"secretName": "web-tls"}}],
                         "containers": [{"name": "web"}]}})),
            Object(json!({"apiVersion": "apps/v1", "kind": "Deployment",
                "metadata": {"name": "web", "namespace": "shop"},
                "spec": {"template": {"spec": {"containers": [{"name": "web",
                    "envFrom": [{"secretRef": {"name": "web-tls"}}],
                    "env": [{"name": "K", "valueFrom": {"secretKeyRef": {"name": "web-tls", "key": "k"}}}]}]}}}})),
            Object(json!({"apiVersion": "apps/v1", "kind": "ReplicaSet",
                "metadata": {"name": "web-7d9f", "namespace": "shop",
                    "ownerReferences": [{"apiVersion": "apps/v1", "kind": "Deployment", "name": "web", "uid": "d"}]},
                "spec": {"template": {"spec": {"containers": [{"name": "web",
                    "envFrom": [{"secretRef": {"name": "web-tls"}}]}]}}}})),
        ]
    }

    fn on_secret(app: &mut App) {
        let secret = Object(json!({"apiVersion": "v1", "kind": "Secret",
            "metadata": {"name": "web-tls", "namespace": "shop"},
            "data": {"tls.key": "aHVudGVyMg=="}}));
        list(app, "secrets", &[secret]);
        select(app, "web-tls");
    }

    /// `U`, and the answer its command would send.
    fn used_by(app: &mut App, fake: &FakeApi) {
        let _ = app.on_event(&ch('U'));
        let target = app
            .write_targets()
            .into_iter()
            .next()
            .expect("a Secret selected");
        let kinds: Vec<ApiResource> = USER_KINDS
            .iter()
            .filter(|(_, _, storage)| !storage)
            .filter_map(|(g, p, _)| {
                app.cluster
                    .resources
                    .iter()
                    .find(|r| r.group == *g && r.plural == *p)
                    .cloned()
            })
            .collect();
        let result = block_on(find(fake, kinds, &target));
        let _ = app.on_message(Msg::UsedBy {
            target: Box::new(target),
            result,
        });
    }

    #[test]
    fn used_by_lists_pods_and_workloads_and_jumps_to_them() {
        let (mut app, fake) = connected(
            "staging",
            FakeApi {
                pods: users(),
                ..FakeApi::default()
            },
        );
        on_secret(&mut app);
        used_by(&mut app, &fake);
        let Some(Modal::Choice(choice)) = &app.modal else {
            panic!("a menu: {:?}", toasts(&app));
        };
        assert_eq!(choice.title, "Used by secret/web-tls · 2 users");
        assert_eq!(
            choice.items,
            [
                (
                    "⇢ Show in the graph".to_owned(),
                    "+secret/web-tls: what uses it".to_owned()
                ),
                ("pod/web-7d9f-abcde".to_owned(), "volume".to_owned()),
                ("deployment/web".to_owned(), "envFrom, env".to_owned()),
            ],
            "an owned ReplicaSet is its Deployment's"
        );
        assert!(
            fake.calls().iter().any(|c| c.starts_with("list pods shop")),
            "{:?}",
            fake.calls()
        );
        crate::snapshots::check("used_by", &mut app);
        // A user: its table, at it.
        let _ = app.on_event(&ch('j'));
        let _ = app.on_event(&key(KeyCode::Enter));
        assert_eq!(app.resources.kind, "deployments");
        assert_eq!(app.resources.restore.as_deref(), Some("web"));
        // The graph: what uses it.
        let _ = app.show_kind("secrets");
        on_secret(&mut app);
        used_by(&mut app, &fake);
        let _ = app.on_event(&ch('k'));
        let _ = app.on_event(&key(KeyCode::Enter));
        assert!(app.graph_active());
        assert_eq!(app.resources.list.filter.value(), "+secret/web-tls");
    }

    #[test]
    fn used_by_works_on_the_kinds_that_are_used() {
        let (mut app, _fake) = connected("staging", FakeApi::default());
        let _ = app.show_kind("deploy");
        let _ = app.on_event(&ch('U'));
        assert!(app.modal.is_none());
        assert!(
            toasts(&app)
                .iter()
                .any(|t| t.contains("Used by works on Secrets"))
        );
    }
}
