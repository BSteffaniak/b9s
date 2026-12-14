//! A subset of kubectl's `JSONPath`, for custom table columns.
//!
//! Fields (`.metadata.name`, `['app.kubernetes.io/name']`), indexes (`[0]`,
//! `[-1]`), every element (`[*]`, `.*`) and recursive descent
//! (`..image`). The outer `{…}` kubectl wraps a path in is optional.
//! Filters (`[?(@.x)]`), slices and `range` are not supported.
//!
//! ```
//! # use b9s_kube_models::jsonpath::JsonPath;
//! # use serde_json::json;
//! let pod = json!({"spec": {"containers": [{"image": "a"}, {"image": "b"}]}});
//! let path = JsonPath::parse(".spec.containers[*].image").unwrap();
//! assert_eq!(path.text(&pod), "a,b");
//! ```

use std::fmt;

use serde_json::Value;

/// One step of a path.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Step {
    /// A field of an object.
    Field(String),
    /// An element of an array (negative: from the end).
    Index(i64),
    /// Every element of an array, or every value of an object.
    All,
    /// This value and every value below it (`..`), then the next step.
    Descend,
}

/// A parsed path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsonPath {
    steps: Vec<Step>,
    source: String,
}

/// Why a path does not parse.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("JSONPath `{path}`: {message} (at {at})")]
pub struct JsonPathError {
    /// The path.
    pub path: String,
    /// Where (a character offset).
    pub at: usize,
    /// What is wrong.
    pub message: String,
}

impl fmt::Display for JsonPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.source)
    }
}

impl JsonPath {
    /// Parse `{.spec.containers[*].image}` (braces optional; a leading `$`
    /// or `.` too).
    ///
    /// # Errors
    ///
    /// * [`JsonPathError`] for an empty path, an unclosed bracket or
    ///   quote, a bad index, or a filter expression (not supported)
    pub fn parse(input: &str) -> Result<Self, JsonPathError> {
        let source = input.trim().to_owned();
        let error = |at: usize, message: &str| JsonPathError {
            path: source.clone(),
            at,
            message: message.to_owned(),
        };
        let mut text = source.as_str();
        let mut offset = if let Some(inner) = text.strip_prefix('{') {
            text = inner
                .strip_suffix('}')
                .ok_or_else(|| error(source.len(), "`{` is never closed"))?;
            1
        } else {
            0
        };
        if let Some(rest) = text.strip_prefix('$') {
            text = rest;
            offset += 1;
        }
        let chars: Vec<char> = text.chars().collect();
        if chars.is_empty() {
            return Err(error(offset, "empty path"));
        }
        let mut steps = Vec::new();
        // A path may start with a bare field (`metadata.name`).
        let mut i = if chars[0] != '.' && chars[0] != '[' {
            let (field, next) = read_field(&chars, 0);
            steps.push(Step::Field(field));
            next
        } else {
            0
        };
        while i < chars.len() {
            match chars[i] {
                '.' if chars.get(i + 1) == Some(&'.') => {
                    steps.push(Step::Descend);
                    i += 2;
                    if i < chars.len() && chars[i] != '[' {
                        i = field_step(&chars, i, &mut steps)
                            .ok_or_else(|| error(offset + i, "a field after `..`"))?;
                    }
                }
                '.' => {
                    i += 1;
                    if i >= chars.len() {
                        // A lone `.` is the whole value.
                        if steps.is_empty() {
                            break;
                        }
                        return Err(error(offset + i, "a field after `.`"));
                    }
                    if chars[i] == '[' {
                        continue;
                    }
                    i = field_step(&chars, i, &mut steps)
                        .ok_or_else(|| error(offset + i, "a field after `.`"))?;
                }
                '[' => {
                    let close = find_close(&chars, i + 1)
                        .ok_or_else(|| error(offset + i, "`[` is never closed"))?;
                    let inside: String = chars[i + 1..close].iter().collect();
                    let inside = inside.trim();
                    let step =
                        if inside == "*" {
                            Step::All
                        } else if inside.starts_with('?') {
                            return Err(error(offset + i, "filter expressions are not supported"));
                        } else if let Some(name) = quoted(inside) {
                            Step::Field(name)
                        } else if inside.contains(':') {
                            return Err(error(offset + i, "slices are not supported"));
                        } else {
                            Step::Index(inside.parse().map_err(|_| {
                                error(offset + i + 1, "an index, `*` or a quoted name")
                            })?)
                        };
                    steps.push(step);
                    i = close + 1;
                }
                c => {
                    return Err(error(
                        offset + i,
                        &format!("unexpected `{c}` (fields start with `.`)"),
                    ));
                }
            }
        }
        Ok(Self { steps, source })
    }

