//! Custom columns (`[views."<kind>"]`).
//!
//! Which of the table's columns show, in what order, and new ones read
//! from each row's object with a `JSONPath`
//! (`IMAGE:.spec.containers[*].image`), with k9s's flags (`|R`
//! right-aligned, `|N` sorted as numbers, `|W` wide only, `|H` hidden).
//!
//! A view applies to the kind its key names, found through discovery like
//! an alias (a name, short name or `plural.group`). It is resolved when a
//! table arrives ([`App::refresh_view`]), not on every frame: the columns
//! shown ([`App::columns`]) only look up headers. A named column the table
//! does not have is left out with a warning that says where the view was
//! set; it is said once per kind and column.
//!
//! The rows carry their whole objects already: the reflector asks for
//! Tables with `includeObject=Object` for every kind, so a `JSONPath` column
//! needs no other request. A Secret's values are masked before a path
//! reads them.

use std::sync::Arc;

use b9s_config::ColumnSpec;
use b9s_kube::models::jsonpath::JsonPath;
use b9s_kube::models::{ApiResource, Object, Table, TableRow};
use b9s_theme::Tone;
use serde_json::Value;

use crate::state::{App, Column};

/// One configured column.
#[derive(Debug, Clone)]
pub struct ViewColumn {
    /// As configured.
    pub spec: ColumnSpec,
    /// Its `JSONPath`, parsed (`None`: a column the table has).
    pub path: Option<JsonPath>,
}

/// A kind's view, resolved.
#[derive(Debug, Clone)]
pub struct ResolvedView {
    /// The `[views]` key it came from.
    pub key: String,
    /// The columns, in order (broken entries left out).
    pub columns: Vec<ViewColumn>,
}

impl ResolvedView {
    /// The flags of the column headed `name` (any case).
    #[must_use]
    pub fn spec(&self, name: &str) -> Option<&ColumnSpec> {
        self.columns
            .iter()
            .map(|c| &c.spec)
            .find(|s| s.header.eq_ignore_ascii_case(name))
    }

    /// Whether it lists the namespace column.
    #[must_use]
    pub fn lists_namespace(&self) -> bool {
        self.spec("NAMESPACE").is_some()
    }
}

/// A Secret's `data` and `stringData` values redacted as the assistant
/// sees them (`<redacted, N bytes>`): paths, and so the table and saved
/// CSVs, never read them.
fn masked(object: &Object) -> Value {
    let mut value = object.value().clone();
    for field in ["data", "stringData"] {
        if let Some(Value::Object(map)) = value.get_mut(field) {
            for v in map.values_mut() {
                let text = v.as_str().unwrap_or_default();
                let bytes = if field == "data" {
                    b9s_kube::models::base64::decode(text).map_or(text.len(), |d| d.len())
                } else {
                    text.len()
                };
                *v = Value::String(format!("<redacted, {bytes} bytes>"));
            }
        }
    }
    value
}

/// A `JSONPath` column's text for `row`.
#[must_use]
pub fn path_text(path: &JsonPath, row: &TableRow, secret: bool) -> String {
    let Some(object) = row.object.as_ref() else {
        return String::new();
    };
    if secret {
        return path.text(&masked(object));
    }
    path.text(object.value())
}

impl App {
    /// The `[views]` entry for `resource`, resolved (`None`: none).
    #[must_use]
    pub fn view_for(&self, resource: &ApiResource) -> Option<ResolvedView> {
        let (key, settings) = self.config.views.iter().find(|(key, _)| {
            self.cluster
                .find(key, &self.config.aliases)
                .map_or_else(|| resource.matches_name(key), |found| found == resource)
        })?;
        let columns = settings
            .columns
            .iter()
            .filter_map(|text| {
                let spec = ColumnSpec::parse(text).ok()?;
                let path = match &spec.path {
                    Some(path) => Some(JsonPath::parse(path).ok()?),
                    None => None,
                };
                Some(ViewColumn { spec, path })
            })
            .collect();
        Some(ResolvedView {
            key: key.clone(),
            columns,
        })
    }

    /// Resolve the current kind's view (a table arrived, the config
    /// changed), and warn once about named columns the table lacks.
    pub fn refresh_view(&mut self) {
        // No views: nothing to resolve (and nothing allocated per table).
        if self.config.views.is_empty() {
            self.resources.columns_view = None;
            return;
        }
        let view = self
            .resources
            .resource
            .as_ref()
            .and_then(|r| self.view_for(r))
            .map(Arc::new);
        if let (Some(view), Some(table)) = (&view, &self.resources.table) {
            let unknown = self.unknown_columns(view, table);
            for name in unknown {
                let place = format!("views.{}.columns: {name}", view.key);
                if self.resources.view_warned.insert(place) {
                    let origin = self
                        .config
                        .views
                        .get(&view.key)
                        .and_then(|v| v.origin.clone());
                    let kind = self.resources.kind.clone();
                    self.toast(
                        Tone::Warning,
                        format!(
                            "{}views.{}.columns: no column `{name}` in {kind} (left out)",
                            origin.map_or_else(String::new, |o| format!("{o}: ")),
                            view.key
                        ),
                    );
                }
            }
        }
        self.resources.columns_view = view;
    }

