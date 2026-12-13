//! Kubernetes label selectors: `matchLabels` and `matchExpressions`, and the
//! plain maps Services use.

use std::collections::BTreeMap;

use serde_json::Value;

/// A `matchExpressions` operator.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Operator {
    /// The label has one of the values.
    In,
    /// The label is missing or has none of the values.
    NotIn,
    /// The label is present.
    Exists,
    /// The label is missing.
    DoesNotExist,
    /// Anything else: matches nothing, as the API server would reject it.
    Invalid(String),
}

/// One `matchExpressions` entry.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Requirement {
    /// The label key.
    pub key: String,
    /// How it is compared.
    pub operator: Operator,
    /// The values (`In`, `NotIn`).
    pub values: Vec<String>,
}

impl Requirement {
    /// Whether `labels` meet this requirement.
    #[must_use]
    pub fn matches(&self, labels: &BTreeMap<String, String>) -> bool {
        let value = labels.get(&self.key);
        match &self.operator {
            Operator::In => value.is_some_and(|v| self.values.contains(v)),
            Operator::NotIn => value.is_none_or(|v| !self.values.contains(v)),
            Operator::Exists => value.is_some(),
            Operator::DoesNotExist => value.is_none(),
            Operator::Invalid(_) => false,
        }
    }
}

/// A `metav1.LabelSelector`. Empty selects everything.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LabelSelector {
    /// Labels that must have exactly these values.
    pub match_labels: BTreeMap<String, String>,
    /// Further requirements, all of which must hold.
    pub match_expressions: Vec<Requirement>,
}

fn string_map(value: Option<&Value>) -> BTreeMap<String, String> {
    value.and_then(Value::as_object).map_or_default(|map| {
        map.iter()
            .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
            .collect()
    })
}

impl LabelSelector {
    /// A `LabelSelector` object (`{matchLabels, matchExpressions}`); anything
    /// else is empty.
    #[must_use]
    pub fn from_value(value: &Value) -> Self {
        let match_expressions = value
            .get("matchExpressions")
            .and_then(Value::as_array)
            .map_or_default(|exprs| {
                exprs
                    .iter()
                    .map(|e| {
                        let text = |f: &str| e.get(f).and_then(Value::as_str).unwrap_or_default();
                        let operator = match text("operator") {
                            "In" => Operator::In,
                            "NotIn" => Operator::NotIn,
                            "Exists" => Operator::Exists,
                            "DoesNotExist" => Operator::DoesNotExist,
                            other => Operator::Invalid(other.to_owned()),
                        };
                        Requirement {
                            key: text("key").to_owned(),
                            operator,
                            values: e
                                .get("values")
                                .and_then(Value::as_array)
                                .map_or_default(|v| {
                                    v.iter()
                                        .filter_map(|s| s.as_str().map(str::to_owned))
                                        .collect()
                                }),
                        }
                    })
                    .collect()
            });
        Self {
            match_labels: string_map(value.get("matchLabels")),
            match_expressions,
        }
    }

    /// A plain `{key: value}` map, as a Service's `spec.selector`.
    #[must_use]
    pub fn from_map(value: &Value) -> Self {
        Self {
            match_labels: string_map(Some(value)),
            match_expressions: Vec::new(),
        }
    }

    /// Whether it has no requirements (and so selects everything).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.match_labels.is_empty() && self.match_expressions.is_empty()
    }

    /// Whether `labels` satisfy every requirement.
    #[must_use]
    pub fn matches(&self, labels: &BTreeMap<String, String>) -> bool {
        self.match_labels
            .iter()
            .all(|(k, v)| labels.get(k) == Some(v))
            && self.match_expressions.iter().all(|r| r.matches(labels))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn labels(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn match_labels_and_expressions() {
        let s = LabelSelector::from_value(&json!({
            "matchLabels": {"app": "web"},
            "matchExpressions": [
                {"key": "tier", "operator": "In", "values": ["front", "edge"]},
                {"key": "canary", "operator": "DoesNotExist"},
                {"key": "zone", "operator": "NotIn", "values": ["b"]},
                {"key": "team", "operator": "Exists"}
            ]
        }));
        let base = [("app", "web"), ("tier", "front"), ("team", "x")];
        assert!(s.matches(&labels(&base)));
        assert!(s.matches(&labels(&[
            ("app", "web"),
            ("tier", "edge"),
            ("team", "x"),
            ("zone", "a")
        ])));
        assert!(!s.matches(&labels(&[("app", "web"), ("tier", "back"), ("team", "x")])));
        assert!(!s.matches(&labels(&[
            ("app", "web"),
            ("tier", "front"),
            ("team", "x"),
            ("canary", "1")
        ])));
        assert!(!s.matches(&labels(&[
            ("app", "web"),
            ("tier", "front"),
            ("team", "x"),
            ("zone", "b")
        ])));
        assert!(!s.matches(&labels(&[("app", "web"), ("tier", "front")])));
        assert!(!s.matches(&labels(&[("app", "api"), ("tier", "front"), ("team", "x")])));
    }

    #[test]
    fn empty_selects_everything_and_bad_operators_nothing() {
        assert!(LabelSelector::from_value(&json!({})).matches(&labels(&[])));
        assert!(LabelSelector::from_value(&json!({})).is_empty());
        let bad = LabelSelector::from_value(&json!({
            "matchExpressions": [{"key": "a", "operator": "Like", "values": ["x"]}]
        }));
        assert!(!bad.matches(&labels(&[("a", "x")])));
        let map = LabelSelector::from_map(&json!({"app": "web"}));
        assert!(map.matches(&labels(&[("app", "web"), ("x", "y")])));
        assert!(!map.matches(&labels(&[])));
    }
}
