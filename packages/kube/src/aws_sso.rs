//! When an AWS SSO sign-in expires, read from the AWS CLI's own files, so b9s can warn
//! before an exec plugin (`aws eks get-token`) starts failing.
//!
//! * `~/.aws/config` (`$AWS_CONFIG_FILE`), read with a small INI reader ([`parse_ini`]):
//!   the profile's `sso_session` names an `[sso-session <name>]` section; a legacy
//!   profile holds `sso_start_url` itself.
//! * The token cache, `~/.aws/sso/cache/<sha1 hex>.json`, hashed (as the AWS CLI v2's
//!   `botocore.utils.SSOTokenLoader._generate_cache_key` does) from the sso-session name
//!   when the profile names one, else from the start URL.
//!
//! Only the cache file's `expiresAt` is read, and whether it has a `refreshToken`. The
//! token itself is never deserialized, kept, logged or shown. With a refresh token (every
//! `sso_session` profile), `expiresAt` is the access token's expiry: the AWS CLI renews it
//! until the SSO session ends, and when that is is not written anywhere. Without one
//! (legacy profiles), `expiresAt` is when signing in again is needed.
//!
//! Missing or unreadable files mean "nothing known": every reader returns `None`.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use b9s_kube_models::{Timestamp, sha1};
use serde::Deserialize;

use crate::kubeconfig::ExecConfig;

/// Where the AWS CLI keeps its config and its SSO token cache.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AwsFiles {
    /// `~/.aws/config`, or `$AWS_CONFIG_FILE`.
    pub config: PathBuf,
    /// `~/.aws/sso/cache`.
    pub cache_dir: PathBuf,
}

impl AwsFiles {
    /// The files under `home` (`<home>/.aws/config`, `<home>/.aws/sso/cache`).
    #[must_use]
    pub fn under_home(home: &Path) -> Self {
        Self {
            config: home.join(".aws").join("config"),
            cache_dir: home.join(".aws").join("sso").join("cache"),
        }
    }

    /// The user's files: `$AWS_CONFIG_FILE` (else `~/.aws/config`) and `~/.aws/sso/cache`.
    /// `None` without a home directory.
    #[must_use]
    pub fn from_env() -> Option<Self> {
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .filter(|h| !h.is_empty())?;
        let mut files = Self::under_home(Path::new(&home));
        if let Some(config) = std::env::var_os("AWS_CONFIG_FILE").filter(|c| !c.is_empty()) {
            files.config = PathBuf::from(config);
        }
        Some(files)
    }
}

/// An INI file: sections (`[profile dev]`) to their keys and values. Keys before any
/// section, comments (`#`, `;`) and indented continuation lines (nested values such as
/// `s3 =`'s) are left out; later keys win.
#[must_use]
pub fn parse_ini(text: &str) -> BTreeMap<String, BTreeMap<String, String>> {
    let mut sections: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    let mut current: Option<String> = None;
    for line in text.lines() {
        if line.starts_with([' ', '\t']) {
            continue;
        }
        let line = line.trim();
        if line.is_empty() || line.starts_with(['#', ';']) {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
            sections.entry(name.clone()).or_default();
            current = Some(name);
            continue;
        }
        let (Some(section), Some((key, value))) = (&current, line.split_once('=')) else {
            continue;
        };
        sections
            .entry(section.clone())
            .or_default()
            .insert(key.trim().to_owned(), value.trim().to_owned());
    }
    sections
}

/// What an SSO sign-in is cached under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SsoSession {
    /// An `[sso-session <name>]` the profile names.
    Named(String),
    /// A legacy profile's `sso_start_url`.
    StartUrl(String),
}

impl SsoSession {
    /// The cache file's name without `.json`: the SHA-1 of the session name, or of the
    /// start URL.
    #[must_use]
    pub fn cache_key(&self) -> String {
        sha1::hex(self.label().as_bytes())
    }

    /// The session name, or the start URL.
    #[must_use]
    pub fn label(&self) -> &str {
        match self {
            Self::Named(name) | Self::StartUrl(name) => name,
        }
    }
}

/// The SSO sign-in `profile` uses, from the AWS config's text.
#[must_use]
pub fn profile_session(config: &str, profile: &str) -> Option<SsoSession> {
    let sections = parse_ini(config);
    let named = format!("profile {profile}");
    let section = sections.get(&named).or_else(|| {
        (profile == "default")
            .then(|| sections.get("default"))
            .flatten()
    })?;
    if let Some(session) = section.get("sso_session").filter(|s| !s.is_empty()) {
        return Some(SsoSession::Named(session.clone()));
    }
    section
        .get("sso_start_url")
        .filter(|url| !url.is_empty())
        .map(|url| SsoSession::StartUrl(url.clone()))
}

