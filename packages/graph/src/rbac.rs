//! RBAC, evaluated in-house.
//!
//! From Roles, `ClusterRoles`, `RoleBindings` and
//! `ClusterRoleBindings`: every rule with the bindings that grant it
//! ([`Rbac::rows`]), who may do something ([`Rbac::who_can`]), and what a
//! subject may do ([`Rbac::what_can`]). No I/O.
//!
//! Matching follows the API server's authorizer
//! (`plugin/pkg/auth/authorizer/rbac`): a rule allows a request when its
//! verbs, API groups and resources each contain the request's (or `*`), a
//! subresource matches `resource/sub` or `*/sub`, and `resourceNames`, when
//! set, contain the object's name. A `ClusterRoleBinding` grants its role
//! everywhere; a `RoleBinding` grants its Role, or a `ClusterRole`'s rules,
//! in its own namespace only. Aggregated `ClusterRoles` are read as the
//! server materializes them (their `rules`). Subjects match as the server
//! sees them: a `ServiceAccount` is also the user
//! `system:serviceaccount:<ns>:<name>` and in the groups
//! `system:serviceaccounts`, `system:serviceaccounts:<ns>` and
//! `system:authenticated`; any user is in `system:authenticated`.
//!
//! What this cannot see: other authorizers (webhooks, node, ABAC), and
//! `system:masters`, which bypasses RBAC. For the current user, ask the
//! server (`SelfSubjectAccessReview`).

use std::fmt;

use b9s_kube_models::Object;
use serde_json::Value;

/// One rule of a role.
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Rule {
    /// Verbs (`get`, `*`).
    pub verbs: Vec<String>,
    /// API groups (`""` is the core group, `*` any).
    pub api_groups: Vec<String>,
    /// Resources (`pods`, `pods/log`, `*/scale`, `*`).
    pub resources: Vec<String>,
    /// Only these objects (empty: any).
    pub resource_names: Vec<String>,
    /// Non-resource URLs (`/healthz`, `/metrics`).
    pub non_resource_urls: Vec<String>,
}

