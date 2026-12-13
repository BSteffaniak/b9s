//! Helm 3 releases, read from Helm's own storage. No I/O.
//!
//! Helm keeps one object per revision of a release in the release's
//! namespace: a Secret of type `helm.sh/release.v1` named
//! `sh.helm.release.v1.<release>.v<revision>` (the default driver), or a
//! `ConfigMap` of the same name (the configmap driver). Both carry the labels
//! `owner=helm`, `name`, `status` and `version`, so a release's revisions,
//! their statuses and their times are known from metadata alone
//! ([`Record`], [`summaries`]): listing never reads a release's contents.
//!
//! The release itself is `data.release`: JSON, gzipped, base64-encoded (and,
//! in a Secret, base64-encoded again by the API). [`decode_storage`] reads it
//! back into a [`Release`] and [`storage_object`] writes one the way Helm's
//! storage driver does, so a rollback can record its revision as Helm would.
//! A release's values and manifest can hold secrets: decode one only when it
//! is asked for, keep it in memory, and never log or persist it.
//!
//! Objects a release manages carry the label
//! `app.kubernetes.io/managed-by=Helm` and the annotations
//! `meta.helm.sh/release-name` and `meta.helm.sh/release-namespace`
//! ([`managed_by`]), which is how the graph relates them to their release.

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};

use crate::{ApiResource, Object, Timestamp, base64};

/// The API group of b9s's synthetic Release kind (Helm's own domain: no
/// cluster serves it).
pub const GROUP: &str = "helm.sh";
/// The synthetic Release kind.
pub const KIND: &str = "Release";
/// The synthetic Release objects' `apiVersion`.
pub const API_VERSION: &str = "helm.sh/v3";
/// The Secret type Helm stores releases as.
pub const SECRET_TYPE: &str = "helm.sh/release.v1";
/// The prefix of every storage object's name.
pub const STORAGE_PREFIX: &str = "sh.helm.release.v1.";
/// The label selector of Helm's storage objects.
pub const SELECTOR: &str = "owner=helm";
/// The label marking objects Helm manages.
pub const MANAGED_BY: &str = "app.kubernetes.io/managed-by";
/// The annotation naming the release that manages an object.
pub const RELEASE_NAME: &str = "meta.helm.sh/release-name";
/// The annotation naming that release's namespace.
pub const RELEASE_NAMESPACE: &str = "meta.helm.sh/release-namespace";
/// The annotation that keeps an object when its release is uninstalled
/// (`keep`).
pub const RESOURCE_POLICY: &str = "helm.sh/resource-policy";

/// A release's status, as Helm writes it.
pub mod status {
    /// Deployed: the current revision.
    pub const DEPLOYED: &str = "deployed";
    /// An earlier revision.
    pub const SUPERSEDED: &str = "superseded";
    /// Failed.
    pub const FAILED: &str = "failed";
    /// Uninstalled with `--keep-history`.
    pub const UNINSTALLED: &str = "uninstalled";
    /// Being rolled back.
    pub const PENDING_ROLLBACK: &str = "pending-rollback";

    /// Whether another operation is in progress (`pending-install`,
    /// `pending-upgrade`, `pending-rollback`, `uninstalling`): Helm refuses
    /// a new one until it ends.
    #[must_use]
    pub fn in_progress(status: &str) -> bool {
        status.starts_with("pending-") || status == "uninstalling"
    }
}

/// b9s's synthetic Release kind: listed from Helm's storage objects, never
/// served by the cluster. Its only verbs are `get` and `list`, so the
/// generic writes (delete, edit, label) never apply to it.
#[must_use]
pub fn resource() -> ApiResource {
    ApiResource {
        group: GROUP.to_owned(),
        version: "v3".to_owned(),
        kind: KIND.to_owned(),
        plural: "releases".to_owned(),
        singular: "release".to_owned(),
        short_names: vec!["helm".to_owned()],
        namespaced: true,
        verbs: vec!["get".to_owned(), "list".to_owned()],
        categories: Vec::new(),
    }
}

/// Whether `resource` is the synthetic Release kind.
#[must_use]
pub fn is_release(resource: &ApiResource) -> bool {
    resource.group == GROUP && resource.kind == KIND
}

