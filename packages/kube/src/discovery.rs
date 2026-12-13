//! Parsing API discovery documents: aggregated discovery (`apidiscovery.k8s.io/v2` and
//! `v2beta1`, Kubernetes 1.26+) and the legacy `/api`, `/apis`, `APIResourceList` documents.

use b9s_kube_models::ApiResource;
use serde_json::Value;

/// `Accept` for aggregated discovery, falling back to the legacy documents on servers
/// without it (they ignore the profiles and answer plain JSON).
pub const AGGREGATED_ACCEPT: &str = "application/json;g=apidiscovery.k8s.io;v=v2;as=APIGroupDiscoveryList,application/json;g=apidiscovery.k8s.io;v=v2beta1;as=APIGroupDiscoveryList,application/json";

fn strings(value: Option<&Value>) -> Vec<String> {
    value.and_then(Value::as_array).map_or_default(|items| {
        items
            .iter()
            .filter_map(|v| Some(v.as_str()?.to_owned()))
            .collect()
    })
}

fn str_field<'a>(value: &'a Value, field: &str) -> &'a str {
    value.get(field).and_then(Value::as_str).unwrap_or_default()
}

/// Whether a document is an aggregated `APIGroupDiscoveryList`.
#[must_use]
pub fn is_aggregated(doc: &Value) -> bool {
    doc.get("kind").and_then(Value::as_str) == Some("APIGroupDiscoveryList")
}

/// The resources of each group's preferred (first-listed) version in an
/// `APIGroupDiscoveryList`. Subresources are left out.
#[must_use]
pub fn parse_aggregated(doc: &Value) -> Vec<ApiResource> {
    let mut out = Vec::new();
    for group in doc
        .get("items")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let group_name = group
            .pointer("/metadata/name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let Some(version) = group
            .get("versions")
            .and_then(Value::as_array)
            .and_then(|v| v.first())
        else {
            continue;
        };
        let version_name = str_field(version, "version");
        for res in version
            .get("resources")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let plural = str_field(res, "resource");
            if plural.is_empty() {
                continue;
            }
            out.push(ApiResource {
                group: group_name.to_owned(),
                version: version_name.to_owned(),
                kind: res
                    .pointer("/responseKind/kind")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                plural: plural.to_owned(),
                singular: str_field(res, "singularResource").to_owned(),
                short_names: strings(res.get("shortNames")),
                namespaced: str_field(res, "scope") == "Namespaced",
                verbs: strings(res.get("verbs")),
                categories: strings(res.get("categories")),
            });
        }
    }
    out
}

/// The `group/version` strings of each group's preferred version in an `APIGroupList`.
#[must_use]
pub fn preferred_group_versions(doc: &Value) -> Vec<String> {
    doc.get("groups")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|group| {
            group
                .pointer("/preferredVersion/groupVersion")
                .or_else(|| group.pointer("/versions/0/groupVersion"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .collect()
}

/// The resources in an `APIResourceList` (`/api/v1`, `/apis/apps/v1`). Subresources
/// (`pods/log`) are left out.
#[must_use]
pub fn parse_resource_list(doc: &Value) -> Vec<ApiResource> {
    let group_version = str_field(doc, "groupVersion");
    let (group, version) = group_version.split_once('/').unwrap_or(("", group_version));
    doc.get("resources")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|res| {
            let name = str_field(res, "name");
            if name.is_empty() || name.contains('/') {
                return None;
            }
            Some(ApiResource {
                group: res
                    .get("group")
                    .and_then(Value::as_str)
                    .unwrap_or(group)
                    .to_owned(),
                version: res
                    .get("version")
                    .and_then(Value::as_str)
                    .unwrap_or(version)
                    .to_owned(),
                kind: str_field(res, "kind").to_owned(),
                plural: name.to_owned(),
                singular: str_field(res, "singularName").to_owned(),
                short_names: strings(res.get("shortNames")),
                namespaced: res
                    .get("namespaced")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                verbs: strings(res.get("verbs")),
                categories: strings(res.get("categories")),
            })
        })
        .collect()
}

/// The resource `name` means, as kubectl resolves it.
///
/// `name` is a plural, singular, kind, short name or `plural.group`, after
/// `aliases` (b9s's `[aliases]`, alias → name) are applied. When several groups define the name, the core
/// group wins, then the built-in Kubernetes groups, then the rest by group
/// name, so `events` is `v1/events` and not `events.k8s.io`.
#[must_use]
pub fn find<'a>(
    resources: &'a [ApiResource],
    name: &str,
    aliases: &std::collections::BTreeMap<String, String>,
) -> Option<&'a ApiResource> {
    let lower = name.trim().to_ascii_lowercase();
    let name = aliases.get(&lower).map_or(lower.as_str(), String::as_str);
    resources
        .iter()
        .filter(|r| r.matches_name(name))
        .min_by_key(|r| (group_rank(&r.group), r.group.clone()))
}

