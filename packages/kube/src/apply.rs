//! Manifests to apply: reading files, splitting documents, finding each
//! object's resource, and what a server-side apply changed.
//!
//! Pure except [`read_manifests`], which reads files. The requests are
//! [`Client::patch`](crate::Client::patch) with
//! [`PatchKind::apply`](crate::PatchKind::apply) (`fieldManager=b9s`);
//! the app previews them as a dry run and the CLI's `b9s apply` does the
//! same through the app's write seam.
//!
//! Kustomize (`kustomization.yaml`) is not built: a directory is read as
//! plain manifests, and a kustomization file is reported, not applied.

use std::path::{Path, PathBuf};

use b9s_kube_models::{ApiResource, Object};
use serde_json::{Value, json};

use crate::Error;

/// Extensions read from a directory.
const EXTENSIONS: &[&str] = &["yaml", "yml", "json"];
/// The most bytes read from one file.
const MAX_FILE: u64 = 16 * 1024 * 1024;
/// The most files read from a directory.
const MAX_FILES: usize = 2000;

/// A file's text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    /// Where it was read from.
    pub path: PathBuf,
    /// Its contents.
    pub text: String,
}

/// Why manifests could not be read or planned.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ApplyError {
    /// A file or directory could not be read.
    #[error("{path}: {message}")]
    Read {
        /// The path.
        path: String,
        /// Why.
        message: String,
    },
    /// A document is not valid YAML or JSON.
    #[error("{path}: {message}")]
    Parse {
        /// The file.
        path: String,
        /// Where and why.
        message: String,
    },
    /// A document is not a Kubernetes object.
    #[error("{at}: {message}")]
    Invalid {
        /// The file and document (`web.yaml#2`).
        at: String,
        /// What is missing.
        message: String,
    },
    /// Nothing to apply.
    #[error("no objects in {0}")]
    Empty(String),
}

/// Read `path`: a file, or a directory's `.yaml`, `.yml` and `.json` files
/// (recursively, in path order; hidden entries skipped). A
/// `kustomization.yaml` is refused: kustomize is not built.
///
/// # Errors
///
/// * [`ApplyError::Read`] when something cannot be read, or a directory
///   holds a kustomization
pub fn read_manifests(path: &Path) -> Result<Vec<Source>, ApplyError> {
    let read_error = |path: &Path, e: &dyn std::fmt::Display| ApplyError::Read {
        path: path.display().to_string(),
        message: e.to_string(),
    };
    let meta = std::fs::metadata(path).map_err(|e| read_error(path, &e))?;
    let mut files = Vec::new();
    if meta.is_dir() {
        collect(path, &mut files).map_err(|e| read_error(path, &e))?;
        files.sort();
        if let Some(kustomization) = files.iter().find(|f| {
            f.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("kustomization.") || n == "Kustomization")
        }) {
            return Err(ApplyError::Read {
                path: kustomization.display().to_string(),
                message: "kustomize is not supported: build it first (kubectl kustomize) and apply the output".to_owned(),
            });
        }
        if files.len() > MAX_FILES {
            return Err(read_error(
                path,
                &format!("more than {MAX_FILES} manifest files"),
            ));
        }
    } else {
        files.push(path.to_path_buf());
    }
    files
        .into_iter()
        .map(|file| {
            let len = std::fs::metadata(&file)
                .map_err(|e| read_error(&file, &e))?
                .len();
            if len > MAX_FILE {
                return Err(read_error(&file, &"larger than 16 MiB"));
            }
            let text = std::fs::read_to_string(&file).map_err(|e| read_error(&file, &e))?;
            Ok(Source { path: file, text })
        })
        .collect()
}

fn collect(dir: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        let kind = entry.file_type()?;
        if kind.is_dir() {
            collect(&path, out)?;
        } else if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
        {
            out.push(path);
        }
    }
    if out.len() > MAX_FILES {
        return Err(std::io::Error::other(format!(
            "more than {MAX_FILES} manifest files"
        )));
    }
    Ok(())
}

/// One object of a manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Document {
    /// Where it came from (`deploy/web.yaml#2`, `#1` for the first).
    pub at: String,
    /// The object.
    pub value: Value,
}

