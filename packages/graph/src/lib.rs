#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

//! The resource index, relations, selection syntax and graph layout. No I/O,
//! no drawing.
//!
//! * [`ResourceGraph`] indexes Kubernetes objects by [`NodeKey`] and uid,
//!   gives each a [`Zone`] (namespace, app) and a [`Health`], and derives
//!   [`Edge`]s: *owns* (`ownerReferences`, so operators and CRDs work with
//!   no extra code), *selects* (Service, PDB, `NetworkPolicy` → Pod; HPA →
//!   target), *routes* (Ingress, Gateway API routes → Service), *uses* (Pod
//!   and Pod templates → `ConfigMap`, Secret, PVC, `ServiceAccount`; PVC → PV →
//!   `StorageClass`) and *runs on* (Pod → Node).
//! * [`Selection`] parses b9s's selection syntax:
//!
//!   | Term | Matches |
//!   |---|---|
//!   | `kind:pod`, `kind:deploy`, `kind:widgets` | kind, plural or short name |
//!   | `deploy/web` | `kind:deploy name:web` |
//!   | `name:web-*`, any other word | name glob / part of the name |
//!   | `ns:shop`, `app:web`, `node:node-1` | namespace, app, the Node a Pod runs on |
//!   | `label:tier=front`, `label:tier!=front`, `label:tier` | labels |
//!   | `status:failed`, `status:problem`, `status:crashloop` | health, or part of the status |
//!   | `restarts:>3` | container restarts |
//!   | `+term`, `term+`, `2+term`, `term+2`, `+term+` | add everything (or N hops) upstream / downstream |
//!   | `roots(…)`, `sinks(…)` | members with nothing upstream / downstream in the set |
//!   | `( … )`, `+( … )+` | grouping, with lineage |
//!   | `not`, `!term`, `and` (or a space), `or` | in that order of precedence |
//! * [`layout()`] lays a subset out through [`bmux_arrange`], zoned by
//!   namespace and app, with folding.
//! * [`rbac`] evaluates RBAC: rules and who they are granted to, who can
//!   do something, what a subject can do.
//! * [`fuzzy_score`] ranks palette matches.

mod graph;
pub mod health;
pub mod kinds;
pub mod layout;
pub mod rbac;
pub mod relations;
mod selection;
pub mod selector;
pub mod used_by;

pub use graph::{
    CLUSTER_ZONE, Direction, Edge, EdgeKind, GroupKind, Node, NodeIndex, NodeKey, ResourceGraph,
    Zone,
};
pub use health::{Health, Summary};
pub use layout::{
    Bounds, Cluster, Flow, Fold, LaidEdge, LaidNode, Layout, LayoutOptions, Region, RegionLevel,
    layout, layout_key, layout_key_sized, layout_sized,
};
pub use selection::{KindResolver, ParseError, Selection};
pub use selector::LabelSelector;

pub use bmux_arrange::{InputKey, Size};

/// Case-insensitive glob with `*` (any run) and `?` (one char). A pattern
/// without wildcards must match exactly.
#[must_use]
pub fn glob(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.to_ascii_lowercase().chars().collect();
    let t: Vec<char> = text.to_ascii_lowercase().chars().collect();
    let (mut pi, mut ti) = (0, 0);
    let (mut star, mut mark) = (None, 0);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ti;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// A subsequence match score (higher is better), or `None` if `query` is
/// not a subsequence of `text`. Rewards consecutive runs and matches at
/// word starts (after `/`, `_`, `-`, `.`, space).
#[must_use]
pub fn fuzzy_score(query: &str, text: &str) -> Option<i64> {
    let query: Vec<char> = query
        .to_ascii_lowercase()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    if query.is_empty() {
        return Some(0);
    }
    let chars: Vec<char> = text.to_ascii_lowercase().chars().collect();
    let mut score = 0i64;
    let mut qi = 0;
    let mut run = 0i64;
    let mut prev_match: Option<usize> = None;
    for (i, c) in chars.iter().enumerate() {
        if qi < query.len() && *c == query[qi] {
            let boundary = i == 0 || matches!(chars[i - 1], '/' | '_' | '-' | '.' | ' ');
            run = if prev_match == Some(i.wrapping_sub(1)) {
                run + 1
            } else {
                0
            };
            score += 10 + run * 5 + if boundary { 8 } else { 0 };
            prev_match = Some(i);
            qi += 1;
        }
    }
    (qi == query.len()).then(|| score - i64::try_from(chars.len()).unwrap_or(i64::MAX) / 4)
}

#[cfg(test)]
mod tests;