    /// Every value the path selects in `root`, in document order.
    #[must_use]
    pub fn evaluate<'a>(&self, root: &'a Value) -> Vec<&'a Value> {
        let mut current = vec![root];
        let mut steps = self.steps.iter();
        while let Some(step) = steps.next() {
            let mut next = Vec::new();
            match step {
                Step::Descend => {
                    let mut all = Vec::new();
                    for value in &current {
                        descendants(value, &mut all);
                    }
                    // `..x` is `x` anywhere below: apply the next step to each.
                    match steps.next() {
                        Some(step) => {
                            for value in all {
                                apply(step, value, &mut next);
                            }
                        }
                        None => next = all,
                    }
                }
                step => {
                    for value in &current {
                        apply(step, value, &mut next);
                    }
                }
            }
            current = next;
            if current.is_empty() {
                break;
            }
        }
        current
    }

    /// What the path selects as a cell's text: strings as they are, other
    /// values as JSON, several joined with `,`; empty when nothing matches.
    #[must_use]
    pub fn text(&self, root: &Value) -> String {
        let values = self.evaluate(root);
        let mut out = String::new();
        for (i, value) in values.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            match value {
                Value::String(s) => out.push_str(s),
                Value::Null => {}
                other => out.push_str(&other.to_string()),
            }
        }
        out
    }
}

/// Read a bare field name from `i` (up to `.` or `[`).
fn read_field(chars: &[char], i: usize) -> (String, usize) {
    let mut end = i;
    while end < chars.len() && chars[end] != '.' && chars[end] != '[' {
        end += 1;
    }
    (chars[i..end].iter().collect(), end)
}

/// A field (or `*`) at `i`; the position after it.
fn field_step(chars: &[char], i: usize, steps: &mut Vec<Step>) -> Option<usize> {
    let (field, next) = read_field(chars, i);
    if field.is_empty() {
        return None;
    }
    steps.push(if field == "*" {
        Step::All
    } else {
        Step::Field(field)
    });
    Some(next)
}

/// The `]` closing a bracket opened before `from` (quotes respected).
fn find_close(chars: &[char], from: usize) -> Option<usize> {
    let mut quote: Option<char> = None;
    for (j, c) in chars.iter().enumerate().skip(from) {
        match (quote, c) {
            (Some(q), c) if *c == q => quote = None,
            (None, '\'' | '"') => quote = Some(*c),
            (None, ']') => return Some(j),
            _ => {}
        }
    }
    None
}

/// `'name'` or `"name"` without its quotes.
fn quoted(text: &str) -> Option<String> {
    let first = text.chars().next()?;
    if !matches!(first, '\'' | '"') || text.len() < 2 || !text.ends_with(first) {
        return None;
    }
    Some(text[1..text.len() - 1].to_owned())
}

/// One step from `value`, its results pushed onto `out`.
fn apply<'a>(step: &Step, value: &'a Value, out: &mut Vec<&'a Value>) {
    match (step, value) {
        (Step::Field(name), Value::Object(map)) => out.extend(map.get(name)),
        (Step::Index(index), Value::Array(items)) => {
            let len = i64::try_from(items.len()).unwrap_or(i64::MAX);
            let at = if *index < 0 { len + index } else { *index };
            if let Ok(at) = usize::try_from(at) {
                out.extend(items.get(at));
            }
        }
        (Step::All, Value::Array(items)) => out.extend(items),
        (Step::All, Value::Object(map)) => out.extend(map.values()),
        _ => {}
    }
}