/// Every object in `text` (YAML, so JSON too): `---` separated documents,
/// empty ones skipped, `kind: List` (and `*List`) items flattened. `at`
/// names the file in [`Document::at`].
///
/// # Errors
///
/// * [`ApplyError::Parse`] for invalid YAML
pub fn documents(at: &str, text: &str) -> Result<Vec<Document>, ApplyError> {
    let docs = b9s_yaml::from_str_multi(text).map_err(|e| ApplyError::Parse {
        path: at.to_owned(),
        message: e.to_string(),
    })?;
    let mut out = Vec::new();
    for (i, doc) in docs.into_iter().enumerate() {
        let place = format!("{at}#{}", i + 1);
        match doc {
            Value::Null => {}
            Value::Object(map)
                if map
                    .get("kind")
                    .and_then(Value::as_str)
                    .is_some_and(|k| k == "List" || k.ends_with("List"))
                    && map.get("items").is_some_and(Value::is_array) =>
            {
                let items = map
                    .get("items")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                for (j, item) in items.into_iter().enumerate() {
                    out.push(Document {
                        at: format!("{place}.items[{j}]"),
                        value: item,
                    });
                }
            }
            value => out.push(Document { at: place, value }),
        }
    }
    Ok(out)
}

/// Every object of every source.
///
/// # Errors
///
/// * As [`documents`]; [`ApplyError::Empty`] when there are none
pub fn source_documents(label: &str, sources: &[Source]) -> Result<Vec<Document>, ApplyError> {
    let mut out = Vec::new();
    for source in sources {
        out.extend(documents(&source.path.display().to_string(), &source.text)?);
    }
    if out.is_empty() {
        return Err(ApplyError::Empty(label.to_owned()));
    }
    Ok(out)
}

/// An object to apply, with its resource.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Planned {
    /// Where it came from.
    pub at: String,
    /// Its resource (in the document's version).
    pub resource: ApiResource,
    /// Its namespace (`None`: cluster-scoped).
    pub namespace: Option<String>,
    /// Its name.
    pub name: String,
    /// The object as it is applied (namespace filled in).
    pub body: Value,
}

/// The resource of `api_version`/`kind` among `resources`, in that
/// version (discovery lists each group's preferred version; the document's
/// is kept).
#[must_use]
pub fn resource_for(
    resources: &[ApiResource],
    api_version: &str,
    kind: &str,
) -> Option<ApiResource> {
    let (group, version) = api_version.rsplit_once('/').unwrap_or(("", api_version));
    resources
        .iter()
        .find(|r| r.group == group && r.kind == kind && !r.plural.contains('/'))
        .map(|r| ApiResource {
            version: version.to_owned(),
            ..r.clone()
        })
}

/// Each document's resource, namespace and name: namespaced objects
/// without a namespace go to `default_namespace`; a cluster-scoped object's
/// namespace is dropped.
///
/// # Errors
///
/// * [`ApplyError::Invalid`] for a document without `apiVersion`, `kind`
///   or `metadata.name` (`generateName` cannot be applied), or of a kind
///   the server does not serve
pub fn plan(
    documents: Vec<Document>,
    resources: &[ApiResource],
    default_namespace: &str,
) -> Result<Vec<Planned>, ApplyError> {
    documents
        .into_iter()
        .map(|doc| {
            let invalid = |message: String| ApplyError::Invalid {
                at: doc.at.clone(),
                message,
            };
            let object = Object(doc.value.clone());
            let api_version = object
                .api_version()
                .filter(|v| !v.is_empty())
                .ok_or_else(|| invalid("no apiVersion".to_owned()))?;
            let kind = object
                .kind()
                .filter(|v| !v.is_empty())
                .ok_or_else(|| invalid("no kind".to_owned()))?;
            let name = object
                .str_at("/metadata/name")
                .filter(|n| !n.is_empty())
                .ok_or_else(|| {
                    invalid(format!(
                        "{kind} without metadata.name (generateName cannot be applied)"
                    ))
                })?
                .to_owned();
            let resource = resource_for(resources, api_version, kind)
                .ok_or_else(|| invalid(format!("the server has no {kind} in {api_version}")))?;
            let mut body = doc.value;
            let namespace = if resource.namespaced {
                let ns = object
                    .namespace()
                    .filter(|n| !n.is_empty())
                    .unwrap_or(default_namespace)
                    .to_owned();
                body["metadata"]["namespace"] = json!(ns);
                Some(ns)
            } else {
                if let Some(meta) = body.get_mut("metadata").and_then(Value::as_object_mut) {
                    meta.remove("namespace");
                }
                None
            };
            Ok(Planned {
                at: doc.at,
                resource,
                namespace,
                name,
                body,
            })
        })
        .collect()
}

/// What applying an object does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    /// It does not exist yet.
    Create,
    /// It exists and changes.
    Configure,
    /// It exists and stays as it is.
    Unchanged,
}

impl Change {
    /// `create`, `configure`, `unchanged` (kubectl's words).
    #[must_use]
    pub const fn word(self) -> &'static str {
        match self {
            Self::Create => "create",
            Self::Configure => "configure",
            Self::Unchanged => "unchanged",
        }
    }
}

