//! The API server's `/version`.

use serde::{Deserialize, Serialize};

/// What `GET /version` returns.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ServerVersion {
    /// Major version (`1`).
    pub major: String,
    /// Minor version (`30+` on some providers).
    pub minor: String,
    /// The full version (`v1.30.4-eks-a737599`).
    pub git_version: String,
    /// The commit.
    pub git_commit: String,
    /// When it was built.
    pub build_date: String,
    /// The Go version.
    pub go_version: String,
    /// `linux/amd64`.
    pub platform: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_version() {
        let v: ServerVersion = serde_json::from_str(
            r#"{"major":"1","minor":"30+","gitVersion":"v1.30.4-eks-a737599","platform":"linux/amd64","extra":1}"#,
        )
        .unwrap();
        assert_eq!(v.minor, "30+");
        assert_eq!(v.git_version, "v1.30.4-eks-a737599");
    }
}