/// Where a release is stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Driver {
    /// Secrets (Helm's default).
    Secret,
    /// `ConfigMaps` (`HELM_DRIVER=configmap`).
    ConfigMap,
}

impl Driver {
    /// The storage object's kind.
    #[must_use]
    pub const fn kind(self) -> &'static str {
        match self {
            Self::Secret => "Secret",
            Self::ConfigMap => "ConfigMap",
        }
    }
}

/// One revision's storage object, from its metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    /// The release's name (label `name`).
    pub release: String,
    /// The namespace.
    pub namespace: String,
    /// The revision (label `version`).
    pub revision: u32,
    /// Its status (label `status`).
    pub status: String,
    /// Where it is stored.
    pub driver: Driver,
    /// The storage object's name.
    pub storage: String,
    /// When it was written (label `modifiedAt`, else `createdAt`, else the
    /// object's creation).
    pub updated: Option<Timestamp>,
}

impl Record {
    /// The record of a storage object (`None`: not one of Helm's).
    #[must_use]
    pub fn of(object: &Object) -> Option<Self> {
        let driver = match object.kind()? {
            "Secret" => Driver::Secret,
            "ConfigMap" => Driver::ConfigMap,
            _ => return None,
        };
        // Metadata-only lists keep no `type`; a whole Secret must be Helm's.
        if let Some(kind) = object.str_at("/type")
            && kind != SECRET_TYPE
        {
            return None;
        }
        let labels = object.labels();
        if labels.get("owner").map(String::as_str) != Some("helm") {
            return None;
        }
        let release = labels.get("name")?.clone();
        let revision = labels.get("version")?.parse().ok()?;
        let unix = |key: &str| {
            labels
                .get(key)
                .and_then(|v| v.parse::<i64>().ok())
                .map(Timestamp::from_unix)
        };
        Some(Self {
            namespace: object.namespace().unwrap_or_default().to_owned(),
            status: labels.get("status").cloned().unwrap_or_default(),
            storage: object.name().to_owned(),
            updated: unix("modifiedAt")
                .or_else(|| unix("createdAt"))
                .or_else(|| object.creation_timestamp()),
            release,
            revision,
            driver,
        })
    }
}

/// A release's revisions, from their storage objects' metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Summary {
    /// The release's name.
    pub name: String,
    /// Its namespace.
    pub namespace: String,
    /// Every revision, oldest first.
    pub revisions: Vec<Record>,
}

impl Summary {
    /// The newest revision.
    ///
    /// # Panics
    ///
    /// Never: a summary has at least one revision.
    #[must_use]
    pub fn latest(&self) -> &Record {
        self.revisions.last().expect("a release has a revision")
    }

    /// The release as a synthetic object (`helm.sh/v3` `Release`) that
    /// tables and the graph show: its name, namespace, the latest
    /// revision's status as a label, and every revision's record under
    /// `status.revisions`. Nothing from the release's contents.
    #[must_use]
    pub fn object(&self) -> Object {
        let latest = self.latest();
        let revisions: Vec<Value> = self
            .revisions
            .iter()
            .map(|r| {
                json!({
                    "revision": r.revision,
                    "status": r.status,
                    "storage": r.storage,
                    "updated": r.updated.map(Timestamp::to_rfc3339),
                })
            })
            .collect();
        let mut metadata = json!({
            "name": self.name,
            "namespace": self.namespace,
            "uid": format!("helm:{}/{}", self.namespace, self.name),
            "labels": {"status": latest.status, "version": latest.revision.to_string()},
        });
        if let Some(updated) = latest.updated {
            metadata["creationTimestamp"] = json!(updated.to_rfc3339());
        }
        Object(json!({
            "apiVersion": API_VERSION,
            "kind": KIND,
            "metadata": metadata,
            "status": {
                "status": latest.status,
                "revision": latest.revision,
                "driver": latest.driver.kind(),
                "revisions": revisions,
            },
        }))
    }
}

