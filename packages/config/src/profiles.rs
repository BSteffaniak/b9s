//! `[profiles]`: named context settings that contexts (and other profiles)
//! inherit with `extends = [...]`.
//!
//! Resolution works on the composed document, before it is decoded, so a
//! context inherits exactly the keys a profile sets and its own keys win.
//! Inheritance is `bmux_config_composition`'s: parents apply left to right,
//! a profile may extend several, chains are at most
//! [`ProfileLimits::default`]'s depth, and cycles and unknown names are
//! errors. Profile names are case-insensitive, as in bmux's and bcode's
//! `[composition.profiles]`.

use std::collections::BTreeMap;

use bmux_config_composition::{
    ConfigValue, Document, ErrorKind, MergePolicy, PathSegment, Profile, ProfileLimits, ValuePath,
    resolve_profile_cached,
};

/// A profile problem: the key it is at and what is wrong.
#[derive(Debug)]
pub struct ProfileError {
    /// Path of the offending key.
    pub path: ValuePath,
    /// What is wrong.
    pub detail: String,
}

/// Leaf paths a profile supplied, with the profile's name.
pub type Inherited = BTreeMap<ValuePath, String>;

/// The canonical profile name.
fn canonical(name: &str) -> String {
    name.trim().to_lowercase()
}

fn key(name: &str) -> PathSegment {
    PathSegment::Key(name.to_owned())
}

/// The table at `path`, if it is one.
fn table<'a>(value: &'a ConfigValue, path: &[&str]) -> Option<&'a BTreeMap<String, ConfigValue>> {
    let mut value = value;
    for part in path {
        let ConfigValue::Table(entries) = value else {
            return None;
        };
        value = entries.get(*part)?;
    }
    match value {
        ConfigValue::Table(entries) => Some(entries),
        _ => None,
    }
}

/// `extends` of a settings table; `None` when it is malformed (decoding
/// reports that, with its location).
fn extends(entry: &ConfigValue) -> Option<Vec<String>> {
    let ConfigValue::Table(entry) = entry else {
        return None;
    };
    match entry.get("extends") {
        None => Some(Vec::new()),
        Some(ConfigValue::Array(parents)) => parents
            .iter()
            .map(|parent| match parent {
                ConfigValue::String(name) => Some(name.clone()),
                _ => None,
            })
            .collect(),
        Some(_) => None,
    }
}

/// Resolve every `extends` under `[context]` in `document`, in place, and
/// check every profile (an unused cycle is still an error).
///
/// # Errors
///
/// * Two profile names differ only in case
/// * An `extends` names an unknown profile
/// * Profiles extend each other in a cycle, or a chain is too deep
pub fn resolve(document: &mut Document) -> Result<Inherited, ProfileError> {
    let mut profiles: BTreeMap<String, Profile<Document>> = BTreeMap::new();
    if let Some(declared) = table(&document.value, &["profiles"]) {
        for (name, entry) in declared {
            let Some(parents) = extends(entry) else {
                continue;
            };
            let path = vec![key("profiles"), key(name)];
            let Some(mut value) = document.select(&path) else {
                continue;
            };
            value.remove_key("extends");
            let parents = check_parents(&parents, declared, &path)?;
            if profiles
                .insert(canonical(name), Profile { parents, value })
                .is_some()
            {
                return Err(ProfileError {
                    path,
                    detail: "another profile has the same name (names ignore case)".to_owned(),
                });
            }
        }
        for name in declared.keys() {
            let path = vec![key("profiles"), key(name)];
            if profiles.contains_key(&canonical(name)) {
                resolve_one(&canonical(name), &profiles, &path)?;
            }
        }
    }

    let contexts: Vec<(String, Vec<String>)> =
        table(&document.value, &["context"]).map_or_default(|contexts| {
            contexts
                .iter()
                .filter_map(|(name, entry)| Some((name.clone(), extends(entry)?)))
                .filter(|(_, parents)| !parents.is_empty())
                .collect()
        });
    let declared = table(&document.value, &["profiles"])
        .cloned()
        .unwrap_or_default();
    let mut inherited = Inherited::new();
    for (name, parents) in contexts {
        let path = vec![key("context"), key(&name)];
        let parents = check_parents(&parents, &declared, &path)?;
        let Some(own) = document.select(&path) else {
            continue;
        };
        let mut merged: Option<Document> = None;
        for parent in &parents {
            let resolved = resolve_one(parent, &profiles, &path)?;
            for leaf in resolved.provenance.keys() {
                let mut full = path.clone();
                full.extend(leaf.iter().cloned());
                inherited.insert(full, parent.clone());
            }
            match &mut merged {
                Some(merged) => merge(merged, resolved, &path)?,
                None => merged = Some(resolved),
            }
        }
        let Some(mut merged) = merged else {
            continue;
        };
        for leaf in own.provenance.keys() {
            let mut full = path.clone();
            full.extend(leaf.iter().cloned());
            inherited.remove(&full);
        }
        merge(&mut merged, own, &path)?;
        splice(document, &path, merged);
    }
    Ok(inherited)
}

/// Canonical parent names, each of which must be declared.
fn check_parents(
    parents: &[String],
    declared: &BTreeMap<String, ConfigValue>,
    path: &ValuePath,
) -> Result<Vec<String>, ProfileError> {
    parents
        .iter()
        .map(|parent| {
            let name = canonical(parent);
            if declared.keys().any(|declared| canonical(declared) == name) {
                Ok(name)
            } else {
                let mut path = path.clone();
                path.push(key("extends"));
                Err(ProfileError {
                    path,
                    detail: format!(
                        "unknown profile `{parent}` (declare it as [profiles.{parent}])"
                    ),
                })
            }
        })
        .collect()
}

fn resolve_one(
    name: &str,
    profiles: &BTreeMap<String, Profile<Document>>,
    path: &ValuePath,
) -> Result<Document, ProfileError> {
    let limits = ProfileLimits::default();
    resolve_profile_cached(name, profiles, limits, |base, overlay| {
        base.merge(overlay, &MergePolicy::default())
    })
    .map_err(|error| ProfileError {
        path: path.clone(),
        detail: match error.kind {
            ErrorKind::ProfileCycle => format!("profile `{name}` extends itself through a cycle"),
            ErrorKind::Limit => format!(
                "profile `{name}` inherits more than {} levels deep",
                limits.max_depth
            ),
            ErrorKind::UnknownProfile => format!("profile `{name}` extends an unknown profile"),
            kind => format!("profile `{name}`: {kind:?}"),
        },
    })
}

fn merge(base: &mut Document, overlay: Document, path: &ValuePath) -> Result<(), ProfileError> {
    base.merge(overlay, &MergePolicy::default())
        .map_err(|error| ProfileError {
            path: path.clone(),
            detail: format!("cannot apply profiles: {:?}", error.kind),
        })
}

/// Replace the subtree at `path` (which exists) with `sub`, origins included.
fn splice(document: &mut Document, path: &[PathSegment], sub: Document) {
    let mut value = &mut document.value;
    for segment in path {
        let (PathSegment::Key(name), ConfigValue::Table(entries)) = (segment, value) else {
            return;
        };
        let Some(next) = entries.get_mut(name) else {
            return;
        };
        value = next;
    }
    *value = sub.value;
    document.provenance.retain(|key, _| !key.starts_with(path));
    for (relative, source) in sub.provenance {
        let mut full = path.to_vec();
        full.extend(relative);
        document.provenance.insert(full, source);
    }
}