fn strings(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

fn text(value: &Value, pointer: &str) -> Option<String> {
    value
        .pointer(pointer)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

impl Rule {
    fn of(value: &Value) -> Self {
        Self {
            verbs: strings(value.get("verbs")),
            api_groups: strings(value.get("apiGroups")),
            resources: strings(value.get("resources")),
            resource_names: strings(value.get("resourceNames")),
            non_resource_urls: strings(value.get("nonResourceURLs")),
        }
    }

    /// Whether it allows `verb`.
    #[must_use]
    pub fn allows_verb(&self, verb: &str) -> bool {
        self.verbs.iter().any(|v| v == "*" || v == verb)
    }

    /// Whether it covers the API group.
    #[must_use]
    pub fn covers_group(&self, group: &str) -> bool {
        self.api_groups.iter().any(|g| g == "*" || g == group)
    }

    /// Whether it covers `resource` (and `subresource`), as the server's
    /// `ResourceMatches`.
    #[must_use]
    pub fn covers_resource(&self, resource: &str, subresource: Option<&str>) -> bool {
        let combined =
            subresource.map_or_else(|| resource.to_owned(), |s| format!("{resource}/{s}"));
        self.resources.iter().any(|r| {
            r == "*"
                || *r == combined
                || subresource.is_some_and(|s| r.strip_prefix("*/") == Some(s))
        })
    }

    /// Whether it covers the object named `name` (`None`: the question is
    /// about any object, which a name-restricted rule covers in part).
    #[must_use]
    pub fn covers_name(&self, name: Option<&str>) -> bool {
        self.resource_names.is_empty()
            || name.is_none_or(|n| self.resource_names.iter().any(|r| r == n))
    }

    /// Whether it allows the request in `query` (resources only).
    #[must_use]
    pub fn allows(&self, query: &Query) -> bool {
        if let Some(url) = &query.non_resource_url {
            return self.allows_verb(&query.verb)
                && self.non_resource_urls.iter().any(|u| {
                    u == "*" || u == url || u.strip_suffix('*').is_some_and(|p| url.starts_with(p))
                });
        }
        self.allows_verb(&query.verb)
            && self.covers_group(&query.group)
            && self.covers_resource(&query.resource, query.subresource.as_deref())
            && self.covers_name(query.name.as_deref())
    }

    /// `pods, pods/log`.
    #[must_use]
    pub fn resources_text(&self) -> String {
        let mut out = if self.resources.is_empty() {
            self.non_resource_urls.join(", ")
        } else {
            self.resources.join(", ")
        };
        if !self.resource_names.is_empty() {
            out.push_str(" [");
            out.push_str(&self.resource_names.join(", "));
            out.push(']');
        }
        out
    }

    /// `"" (core), apps`.
    #[must_use]
    pub fn groups_text(&self) -> String {
        self.api_groups
            .iter()
            .map(|g| if g.is_empty() { "core" } else { g.as_str() })
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// A role: a Role (namespaced) or a `ClusterRole`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Role {
    /// `Role` or `ClusterRole`.
    pub kind: String,
    /// The namespace (Roles).
    pub namespace: Option<String>,
    /// The name.
    pub name: String,
    /// Its rules (an aggregated `ClusterRole`'s as the server materialized
    /// them).
    pub rules: Vec<Rule>,
    /// Whether its rules are aggregated from other `ClusterRoles`.
    pub aggregated: bool,
}

impl Role {
    /// `ClusterRole/view`, `Role/shop/web-reader`.
    #[must_use]
    pub fn label(&self) -> String {
        self.namespace.as_ref().map_or_else(
            || format!("{}/{}", self.kind, self.name),
            |ns| format!("{}/{ns}/{}", self.kind, self.name),
        )
    }
}

/// Who a binding names.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Subject {
    /// `User`, `Group` or `ServiceAccount`.
    pub kind: String,
    /// The name.
    pub name: String,
    /// The namespace (`ServiceAccount`s).
    pub namespace: Option<String>,
}

impl Subject {
    /// A subject.
    #[must_use]
    pub fn new(kind: &str, name: &str, namespace: Option<&str>) -> Self {
        Self {
            kind: kind.to_owned(),
            name: name.to_owned(),
            namespace: namespace.map(str::to_owned),
        }
    }

    /// Parse `User alice`, `group:devs`, `sa shop/web`,
    /// `system:serviceaccount:shop:web`, `ServiceAccount web -n shop`
    /// (a bare name is a user).
    ///
    /// # Errors
    ///
    /// What is missing.
    pub fn parse(text: &str) -> Result<Self, String> {
        let words: Vec<&str> = text.split_whitespace().collect();
        let mut namespace = None;
        let mut rest = Vec::new();
        let mut i = 0;
        while i < words.len() {
            if matches!(words[i], "-n" | "--namespace") {
                namespace = words.get(i + 1).map(|s| (*s).to_owned());
                i += 2;
                continue;
            }
            rest.push(words[i]);
            i += 1;
        }
        let (kind, name) = match rest.as_slice() {
            [one] => match one.split_once(':') {
                Some((k, n)) if !k.starts_with("system") => (k.to_owned(), n.to_owned()),
                _ => ("user".to_owned(), (*one).to_owned()),
            },
            [kind, name] => ((*kind).to_owned(), (*name).to_owned()),
            _ => {
                return Err(
                    "write a subject: User alice, Group devs, or ServiceAccount shop/web"
                        .to_owned(),
                );
            }
        };
        let kind = match kind.to_ascii_lowercase().as_str() {
            "user" | "u" => "User",
            "group" | "g" => "Group",
            "serviceaccount" | "sa" => "ServiceAccount",
            other => {
                return Err(format!(
                    "`{other}`: a subject is a User, Group or ServiceAccount"
                ));
            }
        };
        if let Some(rest) = name.strip_prefix("system:serviceaccount:")
            && let Some((ns, sa)) = rest.split_once(':')
        {
            return Ok(Self::new("ServiceAccount", sa, Some(ns)));
        }
        if kind == "ServiceAccount" {
            let (ns, sa) = match name.split_once('/') {
                Some((ns, sa)) => (Some(ns.to_owned()), sa.to_owned()),
                None => (namespace, name),
            };
            let ns = ns.ok_or("a ServiceAccount needs its namespace: shop/web, or -n shop")?;
            return Ok(Self::new(kind, &sa, Some(&ns)));
        }
        Ok(Self::new(kind, &name, None))
    }

    /// Every identity the server sees this subject as (itself, its user
    /// name and groups).
    fn identities(&self) -> Vec<Self> {
        let mut out = vec![self.clone()];
        match self.kind.as_str() {
            "ServiceAccount" => {
                let ns = self.namespace.clone().unwrap_or_default();
                out.push(Self::new(
                    "User",
                    &format!("system:serviceaccount:{ns}:{}", self.name),
                    None,
                ));
                out.push(Self::new("Group", "system:serviceaccounts", None));
                out.push(Self::new(
                    "Group",
                    &format!("system:serviceaccounts:{ns}"),
                    None,
                ));
                out.push(Self::new("Group", "system:authenticated", None));
            }
            "User" if !self.name.starts_with("system:anonymous") => {
                out.push(Self::new("Group", "system:authenticated", None));
            }
            _ => {}
        }
        out
    }

    /// Whether a binding's subject names `self` (a `ServiceAccount` as its
    /// user name too).
    fn names(&self, other: &Self) -> bool {
        if self.kind == "ServiceAccount" && other.kind == "ServiceAccount" {
            return self.name == other.name && self.namespace == other.namespace;
        }
        self.kind == other.kind && self.name == other.name
    }
}

impl fmt::Display for Subject {
    /// `User alice`, `ServiceAccount shop/web`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.namespace {
            Some(ns) if self.kind == "ServiceAccount" => {
                write!(f, "{} {ns}/{}", self.kind, self.name)
            }
            _ => write!(f, "{} {}", self.kind, self.name),
        }
    }
}