/// Every release among `objects` (Secrets and `ConfigMaps`, metadata is
/// enough), by namespace then name; a release stored by both drivers is
/// read from the driver of its newest revision.
#[must_use]
pub fn summaries(objects: &[Object]) -> Vec<Summary> {
    let mut by_release: BTreeMap<(String, String), Vec<Record>> = BTreeMap::new();
    for record in objects.iter().filter_map(Record::of) {
        by_release
            .entry((record.namespace.clone(), record.release.clone()))
            .or_default()
            .push(record);
    }
    by_release
        .into_iter()
        .map(|((namespace, name), mut revisions)| {
            revisions.sort_by_key(|r| (r.revision, r.driver));
            let driver = revisions.last().map(|r| r.driver);
            revisions.retain(|r| Some(r.driver) == driver);
            Summary {
                name,
                namespace,
                revisions,
            }
        })
        .collect()
}

/// The synthetic Release objects of every release among `objects` (the
/// graph adds them to the Secrets and `ConfigMaps` it lists).
#[must_use]
pub fn release_objects(objects: &[Object]) -> Vec<Object> {
    summaries(objects).iter().map(Summary::object).collect()
}

/// The release managing `object`, as `(namespace, name)`: Helm's label and
/// annotations (`None`: Helm does not manage it). The namespace defaults
/// to the object's own.
#[must_use]
pub fn managed_by(object: &Object) -> Option<(String, String)> {
    let managed = object
        .str_at("/metadata/labels/app.kubernetes.io~1managed-by")
        .is_some_and(|v| v.eq_ignore_ascii_case("helm"));
    if !managed {
        return None;
    }
    let name = object
        .str_at("/metadata/annotations/meta.helm.sh~1release-name")
        .filter(|n| !n.is_empty())?;
    let namespace = object
        .str_at("/metadata/annotations/meta.helm.sh~1release-namespace")
        .or_else(|| object.namespace())
        .unwrap_or_default();
    Some((namespace.to_owned(), name.to_owned()))
}

/// Why a release could not be read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HelmError {
    /// The storage object has no `data.release`.
    #[error("no release data in {0}")]
    Missing(String),
    /// A base64 layer is broken.
    #[error("release data is not base64: {0}")]
    Base64(#[from] base64::DecodeError),
    /// The gzip stream is broken.
    #[error("release data does not inflate: {0}")]
    Gzip(String),
    /// The release is not JSON.
    #[error("release data is not JSON: {0}")]
    Json(String),
}

/// gzip's magic and method bytes, as Helm checks them.
const GZIP_MAGIC: [u8; 3] = [0x1f, 0x8b, 0x08];
/// The largest release inflated (the API caps a storage object at 1 MiB;
/// manifests compress well, but not this well).
const MAX_RELEASE: usize = 64 * 1024 * 1024;

/// Decode Helm's payload: base64, then gzip (when it has gzip's magic;
/// releases stored before Helm compressed them are plain), then JSON.
///
/// # Errors
///
/// * [`HelmError`] when a layer is broken
pub fn decode_payload(payload: &str) -> Result<Release, HelmError> {
    let bytes = base64::decode(payload.trim())?;
    let json = if bytes.starts_with(&GZIP_MAGIC) {
        bmux_deflate::decompress(bmux_deflate::Format::Gzip, &bytes, MAX_RELEASE)
            .map_err(|e| HelmError::Gzip(e.to_string()))?
    } else {
        bytes
    };
    serde_json::from_slice(&json)
        .map(Release)
        .map_err(|e| HelmError::Json(e.to_string()))
}

/// Encode a release as Helm's payload: JSON, gzipped, base64.
#[must_use]
pub fn encode_payload(release: &Value) -> String {
    let json = serde_json::to_vec(release).unwrap_or_default();
    base64::encode(bmux_deflate::compress(
        bmux_deflate::Format::Gzip,
        bmux_deflate::Level::Balanced,
        &json,
    ))
}

/// Decode the release a whole storage object (Secret or `ConfigMap`)
/// holds.
///
/// # Errors
///
/// * [`HelmError`] when it holds none, or a layer is broken
pub fn decode_storage(object: &Object) -> Result<Release, HelmError> {
    let data = object
        .str_at("/data/release")
        .ok_or_else(|| HelmError::Missing(object.name().to_owned()))?;
    if object.kind() == Some("ConfigMap") {
        return decode_payload(data);
    }
    // A Secret's data is base64 once more.
    let payload = base64::decode(data.trim())?;
    decode_payload(&String::from_utf8_lossy(&payload))
}

