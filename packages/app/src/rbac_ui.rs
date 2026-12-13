//! RBAC in the TUI: the `:rbac` table, "who can", "what can" and "can I".
//!
//! * `:rbac` is a synthetic kind ([`crate::synthetic`]): Roles and
//!   `ClusterRoles` flattened into one row per rule (API groups, resources,
//!   verbs) with the bindings that grant it and their subjects, from a
//!   reflector per RBAC kind. Its detail shows the role itself.
//! * Who can (`verb resource [name] [-n ns | -A]`) and what can (a user,
//!   group or `ServiceAccount`) list the four RBAC kinds once and evaluate
//!   them in-house ([`b9s_graph::rbac`]), showing each subject with the
//!   binding, role and rule that allow it.
//! * Can I asks the server about the current user: a
//!   `SelfSubjectAccessReview` (allowed or not, and why) and, for a
//!   namespace, a `SelfSubjectRulesReview` (every rule it has there). The
//!   API models these as `create`s, but a review is a question: the server
//!   answers it and stores nothing, so it changes no cluster state. That is
//!   why it skips preview → confirm and runs even when read-only; it is not
//!   an exception to the rule that writes are confirmed (see
//!   [`crate::actions`]).

use b9s_graph::rbac::{Grant, Query, Rbac, RuleRow, Subject, parse_query};
use b9s_kube::models::{ApiResource, Object, Table, TableColumn, TableRow};
use b9s_theme::Tone;
use bmux_tui_runtime::{Command, CommandKey, Update};
use serde_json::{Value, json};

use crate::field::TextField;
use crate::msg::Msg;
use crate::source::GraphKind;
use crate::state::{App, Modal};
use crate::write_ui::PromptFor;

/// The RBAC API group.
pub const RBAC_GROUP: &str = "rbac.authorization.k8s.io";
/// The synthetic rules kind's group (no cluster serves it).
const GROUP: &str = "b9s.dev";
/// The synthetic rules kind.
const KIND: &str = "RbacRule";
/// The RBAC kinds, by plural.
const KINDS: [&str; 4] = [
    "roles",
    "clusterroles",
    "rolebindings",
    "clusterrolebindings",
];

/// The synthetic `:rbac` kind.
#[must_use]
pub fn resource() -> ApiResource {
    ApiResource {
        group: GROUP.to_owned(),
        version: "v1".to_owned(),
        kind: KIND.to_owned(),
        plural: "rbac".to_owned(),
        singular: "rbacrule".to_owned(),
        short_names: vec!["rules".to_owned()],
        namespaced: true,
        verbs: vec!["list".to_owned()],
        categories: Vec::new(),
    }
}

/// Whether `resource` is the synthetic `:rbac` kind.
#[must_use]
pub fn is_rules(resource: &ApiResource) -> bool {
    resource.group == GROUP && resource.kind == KIND
}

/// The kinds `:rbac` lists.
#[must_use]
pub fn feed_kinds(resources: &[ApiResource]) -> Vec<GraphKind> {
    KINDS
        .iter()
        .filter_map(|plural| {
            resources
                .iter()
                .find(|r| r.group == RBAC_GROUP && r.plural == *plural)
        })
        .map(|r| GraphKind::new(r.clone()))
        .collect()
}

/// `user:alice`, `group:devs`, `sa:shop/web`.
fn short_subject(subject: &Subject) -> String {
    match subject.kind.as_str() {
        "ServiceAccount" => format!(
            "sa:{}/{}",
            subject.namespace.as_deref().unwrap_or_default(),
            subject.name
        ),
        kind => format!("{}:{}", kind.to_ascii_lowercase(), subject.name),
    }
}

/// The `:rbac` table: one row per rule.
#[must_use]
pub fn table(kinds: &[(ApiResource, Vec<Object>)]) -> Table {
    let rbac = Rbac::from_objects(kinds.iter().flat_map(|(_, objects)| objects));
    let column = |name: &str, priority: i32| TableColumn {
        name: name.to_owned(),
        type_: "string".to_owned(),
        format: if name == "Name" { "name" } else { "" }.to_owned(),
        description: String::new(),
        priority,
    };
    let rows = rbac
        .rows(None)
        .into_iter()
        .map(|row| table_row(&row))
        .collect();
    Table {
        column_definitions: vec![
            column("Name", 0),
            column("Kind", 0),
            column("API Groups", 0),
            column("Resources", 0),
            column("Verbs", 0),
            column("Subjects", 0),
            column("Bindings", 1),
        ],
        rows,
        metadata: Value::Null,
    }
}

