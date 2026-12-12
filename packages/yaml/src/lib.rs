#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

//! YAML for Kubernetes: parse into `serde_json::Value`, emit in kubectl's style.
//!
//! The parser covers the YAML that kubeconfigs and Kubernetes manifests use:
//! block and flow collections, every scalar style, anchors, aliases and merge
//! keys, tags, comments, and multi-document streams. Scalars resolve under
//! the YAML 1.2 core schema. JSON cannot hold infinities or NaN, so `.inf`
//! and `.nan` resolve to strings. Complex (`?`) keys are rejected.
//!
//! Without `serde_json`'s `preserve_order`, parsed mappings come out with
//! sorted keys. The emitter puts Kubernetes objects back in kubectl's
//! conventional order (`apiVersion`, `kind`, `metadata`, `spec`, ... and
//! `name`, `namespace` first in `metadata`).

mod emitter;
mod parser;
mod scalar;

use serde_json::Value;

/// A YAML syntax error and where it occurred (1-based).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("line {line}, column {column}: {message}")]
pub struct Error {
    pub line: usize,
    pub column: usize,
    pub message: String,
}

/// Parses a single YAML document. An empty document is `Value::Null`.
///
/// # Errors
///
/// Returns an [`Error`] if `input` is not valid YAML or holds more than one
/// document.
pub fn from_str(input: &str) -> Result<Value, Error> {
    let mut docs = parser::parse(input)?;
    if docs.len() > 1 {
        let second = &docs[1];
        return Err(Error {
            line: second.line,
            column: second.column,
            message: "expected a single document, found more than one".to_owned(),
        });
    }
    Ok(docs.pop().map_or(Value::Null, |doc| doc.value))
}

/// Parses every document in a `---` separated stream. A document that is
/// started explicitly with `---` but has no content is `Value::Null`.
///
/// # Errors
///
/// Returns an [`Error`] if `input` is not valid YAML.
pub fn from_str_multi(input: &str) -> Result<Vec<Value>, Error> {
    Ok(parser::parse(input)?
        .into_iter()
        .map(|doc| doc.value)
        .collect())
}

/// Writes `value` as a block-style YAML document with two-space indentation,
/// laid out like kubectl's output. The result always ends with a newline and
/// parses back to `value`.
#[must_use]
pub fn to_string(value: &Value) -> String {
    emitter::to_string(value)
}
