//! Several rows of the resource table at once: marks apart from the
//! cursor, ready for bulk actions.
//!
//! Adapted from bdag's `selection.rs` (the list half).
//!
//! * Toggle one row: `space` on the cursor, or ctrl+click.
//! * A range from the anchor (the last row marked or clicked): `S` on the
//!   cursor, or alt+click. The range is the rows between them as shown.
//! * A region: ctrl+drag toggles every row it covers.
//!
//! With marks, `y` copies them (`kind/name` per line), `O` shows only them,
//! and `esc` clears them. Marks are kept by `(namespace, name)`, so they
//! survive live updates and re-sorts; rows that disappear lose theirs. They
//! belong to the kind shown and are cleared when the kind, namespace or
//! context changes. The detail keeps showing the cursor's row.

use b9s_kube::models::TableRow;
use b9s_theme::Tone;
use bmux_tui_runtime::Update;

use crate::browse::mark_key;
use crate::msg::Msg;
use crate::state::{App, MarkKey};

impl App {
    /// The table's Name column.
    fn name_column(&self) -> Option<usize> {
        self.resources
            .table
            .as_ref()
            .and_then(|t| t.column_index("Name"))
    }

    /// The key of the row shown at `position`.
    fn key_at(&self, position: usize) -> Option<MarkKey> {
        let table = self.resources.table.as_ref()?;
        let index = *self.resources.visible.get(position)?;
        Some(mark_key(table.rows.get(index)?, self.name_column()))
    }

    /// Whether the row is marked.
    #[must_use]
    pub fn is_marked(&self, row: &TableRow) -> bool {
        !self.resources.marks.is_empty()
            && self
                .resources
                .marks
                .contains(&mark_key(row, self.name_column()))
    }

    /// The marked rows, in table order (rows the filter hides included).
    #[must_use]
    pub fn marked_rows(&self) -> Vec<&TableRow> {
        let (Some(table), false) = (&self.resources.table, self.resources.marks.is_empty()) else {
            return Vec::new();
        };
        let name = self.name_column();
        table
            .rows
            .iter()
            .filter(|r| self.resources.marks.contains(&mark_key(r, name)))
            .collect()
    }

    /// What a bulk action acts on: the marked rows, else the cursor's row.
    #[must_use]
    pub fn selected_objects(&self) -> Vec<&TableRow> {
        let marked = self.marked_rows();
        if marked.is_empty() {
            self.selected_row().into_iter().collect()
        } else {
            marked
        }
    }

    fn toggle_key(&mut self, key: MarkKey) {
        if !self.resources.marks.remove(&key) {
            self.resources.marks.insert(key);
        }
    }

    /// Mark or unmark the row at `position`; it becomes the anchor.
    pub fn toggle_mark(&mut self, position: usize) -> Update<Msg> {
        let Some(key) = self.key_at(position) else {
            return Update::none();
        };
        self.toggle_key(key.clone());
        self.resources.anchor = Some(key);
        self.after_marks_change()
    }

    /// Mark or unmark the cursor's row.
    pub fn toggle_mark_cursor(&mut self) -> Update<Msg> {
        self.toggle_mark(self.resources.list.rows.selected)
    }

    /// Mark the rows from the anchor to `position` (as shown); without an
    /// anchor on screen, mark just that row.
    pub fn mark_range(&mut self, position: usize) -> Update<Msg> {
        let Some(target) = self.key_at(position) else {
            return Update::none();
        };
        let from = self.resources.anchor.as_ref().and_then(|anchor| {
            (0..self.resources.visible.len()).find(|p| self.key_at(*p).as_ref() == Some(anchor))
        });
        let Some(from) = from else {
            self.resources.marks.insert(target.clone());
            self.resources.anchor = Some(target);
            return self.after_marks_change();
        };
        for p in from.min(position)..=from.max(position) {
            if let Some(key) = self.key_at(p) {
                self.resources.marks.insert(key);
            }
        }
        self.after_marks_change()
    }

    /// The range from the anchor to the cursor.
    pub fn mark_range_cursor(&mut self) -> Update<Msg> {
        self.mark_range(self.resources.list.rows.selected)
    }

    /// Toggle rows `a..=b` as shown (a ctrl+drag); `b` becomes the anchor.
    pub fn toggle_rows(&mut self, a: usize, b: usize) -> Update<Msg> {
        let last = self.resources.visible.len().saturating_sub(1);
        for p in a.min(b)..=a.max(b).min(last) {
            if let Some(key) = self.key_at(p) {
                self.toggle_key(key);
            }
        }
        if let Some(key) = self.key_at(b.min(last)) {
            self.resources.anchor = Some(key);
        }
        self.after_marks_change()
    }

    /// Forget every mark.
    pub fn clear_marks(&mut self) -> Update<Msg> {
        self.resources.marks.clear();
        self.resources.mark_drag = None;
        if self.resources.only_marked {
            self.resources.only_marked = false;
            self.refilter_resources(true);
        }
        Update::redraw()
    }

    /// Show only the marked rows, or every row again.
    pub fn toggle_only_marked(&mut self) -> Update<Msg> {
        if !self.resources.only_marked && self.resources.marks.is_empty() {
            let key = self
                .keymap
                .key(crate::keymap::Action::MarkToggle)
                .map_or_default(|k| format!(" ({k})"));
            self.toast(Tone::Info, format!("Mark some rows first{key}"));
            return Update::redraw();
        }
        self.resources.only_marked = !self.resources.only_marked;
        self.refilter_resources(true);
        self.sync_detail().merge(Update::redraw())
    }

    /// Marks changed: an only-marked view follows them.
    fn after_marks_change(&mut self) -> Update<Msg> {
        if self.resources.only_marked {
            if self.resources.marks.is_empty() {
                self.resources.only_marked = false;
            }
            self.refilter_resources(true);
            return self.sync_detail().merge(Update::redraw());
        }
        Update::redraw()
    }

    /// Drop the marks of rows no longer listed.
    pub(crate) fn prune_marks(&mut self) {
        if self.resources.marks.is_empty() {
            return;
        }
        let Some(table) = &self.resources.table else {
            return;
        };
        let name = table.column_index("Name");
        let listed: std::collections::BTreeSet<MarkKey> =
            table.rows.iter().map(|r| mark_key(r, name)).collect();
        self.resources.marks.retain(|k| listed.contains(k));
        if self
            .resources
            .anchor
            .as_ref()
            .is_some_and(|a| !listed.contains(a))
        {
            self.resources.anchor = None;
        }
        if self.resources.marks.is_empty() {
            self.resources.only_marked = false;
        }
    }

    /// The marked rows as `kind/name` lines (`namespace/kind/name` across
    /// namespaces), the way `kubectl get -o name` names them.
    #[must_use]
    pub fn marked_names(&self) -> Vec<String> {
        let kind = self.resources.resource.as_ref().map_or_else(
            || "object".to_owned(),
            |r| {
                let kind = r.kind.to_ascii_lowercase();
                if r.group.is_empty() {
                    kind
                } else {
                    format!("{kind}.{}", r.group)
                }
            },
        );
        let name = self.name_column();
        let qualify = self.namespace.is_none();
        self.marked_rows()
            .into_iter()
            .map(|row| {
                let (namespace, name) = mark_key(row, name);
                if qualify && !namespace.is_empty() {
                    format!("{namespace}/{kind}/{name}")
                } else {
                    format!("{kind}/{name}")
                }
            })
            .collect()
    }
}
