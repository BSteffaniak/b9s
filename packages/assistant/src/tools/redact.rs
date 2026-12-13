//! What never reaches the model: Secret values and Helm release payloads.
//!
//! [`redact`] walks any JSON a tool returns (or any object the app is asked
//! to render) and, wherever it finds a Secret, keeps its keys and replaces
//! each value of `data` and `stringData` with `<redacted, N bytes>`, and
//! drops the `kubectl.kubernetes.io/last-applied-configuration` annotation
//! (it holds the applied values). Helm's release storage (Secrets, or
//! `ConfigMaps` labelled `owner=helm`) holds every value and manifest of a
//! release, so its payload is redacted the same way.

use serde_json::Value;

/// The annotation `kubectl apply` keeps the applied object in.
const LAST_APPLIED: &str = "kubectl.kubernetes.io/last-applied-configuration";

/// Redact every Secret (and Helm release payload) inside `value`.
pub fn redact(value: &mut Value) {
    match value {
        Value::Object(map) => {
            let kind = map.get("kind").and_then(Value::as_str).unwrap_or_default();
            let helm_config_map = kind == "ConfigMap"
                && map
                    .get("metadata")
                    .and_then(|m| m.get("labels"))
                    .and_then(|l| l.get("owner"))
                    .and_then(Value::as_str)
                    == Some("helm");
            if kind == "Secret" || helm_config_map {
                redact_object(map);
            }
            for child in map.values_mut() {
                redact(child);
            }
        }
        Value::Array(items) => {
            for item in items {
                redact(item);
            }
        }
        _ => {}
    }
}

/// Whether `value` is (or holds) a Secret or Helm release storage.
#[must_use]
pub fn holds_secret(value: &Value) -> bool {
    let mut copy = value.clone();
    redact(&mut copy);
    copy != *value
}

fn redact_object(map: &mut serde_json::Map<String, Value>) {
    if let Some(Value::Object(data)) = map.get_mut("data") {
        for value in data.values_mut() {
            let bytes = value.as_str().map_or(0, base64_len);
            *value = Value::String(format!("<redacted, {bytes} bytes>"));
        }
    }
    for key in ["stringData", "binaryData"] {
        if let Some(Value::Object(data)) = map.get_mut(key) {
            for value in data.values_mut() {
                let bytes = match value {
                    Value::String(text) if key == "binaryData" => base64_len(text),
                    Value::String(text) => text.len(),
                    _ => 0,
                };
                *value = Value::String(format!("<redacted, {bytes} bytes>"));
            }
        }
    }
    if let Some(Value::Object(annotations)) = map
        .get_mut("metadata")
        .and_then(|m| m.get_mut("annotations"))
        && let Some(applied) = annotations.get_mut(LAST_APPLIED)
    {
        *applied = Value::String("<redacted>".to_owned());
    }
}

/// The decoded length of base64 `text`.
fn base64_len(text: &str) -> usize {
    let clean = text.trim().trim_end_matches('=');
    let chars = clean.chars().filter(|c| !c.is_whitespace()).count();
    chars * 3 / 4
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn secrets_keep_their_keys_and_lose_their_values() {
        let mut list = json!({"items": [
            {"kind": "Secret", "metadata": {"name": "db", "annotations": {
                LAST_APPLIED: "{\"stringData\":{\"password\":\"hunter2\"}}",
                "team": "shop"
            }}, "data": {"password": "aHVudGVyMg=="}, "stringData": {"token": "hunter2"}},
            {"kind": "ConfigMap", "metadata": {"name": "app"}, "data": {"LEVEL": "debug"}},
            {"kind": "ConfigMap", "metadata": {"name": "sh.helm.release.v1.web.v1",
                "labels": {"owner": "helm"}}, "data": {"release": "H4sI..."}}
        ]});
        assert!(holds_secret(&list));
        redact(&mut list);
        let text = list.to_string();
        assert!(!text.contains("hunter2"), "{text}");
        assert!(!text.contains("aHVudGVyMg"), "{text}");
        assert_eq!(list["items"][0]["data"]["password"], "<redacted, 7 bytes>");
        assert_eq!(
            list["items"][0]["stringData"]["token"],
            "<redacted, 7 bytes>"
        );
        assert_eq!(list["items"][0]["metadata"]["annotations"]["team"], "shop");
        // ConfigMaps are sent (the README says so), except Helm's storage.
        assert_eq!(list["items"][1]["data"]["LEVEL"], "debug");
        assert!(
            list["items"][2]["data"]["release"]
                .as_str()
                .unwrap()
                .starts_with("<redacted")
        );
        assert!(!holds_secret(&json!({"kind": "Pod"})));
    }
}