/// An object without what the server keeps for itself (`managedFields`,
/// `resourceVersion`, `generation`, `uid`, `creationTimestamp`, `status`),
/// so two versions of it compare by what was asked for.
#[must_use]
pub fn comparable(value: &Value) -> Value {
    let mut value = value.clone();
    if let Some(meta) = value.get_mut("metadata").and_then(Value::as_object_mut) {
        for key in [
            "managedFields",
            "resourceVersion",
            "generation",
            "uid",
            "creationTimestamp",
            "selfLink",
        ] {
            meta.remove(key);
        }
        if meta
            .get("annotations")
            .and_then(Value::as_object)
            .is_some_and(serde_json::Map::is_empty)
        {
            meta.remove("annotations");
        }
    }
    if let Some(map) = value.as_object_mut() {
        map.remove("status");
    }
    value
}

/// What applying changes: the live object (`None`: it does not exist)
/// against the server's dry-run answer.
#[must_use]
pub fn classify(live: Option<&Value>, applied: &Value) -> Change {
    match live {
        None => Change::Create,
        Some(live) if comparable(live) == comparable(applied) => Change::Unchanged,
        Some(_) => Change::Configure,
    }
}

/// A server-side apply conflict: who else owns which field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict {
    /// The other manager (`kubectl-client-side-apply`).
    pub manager: String,
    /// The field (`.spec.replicas`).
    pub field: String,
}