fn table_row(row: &RuleRow) -> TableRow {
    let subjects: Vec<String> = row
        .bindings
        .iter()
        .flat_map(|b| b.subjects.iter().map(short_subject))
        .collect();
    let bindings: Vec<String> = row
        .bindings
        .iter()
        .map(b9s_graph::rbac::Binding::label)
        .collect();
    let mut metadata = json!({
        "name": row.role.name,
        "uid": format!("rbac:{}", row.role.label()),
    });
    if let Some(ns) = &row.role.namespace {
        metadata["namespace"] = json!(ns);
    }
    let kind = if row.role.aggregated {
        format!("{} (aggregated)", row.role.kind)
    } else {
        row.role.kind.clone()
    };
    TableRow {
        cells: vec![
            json!(row.role.name),
            json!(kind),
            json!(row.rule.groups_text()),
            json!(row.rule.resources_text()),
            json!(row.rule.verbs.join(",")),
            json!(if subjects.is_empty() {
                "(not bound)".to_owned()
            } else {
                subjects.join(" ")
            }),
            json!(bindings.join(" ")),
        ],
        object: Some(Object(json!({
            "apiVersion": format!("{GROUP}/v1"),
            "kind": KIND,
            "metadata": metadata,
            "role": {"kind": row.role.kind, "index": row.index},
            "subjects": row.bindings.iter().flat_map(|b| b.subjects.iter().map(ToString::to_string)).collect::<Vec<_>>(),
        }))),
    }
}

/// The role a `:rbac` row stands for (its detail): the Role or
/// `ClusterRole`'s resource.
#[must_use]
pub fn role_resource(resources: &[ApiResource], row: &Object) -> Option<ApiResource> {
    let kind = row.str_at("/role/kind")?;
    resources
        .iter()
        .find(|r| r.group == RBAC_GROUP && r.kind == kind)
        .cloned()
}

/// What an RBAC question asks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Question {
    /// Who can do something (and the words asked).
    WhoCan(Query, String),
    /// What a subject can do.
    WhatCan(Subject),
}

