//! Watch events: the API server writes one JSON `{"type": .., "object": ..}` per line of a
//! `?watch=true` response.

use serde_json::Value;

use crate::{object::Object, status::Status};

/// One watch event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchEvent<T = Object> {
    /// An object was created (or existed when a watch without a resource version started).
    Added(T),
    /// An object changed.
    Modified(T),
    /// An object was deleted; this is its last state.
    Deleted(T),
    /// A progress marker: everything up to `resource_version` has been sent.
    Bookmark {
        /// The resource version to resume from.
        resource_version: String,
    },
    /// The server reported an error on the stream (410 `Expired` is reported separately by
    /// the client as `Error::Gone`).
    Error(Status),
}

/// Why a line is not a watch event.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WatchEventError {
    /// Not JSON.
    #[error("invalid JSON: {0}")]
    Json(String),
    /// JSON, but not a watch event.
    #[error("not a watch event: {0}")]
    Shape(String),
}

impl WatchEvent<Object> {
    /// Parse one line of a watch response.
    ///
    /// # Errors
    ///
    /// * [`WatchEventError`] if the line is not a watch event
    pub fn from_line(line: &[u8]) -> Result<Self, WatchEventError> {
        let value: Value =
            serde_json::from_slice(line).map_err(|e| WatchEventError::Json(e.to_string()))?;
        Self::from_value(value)
    }

    /// Parse a decoded watch event.
    ///
    /// # Errors
    ///
    /// * [`WatchEventError::Shape`] without a known `type` or an `object`
    pub fn from_value(mut value: Value) -> Result<Self, WatchEventError> {
        let type_ = value
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let Some(object @ Value::Object(_)) = value.get_mut("object").map(Value::take) else {
            return Err(WatchEventError::Shape(format!("{type_} without an object")));
        };
        Ok(match type_.as_str() {
            "ADDED" => Self::Added(Object(object)),
            "MODIFIED" => Self::Modified(Object(object)),
            "DELETED" => Self::Deleted(Object(object)),
            "BOOKMARK" => Self::Bookmark {
                resource_version: event_resource_version(&Object(object))
                    .unwrap_or_default()
                    .to_owned(),
            },
            "ERROR" => Self::Error(
                serde_json::from_value(object)
                    .map_err(|e| WatchEventError::Shape(format!("ERROR object: {e}")))?,
            ),
            other => return Err(WatchEventError::Shape(format!("unknown type `{other}`"))),
        })
    }
}

impl<T> WatchEvent<T> {
    /// The object of an added, modified or deleted event.
    #[must_use]
    pub const fn object(&self) -> Option<&T> {
        match self {
            Self::Added(object) | Self::Modified(object) | Self::Deleted(object) => Some(object),
            Self::Bookmark { .. } | Self::Error(_) => None,
        }
    }

    /// The event with its object converted.
    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> WatchEvent<U> {
        match self {
            Self::Added(object) => WatchEvent::Added(f(object)),
            Self::Modified(object) => WatchEvent::Modified(f(object)),
            Self::Deleted(object) => WatchEvent::Deleted(f(object)),
            Self::Bookmark { resource_version } => WatchEvent::Bookmark { resource_version },
            Self::Error(status) => WatchEvent::Error(status),
        }
    }
}

/// The resource version an event object carries: its own `metadata.resourceVersion`, or for
/// a one-row Table (a watch with `as=Table`) its row object's, else the Table's.
#[must_use]
pub fn event_resource_version(object: &Object) -> Option<&str> {
    fn nonempty(version: Option<&str>) -> Option<&str> {
        version.filter(|v| !v.is_empty())
    }
    if object.kind() == Some("Table") {
        nonempty(object.str_at("/rows/0/object/metadata/resourceVersion"))
            .or_else(|| nonempty(object.str_at("/metadata/resourceVersion")))
    } else {
        nonempty(object.resource_version())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_events() {
        let added = WatchEvent::from_line(
            br#"{"type":"ADDED","object":{"kind":"Pod","metadata":{"name":"web-0","resourceVersion":"7"}}}"#,
        )
        .unwrap();
        let WatchEvent::Added(pod) = &added else {
            panic!("{added:?}")
        };
        assert_eq!(pod.name(), "web-0");
        assert_eq!(event_resource_version(pod), Some("7"));
        assert_eq!(added.object().map(Object::name), Some("web-0"));

        let bookmark = WatchEvent::from_line(
            br#"{"type":"BOOKMARK","object":{"kind":"Pod","metadata":{"resourceVersion":"12"}}}"#,
        )
        .unwrap();
        assert_eq!(
            bookmark,
            WatchEvent::Bookmark {
                resource_version: "12".into()
            }
        );
        let table_bookmark = WatchEvent::from_line(
            br#"{"type":"BOOKMARK","object":{"kind":"Table","metadata":{"resourceVersion":"13"},"rows":[]}}"#,
        )
        .unwrap();
        assert_eq!(
            table_bookmark,
            WatchEvent::Bookmark {
                resource_version: "13".into()
            }
        );

        let error = WatchEvent::from_line(
            br#"{"type":"ERROR","object":{"kind":"Status","status":"Failure","reason":"Expired","code":410,"message":"too old resource version"}}"#,
        )
        .unwrap();
        let WatchEvent::Error(status) = error else {
            panic!()
        };
        assert_eq!((status.code, status.reason.as_str()), (410, "Expired"));

        assert!(matches!(
            WatchEvent::from_line(b"{\"type\":\"ADDED\"}"),
            Err(WatchEventError::Shape(_))
        ));
        assert!(matches!(
            WatchEvent::from_line(b"{\"type\":\"NOPE\",\"object\":{}}"),
            Err(WatchEventError::Shape(_))
        ));
        assert!(matches!(
            WatchEvent::from_line(b"{oops"),
            Err(WatchEventError::Json(_))
        ));
    }

    #[test]
    fn table_event_version() {
        let table = Object(serde_json::json!({
            "kind": "Table",
            "metadata": {"resourceVersion": "5"},
            "rows": [{"cells": [], "object": {"metadata": {"name": "a", "resourceVersion": "9"}}}]
        }));
        assert_eq!(event_resource_version(&table), Some("9"));
        let map = WatchEvent::Deleted(1).map(|n| n + 1);
        assert_eq!(map, WatchEvent::Deleted(2));
    }
}