/// The conflicts a refused apply reports (409 `Conflict` with
/// `FieldManagerConflict` causes); empty for any other error.
#[must_use]
pub fn conflicts(error: &Error) -> Vec<Conflict> {
    let Some(api) = error.api().filter(|_| error.is_conflict()) else {
        return Vec::new();
    };
    let causes = api
        .status
        .details
        .as_ref()
        .and_then(|d| d.get("causes"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    causes
        .iter()
        .filter(|c| c.get("reason").and_then(Value::as_str) == Some("FieldManagerConflict"))
        .map(|c| {
            let message = c.get("message").and_then(Value::as_str).unwrap_or_default();
            // `conflict with "helm" using apps/v1`
            let manager = message.split('"').nth(1).unwrap_or(message).to_owned();
            Conflict {
                manager,
                field: c
                    .get("field")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resource(
        group: &str,
        version: &str,
        kind: &str,
        plural: &str,
        namespaced: bool,
    ) -> ApiResource {
        ApiResource {
            group: group.to_owned(),
            version: version.to_owned(),
            kind: kind.to_owned(),
            plural: plural.to_owned(),
            namespaced,
            ..ApiResource::default()
        }
    }

    fn resources() -> Vec<ApiResource> {
        vec![
            resource("", "v1", "ConfigMap", "configmaps", true),
            resource("", "v1", "Namespace", "namespaces", false),
            resource("apps", "v1", "Deployment", "deployments", true),
            resource("apps", "v1", "Deployment", "deployments/scale", true),
            resource("example.com", "v1", "Widget", "widgets", true),
        ]
    }

    #[test]
    fn documents_split_skip_empty_and_flatten_lists() {
        let text = "---\napiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: a\n---\n# only a comment\n---\napiVersion: v1\nkind: List\nitems:\n- apiVersion: v1\n  kind: ConfigMap\n  metadata: {name: b}\n- apiVersion: v1\n  kind: ConfigMap\n  metadata: {name: c}\n";
        let docs = documents("web.yaml", text).unwrap();
        let at: Vec<&str> = docs.iter().map(|d| d.at.as_str()).collect();
        assert_eq!(
            at,
            ["web.yaml#1", "web.yaml#3.items[0]", "web.yaml#3.items[1]"]
        );
        assert_eq!(docs[2].value["metadata"]["name"], "c");
        let json = documents(
            "x.json",
            r#"{"apiVersion":"v1","kind":"ConfigMap","metadata":{"name":"j"}}"#,
        )
        .unwrap();
        assert_eq!(json.len(), 1);
        assert!(matches!(
            documents("bad.yaml", "a: [1, 2"),
            Err(ApplyError::Parse { .. })
        ));
    }

    #[test]
    fn plans_resources_namespaces_and_refusals() {
        let docs = documents(
            "m.yaml",
            "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: web\n---\napiVersion: v1\nkind: Namespace\nmetadata:\n  name: shop\n  namespace: ignored\n---\napiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: cfg\n  namespace: other\n---\napiVersion: example.com/v1beta1\nkind: Widget\nmetadata:\n  name: w\n",
        )
        .unwrap();
        let planned = plan(docs, &resources(), "shop").unwrap();
        let summary: Vec<String> = planned
            .iter()
            .map(|p| {
                format!(
                    "{} {}/{} {:?}",
                    p.resource.api_version(),
                    p.resource.plural,
                    p.name,
                    p.namespace
                )
            })
            .collect();
        assert_eq!(
            summary,
            [
                "apps/v1 deployments/web Some(\"shop\")",
                "v1 namespaces/shop None",
                "v1 configmaps/cfg Some(\"other\")",
                "example.com/v1beta1 widgets/w Some(\"shop\")",
            ]
        );
        assert_eq!(planned[0].body["metadata"]["namespace"], "shop");
        assert!(planned[1].body["metadata"].get("namespace").is_none());
        let unknown = documents(
            "u.yaml",
            "apiVersion: v1\nkind: Gizmo\nmetadata:\n  name: g\n",
        )
        .unwrap();
        let err = plan(unknown, &resources(), "shop").unwrap_err();
        assert_eq!(err.to_string(), "u.yaml#1: the server has no Gizmo in v1");
        let nameless = documents(
            "n.yaml",
            "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  generateName: x-\n",
        )
        .unwrap();
        assert!(
            plan(nameless, &resources(), "shop")
                .unwrap_err()
                .to_string()
                .contains("generateName")
        );
    }

    #[test]
    fn classifies_against_the_live_object() {
        let applied = json!({"apiVersion": "v1", "kind": "ConfigMap",
            "metadata": {"name": "a", "resourceVersion": "9", "managedFields": [{}], "uid": "u"},
            "data": {"k": "v"}});
        let same = json!({"apiVersion": "v1", "kind": "ConfigMap",
            "metadata": {"name": "a", "resourceVersion": "8", "uid": "u"}, "data": {"k": "v"}});
        let other = json!({"apiVersion": "v1", "kind": "ConfigMap", "metadata": {"name": "a"}, "data": {"k": "old"}});
        assert_eq!(classify(None, &applied), Change::Create);
        assert_eq!(classify(Some(&same), &applied), Change::Unchanged);
        assert_eq!(classify(Some(&other), &applied), Change::Configure);
        assert_eq!(Change::Configure.word(), "configure");
    }

    #[test]
    fn reads_conflicting_managers() {
        let body = json!({"kind": "Status", "apiVersion": "v1", "status": "Failure", "code": 409, "reason": "Conflict",
            "message": "Apply failed with 1 conflict: conflict with \"helm\" using apps/v1: .spec.replicas",
            "details": {"causes": [{"reason": "FieldManagerConflict",
                "message": "conflict with \"helm\" using apps/v1", "field": ".spec.replicas"}]}});
        let error = Error::from_status(
            409,
            "/apis/apps/v1/namespaces/shop/deployments/web",
            body.to_string().as_bytes(),
        );
        assert_eq!(
            conflicts(&error),
            [Conflict {
                manager: "helm".to_owned(),
                field: ".spec.replicas".to_owned()
            }]
        );
        assert_eq!(conflicts(&Error::from_status(404, "/x", b"")), Vec::new());
    }

    #[test]
    fn reads_files_and_directories_and_refuses_kustomize() {
        let temp = b9s_test_support::TempDir::new();
        let dir = temp.path().to_path_buf();
        std::fs::create_dir_all(dir.join("nested")).unwrap();
        std::fs::write(
            dir.join("b.yaml"),
            "apiVersion: v1\nkind: ConfigMap\nmetadata: {name: b}\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("nested/a.yml"),
            "apiVersion: v1\nkind: ConfigMap\nmetadata: {name: a}\n",
        )
        .unwrap();
        std::fs::write(dir.join("notes.txt"), "not a manifest").unwrap();
        std::fs::write(dir.join(".hidden.yaml"), "garbage: [").unwrap();
        let sources = read_manifests(&dir).unwrap();
        let names: Vec<String> = sources
            .iter()
            .map(|s| s.path.strip_prefix(&dir).unwrap().display().to_string())
            .collect();
        assert_eq!(names, ["b.yaml", "nested/a.yml"]);
        let docs = source_documents("dir", &sources).unwrap();
        assert_eq!(docs.len(), 2);
        let one = read_manifests(&dir.join("b.yaml")).unwrap();
        assert_eq!(one.len(), 1);
        std::fs::write(dir.join("kustomization.yaml"), "resources: [b.yaml]\n").unwrap();
        assert!(
            read_manifests(&dir)
                .unwrap_err()
                .to_string()
                .contains("kustomize")
        );
        assert!(read_manifests(&dir.join("missing")).is_err());
    }
}