/// When an SSO sign-in expires.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SsoExpiry {
    /// The profile.
    pub profile: String,
    /// The session it signs in with.
    pub session: SsoSession,
    /// The cached access token's expiry.
    pub expires_at: Timestamp,
    /// The cache holds a refresh token: the AWS CLI renews the access token until the
    /// session ends, so `expires_at` is not when signing in is needed.
    pub refreshes: bool,
}

impl SsoExpiry {
    /// Whether signing in again is needed at `now` (never known for a session that
    /// refreshes itself).
    #[must_use]
    pub const fn expired_at(&self, now: Timestamp) -> bool {
        !self.refreshes && self.expires_at.unix_seconds() <= now.unix_seconds()
    }

    /// Seconds left at `now` (negative once past).
    #[must_use]
    pub const fn seconds_left(&self, now: Timestamp) -> i64 {
        self.expires_at.unix_seconds() - now.unix_seconds()
    }
}

/// The two fields b9s reads of a cached token. Everything else (the token itself) is
/// skipped by the parser, never stored.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CachedToken {
    expires_at: String,
    /// Present or not; its value is ignored.
    #[serde(default)]
    refresh_token: Option<serde::de::IgnoredAny>,
}

/// The expiry in a cache file's text.
fn cached_expiry(text: &str) -> Option<(Timestamp, bool)> {
    let cached: CachedToken = serde_json::from_str(text).ok()?;
    // Older AWS CLIs wrote `2024-01-02T03:04:05UTC`.
    let at = cached.expires_at.trim();
    let at = at
        .strip_suffix("UTC")
        .map_or_else(|| at.to_owned(), |stem| format!("{stem}Z"));
    Some((Timestamp::parse(&at).ok()?, cached.refresh_token.is_some()))
}

/// When `profile`'s SSO sign-in expires, from the files. `None` when the profile signs in
/// some other way, or a file is missing or unreadable.
#[must_use]
pub fn read_expiry(files: &AwsFiles, profile: &str) -> Option<SsoExpiry> {
    let config = std::fs::read_to_string(&files.config).ok()?;
    let session = profile_session(&config, profile)?;
    let path = files
        .cache_dir
        .join(format!("{}.json", session.cache_key()));
    let text = std::fs::read_to_string(path).ok()?;
    let (expires_at, refreshes) = cached_expiry(&text)?;
    Some(SsoExpiry {
        profile: profile.to_owned(),
        session,
        expires_at,
        refreshes,
    })
}

/// The SSO expiry behind an exec plugin that runs the AWS CLI (`aws eks get-token`), for
/// its profile (`default` when it names none). `None` for other plugins.
#[must_use]
pub fn plugin_expiry(exec: &ExecConfig, files: &AwsFiles) -> Option<SsoExpiry> {
    plugin_expiry_with(exec, files, std::env::var("AWS_PROFILE").ok())
}

/// [`plugin_expiry`] with the process environment's `AWS_PROFILE` given.
#[must_use]
pub fn plugin_expiry_with(
    exec: &ExecConfig,
    files: &AwsFiles,
    process_profile: Option<String>,
) -> Option<SsoExpiry> {
    let command = exec.command.rsplit(['/', '\\']).next().unwrap_or_default();
    if !matches!(
        command.strip_suffix(".exe").unwrap_or(command),
        "aws" | "aws-iam-authenticator"
    ) {
        return None;
    }
    let profile = crate::sign_in::aws_profile_with(exec, process_profile)
        .unwrap_or_else(|| "default".to_owned());
    read_expiry(files, &profile)
}

#[cfg(test)]
mod tests {
    use b9s_test_support::TempDir;

    use super::*;
    use crate::kubeconfig::ExecEnvVar;

    const CONFIG: &str = "\
[default]
region = us-east-1

# A profile signing in through an sso-session.
[profile shop-dev]
sso_session = shop
sso_account_id = 111122223333
sso_role_name = Engineer
s3 =
  max_concurrent_requests = 20

[profile legacy]
sso_start_url = https://example.com/start
sso_region = us-east-1

[profile keys]
aws_access_key_id = AKIAEXAMPLE

[sso-session shop]
sso_start_url = https://example.com/start
sso_region = us-east-1
";