    /// The named columns of `view` that `table` (and b9s) lacks.
    fn unknown_columns(&self, view: &ResolvedView, table: &Table) -> Vec<String> {
        let metrics = self
            .resources
            .resource
            .as_ref()
            .map_or(&[][..], |r| crate::metrics::columns_for(&r.group, &r.kind));
        view.columns
            .iter()
            .filter(|c| c.path.is_none())
            .map(|c| c.spec.header.clone())
            .filter(|name| {
                !name.eq_ignore_ascii_case("NAMESPACE")
                    && table.column_index(name).is_none()
                    && !metrics.iter().any(|m| m.name().eq_ignore_ascii_case(name))
            })
            .collect()
    }

    /// The columns a view shows, in its order.
    pub(crate) fn view_columns(&self, view: &ResolvedView, table: &Table) -> Vec<Column> {
        let namespaced = self
            .resources
            .resource
            .as_ref()
            .is_none_or(|r| r.namespaced);
        let all_namespaces = self.namespace.is_none() && namespaced;
        let mut out = Vec::new();
        if all_namespaces && !view.lists_namespace() {
            out.push(Column::Namespace);
        }
        let metrics = self
            .resources
            .resource
            .as_ref()
            .filter(|_| !self.resources.usage.is_empty())
            .map_or(&[][..], |r| crate::metrics::columns_for(&r.group, &r.kind));
        for (i, column) in view.columns.iter().enumerate() {
            let spec = &column.spec;
            if spec.hidden || (spec.wide && !self.resources.wide) {
                continue;
            }
            if column.path.is_some() {
                out.push(Column::Custom(i));
                continue;
            }
            let name = spec.header.as_str();
            if name.eq_ignore_ascii_case("NAMESPACE") {
                if all_namespaces {
                    out.push(Column::Namespace);
                }
            } else if let Some(cell) = table.column_index(name) {
                out.push(Column::Cell(cell));
            } else if let Some(metric) =
                metrics.iter().find(|m| m.name().eq_ignore_ascii_case(name))
            {
                out.push(Column::Metric(*metric));
            }
        }
        out
    }

    /// How a shown column is drawn and sorted: its view flags (`None`:
    /// no view, or not listed).
    #[must_use]
    pub fn column_spec(&self, column: Column) -> Option<&ColumnSpec> {
        let view = self.resources.columns_view.as_ref()?;
        match column {
            Column::Custom(i) => view.columns.get(i).map(|c| &c.spec),
            other => view.spec(&self.column_name(other)),
        }
    }
}

#[cfg(test)]
mod tests {
    use b9s_kube::models::TableRow;
    use serde_json::json;

    use super::*;
    use crate::fixtures::{feed, live};
    use crate::source::{Feed, Snapshot};
    use crate::tests::{app, launch, screen};

    fn with_views(views: &[(&str, &[&str])]) -> App {
        let mut launch = launch("staging");
        for (kind, columns) in views {
            launch.config.views.insert(
                (*kind).to_owned(),
                b9s_config::ViewSettings {
                    columns: columns.iter().map(|c| (*c).to_owned()).collect(),
                    origin: Some("~/.config/b9s/config.toml".to_owned()),
                },
            );
        }
        let mut app = App::new(launch);
        app.assistant.status = crate::assistant::Status::Off("frames".to_owned());
        app
    }

    /// The fixture pods, whole (images, labels).
    fn pods_with_objects() -> Table {
        let mut table = crate::fixtures::pods();
        for (i, row) in table.rows.iter_mut().enumerate() {
            let object = row.object.as_mut().unwrap();
            object.0["spec"] = json!({"containers": [
                {"name": "app", "image": format!("example.com/app:{i}")},
                {"name": "proxy", "image": "example.com/proxy:2"}
            ]});
            object.0["metadata"]["labels"]["team"] = json!(["cart", "shop", "web", "ops"][i]);
        }
        table
    }

    fn names(app: &App) -> Vec<String> {
        app.columns()
            .into_iter()
            .map(|c| app.column_name(c))
            .collect()
    }