/// The storage object's name for a release's revision.
#[must_use]
pub fn storage_name(release: &str, revision: u32) -> String {
    format!("{STORAGE_PREFIX}{release}.v{revision}")
}

/// A storage object for `release` as Helm's driver writes it.
///
/// It is named for its revision, labelled `name`, `owner=helm`, `status`,
/// `version` (over the release's own labels) and `createdAt` (or, when
/// `modified`, `modifiedAt`), and holds the encoded release.
#[must_use]
pub fn storage_object(release: &Release, driver: Driver, now: Timestamp, modified: bool) -> Value {
    let mut labels: Map<String, Value> = release
        .0
        .get("labels")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    labels.insert("name".to_owned(), json!(release.name()));
    labels.insert("owner".to_owned(), json!("helm"));
    labels.insert("status".to_owned(), json!(release.status()));
    labels.insert("version".to_owned(), json!(release.revision().to_string()));
    let stamp = json!(now.unix_seconds().to_string());
    if modified {
        labels.insert("modifiedAt".to_owned(), stamp);
    } else {
        labels.insert("createdAt".to_owned(), stamp);
    }
    let payload = encode_payload(&release.0);
    let metadata = json!({
        "name": storage_name(release.name(), release.revision()),
        "namespace": release.namespace(),
        "labels": labels,
    });
    match driver {
        Driver::Secret => json!({
            "apiVersion": "v1",
            "kind": "Secret",
            "metadata": metadata,
            "type": SECRET_TYPE,
            "data": {"release": base64::encode(payload)},
        }),
        Driver::ConfigMap => json!({
            "apiVersion": "v1",
            "kind": "ConfigMap",
            "metadata": metadata,
            "data": {"release": payload},
        }),
    }
}

/// A decoded release (Helm's `release.Release` as JSON). Held in memory
/// only: its values and manifest can hold secrets.
#[derive(Clone, PartialEq, Eq)]
pub struct Release(pub Value);

impl std::fmt::Debug for Release {
    /// Names the release, never its contents (a stray `{:?}` must not log
    /// values or manifests).
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Release({}/{} v{})",
            self.namespace(),
            self.name(),
            self.revision()
        )
    }
}

impl Release {
    fn text(&self, pointer: &str) -> &str {
        self.0
            .pointer(pointer)
            .and_then(Value::as_str)
            .unwrap_or_default()
    }

    /// Its name.
    #[must_use]
    pub fn name(&self) -> &str {
        self.text("/name")
    }

    /// Its namespace.
    #[must_use]
    pub fn namespace(&self) -> &str {
        self.text("/namespace")
    }

    /// Its revision.
    #[must_use]
    pub fn revision(&self) -> u32 {
        self.0
            .get("version")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(0)
    }

    /// Its status (`deployed`).
    #[must_use]
    pub fn status(&self) -> &str {
        self.text("/info/status")
    }

    /// What its last operation said (`Upgrade complete`).
    #[must_use]
    pub fn description(&self) -> &str {
        self.text("/info/description")
    }

    /// The chart's name.
    #[must_use]
    pub fn chart_name(&self) -> &str {
        self.text("/chart/metadata/name")
    }

    /// The chart's version.
    #[must_use]
    pub fn chart_version(&self) -> &str {
        self.text("/chart/metadata/version")
    }

    /// `name-version`, as `helm list` shows the chart.
    #[must_use]
    pub fn chart(&self) -> String {
        match (self.chart_name(), self.chart_version()) {
            ("", _) => String::new(),
            (name, "") => name.to_owned(),
            (name, version) => format!("{name}-{version}"),
        }
    }

    /// The app version the chart declares.
    #[must_use]
    pub fn app_version(&self) -> &str {
        self.text("/chart/metadata/appVersion")
    }

    /// When it was first deployed.
    #[must_use]
    pub fn first_deployed(&self) -> Option<Timestamp> {
        Timestamp::parse(self.text("/info/first_deployed")).ok()
    }

    /// When this revision was deployed.
    #[must_use]
    pub fn last_deployed(&self) -> Option<Timestamp> {
        Timestamp::parse(self.text("/info/last_deployed")).ok()
    }

