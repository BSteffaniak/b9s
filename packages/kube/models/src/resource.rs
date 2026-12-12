//! What API discovery reports: resource kinds and how to address them.

use std::fmt;

use serde::{Deserialize, Serialize};

/// A group, version and kind (`apps`, `v1`, `Deployment`). The core group is `""`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize)]
pub struct GroupVersionKind {
    /// The API group; empty for the core group.
    pub group: String,
    /// The version (`v1`).
    pub version: String,
    /// The kind (`Deployment`).
    pub kind: String,
}

impl GroupVersionKind {
    /// A GVK from its parts.
    #[must_use]
    pub fn new(group: &str, version: &str, kind: &str) -> Self {
        Self {
            group: group.to_owned(),
            version: version.to_owned(),
            kind: kind.to_owned(),
        }
    }

    /// The `apiVersion` string: `v1` for the core group, else `group/version`.
    #[must_use]
    pub fn api_version(&self) -> String {
        api_version(&self.group, &self.version)
    }
}

impl fmt::Display for GroupVersionKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}, Kind={}", self.api_version(), self.kind)
    }
}

/// `v1` for the core group, else `group/version`.
#[must_use]
pub fn api_version(group: &str, version: &str) -> String {
    if group.is_empty() {
        version.to_owned()
    } else {
        format!("{group}/{version}")
    }
}

/// A resource the API server serves (`deployments` in `apps/v1`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize)]
pub struct ApiResource {
    /// The API group; empty for the core group.
    pub group: String,
    /// The version.
    pub version: String,
    /// The kind of object it holds (`Deployment`).
    pub kind: String,
    /// The plural name used in URLs (`deployments`).
    pub plural: String,
    /// The singular name (`deployment`); may be empty on older servers.
    pub singular: String,
    /// Short names (`deploy`).
    pub short_names: Vec<String>,
    /// Whether objects live in namespaces.
    pub namespaced: bool,
    /// Supported verbs (`get`, `list`, `watch`, ...).
    pub verbs: Vec<String>,
    /// Categories (`all`).
    pub categories: Vec<String>,
}

impl ApiResource {
    /// The `apiVersion` string.
    #[must_use]
    pub fn api_version(&self) -> String {
        api_version(&self.group, &self.version)
    }

    /// The group, version and kind.
    #[must_use]
    pub fn gvk(&self) -> GroupVersionKind {
        GroupVersionKind::new(&self.group, &self.version, &self.kind)
    }

    /// Whether `verb` is supported.
    #[must_use]
    pub fn supports(&self, verb: &str) -> bool {
        self.verbs.iter().any(|v| v == verb)
    }

    /// Whether `name` (case-insensitive) is this resource's plural, singular, kind, a short
    /// name, or `plural.group` (`deployments.apps`).
    #[must_use]
    pub fn matches_name(&self, name: &str) -> bool {
        let name = name.to_ascii_lowercase();
        if name == self.plural
            || (!self.singular.is_empty() && name == self.singular)
            || name == self.kind.to_ascii_lowercase()
            || self.short_names.contains(&name)
        {
            return true;
        }
        !self.group.is_empty()
            && name
                .strip_prefix(&self.plural)
                .and_then(|rest| rest.strip_prefix('.'))
                .is_some_and(|group| group == self.group)
    }

    /// The URL path of the collection, in `namespace` when given and the resource is
    /// namespaced (`/apis/apps/v1/namespaces/default/deployments`), else across the cluster.
    #[must_use]
    pub fn collection_path(&self, namespace: Option<&str>) -> String {
        let mut path = if self.group.is_empty() {
            format!("/api/{}", self.version)
        } else {
            format!("/apis/{}/{}", self.group, self.version)
        };
        if self.namespaced
            && let Some(ns) = namespace
        {
            path.push_str("/namespaces/");
            path.push_str(&encode_segment(ns));
        }
        path.push('/');
        path.push_str(&self.plural);
        path
    }

    /// The URL path of one object.
    #[must_use]
    pub fn object_path(&self, namespace: Option<&str>, name: &str) -> String {
        let mut path = self.collection_path(namespace);
        path.push('/');
        path.push_str(&encode_segment(name));
        path
    }
}

/// Percent-encode a path segment (names are DNS labels in practice; this guards the rest).
#[must_use]
pub fn encode_segment(segment: &str) -> String {
    percent_encode(segment, |b| {
        b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b':' | b'@')
    })
}

/// Percent-encode a query component (`labelSelector` values contain `=`, `,`, `!` and spaces).
#[must_use]
pub fn encode_query(value: &str) -> String {
    percent_encode(value, |b| {
        b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~')
    })
}

fn percent_encode(value: &str, keep: impl Fn(u8) -> bool) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(value.len());
    for &b in value.as_bytes() {
        if keep(b) {
            out.push(char::from(b));
        } else {
            out.push('%');
            out.push(char::from(HEX[usize::from(b >> 4)]));
            out.push(char::from(HEX[usize::from(b & 0xf)]));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deployments() -> ApiResource {
        ApiResource {
            group: "apps".into(),
            version: "v1".into(),
            kind: "Deployment".into(),
            plural: "deployments".into(),
            singular: "deployment".into(),
            short_names: vec!["deploy".into()],
            namespaced: true,
            verbs: vec!["get".into(), "list".into()],
            categories: vec!["all".into()],
        }
    }

    #[test]
    fn paths() {
        let d = deployments();
        assert_eq!(d.api_version(), "apps/v1");
        assert_eq!(d.collection_path(None), "/apis/apps/v1/deployments");
        assert_eq!(
            d.object_path(Some("kube-system"), "coredns"),
            "/apis/apps/v1/namespaces/kube-system/deployments/coredns"
        );
        let nodes = ApiResource {
            version: "v1".into(),
            plural: "nodes".into(),
            namespaced: false,
            ..ApiResource::default()
        };
        assert_eq!(nodes.collection_path(Some("ignored")), "/api/v1/nodes");
    }

    #[test]
    fn names() {
        let d = deployments();
        for name in [
            "deployments",
            "deployment",
            "Deployment",
            "deploy",
            "deployments.apps",
        ] {
            assert!(d.matches_name(name), "{name}");
        }
        assert!(!d.matches_name("deployments.extensions"));
        assert!(!d.matches_name("pods"));
    }

    #[test]
    fn query_encoding() {
        assert_eq!(encode_query("app=web,tier!=db"), "app%3Dweb%2Ctier%21%3Ddb");
        assert_eq!(encode_query("a b"), "a%20b");
    }
}