    #[test]
    fn a_view_orders_keeps_and_adds_columns() {
        let mut app = with_views(&[(
            "po",
            &[
                "NAME",
                "READY",
                "IMAGE:.spec.containers[*].image",
                "TEAM:.metadata.labels.team|R",
                "NODE|W",
                "IP|H",
                "AGE",
            ],
        )]);
        live(&mut app);
        feed(&mut app, Feed::Table, Snapshot::Table(pods_with_objects()));
        assert_eq!(names(&app), ["Name", "Ready", "IMAGE", "TEAM", "Age"]);
        let _ = app.toggle_wide();
        assert_eq!(
            names(&app),
            ["Name", "Ready", "IMAGE", "TEAM", "Node", "Age"]
        );
        let _ = app.toggle_wide();
        let columns = app.columns();
        let row = &app.resources.table.as_ref().unwrap().rows[0];
        assert_eq!(
            app.cell(0, row, columns[2]),
            "example.com/app:0,example.com/proxy:2"
        );
        assert_eq!(app.cell(0, row, columns[3]), "cart");
        assert!(app.column_spec(columns[3]).unwrap().right);
        // Every namespace: the namespace column comes first.
        let _ = app.set_namespace(None);
        feed(&mut app, Feed::Table, Snapshot::Table(pods_with_objects()));
        assert_eq!(names(&app)[0], "Namespace");
    }

    #[test]
    fn numeric_columns_sort_as_numbers() {
        let mut app = with_views(&[("pods", &["NAME", "N:.metadata.labels.n|N"])]);
        live(&mut app);
        let mut table = crate::fixtures::pods();
        for (row, n) in table.rows.iter_mut().zip(["10", "9", "100", "1"]) {
            row.object.as_mut().unwrap().0["metadata"]["labels"]["n"] = json!(n);
        }
        feed(&mut app, Feed::Table, Snapshot::Table(table));
        let _ = app.sort_by("N", Some(false));
        let order: Vec<String> = app
            .resources
            .visible
            .iter()
            .map(|i| app.resources.table.as_ref().unwrap().rows[*i].cell_text(0))
            .collect();
        assert_eq!(
            order,
            [
                "worker-6b8c-klmno",
                "web-7d9f-abcde",
                "api-5c4b-xyz12",
                "web-7d9f-fghij"
            ]
        );
    }

    #[test]
    fn unknown_columns_are_left_out_with_a_located_warning_once() {
        let mut app = with_views(&[("pods", &["NAME", "COLOUR", "STATUS"])]);
        live(&mut app);
        assert_eq!(names(&app), ["Name", "Status"]);
        let warnings: Vec<&String> = app
            .toasts
            .iter()
            .map(|t| &t.text)
            .filter(|t| t.contains("COLOUR"))
            .collect();
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(
            warnings[0].starts_with(
                "~/.config/b9s/config.toml: views.pods.columns: no column `COLOUR` in pods"
            ),
            "{}",
            warnings[0]
        );
        feed(
            &mut app,
            Feed::Table,
            Snapshot::Table(crate::fixtures::pods()),
        );
        assert_eq!(
            app.toasts
                .iter()
                .filter(|t| t.text.contains("COLOUR"))
                .count(),
            1,
            "said once"
        );
    }

    #[test]
    fn other_kinds_and_no_view_keep_the_servers_columns() {
        let mut app = app("staging");
        live(&mut app);
        assert_eq!(names(&app), ["Name", "Ready", "Status", "Restarts", "Age"]);
        let mut app = with_views(&[("deploy", &["NAME"])]);
        live(&mut app);
        assert_eq!(names(&app), ["Name", "Ready", "Status", "Restarts", "Age"]);
    }

    #[test]
    fn secret_values_are_masked_before_a_path_reads_them() {
        let path = JsonPath::parse(".data.password").unwrap();
        let row = TableRow {
            cells: Vec::new(),
            object: Some(Object(
                json!({"kind": "Secret", "data": {"password": "aHVudGVyMg=="}}),
            )),
        };
        assert_eq!(path_text(&path, &row, true), "<redacted, 7 bytes>");
        assert_eq!(path_text(&path, &row, false), "aHVudGVyMg==");
    }

    #[test]
    fn snapshot_custom_columns() {
        let mut app = with_views(&[(
            "pods",
            &[
                "NAME",
                "READY",
                "IMAGE:.spec.containers[*].image",
                "TEAM:.metadata.labels.team|R",
                "RESTARTS|R",
                "AGE",
            ],
        )]);
        live(&mut app);
        feed(&mut app, Feed::Table, Snapshot::Table(pods_with_objects()));
        let _ = screen(&mut app, 120, 36);
        // The table alone (maximized): every column.
        let _ = app.on_event(&crate::tests::ctrl('w'));
        let _ = app.on_event(&crate::tests::ch('o'));
        crate::snapshots::check("custom_columns", &mut app);
    }
}
