//! Kinds b9s lists that the cluster does not serve.
//!
//! Helm releases (`:helm`, from Helm's storage Secrets), RBAC rules (`:rbac`, Roles
//! and `ClusterRoles` flattened with the bindings that grant them), and a
//! pod's containers (`enter` on a pod; [`crate::containers`], never added
//! to discovery), and every workload kind in one table (`:workloads`,
//! [`crate::workloads`]).
//!
//! Each is an [`ApiResource`] added to discovery when the kinds it reads
//! are there ([`add`]), so the palette, `:` jumps, the table and the detail
//! treat it like any kind. Its feed runs a reflector per kind it reads
//! ([`kinds`]) and folds them into a table ([`table`]) off the UI thread,
//! the way the graph's feed does. Its verbs are `get` and `list` only, so
//! the generic writes never apply to it.

use b9s_kube::models::{ApiResource, Object, Table, Timestamp, helm};

use crate::source::GraphKind;

/// A synthetic kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Synthetic {
    /// Helm releases.
    Helm,
    /// RBAC rules.
    Rbac,
    /// A pod's containers (a drill-down: never in discovery).
    Containers,
    /// Every workload kind in one table (`:workloads`).
    Workloads,
}

/// Whether `resource` is a synthetic kind, and which.
#[must_use]
pub fn of(resource: &ApiResource) -> Option<Synthetic> {
    if helm::is_release(resource) {
        Some(Synthetic::Helm)
    } else if crate::rbac_ui::is_rules(resource) {
        Some(Synthetic::Rbac)
    } else if crate::containers::is_containers(resource) {
        Some(Synthetic::Containers)
    } else if crate::workloads::is_workloads(resource) {
        Some(Synthetic::Workloads)
    } else {
        None
    }
}

/// Whether discovery has `group`/`plural` listable and watchable.
fn watchable(resources: &[ApiResource], group: &str, plural: &str) -> bool {
    resources.iter().any(|r| {
        r.group == group && r.plural == plural && r.supports("list") && r.supports("watch")
    })
}

/// Add the synthetic kinds whose sources discovery found.
pub fn add(resources: &mut Vec<ApiResource>) {
    if watchable(resources, "", "secrets") && !resources.iter().any(helm::is_release) {
        resources.push(helm::resource());
    }
    let rbac = crate::rbac_ui::RBAC_GROUP;
    if [
        "roles",
        "clusterroles",
        "rolebindings",
        "clusterrolebindings",
    ]
    .iter()
    .all(|plural| watchable(resources, rbac, plural))
        && !resources.iter().any(crate::rbac_ui::is_rules)
    {
        resources.push(crate::rbac_ui::resource());
    }
    if !crate::workloads::feed_kinds(resources).is_empty()
        && !resources.iter().any(crate::workloads::is_workloads)
    {
        resources.push(crate::workloads::resource());
    }
}

/// The kinds a synthetic kind's feed lists.
#[must_use]
pub fn kinds(kind: Synthetic, resources: &[ApiResource]) -> Vec<GraphKind> {
    match kind {
        Synthetic::Helm => crate::helm::feed_kinds(resources),
        Synthetic::Rbac => crate::rbac_ui::feed_kinds(resources),
        // The pod's: the app names it (`App::wanted_feeds`).
        Synthetic::Containers => Vec::new(),
        Synthetic::Workloads => crate::workloads::feed_kinds(resources),
    }
}

/// The table of a synthetic kind from its kinds' objects.
#[must_use]
pub fn table(kind: Synthetic, kinds: &[(ApiResource, Vec<Object>)], now: Timestamp) -> Table {
    match kind {
        Synthetic::Helm => {
            let objects: Vec<Object> = kinds.iter().flat_map(|(_, o)| o.iter().cloned()).collect();
            crate::helm::table(&objects, now)
        }
        Synthetic::Rbac => crate::rbac_ui::table(kinds),
        Synthetic::Containers => crate::containers::table(kinds),
        Synthetic::Workloads => crate::workloads::table(kinds, now),
    }
}