/// A `RoleBinding` or `ClusterRoleBinding`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Binding {
    /// `RoleBinding` or `ClusterRoleBinding`.
    pub kind: String,
    /// The namespace (`RoleBindings`).
    pub namespace: Option<String>,
    /// The name.
    pub name: String,
    /// The role's kind (`Role` or `ClusterRole`).
    pub role_kind: String,
    /// The role's name.
    pub role_name: String,
    /// Who it names.
    pub subjects: Vec<Subject>,
}

impl Binding {
    /// `ClusterRoleBinding/admins`, `RoleBinding/shop/readers`.
    #[must_use]
    pub fn label(&self) -> String {
        self.namespace.as_ref().map_or_else(
            || format!("{}/{}", self.kind, self.name),
            |ns| format!("{}/{ns}/{}", self.kind, self.name),
        )
    }

    /// Whether it grants in `namespace` (`None`: cluster-wide, which only
    /// a `ClusterRoleBinding` does).
    fn applies_in(&self, namespace: Option<&str>, any: bool) -> bool {
        self.namespace.is_none()
            || any
            || self.namespace.as_deref() == namespace && namespace.is_some()
    }
}

/// A question: may someone `verb` a resource (or a non-resource URL)?
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Query {
    /// The verb (`get`, `list`, `create`, …).
    pub verb: String,
    /// The API group (`""` for the core group).
    pub group: String,
    /// The resource's plural (`pods`).
    pub resource: String,
    /// A subresource (`log`, `exec`).
    pub subresource: Option<String>,
    /// One object's name.
    pub name: Option<String>,
    /// The namespace (`None`: cluster-wide).
    pub namespace: Option<String>,
    /// In any namespace (`-A`): `RoleBindings` everywhere count too.
    pub any_namespace: bool,
    /// A non-resource URL instead of a resource.
    pub non_resource_url: Option<String>,
}