/// A table of rows with padded columns.
fn columns(rows: &[Vec<String>]) -> Vec<String> {
    let mut widths = Vec::new();
    for row in rows {
        for (i, cell) in row.iter().enumerate() {
            let w = cell.chars().count();
            if widths.len() <= i {
                widths.push(w);
            } else {
                widths[i] = widths[i].max(w);
            }
        }
    }
    rows.iter()
        .map(|row| {
            let last = row.len().saturating_sub(1);
            row.iter()
                .enumerate()
                .map(|(i, cell)| {
                    if i == last {
                        cell.clone()
                    } else {
                        format!("{cell:<width$}  ", width = widths[i])
                    }
                })
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect()
}

/// `get,list pods, services`; other groups before their resources
/// (`apps: deployments`).
fn rule_text(grant: &Grant) -> String {
    let groups = grant.rule.groups_text();
    if grant.rule.resources.is_empty() || groups == "core" {
        format!(
            "{} {}",
            grant.rule.verbs.join(","),
            grant.rule.resources_text()
        )
    } else {
        format!(
            "{} {groups}: {}",
            grant.rule.verbs.join(","),
            grant.rule.resources_text()
        )
    }
}

/// What the scope of a who-can question covers, in words.
fn scope(query: &Query) -> String {
    if query.non_resource_url.is_some() {
        "(cluster-wide: ClusterRoleBindings)".to_owned()
    } else if query.any_namespace {
        "in any namespace (every binding)".to_owned()
    } else if let Some(ns) = &query.namespace {
        format!("in {ns} (its RoleBindings and every ClusterRoleBinding)")
    } else {
        "cluster-wide (ClusterRoleBindings; -n <ns> adds a namespace's RoleBindings)".to_owned()
    }
}

/// The answer to `question`, as a title and lines.
#[must_use]
pub fn answer(rbac: &Rbac, question: &Question) -> (String, Vec<String>) {
    const CAVEAT: &str = "From RBAC objects only: other authorizers (webhooks, node) and system:masters (which bypasses RBAC) are not seen.";
    match question {
        Question::WhoCan(query, asked) => {
            let grants = rbac.who_can(query);
            let mut lines = vec![format!("Who can {asked}: {}", scope(query)), String::new()];
            if grants.is_empty() {
                lines.push("Nobody, as far as RBAC objects say.".to_owned());
            } else {
                let mut rows = vec![vec![
                    "SUBJECT".to_owned(),
                    "BINDING".to_owned(),
                    "ROLE".to_owned(),
                    "RULE".to_owned(),
                ]];
                rows.extend(grants.iter().map(|g| {
                    vec![
                        g.subject.to_string(),
                        g.binding.clone(),
                        g.role.clone(),
                        rule_text(g),
                    ]
                }));
                lines.extend(columns(&rows));
                let subjects: std::collections::BTreeSet<&Subject> =
                    grants.iter().map(|g| &g.subject).collect();
                lines.push(String::new());
                lines.push(crate::ui::plural(subjects.len(), "subject", "subjects"));
            }
            lines.push(CAVEAT.to_owned());
            (format!("Who can {asked}"), lines)
        }
        Question::WhatCan(subject) => {
            let grants = rbac.what_can(subject);
            let mut lines = vec![
                format!("What {subject} can do (with the groups it belongs to)"),
                String::new(),
            ];
            if grants.is_empty() {
                lines.push("Nothing, as far as RBAC objects say.".to_owned());
            } else {
                let mut rows = vec![vec![
                    "WHERE".to_owned(),
                    "VERBS".to_owned(),
                    "RESOURCES".to_owned(),
                    "API GROUPS".to_owned(),
                    "VIA".to_owned(),
                ]];
                rows.extend(grants.iter().map(|g| {
                    let via = if g.subject == *subject {
                        format!("{} → {}", g.binding, g.role)
                    } else {
                        format!("{} → {} (as {})", g.binding, g.role, g.subject)
                    };
                    vec![
                        g.namespace
                            .clone()
                            .unwrap_or_else(|| "everywhere".to_owned()),
                        g.rule.verbs.join(","),
                        g.rule.resources_text(),
                        g.rule.groups_text(),
                        via,
                    ]
                }));
                lines.extend(columns(&rows));
            }
            lines.push(String::new());
            lines.push(CAVEAT.to_owned());
            (format!("What can {subject} do"), lines)
        }
    }
}

/// The server's answer to "can I", as lines: the access review, then the
/// rules review (when asked for a namespace).
#[must_use]
pub fn can_i_lines(asked: &str, review: &Value, rules: Option<&Value>) -> Vec<String> {
    let allowed = review.pointer("/status/allowed").and_then(Value::as_bool) == Some(true);
    let denied = review.pointer("/status/denied").and_then(Value::as_bool) == Some(true);
    let reason = review
        .pointer("/status/reason")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let mut lines = vec![format!(
        "Can I {asked}: {}",
        if allowed {
            "yes"
        } else if denied {
            "no (denied)"
        } else {
            "no"
        }
    )];
    if !reason.is_empty() {
        lines.push(format!("  {reason}"));
    }
    if let Some(error) = review
        .pointer("/status/evaluationError")
        .and_then(Value::as_str)
        .filter(|e| !e.is_empty())
    {
        lines.push(format!("  evaluation error: {error}"));
    }
    let Some(rules) = rules else {
        return lines;
    };
    lines.push(String::new());
    lines.push("Everything I can do in the namespace (SelfSubjectRulesReview):".to_owned());
    let mut rows = vec![vec![
        "VERBS".to_owned(),
        "RESOURCES".to_owned(),
        "API GROUPS".to_owned(),
        "NAMES".to_owned(),
    ]];
    let list = |v: &Value, key: &str| -> String {
        v.get(key)
            .and_then(Value::as_array)
            .map_or_else(String::new, |a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(|s| if s.is_empty() { "core" } else { s })
                    .collect::<Vec<_>>()
                    .join(",")
            })
    };
    for rule in rules
        .pointer("/status/resourceRules")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        rows.push(vec![
            list(rule, "verbs"),
            list(rule, "resources"),
            list(rule, "apiGroups"),
            list(rule, "resourceNames"),
        ]);
    }
    for rule in rules
        .pointer("/status/nonResourceRules")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        rows.push(vec![
            list(rule, "verbs"),
            list(rule, "nonResourceURLs"),
            String::new(),
            String::new(),
        ]);
    }
    lines.extend(columns(&rows));
    if rules.pointer("/status/incomplete").and_then(Value::as_bool) == Some(true) {
        lines.push("(incomplete: another authorizer may allow more)".to_owned());
    }
    lines
}

/// The `authorization.k8s.io` review kinds.
fn review_resource(plural: &str, kind: &str) -> ApiResource {
    ApiResource {
        group: "authorization.k8s.io".to_owned(),
        version: "v1".to_owned(),
        kind: kind.to_owned(),
        plural: plural.to_owned(),
        namespaced: false,
        verbs: vec!["create".to_owned()],
        ..ApiResource::default()
    }
}