    /// The chart's rendered NOTES.txt.
    #[must_use]
    pub fn notes(&self) -> &str {
        self.text("/info/notes")
    }

    /// The rendered manifest (`---` separated documents).
    #[must_use]
    pub fn manifest(&self) -> &str {
        self.text("/manifest")
    }

    /// The values the user supplied (`helm get values`).
    #[must_use]
    pub fn user_values(&self) -> Value {
        match self.0.get("config") {
            Some(Value::Object(map)) => Value::Object(map.clone()),
            _ => Value::Object(Map::new()),
        }
    }

    /// The chart's default values.
    #[must_use]
    pub fn chart_values(&self) -> Value {
        match self.0.pointer("/chart/values") {
            Some(Value::Object(map)) => Value::Object(map.clone()),
            _ => Value::Object(Map::new()),
        }
    }

    /// Every value the chart was rendered with (`helm get values --all`):
    /// the chart's defaults coalesced with the user's values, which win
    /// (a user `null` removes a default).
    #[must_use]
    pub fn computed_values(&self) -> Value {
        coalesce(self.chart_values(), &self.user_values())
    }

    /// This release with another status (and, when given, description).
    #[must_use]
    pub fn with_status(&self, status: &str, description: Option<&str>) -> Self {
        let mut value = self.0.clone();
        if !value.get("info").is_some_and(Value::is_object) {
            value["info"] = json!({});
        }
        value["info"]["status"] = json!(status);
        if let Some(description) = description {
            value["info"]["description"] = json!(description);
        }
        Self(value)
    }

    /// The release `helm rollback` records when it rolls `current` (the
    /// latest revision) back to `self`: `self`'s chart, values, manifest,
    /// hooks, notes and labels as revision `revision`, first deployed when
    /// `current` was, deployed `now`, `pending-rollback`, described
    /// `Rollback to <self's revision>`.
    #[must_use]
    pub fn rollback_from(&self, current: &Self, revision: u32, now: Timestamp) -> Self {
        let mut info = json!({
            "first_deployed": current.0.pointer("/info/first_deployed").cloned().unwrap_or(Value::Null),
            "last_deployed": now.to_rfc3339_nanos(),
            "deleted": "",
            "description": format!("Rollback to {}", self.revision()),
            "status": status::PENDING_ROLLBACK,
        });
        if !self.notes().is_empty() {
            info["notes"] = json!(self.notes());
        }
        let field = |key: &str| self.0.get(key).cloned().unwrap_or(Value::Null);
        let mut value = json!({
            "name": current.name(),
            "namespace": current.namespace(),
            "info": info,
            "chart": field("chart"),
            "config": field("config"),
            "manifest": field("manifest"),
            "version": revision,
        });
        if let Some(hooks) = self.0.get("hooks").filter(|h| !h.is_null()) {
            value["hooks"] = hooks.clone();
        }
        if let Some(labels) = self.0.get("labels").filter(|l| !l.is_null()) {
            value["labels"] = labels.clone();
        }
        Self(value)
    }
}

