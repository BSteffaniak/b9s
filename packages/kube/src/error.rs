//! The client's error type.

use std::fmt;

use b9s_kube_models::Status;

use crate::{auth::AuthError, kubeconfig::KubeconfigError, tls::TlsError};

/// A failed API request: the HTTP code and the Kubernetes `Status` the server sent (or one
/// synthesized from the body when it sent something else).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiError {
    /// The HTTP status code.
    pub code: u16,
    /// The request path.
    pub path: String,
    /// The server's Status.
    pub status: Status,
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ", self.code)?;
        if !self.status.reason.is_empty() {
            write!(f, "{} ", self.status.reason)?;
        }
        if self.status.message.is_empty() {
            write!(f, "for {}", self.path)
        } else {
            write!(f, "{}", self.status.message)
        }
    }
}

/// Errors from [`crate::Client`].
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The kubeconfig could not be loaded or the context resolved.
    #[error(transparent)]
    Kubeconfig(#[from] KubeconfigError),
    /// Credentials could not be obtained.
    #[error(transparent)]
    Auth(#[from] AuthError),
    /// TLS could not be configured.
    #[error(transparent)]
    Tls(#[from] TlsError),
    /// The cluster's `server` is not a usable URL.
    #[error("invalid server URL `{0}`")]
    InvalidServer(String),
    /// The proxy is not usable (only `http://` proxies are supported).
    #[error("invalid proxy-url `{0}`")]
    InvalidProxy(String),
    /// Connecting or talking HTTP failed.
    #[error("{path}: {source}")]
    Transport {
        /// The request path.
        path: String,
        /// The cause.
        source: switchy_http::native::Error,
    },
    /// 401: the credentials were rejected (after one refresh, for refreshable ones).
    #[error("unauthorized: {0}")]
    Unauthorized(Box<ApiError>),
    /// 403: RBAC denies the request.
    #[error("forbidden: {0}")]
    Forbidden(Box<ApiError>),
    /// 404.
    #[error("not found: {0}")]
    NotFound(Box<ApiError>),
    /// 409.
    #[error("conflict: {0}")]
    Conflict(Box<ApiError>),
    /// 410: a resource version or continue token expired.
    #[error("gone: {0}")]
    Gone(Box<ApiError>),
    /// Any other error status.
    #[error("api error: {0}")]
    Api(Box<ApiError>),
    /// The response body is not what the endpoint returns.
    #[error("decoding {path}: {message}")]
    Decode {
        /// The request path.
        path: String,
        /// What was wrong.
        message: String,
    },
}

impl Error {
    /// Classify an error response.
    #[must_use]
    pub fn from_status(code: u16, path: &str, body: &[u8]) -> Self {
        let status = Status::from_body(body).unwrap_or_else(|| Status {
            status: "Failure".to_owned(),
            message: String::from_utf8_lossy(body)
                .trim()
                .chars()
                .take(512)
                .collect(),
            reason: String::new(),
            code,
            details: None,
        });
        let api = Box::new(ApiError {
            code,
            path: path.to_owned(),
            status,
        });
        match code {
            401 => Self::Unauthorized(api),
            403 => Self::Forbidden(api),
            404 => Self::NotFound(api),
            409 => Self::Conflict(api),
            410 => Self::Gone(api),
            _ => Self::Api(api),
        }
    }

    /// The API error, for error statuses.
    #[must_use]
    pub const fn api(&self) -> Option<&ApiError> {
        match self {
            Self::Unauthorized(e)
            | Self::Forbidden(e)
            | Self::NotFound(e)
            | Self::Conflict(e)
            | Self::Gone(e)
            | Self::Api(e) => Some(e),
            _ => None,
        }
    }

    /// The HTTP status code, for error statuses.
    #[must_use]
    pub fn status_code(&self) -> Option<u16> {
        self.api().map(|e| e.code)
    }

    /// Whether this is a 404.
    #[must_use]
    pub const fn is_not_found(&self) -> bool {
        matches!(self, Self::NotFound(_))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_statuses() {
        let body = br#"{"kind":"Status","apiVersion":"v1","status":"Failure","message":"pods is forbidden: User \"dev\" cannot list resource \"pods\"","reason":"Forbidden","code":403}"#;
        let err = Error::from_status(403, "/api/v1/pods", body);
        assert!(matches!(err, Error::Forbidden(_)));
        assert_eq!(err.status_code(), Some(403));
        assert_eq!(
            err.to_string(),
            "forbidden: 403 Forbidden pods is forbidden: User \"dev\" cannot list resource \"pods\""
        );
        assert!(Error::from_status(404, "/x", b"").is_not_found());
        assert!(matches!(Error::from_status(410, "/x", b""), Error::Gone(_)));
        assert!(matches!(
            Error::from_status(409, "/x", b""),
            Error::Conflict(_)
        ));
        assert!(matches!(
            Error::from_status(401, "/x", b""),
            Error::Unauthorized(_)
        ));
        let other = Error::from_status(503, "/apis/metrics.k8s.io/v1beta1", b"service unavailable");
        assert_eq!(other.to_string(), "api error: 503 service unavailable");
        assert_eq!(
            Error::from_status(500, "/x", b"").to_string(),
            "api error: 500 for /x"
        );
    }
}