/// The access review asking `query`.
#[must_use]
pub fn access_review(query: &Query) -> Value {
    let mut attributes = json!({"verb": query.verb});
    if let Some(url) = &query.non_resource_url {
        return json!({
            "apiVersion": "authorization.k8s.io/v1",
            "kind": "SelfSubjectAccessReview",
            "spec": {"nonResourceAttributes": {"verb": query.verb, "path": url}},
        });
    }
    attributes["group"] = json!(query.group);
    attributes["resource"] = json!(query.resource);
    if let Some(sub) = &query.subresource {
        attributes["subresource"] = json!(sub);
    }
    if let Some(name) = &query.name {
        attributes["name"] = json!(name);
    }
    if let Some(ns) = &query.namespace {
        attributes["namespace"] = json!(ns);
    }
    json!({
        "apiVersion": "authorization.k8s.io/v1",
        "kind": "SelfSubjectAccessReview",
        "spec": {"resourceAttributes": attributes},
    })
}

impl App {
    /// `(group, plural)` of a kind as discovery knows it.
    fn discovered_kind(&self, name: &str) -> Option<(String, String)> {
        self.cluster
            .find(name, &self.config.aliases)
            .map(|r| (r.group.clone(), r.plural.clone()))
    }

    /// The question the selection suggests (`get pods -n shop`).
    fn suggested_question(&self) -> String {
        let kind = self
            .resources
            .resource
            .as_ref()
            .filter(|r| crate::synthetic::of(r).is_none())
            .map_or_else(|| "pods".to_owned(), |r| self.kind_name(r));
        self.namespace
            .as_ref()
            .map_or_else(|| format!("get {kind}"), |ns| format!("get {kind} -n {ns}"))
    }

    /// The subject the selection suggests (a `ServiceAccount` row, or the
    /// first subject of a `:rbac` row).
    fn suggested_subject(&self) -> String {
        let Some(row) = self.selected_row().and_then(|r| r.object.as_ref()) else {
            return String::new();
        };
        match row.kind() {
            Some("ServiceAccount") => format!(
                "ServiceAccount {}/{}",
                row.namespace().unwrap_or_default(),
                row.name()
            ),
            Some(KIND) => row
                .pointer("/subjects/0")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            _ => String::new(),
        }
    }

    /// The RBAC keys: open their prompts.
    pub(crate) fn rbac_action(&mut self, action: crate::keymap::Action) -> Update<Msg> {
        use crate::keymap::Action;
        let (title, placeholder, value, purpose) = match action {
            Action::WhoCan => (
                "Who can: verb resource [name] [-n namespace | -A]",
                "get pods -n shop",
                self.suggested_question(),
                PromptFor::WhoCan,
            ),
            Action::WhatCan => (
                "What can: User alice · Group devs · ServiceAccount shop/web",
                "ServiceAccount shop/web",
                self.suggested_subject(),
                PromptFor::WhatCan,
            ),
            Action::CanI => (
                "Can I: verb resource [name] [-n namespace]",
                "delete pods -n shop",
                self.suggested_question(),
                PromptFor::CanI,
            ),
            _ => return Update::none(),
        };
        self.modal = Some(Modal::Prompt {
            title: title.to_owned(),
            field: TextField::new(placeholder).with_value(&value),
            purpose,
        });
        Update::redraw()
    }

    /// A who-can, what-can or can-I prompt was answered.
    pub(crate) fn submit_rbac(&mut self, purpose: &PromptFor, answer: &str) -> Update<Msg> {
        let question = match purpose {
            PromptFor::WhoCan => match parse_query(answer, |name| self.discovered_kind(name)) {
                Ok(query) => Question::WhoCan(query, answer.to_owned()),
                Err(e) => {
                    self.toast(Tone::Warning, e);
                    return Update::redraw();
                }
            },
            PromptFor::WhatCan => match Subject::parse(answer) {
                Ok(subject) => Question::WhatCan(subject),
                Err(e) => {
                    self.toast(Tone::Warning, e);
                    return Update::redraw();
                }
            },
            PromptFor::CanI => return self.ask_can_i(answer),
            _ => return Update::none(),
        };
        self.modal = None;
        self.load_rbac(question)
    }