/// Someone allowed something, and why.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Grant {
    /// Who.
    pub subject: Subject,
    /// The binding that grants it (`RoleBinding/shop/readers`).
    pub binding: String,
    /// The role it binds (`ClusterRole/view`).
    pub role: String,
    /// The rule that allows it.
    pub rule: Rule,
    /// Where it applies (`None`: everywhere).
    pub namespace: Option<String>,
}

/// One rule of one role, and who it is granted to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleRow {
    /// The role.
    pub role: Role,
    /// The rule's index in the role.
    pub index: usize,
    /// The rule.
    pub rule: Rule,
    /// The bindings that grant the role, with their subjects.
    pub bindings: Vec<Binding>,
}

/// Every role and binding.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Rbac {
    /// Roles and `ClusterRoles`.
    pub roles: Vec<Role>,
    /// `RoleBindings` and `ClusterRoleBindings`.
    pub bindings: Vec<Binding>,
}

impl Rbac {
    /// Read roles and bindings from `objects` (other kinds are ignored).
    #[must_use]
    pub fn from_objects<'a>(objects: impl IntoIterator<Item = &'a Object>) -> Self {
        let mut rbac = Self::default();
        for object in objects {
            let value = object.value();
            let kind = object.kind().unwrap_or_default();
            let namespace = object
                .namespace()
                .filter(|n| !n.is_empty())
                .map(str::to_owned);
            match kind {
                "Role" | "ClusterRole" => rbac.roles.push(Role {
                    kind: kind.to_owned(),
                    namespace: if kind == "Role" { namespace } else { None },
                    name: object.name().to_owned(),
                    rules: value
                        .get("rules")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .map(Rule::of)
                        .collect(),
                    aggregated: value.get("aggregationRule").is_some_and(|a| !a.is_null()),
                }),
                "RoleBinding" | "ClusterRoleBinding" => {
                    let binding_ns = if kind == "RoleBinding" {
                        namespace
                    } else {
                        None
                    };
                    let subjects = value
                        .get("subjects")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(|s| {
                            let kind = text(s, "/kind")?;
                            let name = text(s, "/name")?;
                            // A RoleBinding's ServiceAccount defaults to its namespace.
                            let ns = text(s, "/namespace").or_else(|| {
                                (kind == "ServiceAccount")
                                    .then(|| binding_ns.clone())
                                    .flatten()
                            });
                            Some(Subject {
                                namespace: if kind == "ServiceAccount" { ns } else { None },
                                kind,
                                name,
                            })
                        })
                        .collect();
                    rbac.bindings.push(Binding {
                        kind: kind.to_owned(),
                        namespace: binding_ns,
                        name: object.name().to_owned(),
                        role_kind: text(value, "/roleRef/kind").unwrap_or_default(),
                        role_name: text(value, "/roleRef/name").unwrap_or_default(),
                        subjects,
                    });
                }
                _ => {}
            }
        }
        rbac.roles.sort_by(|a, b| {
            (&a.kind, &a.namespace, &a.name).cmp(&(&b.kind, &b.namespace, &b.name))
        });
        rbac.bindings.sort_by(|a, b| {
            (&a.kind, &a.namespace, &a.name).cmp(&(&b.kind, &b.namespace, &b.name))
        });
        rbac
    }

    /// The role a binding refers to (a `RoleBinding`'s Role is in its
    /// namespace).
    #[must_use]
    pub fn role_of(&self, binding: &Binding) -> Option<&Role> {
        self.roles.iter().find(|r| {
            r.kind == binding.role_kind
                && r.name == binding.role_name
                && (r.kind == "ClusterRole" || r.namespace == binding.namespace)
        })
    }

    /// The bindings that grant `role`.
    fn bindings_of(&self, role: &Role) -> Vec<Binding> {
        self.bindings
            .iter()
            .filter(|b| self.role_of(b).is_some_and(|r| r == role))
            .cloned()
            .collect()
    }

    /// Every rule of every role, with the bindings granting it: Roles in
    /// `namespace` (every namespace's when `None`) and every
    /// `ClusterRole`.
    #[must_use]
    pub fn rows(&self, namespace: Option<&str>) -> Vec<RuleRow> {
        let mut out = Vec::new();
        for role in &self.roles {
            if role.kind == "Role" && namespace.is_some() && role.namespace.as_deref() != namespace
            {
                continue;
            }
            let bindings: Vec<Binding> = self
                .bindings_of(role)
                .into_iter()
                .filter(|b| {
                    namespace.is_none()
                        || b.namespace.is_none()
                        || b.namespace.as_deref() == namespace
                })
                .collect();
            for (index, rule) in role.rules.iter().enumerate() {
                out.push(RuleRow {
                    role: role.clone(),
                    index,
                    rule: rule.clone(),
                    bindings: bindings.clone(),
                });
            }
        }
        out
    }

    /// Who may do what `query` asks, with the binding and rule that allow
    /// it: `ClusterRoleBindings`, and `RoleBindings` in the query's
    /// namespace (or every namespace, with `any_namespace`).
    #[must_use]
    pub fn who_can(&self, query: &Query) -> Vec<Grant> {
        let mut out = Vec::new();
        for binding in &self.bindings {
            if !binding.applies_in(query.namespace.as_deref(), query.any_namespace) {
                continue;
            }
            // Non-resource URLs are cluster-wide only.
            if query.non_resource_url.is_some() && binding.namespace.is_some() {
                continue;
            }
            let Some(role) = self.role_of(binding) else {
                continue;
            };
            let Some(allowing) = role.rules.iter().find(|r| r.allows(query)) else {
                continue;
            };
            for subject in &binding.subjects {
                out.push(Grant {
                    subject: subject.clone(),
                    binding: binding.label(),
                    role: role.label(),
                    rule: allowing.clone(),
                    namespace: binding.namespace.clone(),
                });
            }
        }
        out.sort();
        out.dedup();
        out
    }

    /// Everything `subject` may do: each rule of each role bound to it
    /// (or to a user name or group it belongs to), with where it applies.
    #[must_use]
    pub fn what_can(&self, subject: &Subject) -> Vec<Grant> {
        let identities = subject.identities();
        let mut out = Vec::new();
        for binding in &self.bindings {
            let Some(via) = binding
                .subjects
                .iter()
                .find(|s| identities.iter().any(|i| i.names(s)))
            else {
                continue;
            };
            let Some(role) = self.role_of(binding) else {
                continue;
            };
            for rule in &role.rules {
                out.push(Grant {
                    subject: via.clone(),
                    binding: binding.label(),
                    role: role.label(),
                    rule: rule.clone(),
                    namespace: binding.namespace.clone(),
                });
            }
        }
        out.sort_by(|a, b| {
            (&a.namespace, &a.binding, &a.rule).cmp(&(&b.namespace, &b.binding, &b.rule))
        });
        out.dedup();
        out
    }
}

