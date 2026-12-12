//! The `meta/v1` Status the API server returns with failed requests.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A `Status` object (`kind: Status`). Every field is optional on the wire.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    /// `Success` or `Failure`.
    #[serde(default)]
    pub status: String,
    /// A human-readable description.
    #[serde(default)]
    pub message: String,
    /// A machine-readable reason (`NotFound`, `Forbidden`, `Expired`, ...).
    #[serde(default)]
    pub reason: String,
    /// The HTTP status code it was sent with.
    #[serde(default)]
    pub code: u16,
    /// Extra details (`name`, `kind`, `causes`, `retryAfterSeconds`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
}

impl Status {
    /// Parse a response body as a Status, if it is one.
    #[must_use]
    pub fn from_body(body: &[u8]) -> Option<Self> {
        let value: Value = serde_json::from_slice(body).ok()?;
        if value.get("kind").and_then(Value::as_str) != Some("Status") {
            return None;
        }
        serde_json::from_value(value).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_status_body() {
        let body = br#"{"kind":"Status","apiVersion":"v1","metadata":{},"status":"Failure","message":"pods \"x\" not found","reason":"NotFound","details":{"name":"x","kind":"pods"},"code":404}"#;
        let status = Status::from_body(body).unwrap();
        assert_eq!(status.code, 404);
        assert_eq!(status.reason, "NotFound");
        assert_eq!(status.message, "pods \"x\" not found");
        assert!(Status::from_body(b"{\"kind\":\"Pod\"}").is_none());
        assert!(Status::from_body(b"not json").is_none());
    }
}