    /// List the RBAC kinds and answer `question`.
    fn load_rbac(&mut self, question: Question) -> Update<Msg> {
        let kinds: Vec<ApiResource> = feed_kinds(&self.cluster.resources)
            .into_iter()
            .map(|k| k.resource)
            .collect();
        let Some(client) = self
            .cluster
            .client
            .clone()
            .filter(|_| kinds.len() == KINDS.len())
        else {
            self.toast(
                Tone::Warning,
                "Not connected, or this cluster serves no RBAC kinds",
            );
            return Update::redraw();
        };
        self.toast(Tone::Info, "Reading roles and bindings…");
        Update::redraw().with_command(Command::replace(CommandKey::new("rbac"), async move {
            let mut objects = Vec::new();
            for kind in &kinds {
                match client.list(kind, None, None, None).await {
                    Ok(listed) => objects.extend(listed),
                    Err(e) => {
                        return Some(Msg::Rbac {
                            question: Box::new(question),
                            result: Err(format!("{}: {e}", kind.plural)),
                        });
                    }
                }
            }
            Some(Msg::Rbac {
                question: Box::new(question),
                result: Ok(objects),
            })
        }))
    }

    /// Roles and bindings arrived: answer the question.
    pub fn on_rbac(
        &mut self,
        question: &Question,
        result: Result<Vec<Object>, String>,
    ) -> Update<Msg> {
        let objects = match result {
            Ok(objects) => objects,
            Err(e) => {
                self.toast(Tone::Error, format!("Reading RBAC: {e}"));
                return Update::redraw();
            }
        };
        let rbac = Rbac::from_objects(&objects);
        let (title, lines) = answer(&rbac, question);
        self.modal = Some(Modal::Text {
            title,
            lines,
            scroll: 0,
        });
        Update::redraw()
    }

    /// Ask the server whether the current user may do `asked`: an access
    /// review, and a rules review for its namespace. Reviews store nothing
    /// (see the module's documentation), so nothing is confirmed.
    fn ask_can_i(&mut self, asked: &str) -> Update<Msg> {
        let query = match parse_query(asked, |name| self.discovered_kind(name)) {
            Ok(query) => query,
            Err(e) => {
                self.toast(Tone::Warning, e);
                return Update::redraw();
            }
        };
        let Some(api) = self.write_api() else {
            self.toast(Tone::Warning, "not connected");
            return Update::redraw();
        };
        self.modal = None;
        let asked = asked.to_owned();
        Update::redraw().with_command(Command::replace(CommandKey::new("can-i"), async move {
            let review = access_review(&query);
            let result = async {
                let answer = api
                    .create(
                        &review_resource("selfsubjectaccessreviews", "SelfSubjectAccessReview"),
                        None,
                        &review,
                        false,
                    )
                    .await
                    .map_err(|e| e.to_string())?;
                let rules = match &query.namespace {
                    Some(ns) => Some(
                        api.create(
                            &review_resource("selfsubjectrulesreviews", "SelfSubjectRulesReview"),
                            None,
                            &json!({
                                "apiVersion": "authorization.k8s.io/v1",
                                "kind": "SelfSubjectRulesReview",
                                "spec": {"namespace": ns},
                            }),
                            false,
                        )
                        .await
                        .map_err(|e| e.to_string())?,
                    ),
                    None => None,
                };
                Ok::<_, String>((answer, rules))
            }
            .await;
            Some(Msg::CanI {
                asked,
                result: Box::new(result),
            })
        }))
    }

    /// The server answered "can I".
    pub fn on_can_i(
        &mut self,
        asked: &str,
        result: Result<(Value, Option<Value>), String>,
    ) -> Update<Msg> {
        match result {
            Ok((review, rules)) => {
                self.modal = Some(Modal::Text {
                    title: format!("Can I {asked}"),
                    lines: can_i_lines(asked, &review, rules.as_ref()),
                    scroll: 0,
                });
            }
            Err(e) => self.toast(Tone::Error, format!("Can I: {e}")),
        }
        Update::redraw()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn access_reviews_ask_what_was_written() {
        let query = parse_query("get pods/log web -n shop", |n| {
            (n == "pods").then(|| (String::new(), "pods".to_owned()))
        })
        .unwrap();
        let review = access_review(&query);
        assert_eq!(
            review["spec"]["resourceAttributes"],
            json!({"verb": "get", "group": "", "resource": "pods", "subresource": "log", "name": "web", "namespace": "shop"})
        );
        let lines = can_i_lines(
            "get pods -n shop",
            &json!({"status": {"allowed": true, "reason": "RBAC: allowed by RoleBinding \"viewers\""}}),
            Some(
                &json!({"status": {"resourceRules": [{"verbs": ["get", "list"], "apiGroups": [""], "resources": ["pods"]}], "incomplete": false}}),
            ),
        );
        assert_eq!(lines[0], "Can I get pods -n shop: yes");
        assert!(
            lines
                .iter()
                .any(|l| l.starts_with("get,list") && l.contains("core"))
        );
    }
}