/// Lower is preferred: core, then the groups Kubernetes itself serves.
fn group_rank(group: &str) -> u8 {
    match group {
        "" => 0,
        "apps" | "batch" | "autoscaling" | "policy" | "networking.k8s.io" => 1,
        g if g.ends_with(".k8s.io") => 2,
        _ => 3,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn aggregated() {
        let doc = json!({
            "kind": "APIGroupDiscoveryList",
            "apiVersion": "apidiscovery.k8s.io/v2",
            "items": [
                {
                    "metadata": {"name": "apps"},
                    "versions": [
                        {"version": "v1", "resources": [
                            {"resource": "deployments", "responseKind": {"group": "", "version": "", "kind": "Deployment"},
                             "scope": "Namespaced", "singularResource": "deployment", "verbs": ["get", "list", "watch"],
                             "shortNames": ["deploy"], "categories": ["all"],
                             "subresources": [{"subresource": "scale"}]}
                        ]},
                        {"version": "v1beta1", "resources": [{"resource": "old"}]}
                    ]
                },
                {"metadata": {}, "versions": [{"version": "v1", "resources": [
                    {"resource": "nodes", "responseKind": {"kind": "Node"}, "scope": "Cluster", "verbs": ["list"]}
                ]}]}
            ]
        });
        assert!(is_aggregated(&doc));
        let res = parse_aggregated(&doc);
        assert_eq!(res.len(), 2);
        assert_eq!(res[0].api_version(), "apps/v1");
        assert_eq!(res[0].kind, "Deployment");
        assert_eq!(res[0].short_names, ["deploy"]);
        assert!(res[0].namespaced);
        assert_eq!(res[1].api_version(), "v1");
        assert!(!res[1].namespaced);
        assert_eq!(res[1].categories, Vec::<String>::new());
    }

    #[test]
    fn legacy() {
        let groups = json!({
            "kind": "APIGroupList",
            "groups": [
                {"name": "apps", "versions": [{"groupVersion": "apps/v1", "version": "v1"}],
                 "preferredVersion": {"groupVersion": "apps/v1", "version": "v1"}},
                {"name": "x.example.com", "versions": [{"groupVersion": "x.example.com/v2", "version": "v2"}]}
            ]
        });
        assert!(!is_aggregated(&groups));
        assert_eq!(
            preferred_group_versions(&groups),
            ["apps/v1", "x.example.com/v2"]
        );
        let core = json!({
            "kind": "APIResourceList",
            "groupVersion": "v1",
            "resources": [
                {"name": "pods", "singularName": "pod", "namespaced": true, "kind": "Pod",
                 "verbs": ["get", "list"], "shortNames": ["po"], "categories": ["all"]},
                {"name": "pods/log", "namespaced": true, "kind": "Pod", "verbs": ["get"]}
            ]
        });
        let res = parse_resource_list(&core);
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].group, "");
        assert_eq!(res[0].version, "v1");
        assert_eq!(res[0].short_names, ["po"]);
        let apps = json!({"groupVersion": "apps/v1", "resources": [{"name": "deployments", "kind": "Deployment", "namespaced": true}]});
        assert_eq!(parse_resource_list(&apps)[0].api_version(), "apps/v1");
    }

    #[test]
    fn find_prefers_core_then_kubernetes_groups_and_applies_aliases() {
        let resource = |group: &str, plural: &str, kind: &str, short: &[&str]| ApiResource {
            group: group.to_owned(),
            version: "v1".to_owned(),
            kind: kind.to_owned(),
            plural: plural.to_owned(),
            singular: String::new(),
            short_names: short.iter().map(|s| (*s).to_owned()).collect(),
            namespaced: true,
            verbs: Vec::new(),
            categories: Vec::new(),
        };
        let resources = vec![
            resource("events.k8s.io", "events", "Event", &["ev"]),
            resource("example.com", "events", "Event", &[]),
            resource("", "events", "Event", &["ev"]),
            resource("apps", "deployments", "Deployment", &["deploy"]),
        ];
        let none = std::collections::BTreeMap::new();
        assert_eq!(find(&resources, "ev", &none).unwrap().group, "");
        assert_eq!(
            find(&resources, "events.example.com", &none).unwrap().group,
            "example.com"
        );
        assert_eq!(
            find(&resources, "Deploy", &none).unwrap().plural,
            "deployments"
        );
        let aliases = [("dp".to_owned(), "deployments".to_owned())].into();
        assert_eq!(
            find(&resources, "dp", &aliases).unwrap().plural,
            "deployments"
        );
        assert!(find(&resources, "nope", &none).is_none());
    }
}