/// `value` and everything below it, depth first.
fn descendants<'a>(value: &'a Value, out: &mut Vec<&'a Value>) {
    out.push(value);
    match value {
        Value::Array(items) => {
            for item in items {
                descendants(item, out);
            }
        }
        Value::Object(map) => {
            for item in map.values() {
                descendants(item, out);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn pod() -> Value {
        json!({
            "metadata": {"name": "web-1", "labels": {"team": "shop", "app.kubernetes.io/name": "web"}},
            "spec": {
                "initContainers": [{"name": "migrate", "image": "example.com/migrate:1"}],
                "containers": [
                    {"name": "web", "image": "example.com/web:1.2", "ports": [{"containerPort": 8080}]},
                    {"name": "proxy", "image": "example.com/proxy:2"}
                ]
            },
            "status": {"phase": "Running", "restartCount": 3, "ready": true}
        })
    }

    fn text(path: &str) -> String {
        JsonPath::parse(path).unwrap().text(&pod())
    }

    #[test]
    fn fields_and_braces() {
        assert_eq!(text(".metadata.name"), "web-1");
        assert_eq!(text("{.metadata.name}"), "web-1");
        assert_eq!(text("metadata.name"), "web-1");
        assert_eq!(text("$.status.phase"), "Running");
        assert_eq!(text(".status.restartCount"), "3");
        assert_eq!(text(".status.ready"), "true");
        assert_eq!(text(".metadata.labels.team"), "shop");
        assert_eq!(text(".metadata.missing"), "");
        assert_eq!(text(".metadata.name.deeper"), "");
    }

    #[test]
    fn quoted_names_keep_their_dots() {
        assert_eq!(text(".metadata.labels['app.kubernetes.io/name']"), "web");
        assert_eq!(text(r#".metadata.labels["app.kubernetes.io/name"]"#), "web");
    }

    #[test]
    fn indexes_and_every_element() {
        assert_eq!(text(".spec.containers[0].name"), "web");
        assert_eq!(text(".spec.containers[-1].name"), "proxy");
        assert_eq!(text(".spec.containers[5].name"), "");
        assert_eq!(
            text(".spec.containers[*].image"),
            "example.com/web:1.2,example.com/proxy:2"
        );
        assert_eq!(text(".metadata.labels.*"), "web,shop");
        assert_eq!(text(".spec.containers[0].ports[*].containerPort"), "8080");
    }

    #[test]
    fn recursive_descent_finds_a_field_anywhere() {
        assert_eq!(
            text("..image"),
            "example.com/web:1.2,example.com/proxy:2,example.com/migrate:1",
            "fields in key order"
        );
        assert_eq!(text(".spec..name"), "web,proxy,migrate");
        assert_eq!(text("..containerPort"), "8080");
    }

    #[test]
    fn objects_and_lists_show_as_json() {
        assert_eq!(
            text(".spec.containers[0].ports"),
            r#"[{"containerPort":8080}]"#
        );
    }

    #[test]
    fn errors_say_where() {
        let error = |p: &str| JsonPath::parse(p).unwrap_err();
        assert!(error("").message.contains("empty"));
        assert!(error(".spec.containers[0").message.contains("never closed"));
        assert!(
            error(".spec.containers[?(@.name=='web')]")
                .message
                .contains("filter")
        );
        assert!(error(".spec.containers[1:2]").message.contains("slices"));
        assert!(error(".spec.containers[x]").message.contains("index"));
        assert!(error("{.metadata.name").message.contains("never closed"));
        assert!(error(".metadata.").message.contains("field"));
        let e = error(".a[b]");
        assert_eq!(e.at, 3);
        assert!(e.to_string().contains("JSONPath `.a[b]`"), "{e}");
    }
}