/// Parse `verb resource [name] [-n ns | -A]` into a query.
///
/// For example `get pods`, `create deployments.apps -n shop`, `get
/// pods/log web -n shop`, `get /healthz`. `resolve` maps what was written (a plural, short name or
/// kind, `plural.group`) to `(group, plural)` as discovery knows it.
///
/// # Errors
///
/// What is missing or unknown.
pub fn parse_query(
    text: &str,
    resolve: impl Fn(&str) -> Option<(String, String)>,
) -> Result<Query, String> {
    let words: Vec<&str> = text.split_whitespace().collect();
    let mut query = Query::default();
    let mut rest = Vec::new();
    let mut i = 0;
    while i < words.len() {
        match words[i] {
            "-n" | "--namespace" => {
                query.namespace =
                    Some((*words.get(i + 1).ok_or("-n needs a namespace")?).to_owned());
                i += 2;
                continue;
            }
            "-A" | "--all-namespaces" => query.any_namespace = true,
            word => rest.push(word),
        }
        i += 1;
    }
    let (verb, what, name) = match rest.as_slice() {
        [verb, what] => (*verb, *what, None),
        [verb, what, name] => (*verb, *what, Some((*name).to_owned())),
        _ => return Err("write: verb resource [name] [-n namespace | -A]".to_owned()),
    };
    query.verb = verb.to_ascii_lowercase();
    query.name = name;
    if what.starts_with('/') {
        query.non_resource_url = Some(what.to_owned());
        query.namespace = None;
        return Ok(query);
    }
    let (resource, subresource) = match what.split_once('/') {
        Some((r, s)) => (r, Some(s.to_owned())),
        None => (what, None),
    };
    if resource == "*" {
        "*".clone_into(&mut query.resource);
        "*".clone_into(&mut query.group);
    } else {
        let (group, plural) =
            resolve(resource).ok_or_else(|| format!("no kind `{resource}` here"))?;
        query.group = group;
        query.resource = plural;
    }
    query.subresource = subresource;
    Ok(query)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn object(kind: &str, ns: Option<&str>, name: &str, body: Value) -> Object {
        let mut value = json!({
            "apiVersion": "rbac.authorization.k8s.io/v1",
            "kind": kind,
            "metadata": {"name": name},
        });
        if let Some(ns) = ns {
            value["metadata"]["namespace"] = json!(ns);
        }
        if let Value::Object(extra) = body {
            for (k, v) in extra {
                value[k] = v;
            }
        }
        Object(value)
    }

    #[allow(clippy::too_many_lines)] // one fixture, every case in view
    fn rbac() -> Rbac {
        let objects = vec![
            object(
                "ClusterRole",
                None,
                "view",
                json!({"rules": [
                    {"apiGroups": [""], "resources": ["pods", "services"], "verbs": ["get", "list", "watch"]},
                    {"apiGroups": ["apps"], "resources": ["deployments"], "verbs": ["get", "list"]}
                ]}),
            ),
            // Aggregated: the server keeps the union in `rules`.
            object(
                "ClusterRole",
                None,
                "monitoring",
                json!({
                    "aggregationRule": {"clusterRoleSelectors": [{"matchLabels": {"example.com/aggregate-to-monitoring": "true"}}]},
                    "rules": [{"apiGroups": ["metrics.k8s.io"], "resources": ["pods"], "verbs": ["get"]}]
                }),
            ),
            object(
                "ClusterRole",
                None,
                "admin-all",
                json!({"rules": [
                    {"apiGroups": ["*"], "resources": ["*"], "verbs": ["*"]},
                    {"nonResourceURLs": ["/healthz", "/metrics*"], "verbs": ["get"]}
                ]}),
            ),
            object(
                "ClusterRole",
                None,
                "scaler",
                json!({"rules": [
                    {"apiGroups": ["apps"], "resources": ["*/scale"], "verbs": ["update", "patch"]}
                ]}),
            ),
            object(
                "Role",
                Some("shop"),
                "log-reader",
                json!({"rules": [
                    {"apiGroups": [""], "resources": ["pods/log"], "verbs": ["get"]},
                    {"apiGroups": [""], "resources": ["secrets"], "resourceNames": ["web-tls"], "verbs": ["get"]}
                ]}),
            ),
            object(
                "ClusterRoleBinding",
                None,
                "admins",
                json!({
                    "roleRef": {"kind": "ClusterRole", "name": "admin-all"},
                    "subjects": [{"kind": "Group", "name": "ops"}]
                }),
            ),
            object(
                "ClusterRoleBinding",
                None,
                "monitoring",
                json!({
                    "roleRef": {"kind": "ClusterRole", "name": "monitoring"},
                    "subjects": [{"kind": "ServiceAccount", "name": "prometheus", "namespace": "monitoring"}]
                }),
            ),
            // A ClusterRole granted in one namespace only.
            object(
                "RoleBinding",
                Some("shop"),
                "viewers",
                json!({
                    "roleRef": {"kind": "ClusterRole", "name": "view"},
                    "subjects": [{"kind": "User", "name": "alice"}, {"kind": "ServiceAccount", "name": "web"}]
                }),
            ),
            object(
                "RoleBinding",
                Some("shop"),
                "logs",
                json!({
                    "roleRef": {"kind": "Role", "name": "log-reader"},
                    "subjects": [{"kind": "Group", "name": "system:serviceaccounts:shop"}]
                }),
            ),
            object(
                "RoleBinding",
                Some("other"),
                "scalers",
                json!({
                    "roleRef": {"kind": "ClusterRole", "name": "scaler"},
                    "subjects": [{"kind": "User", "name": "bob"}]
                }),
            ),
            // Its role does not exist: it grants nothing.
            object(
                "ClusterRoleBinding",
                None,
                "dangling",
                json!({
                    "roleRef": {"kind": "ClusterRole", "name": "gone"},
                    "subjects": [{"kind": "User", "name": "carol"}]
                }),
            ),
        ];
        Rbac::from_objects(&objects)
    }

    fn resolve(name: &str) -> Option<(String, String)> {
        match name {
            "pods" | "po" | "pod" => Some((String::new(), "pods".to_owned())),
            "secrets" => Some((String::new(), "secrets".to_owned())),
            "deployments" | "deploy" | "deployments.apps" => {
                Some(("apps".to_owned(), "deployments".to_owned()))
            }
            "statefulsets" | "sts" => Some(("apps".to_owned(), "statefulsets".to_owned())),
            _ => None,
        }
    }

    fn who(rbac: &Rbac, question: &str) -> Vec<String> {
        let query = parse_query(question, resolve).unwrap();
        rbac.who_can(&query)
            .iter()
            .map(|g| format!("{} via {}", g.subject, g.binding))
            .collect()
    }

    #[test]
    fn who_can_follows_wildcards_and_binding_scopes() {
        let rbac = rbac();
        // Cluster-wide: only ClusterRoleBindings count.
        assert_eq!(
            who(&rbac, "list pods"),
            ["Group ops via ClusterRoleBinding/admins"]
        );
        // In `shop`: the RoleBinding of a ClusterRole too.
        assert_eq!(
            who(&rbac, "list pods -n shop"),
            [
                "Group ops via ClusterRoleBinding/admins",
                "ServiceAccount shop/web via RoleBinding/shop/viewers",
                "User alice via RoleBinding/shop/viewers",
            ]
        );
        // Not in another namespace.
        assert_eq!(
            who(&rbac, "list pods -n other"),
            ["Group ops via ClusterRoleBinding/admins"]
        );
        // Any namespace.
        assert_eq!(who(&rbac, "get deploy -A").len(), 3);
        // Verbs the role lacks.
        assert_eq!(
            who(&rbac, "delete pods -n shop"),
            ["Group ops via ClusterRoleBinding/admins"]
        );
        // An aggregated ClusterRole's materialized rules.
        let query = Query {
            verb: "get".to_owned(),
            group: "metrics.k8s.io".to_owned(),
            resource: "pods".to_owned(),
            ..Query::default()
        };
        let grants = rbac.who_can(&query);
        assert!(
            grants
                .iter()
                .any(|g| g.subject
                    == Subject::new("ServiceAccount", "prometheus", Some("monitoring")))
        );
        // `*/scale` matches any resource's scale subresource, not the resource.
        assert_eq!(
            who(&rbac, "patch sts/scale -n other"),
            [
                "Group ops via ClusterRoleBinding/admins",
                "User bob via RoleBinding/other/scalers"
            ]
        );
        assert_eq!(
            who(&rbac, "patch sts -n other"),
            ["Group ops via ClusterRoleBinding/admins"]
        );
        // Subresources and resource names.
        assert!(
            who(&rbac, "get pods/log -n shop").contains(
                &"Group system:serviceaccounts:shop via RoleBinding/shop/logs".to_owned()
            )
        );
        assert_eq!(who(&rbac, "get secrets web-tls -n shop").len(), 2);
        assert_eq!(
            who(&rbac, "get secrets db -n shop"),
            ["Group ops via ClusterRoleBinding/admins"]
        );
        // Non-resource URLs, with a trailing wildcard.
        assert_eq!(
            who(&rbac, "get /metrics/cadvisor"),
            ["Group ops via ClusterRoleBinding/admins"]
        );
        assert_eq!(who(&rbac, "post /healthz"), Vec::<String>::new());
    }

    #[test]
    fn what_can_includes_a_service_accounts_groups() {
        let rbac = rbac();
        let web = Subject::parse("sa shop/web").unwrap();
        let grants = rbac.what_can(&web);
        let lines: Vec<String> = grants
            .iter()
            .map(|g| {
                format!(
                    "{} {} {} {}",
                    g.binding,
                    g.rule.verbs.join(","),
                    g.rule.resources_text(),
                    g.subject
                )
            })
            .collect();
        assert_eq!(
            lines,
            [
                "RoleBinding/shop/logs get pods/log Group system:serviceaccounts:shop",
                "RoleBinding/shop/logs get secrets [web-tls] Group system:serviceaccounts:shop",
                "RoleBinding/shop/viewers get,list deployments ServiceAccount shop/web",
                "RoleBinding/shop/viewers get,list,watch pods, services ServiceAccount shop/web",
            ]
        );
        assert!(
            grants
                .iter()
                .all(|g| g.namespace.as_deref() == Some("shop"))
        );
        assert_eq!(rbac.what_can(&Subject::parse("carol").unwrap()), Vec::new());
        assert_eq!(
            rbac.what_can(&Subject::parse("Group ops").unwrap()).len(),
            2
        );
    }

    #[test]
    fn rows_flatten_rules_with_their_bindings() {
        let rbac = rbac();
        let rows = rbac.rows(Some("shop"));
        let view: Vec<&RuleRow> = rows.iter().filter(|r| r.role.name == "view").collect();
        assert_eq!(view.len(), 2);
        assert_eq!(view[0].bindings.len(), 1);
        assert_eq!(view[0].bindings[0].label(), "RoleBinding/shop/viewers");
        // Roles of other namespaces are left out; ClusterRoles stay.
        assert!(
            rows.iter()
                .all(|r| r.role.namespace.as_deref() != Some("other"))
        );
        let monitoring = rows.iter().find(|r| r.role.name == "monitoring").unwrap();
        assert!(monitoring.role.aggregated);
        assert_eq!(monitoring.rule.groups_text(), "metrics.k8s.io");
        assert_eq!(rbac.rows(None).len(), 8);
        // A binding to a role that is not there is no one's.
        let dangling = rbac.bindings.iter().find(|b| b.name == "dangling").unwrap();
        assert!(rbac.role_of(dangling).is_none());
    }

    #[test]
    fn parses_questions_and_subjects() {
        let q = parse_query("get pods/log web -n shop", resolve).unwrap();
        assert_eq!(
            (
                q.verb.as_str(),
                q.group.as_str(),
                q.resource.as_str(),
                q.subresource.as_deref(),
                q.name.as_deref(),
                q.namespace.as_deref()
            ),
            ("get", "", "pods", Some("log"), Some("web"), Some("shop"))
        );
        assert!(parse_query("get", resolve).is_err());
        assert_eq!(
            parse_query("get gizmos", resolve).unwrap_err(),
            "no kind `gizmos` here"
        );
        assert_eq!(
            Subject::parse("alice").unwrap(),
            Subject::new("User", "alice", None)
        );
        assert_eq!(
            Subject::parse("Group devs").unwrap(),
            Subject::new("Group", "devs", None)
        );
        assert_eq!(
            Subject::parse("system:serviceaccount:shop:web").unwrap(),
            Subject::new("ServiceAccount", "web", Some("shop"))
        );
        assert_eq!(
            Subject::parse("ServiceAccount web -n shop").unwrap(),
            Subject::new("ServiceAccount", "web", Some("shop"))
        );
        assert!(Subject::parse("sa web").is_err());
        assert!(Subject::parse("robot x").is_err());
        assert_eq!(
            Subject::new("ServiceAccount", "web", Some("shop")).to_string(),
            "ServiceAccount shop/web"
        );
    }
}
