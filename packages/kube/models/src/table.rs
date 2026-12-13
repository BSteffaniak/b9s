//! The server-side `meta.k8s.io/v1` Table: the columns kubectl prints for any resource.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::object::Object;

/// The `Accept` header that asks the API server for a [`Table`].
pub const TABLE_ACCEPT: &str = "application/json;as=Table;v=v1;g=meta.k8s.io,application/json;as=Table;v=v1beta1;g=meta.k8s.io,application/json";

/// A Table response.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Table {
    /// The columns, in order.
    #[serde(default)]
    pub column_definitions: Vec<TableColumn>,
    /// The rows.
    #[serde(default)]
    pub rows: Vec<TableRow>,
    /// List metadata: `resourceVersion` and `continue`.
    #[serde(default)]
    pub metadata: Value,
}

/// A column definition.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TableColumn {
    /// The header (`Name`, `Ready`, `Age`).
    #[serde(default)]
    pub name: String,
    /// The `OpenAPI` type (`string`, `integer`, `number`, `boolean`, `date`).
    #[serde(default, rename = "type")]
    pub type_: String,
    /// The `OpenAPI` format (`name`, `date-time`, ...).
    #[serde(default)]
    pub format: String,
    /// What the column shows.
    #[serde(default)]
    pub description: String,
    /// 0 for the default view; higher for `-o wide` only.
    #[serde(default)]
    pub priority: i32,
}

/// A row: one cell per column, and the object it describes (by default its metadata only,
/// as `PartialObjectMetadata`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TableRow {
    /// The cells, one per column.
    #[serde(default)]
    pub cells: Vec<Value>,
    /// The object, when the server included it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub object: Option<Object>,
}

impl Table {
    /// The index of the column named `name` (case-insensitive).
    #[must_use]
    pub fn column_index(&self, name: &str) -> Option<usize> {
        self.column_definitions
            .iter()
            .position(|c| c.name.eq_ignore_ascii_case(name))
    }

    /// The `continue` token for the next page, if any.
    #[must_use]
    pub fn continue_token(&self) -> Option<&str> {
        self.metadata
            .get("continue")
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
    }

    /// The list's `resourceVersion`.
    #[must_use]
    pub fn resource_version(&self) -> Option<&str> {
        self.metadata.get("resourceVersion").and_then(Value::as_str)
    }

    /// The columns of a table built without the server: Name and Created At, like the API
    /// server's default table convertor.
    #[must_use]
    pub fn fallback_columns() -> Vec<TableColumn> {
        let column = |name: &str, type_: &str, format: &str| TableColumn {
            name: name.to_owned(),
            type_: type_.to_owned(),
            format: format.to_owned(),
            description: String::new(),
            priority: 0,
        };
        vec![
            column("Name", "string", "name"),
            column("Created At", "date", ""),
        ]
    }
}

impl TableRow {
    /// A row for `object` under [`Table::fallback_columns`].
    #[must_use]
    pub fn fallback(object: Object) -> Self {
        Self {
            cells: vec![
                json!(object.name()),
                object
                    .pointer("/metadata/creationTimestamp")
                    .cloned()
                    .unwrap_or(Value::Null),
            ],
            object: Some(object),
        }
    }

    /// The row a watch event object stands for: the first row of a Table (a watch with
    /// `as=Table`), or a [`Self::fallback`] row for a plain object.
    #[must_use]
    pub fn from_event_object(object: Object) -> Self {
        if object.kind() == Some("Table") {
            let table: Table = serde_json::from_value(object.0).unwrap_or_default();
            table.rows.into_iter().next().unwrap_or_default()
        } else {
            Self::fallback(object)
        }
    }

    /// The cell at `index` as display text: strings as-is, numbers and booleans formatted,
    /// null and missing cells empty.
    #[must_use]
    pub fn cell_text(&self, index: usize) -> String {
        match self.cells.get(index) {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(s)) => s.clone(),
            Some(other) => other.to_string(),
        }
    }

    /// The row's object name and namespace, from the included metadata.
    #[must_use]
    pub fn name(&self) -> Option<&str> {
        self.object.as_ref().map(Object::name)
    }

    /// The row's object namespace, from the included metadata.
    #[must_use]
    pub fn namespace(&self) -> Option<&str> {
        self.object.as_ref().and_then(Object::namespace)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PODS: &str = r#"{
        "kind": "Table",
        "apiVersion": "meta.k8s.io/v1",
        "metadata": {"resourceVersion": "100", "continue": "abc"},
        "columnDefinitions": [
            {"name": "Name", "type": "string", "format": "name", "description": "Name", "priority": 0},
            {"name": "Ready", "type": "string", "format": "", "description": "ready", "priority": 0},
            {"name": "Restarts", "type": "string", "format": "", "description": "", "priority": 0},
            {"name": "Age", "type": "string", "format": "", "description": "", "priority": 0},
            {"name": "IP", "type": "string", "format": "", "description": "", "priority": 1}
        ],
        "rows": [
            {
                "cells": ["web-0", "1/1", 0, "5d", null],
                "object": {
                    "kind": "PartialObjectMetadata",
                    "apiVersion": "meta.k8s.io/v1",
                    "metadata": {"name": "web-0", "namespace": "default", "uid": "u1"}
                }
            },
            {"cells": ["web-1", "0/1", "3 (2m ago)", "6m"]}
        ]
    }"#;

    #[test]
    fn parses_pod_table() {
        let table: Table = serde_json::from_str(PODS).unwrap();
        assert_eq!(table.column_definitions.len(), 5);
        assert_eq!(table.column_definitions[4].priority, 1);
        assert_eq!(table.column_index("ip"), Some(4));
        assert_eq!(table.continue_token(), Some("abc"));
        assert_eq!(table.resource_version(), Some("100"));
        let row = &table.rows[0];
        assert_eq!(row.cell_text(0), "web-0");
        assert_eq!(row.cell_text(2), "0");
        assert_eq!(row.cell_text(4), "");
        assert_eq!(row.cell_text(9), "");
        assert_eq!(row.name(), Some("web-0"));
        assert_eq!(row.namespace(), Some("default"));
        assert!(table.rows[1].object.is_none());
        assert_eq!(table.rows[1].cell_text(2), "3 (2m ago)");
    }

    #[test]
    fn rows_from_event_objects() {
        let table = Object(serde_json::json!({
            "kind": "Table",
            "columnDefinitions": [{"name": "Name"}],
            "rows": [{"cells": ["web-0"], "object": {"metadata": {"name": "web-0", "namespace": "shop"}}}]
        }));
        let row = TableRow::from_event_object(table);
        assert_eq!(row.cell_text(0), "web-0");
        assert_eq!(row.namespace(), Some("shop"));

        let pod = Object(serde_json::json!({
            "kind": "Pod",
            "metadata": {"name": "web-1", "creationTimestamp": "2024-01-02T03:04:05Z"}
        }));
        let row = TableRow::from_event_object(pod);
        assert_eq!(row.cells.len(), Table::fallback_columns().len());
        assert_eq!(row.cell_text(0), "web-1");
        assert_eq!(row.cell_text(1), "2024-01-02T03:04:05Z");
        assert_eq!(row.name(), Some("web-1"));
    }
}