    /// A cache file: `hunter2` stands for the token, which must never be read out.
    fn token(expires_at: &str, refresh: bool) -> String {
        let refresh = if refresh {
            r#","refreshToken":"hunter2-refresh""#
        } else {
            ""
        };
        format!(
            r#"{{"startUrl":"https://example.com/start","region":"us-east-1","accessToken":"hunter2","expiresAt":"{expires_at}"{refresh}}}"#
        )
    }

    fn home() -> (TempDir, AwsFiles) {
        let dir = TempDir::new();
        let files = AwsFiles::under_home(dir.path());
        std::fs::create_dir_all(&files.cache_dir).unwrap();
        std::fs::write(&files.config, CONFIG).unwrap();
        (dir, files)
    }

    #[test]
    fn reads_ini() {
        let ini = parse_ini(CONFIG);
        assert_eq!(ini["profile shop-dev"]["sso_session"], "shop");
        assert_eq!(ini["sso-session shop"]["sso_region"], "us-east-1");
        // Nested values are left out.
        assert!(!ini["profile shop-dev"].contains_key("max_concurrent_requests"));
        assert_eq!(ini["default"]["region"], "us-east-1");
    }

    #[test]
    fn maps_profiles_to_sessions() {
        assert_eq!(
            profile_session(CONFIG, "shop-dev"),
            Some(SsoSession::Named("shop".into()))
        );
        assert_eq!(
            profile_session(CONFIG, "legacy"),
            Some(SsoSession::StartUrl("https://example.com/start".into()))
        );
        assert_eq!(profile_session(CONFIG, "keys"), None);
        assert_eq!(profile_session(CONFIG, "missing"), None);
        assert_eq!(profile_session(CONFIG, "default"), None);
        // The AWS CLI's cache key: SHA-1 of the session name (or the start URL).
        assert_eq!(
            SsoSession::Named("shop".into()).cache_key(),
            sha1::hex(b"shop")
        );
        assert_eq!(
            SsoSession::StartUrl("https://example.com/start".into()).cache_key(),
            sha1::hex(b"https://example.com/start")
        );
    }

    #[test]
    fn reads_only_the_expiry() {
        let (_dir, files) = home();
        assert_eq!(read_expiry(&files, "shop-dev"), None, "no cache file yet");
        let named = files.cache_dir.join(format!("{}.json", sha1::hex(b"shop")));
        std::fs::write(&named, token("2026-01-02T03:04:05Z", true)).unwrap();
        let expiry = read_expiry(&files, "shop-dev").unwrap();
        assert_eq!(
            expiry.expires_at,
            Timestamp::parse("2026-01-02T03:04:05Z").unwrap()
        );
        assert!(expiry.refreshes);
        assert!(!expiry.expired_at(Timestamp::parse("2027-01-01T00:00:00Z").unwrap()));
        assert!(!format!("{expiry:?}").contains("hunter2"));

        let legacy = files
            .cache_dir
            .join(format!("{}.json", sha1::hex(b"https://example.com/start")));
        std::fs::write(&legacy, token("2026-01-02T03:04:05UTC", false)).unwrap();
        let expiry = read_expiry(&files, "legacy").unwrap();
        assert!(!expiry.refreshes);
        let now = Timestamp::parse("2026-01-02T02:04:05Z").unwrap();
        assert_eq!(expiry.seconds_left(now), 3600);
        assert!(!expiry.expired_at(now));
        assert!(expiry.expired_at(Timestamp::parse("2026-01-02T03:04:05Z").unwrap()));

        // Unreadable caches are nothing known.
        std::fs::write(&legacy, "not json").unwrap();
        assert_eq!(read_expiry(&files, "legacy"), None);
        assert_eq!(
            read_expiry(&AwsFiles::under_home(&files.cache_dir), "legacy"),
            None
        );
    }

    #[test]
    fn follows_the_plugins_profile() {
        let (_dir, files) = home();
        let named = files.cache_dir.join(format!("{}.json", sha1::hex(b"shop")));
        std::fs::write(&named, token("2026-01-02T03:04:05Z", true)).unwrap();
        let exec = ExecConfig {
            command: "aws".into(),
            args: vec!["eks".into(), "get-token".into()],
            env: vec![ExecEnvVar {
                name: "AWS_PROFILE".into(),
                value: "shop-dev".into(),
            }],
            ..ExecConfig::default()
        };
        let expiry = plugin_expiry_with(&exec, &files, None).unwrap();
        assert_eq!(expiry.profile, "shop-dev");
        assert_eq!(expiry.session, SsoSession::Named("shop".into()));
        let other = ExecConfig {
            command: "kubelogin".into(),
            ..exec
        };
        assert_eq!(plugin_expiry_with(&other, &files, None), None);
    }
}