/// `overrides` over `defaults`, maps merged key by key, as Helm coalesces
/// values: a `null` override removes the key.
#[must_use]
pub fn coalesce(defaults: Value, overrides: &Value) -> Value {
    match (defaults, overrides) {
        (Value::Object(mut base), Value::Object(over)) => {
            for (key, value) in over {
                if value.is_null() {
                    base.remove(key);
                    continue;
                }
                let merged = match base.remove(key) {
                    Some(old @ Value::Object(_)) if value.is_object() => coalesce(old, value),
                    _ => value.clone(),
                };
                base.insert(key.clone(), merged);
            }
            Value::Object(base)
        }
        (_, over) => over.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A release as Helm's JSON has it.
    fn release(revision: u32, status: &str) -> Value {
        json!({
            "name": "web",
            "namespace": "shop",
            "version": revision,
            "info": {
                "first_deployed": "2026-11-01T10:00:00.123456789Z",
                "last_deployed": "2026-11-02T10:00:00Z",
                "deleted": "",
                "description": "Upgrade complete",
                "status": status,
                "notes": "Visit http://web.example.com"
            },
            "chart": {
                "metadata": {"name": "web", "version": "1.2.3", "appVersion": "2.0.0"},
                "values": {"replicas": 1, "image": {"tag": "1.0", "pullPolicy": "IfNotPresent"}, "debug": false},
                "templates": []
            },
            "config": {"image": {"tag": "2.0"}, "debug": null, "password": "hunter2"},
            "manifest": "---\n# Source: web/templates/deploy.yaml\napiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: web\n",
            "labels": {"team": "shop"}
        })
    }

    /// A storage Secret built the long way round: JSON → gzip (through
    /// `bmux_deflate`) → base64 (Helm's payload) → base64 (the API's).
    fn secret(revision: u32, status: &str) -> Object {
        let json = serde_json::to_vec(&release(revision, status)).unwrap();
        let gzipped =
            bmux_deflate::compress(bmux_deflate::Format::Gzip, bmux_deflate::Level::Fast, &json);
        assert_eq!(&gzipped[..3], &GZIP_MAGIC);
        let payload = base64::encode(gzipped);
        Object(json!({
            "apiVersion": "v1",
            "kind": "Secret",
            "type": SECRET_TYPE,
            "metadata": {
                "name": storage_name("web", revision),
                "namespace": "shop",
                "creationTimestamp": "2026-11-02T10:00:00Z",
                "labels": {"owner": "helm", "name": "web", "status": status, "version": revision.to_string()}
            },
            "data": {"release": base64::encode(payload)}
        }))
    }

    fn metadata(object: &Object) -> Object {
        Object(json!({
            "apiVersion": object.api_version(),
            "kind": object.kind(),
            "metadata": object.pointer("/metadata").cloned(),
        }))
    }

    #[test]
    fn decodes_a_secret_through_both_base64_layers_and_gzip() {
        let release = decode_storage(&secret(3, "deployed")).unwrap();
        assert_eq!(release.name(), "web");
        assert_eq!(release.namespace(), "shop");
        assert_eq!(release.revision(), 3);
        assert_eq!(release.status(), "deployed");
        assert_eq!(release.chart(), "web-1.2.3");
        assert_eq!(release.app_version(), "2.0.0");
        assert_eq!(release.description(), "Upgrade complete");
        assert!(release.manifest().contains("kind: Deployment"));
        assert_eq!(
            release
                .first_deployed()
                .map(Timestamp::to_rfc3339)
                .as_deref(),
            Some("2026-11-01T10:00:00Z")
        );
        assert_eq!(release.user_values()["image"]["tag"], "2.0");
        // Debug output never shows the contents.
        let debug = format!("{release:?}");
        assert_eq!(debug, "Release(shop/web v3)");
        assert!(!debug.contains("hunter2"));
    }

    #[test]
    fn decodes_configmaps_and_uncompressed_releases() {
        let json = serde_json::to_vec(&release(1, "deployed")).unwrap();
        // Before Helm compressed releases: base64 of plain JSON.
        let plain = decode_payload(&base64::encode(&json)).unwrap();
        assert_eq!(plain.revision(), 1);
        let configmap = Object(json!({
            "apiVersion": "v1",
            "kind": "ConfigMap",
            "metadata": {"name": storage_name("web", 1), "namespace": "shop",
                         "labels": {"owner": "helm", "name": "web", "status": "deployed", "version": "1"}},
            "data": {"release": encode_payload(&release(1, "deployed"))}
        }));
        assert_eq!(decode_storage(&configmap).unwrap().chart(), "web-1.2.3");
        assert!(matches!(
            decode_storage(&Object(
                json!({"kind": "Secret", "metadata": {"name": "x"}})
            )),
            Err(HelmError::Missing(_))
        ));
        assert!(matches!(
            decode_payload("not base64!"),
            Err(HelmError::Base64(_))
        ));
        let broken = base64::encode([0x1f, 0x8b, 0x08, 0, 1, 2, 3]);
        assert!(matches!(decode_payload(&broken), Err(HelmError::Gzip(_))));
    }

    #[test]
    fn computed_values_coalesce_defaults_under_user_values() {
        let release = Release(release(1, "deployed"));
        let computed = release.computed_values();
        assert_eq!(computed["replicas"], 1);
        assert_eq!(computed["image"]["tag"], "2.0");
        assert_eq!(computed["image"]["pullPolicy"], "IfNotPresent");
        // A user null removes a default.
        assert!(computed.get("debug").is_none());
        assert_eq!(computed["password"], "hunter2");
    }

    #[test]
    fn summaries_group_revisions_from_metadata_alone() {
        let mut objects: Vec<Object> = [(1, "superseded"), (3, "deployed"), (2, "superseded")]
            .iter()
            .map(|(r, s)| metadata(&secret(*r, s)))
            .collect();
        // Not Helm's: no owner label, or another type.
        objects.push(Object(
            json!({"kind": "Secret", "metadata": {"name": "web-tls", "namespace": "shop"}}),
        ));
        let mut other = secret(1, "deployed");
        other.0["type"] = json!("Opaque");
        objects.push(other);
        let summaries = summaries(&objects);
        assert_eq!(summaries.len(), 1);
        let web = &summaries[0];
        assert_eq!((web.namespace.as_str(), web.name.as_str()), ("shop", "web"));
        let revisions: Vec<u32> = web.revisions.iter().map(|r| r.revision).collect();
        assert_eq!(revisions, [1, 2, 3]);
        assert_eq!(web.latest().status, "deployed");
        let object = web.object();
        assert_eq!(object.kind(), Some("Release"));
        assert_eq!(object.api_version(), Some(API_VERSION));
        assert_eq!(object.str_at("/status/status"), Some("deployed"));
        assert_eq!(
            object.labels().get("version").map(String::as_str),
            Some("3")
        );
        assert_eq!(
            object
                .pointer("/status/revisions")
                .and_then(Value::as_array)
                .map(Vec::len),
            Some(3)
        );
    }

    #[test]
    fn managed_objects_name_their_release() {
        let managed = Object(json!({
            "kind": "Deployment",
            "metadata": {"name": "web", "namespace": "shop",
                "labels": {"app.kubernetes.io/managed-by": "Helm"},
                "annotations": {"meta.helm.sh/release-name": "web", "meta.helm.sh/release-namespace": "shop"}}
        }));
        assert_eq!(
            managed_by(&managed),
            Some(("shop".to_owned(), "web".to_owned()))
        );
        let unmarked = Object(json!({"kind": "Deployment", "metadata": {"name": "web",
            "annotations": {"meta.helm.sh/release-name": "web"}}}));
        assert_eq!(managed_by(&unmarked), None);
    }

    #[test]
    fn rollback_records_a_new_revision_as_helm_does() {
        let current = Release(release(3, "deployed"));
        let mut target = release(1, "superseded");
        target["config"] = json!({"image": {"tag": "1.5"}});
        let target = Release(target);
        let now = Timestamp::parse("2026-12-01T12:00:00Z").unwrap();
        let next = target.rollback_from(&current, 4, now);
        assert_eq!(next.revision(), 4);
        assert_eq!(next.status(), status::PENDING_ROLLBACK);
        assert_eq!(next.description(), "Rollback to 1");
        assert_eq!(next.user_values()["image"]["tag"], "1.5");
        assert_eq!(next.first_deployed(), current.first_deployed());
        assert_eq!(next.last_deployed(), Some(now));
        let stored = storage_object(&next, Driver::Secret, now, false);
        assert_eq!(stored["metadata"]["name"], "sh.helm.release.v1.web.v4");
        assert_eq!(stored["type"], SECRET_TYPE);
        let labels = &stored["metadata"]["labels"];
        assert_eq!(labels["owner"], "helm");
        assert_eq!(labels["status"], "pending-rollback");
        assert_eq!(labels["version"], "4");
        assert_eq!(labels["team"], "shop");
        assert_eq!(labels["createdAt"], now.unix_seconds().to_string());
        // It reads back as the same release.
        let back = decode_storage(&Object(stored)).unwrap();
        assert_eq!(back, next);
        let deployed = next.with_status(status::DEPLOYED, None);
        assert_eq!(deployed.status(), "deployed");
        assert_eq!(deployed.description(), "Rollback to 1");
        assert!(status::in_progress("pending-upgrade"));
        assert!(!status::in_progress("deployed"));
    }
}
