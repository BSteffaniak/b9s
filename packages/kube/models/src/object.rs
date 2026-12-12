//! Any Kubernetes object, kept as JSON, with accessors for the common fields.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::time::Timestamp;

/// A Kubernetes object of any kind. The JSON is kept whole so every view can read what it
/// needs; the accessors cover `apiVersion`, `kind` and `metadata`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Object(pub Value);

/// An entry of `metadata.ownerReferences`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OwnerReference {
    /// The owner's `apiVersion`.
    #[serde(default)]
    pub api_version: String,
    /// The owner's `kind`.
    #[serde(default)]
    pub kind: String,
    /// The owner's name (same namespace as the owned object).
    #[serde(default)]
    pub name: String,
    /// The owner's UID.
    #[serde(default)]
    pub uid: String,
    /// Whether the owner is the managing controller.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub controller: Option<bool>,
    /// Whether the owner cannot be deleted before this object.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block_owner_deletion: Option<bool>,
}

impl Object {
    /// Wrap a JSON value.
    #[must_use]
    pub const fn new(value: Value) -> Self {
        Self(value)
    }

    /// The JSON.
    #[must_use]
    pub const fn value(&self) -> &Value {
        &self.0
    }

    /// The JSON, owned.
    #[must_use]
    pub fn into_value(self) -> Value {
        self.0
    }

    /// The value at a JSON pointer (`/spec/replicas`).
    #[must_use]
    pub fn pointer(&self, pointer: &str) -> Option<&Value> {
        self.0.pointer(pointer)
    }

    /// The string at a JSON pointer.
    #[must_use]
    pub fn str_at(&self, pointer: &str) -> Option<&str> {
        self.0.pointer(pointer).and_then(Value::as_str)
    }

    fn metadata(&self) -> Option<&Value> {
        self.0.get("metadata")
    }

    fn meta_str(&self, field: &str) -> Option<&str> {
        self.metadata()?.get(field)?.as_str()
    }

    /// `apiVersion` (`v1`, `apps/v1`).
    #[must_use]
    pub fn api_version(&self) -> Option<&str> {
        self.0.get("apiVersion")?.as_str()
    }

    /// `kind` (`Pod`).
    #[must_use]
    pub fn kind(&self) -> Option<&str> {
        self.0.get("kind")?.as_str()
    }

    /// `metadata.name`; empty when missing.
    #[must_use]
    pub fn name(&self) -> &str {
        self.meta_str("name").unwrap_or_default()
    }

    /// `metadata.namespace`; `None` for cluster-scoped objects.
    #[must_use]
    pub fn namespace(&self) -> Option<&str> {
        self.meta_str("namespace").filter(|ns| !ns.is_empty())
    }

    /// `metadata.uid`.
    #[must_use]
    pub fn uid(&self) -> Option<&str> {
        self.meta_str("uid")
    }

    /// `metadata.resourceVersion`.
    #[must_use]
    pub fn resource_version(&self) -> Option<&str> {
        self.meta_str("resourceVersion")
    }

    fn string_map(&self, field: &str) -> BTreeMap<String, String> {
        self.metadata()
            .and_then(|m| m.get(field))
            .and_then(Value::as_object)
            .map_or_default(|map| {
                map.iter()
                    .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
                    .collect()
            })
    }

    /// `metadata.labels`.
    #[must_use]
    pub fn labels(&self) -> BTreeMap<String, String> {
        self.string_map("labels")
    }

    /// `metadata.annotations`.
    #[must_use]
    pub fn annotations(&self) -> BTreeMap<String, String> {
        self.string_map("annotations")
    }

    /// `metadata.ownerReferences`; malformed entries are skipped.
    #[must_use]
    pub fn owner_references(&self) -> Vec<OwnerReference> {
        self.metadata()
            .and_then(|m| m.get("ownerReferences"))
            .and_then(Value::as_array)
            .map_or_default(|refs| {
                refs.iter()
                    .filter_map(|r| serde_json::from_value(r.clone()).ok())
                    .collect()
            })
    }

    /// The owner reference marked `controller: true`.
    #[must_use]
    pub fn controller(&self) -> Option<OwnerReference> {
        self.owner_references()
            .into_iter()
            .find(|r| r.controller == Some(true))
    }

    /// `metadata.creationTimestamp`, parsed; `None` when missing or malformed.
    #[must_use]
    pub fn creation_timestamp(&self) -> Option<Timestamp> {
        Timestamp::parse(self.meta_str("creationTimestamp")?).ok()
    }

    /// `metadata.deletionTimestamp`, parsed.
    #[must_use]
    pub fn deletion_timestamp(&self) -> Option<Timestamp> {
        Timestamp::parse(self.meta_str("deletionTimestamp")?).ok()
    }

    /// Set `apiVersion` and `kind` when missing (list responses omit them on items).
    pub fn fill_type(&mut self, api_version: &str, kind: &str) {
        if let Value::Object(map) = &mut self.0 {
            map.entry("apiVersion")
                .or_insert_with(|| Value::String(api_version.to_owned()));
            map.entry("kind")
                .or_insert_with(|| Value::String(kind.to_owned()));
        }
    }
}

impl From<Value> for Object {
    fn from(value: Value) -> Self {
        Self(value)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn pod() -> Object {
        Object(json!({
            "apiVersion": "v1",
            "kind": "Pod",
            "metadata": {
                "name": "web-0",
                "namespace": "default",
                "uid": "abc",
                "resourceVersion": "42",
                "creationTimestamp": "2024-01-02T03:04:05Z",
                "labels": {"app": "web", "tier": "front"},
                "annotations": {"note": "hi"},
                "ownerReferences": [
                    {"apiVersion": "apps/v1", "kind": "StatefulSet", "name": "web", "uid": "s1", "controller": true}
                ]
            }
        }))
    }

    #[test]
    fn accessors() {
        let pod = pod();
        assert_eq!(pod.api_version(), Some("v1"));
        assert_eq!(pod.kind(), Some("Pod"));
        assert_eq!(pod.name(), "web-0");
        assert_eq!(pod.namespace(), Some("default"));
        assert_eq!(pod.uid(), Some("abc"));
        assert_eq!(pod.resource_version(), Some("42"));
        assert_eq!(pod.labels().get("app").map(String::as_str), Some("web"));
        assert_eq!(pod.annotations().len(), 1);
        let owner = pod.controller().unwrap();
        assert_eq!(owner.kind, "StatefulSet");
        assert_eq!(owner.name, "web");
        assert_eq!(
            pod.creation_timestamp().unwrap().unix_seconds(),
            1_704_164_645
        );
    }

    #[test]
    fn missing_metadata_is_empty() {
        let obj = Object(json!({}));
        assert_eq!(obj.name(), "");
        assert_eq!(obj.namespace(), None);
        assert_eq!(obj.labels(), BTreeMap::new());
        assert_eq!(obj.owner_references(), []);
        assert!(obj.creation_timestamp().is_none());
    }

    #[test]
    fn fill_type_keeps_existing() {
        let mut obj = Object(json!({"kind": "Pod"}));
        obj.fill_type("v1", "Other");
        assert_eq!(obj.kind(), Some("Pod"));
        assert_eq!(obj.api_version(), Some("v1"));
    }
}
