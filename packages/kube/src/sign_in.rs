//! Signing in again when an exec credential plugin's sign-in has expired (an AWS SSO
//! session behind `aws eks get-token`).
//!
//! [`classify`] turns a failed plugin run into [`AuthError::SignInRequired`] when signing
//! in may fix it: the AWS CLI said its SSO sign-in expired ([`aws_sign_in_expired`]), or a
//! sign-in command is configured for a plugin b9s cannot read. The error carries the
//! command to run (an argv, run without a shell) and the plugin's `env`, so the sign-in
//! sees the same `AWS_PROFILE` the plugin does.
//!
//! Adapted from bdata (`packages/connection/src/secret.rs`: `aws_sign_in_expired`,
//! `aws_profile_in`, `command_output`; `packages/connection/src/sign_in.rs`: `needs_sign_in`).

use std::fmt;

use crate::{auth::AuthError, kubeconfig::ExecConfig};

/// What to run to sign in again, and why.
#[derive(Clone, PartialEq, Eq)]
pub struct SignInRequired {
    /// What failed (the plugin's message).
    pub message: String,
    /// The sign-in command: the program, then its arguments.
    pub command: Vec<String>,
    /// The AWS profile it signs in, when known.
    pub profile: Option<String>,
    /// The exec plugin's `env`, added to the user's environment for the sign-in.
    pub env: Vec<(String, String)>,
}

impl SignInRequired {
    /// The command as one line, for messages (`aws sso login --profile dev`).
    #[must_use]
    pub fn command_line(&self) -> String {
        command_line(&self.command)
    }
}

// The plugin's env may hold secrets: name the variables only.
impl fmt::Debug for SignInRequired {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SignInRequired")
            .field("message", &self.message)
            .field("command", &self.command)
            .field("profile", &self.profile)
            .field(
                "env",
                &self.env.iter().map(|(name, _)| name).collect::<Vec<_>>(),
            )
            .finish()
    }
}

/// `argv` as one line, quoting arguments with spaces.
#[must_use]
pub fn command_line(argv: &[String]) -> String {
    argv.iter()
        .map(|arg| {
            if arg.is_empty() || arg.contains(char::is_whitespace) {
                format!("'{}'", arg.replace('\'', r"'\''"))
            } else {
                arg.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Whether the AWS CLI failed because its SSO sign-in expired or never happened.
#[must_use]
pub fn aws_sign_in_expired(stderr: &str) -> bool {
    let stderr = stderr.to_lowercase();
    [
        "token has expired",
        "error loading sso token",
        "sso session associated with this profile has expired",
        "the sso session has expired or is invalid",
        "error when retrieving token from sso",
        "aws sso login",
    ]
    .iter()
    .any(|needle| stderr.contains(needle))
}

/// Whether the plugin is the AWS CLI or `aws-iam-authenticator`.
fn plugin_name(exec: &ExecConfig) -> &str {
    let command = exec.command.as_str();
    let base = command.rsplit(['/', '\\']).next().unwrap_or(command);
    base.strip_suffix(".exe").unwrap_or(base)
}

/// The AWS profile the plugin uses: `AWS_PROFILE` in its `env`, else its `--profile`
/// argument, else the process environment's `AWS_PROFILE`.
#[must_use]
pub fn aws_profile(exec: &ExecConfig) -> Option<String> {
    aws_profile_with(exec, std::env::var("AWS_PROFILE").ok())
}

/// [`aws_profile`] with the process environment's `AWS_PROFILE` given.
#[must_use]
pub fn aws_profile_with(exec: &ExecConfig, process: Option<String>) -> Option<String> {
    let from_env = exec
        .env
        .iter()
        .rev()
        .find(|var| var.name == "AWS_PROFILE")
        .map(|var| var.value.clone());
    let mut args = exec.args.iter();
    let mut from_args = None;
    while let Some(arg) = args.next() {
        if arg == "--profile" {
            from_args = args.next().cloned();
        } else if let Some(profile) = arg.strip_prefix("--profile=") {
            from_args = Some(profile.to_owned());
        }
    }
    from_env
        .or(from_args)
        .or(process)
        .filter(|profile| !profile.trim().is_empty())
}

/// The sign-in command for a plugin that failed with `stderr`.
///
/// `configured` when it is set (for the AWS CLI, only when the failure is an expired
/// sign-in), else
/// `aws sso login [--profile <p>]` when the AWS CLI (or `aws-iam-authenticator` with a
/// profile) says its SSO sign-in expired. `None`: signing in would not help.
#[must_use]
pub fn sign_in_command(
    exec: &ExecConfig,
    stderr: &str,
    configured: Option<&[String]>,
    profile: Option<&str>,
) -> Option<Vec<String>> {
    let plugin = plugin_name(exec);
    let aws = plugin == "aws" || (plugin == "aws-iam-authenticator" && profile.is_some());
    let expired = aws && aws_sign_in_expired(stderr);
    if let Some(configured) = configured.filter(|c| !c.is_empty()) {
        // An AWS plugin says why it failed: a network error is no reason to sign in.
        // Another plugin's failure is, when a sign-in is configured for it.
        return (expired || plugin != "aws").then(|| configured.to_vec());
    }
    if !expired {
        return None;
    }
    let mut command = vec!["aws".to_owned(), "sso".to_owned(), "login".to_owned()];
    if let Some(profile) = profile {
        command.extend(["--profile".to_owned(), profile.to_owned()]);
    }
    Some(command)
}

/// The sign-in for `exec` before it fails.
///
/// For an SSO session about to expire, or asked for by hand: `configured`, else `aws sso login [--profile <p>]` for an AWS plugin. `None`
/// for other plugins without a configured command.
#[must_use]
pub fn for_plugin(
    exec: &ExecConfig,
    configured: Option<&[String]>,
    message: &str,
) -> Option<SignInRequired> {
    let profile = aws_profile(exec);
    let plugin = plugin_name(exec);
    let command = match configured.filter(|c| !c.is_empty()) {
        Some(configured) => configured.to_vec(),
        None if plugin == "aws" || (plugin == "aws-iam-authenticator" && profile.is_some()) => {
            let mut command = vec!["aws".to_owned(), "sso".to_owned(), "login".to_owned()];
            if let Some(profile) = &profile {
                command.extend(["--profile".to_owned(), profile.clone()]);
            }
            command
        }
        None => return None,
    };
    Some(SignInRequired {
        message: message.to_owned(),
        command,
        profile,
        env: plugin_env(exec),
    })
}

fn plugin_env(exec: &ExecConfig) -> Vec<(String, String)> {
    exec.env
        .iter()
        .map(|var| (var.name.clone(), var.value.clone()))
        .collect()
}

/// A failed plugin run as [`AuthError::SignInRequired`] when signing in may fix it;
/// anything else is returned as it is.
#[must_use]
pub fn classify(exec: &ExecConfig, error: AuthError, configured: Option<&[String]>) -> AuthError {
    let AuthError::ExecFailed { stderr, .. } = &error else {
        return error;
    };
    let profile = aws_profile(exec);
    let Some(command) = sign_in_command(exec, stderr, configured, profile.as_deref()) else {
        return error;
    };
    let mut message = error.to_string();
    if aws_sign_in_expired(stderr) {
        message.push_str(" (the AWS sign-in has expired)");
    }
    AuthError::SignInRequired(Box::new(SignInRequired {
        message,
        command,
        profile,
        env: plugin_env(exec),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kubeconfig::ExecEnvVar;

    /// What `aws eks get-token` prints when the SSO session has expired (AWS CLI v2).
    const EXPIRED: &str =
        "Error when retrieving token from sso: Token has expired and refresh failed";
    const INVALID: &str = "The SSO session associated with this profile has expired or is otherwise invalid. To refresh this SSO session run aws sso login with the corresponding profile.";
    const NETWORK: &str =
        "Could not connect to the endpoint URL: \"https://eks.us-east-1.amazonaws.com/\"";

    fn aws(env_profile: Option<&str>, args: &[&str]) -> ExecConfig {
        ExecConfig {
            api_version: "client.authentication.k8s.io/v1beta1".into(),
            command: "aws".into(),
            args: [
                "--region",
                "us-east-1",
                "eks",
                "get-token",
                "--cluster-name",
                "web",
            ]
            .iter()
            .chain(args)
            .map(|s| (*s).to_owned())
            .collect(),
            env: env_profile
                .map(|p| ExecEnvVar {
                    name: "AWS_PROFILE".into(),
                    value: p.into(),
                })
                .into_iter()
                .collect(),
            ..ExecConfig::default()
        }
    }

    fn failed(stderr: &str) -> AuthError {
        AuthError::ExecFailed {
            command: "aws".into(),
            status: "exit status: 255".into(),
            stderr: stderr.into(),
        }
    }

    #[test]
    fn recognizes_expired_aws_sign_ins() {
        for stderr in [
            EXPIRED,
            INVALID,
            "Error loading SSO Token: Token for dev does not exist",
            "Error when retrieving token from sso: The SSO session has expired or is invalid",
        ] {
            assert!(aws_sign_in_expired(stderr), "{stderr}");
        }
        assert!(!aws_sign_in_expired(NETWORK));
        assert!(!aws_sign_in_expired("An error occurred (AccessDenied)"));
    }

    #[test]
    fn finds_the_profile() {
        let exec = aws(Some("dev"), &["--profile", "other"]);
        assert_eq!(
            aws_profile_with(&exec, Some("env".into())).as_deref(),
            Some("dev")
        );
        let exec = aws(None, &["--profile", "other"]);
        assert_eq!(
            aws_profile_with(&exec, Some("env".into())).as_deref(),
            Some("other")
        );
        let exec = aws(None, &["--profile=eq"]);
        assert_eq!(aws_profile_with(&exec, None).as_deref(), Some("eq"));
        let exec = aws(None, &[]);
        assert_eq!(
            aws_profile_with(&exec, Some("env".into())).as_deref(),
            Some("env")
        );
        assert_eq!(aws_profile_with(&exec, None), None);
    }

    #[test]
    fn derives_the_command() {
        let exec = aws(Some("dev"), &[]);
        let login = |p: &str| {
            ["aws", "sso", "login", "--profile", p]
                .map(str::to_owned)
                .to_vec()
        };
        assert_eq!(
            sign_in_command(&exec, EXPIRED, None, Some("dev")),
            Some(login("dev"))
        );
        assert_eq!(
            sign_in_command(&exec, EXPIRED, None, None),
            Some(["aws", "sso", "login"].map(str::to_owned).to_vec())
        );
        assert_eq!(sign_in_command(&exec, NETWORK, None, Some("dev")), None);

        // The override, for the AWS CLI only when its sign-in expired.
        let custom = ["aws", "sso", "login", "--sso-session", "shop"].map(str::to_owned);
        assert_eq!(
            sign_in_command(&exec, EXPIRED, Some(&custom), Some("dev")),
            Some(custom.to_vec())
        );
        assert_eq!(
            sign_in_command(&exec, NETWORK, Some(&custom), Some("dev")),
            None
        );

        // Another plugin: any failure, when a sign-in is configured.
        let other = ExecConfig {
            command: "/usr/local/bin/kubelogin".into(),
            ..ExecConfig::default()
        };
        let login = ["kubelogin", "login"].map(str::to_owned);
        assert_eq!(
            sign_in_command(&other, "AADSTS700082: expired", Some(&login), None),
            Some(login.to_vec())
        );
        assert_eq!(sign_in_command(&other, EXPIRED, None, None), None);

        // aws-iam-authenticator, with a profile.
        let authenticator = ExecConfig {
            command: "aws-iam-authenticator".into(),
            ..ExecConfig::default()
        };
        assert_eq!(
            sign_in_command(&authenticator, EXPIRED, None, Some("dev")),
            Some(
                ["aws", "sso", "login", "--profile", "dev"]
                    .map(str::to_owned)
                    .to_vec()
            )
        );
        assert_eq!(sign_in_command(&authenticator, EXPIRED, None, None), None);
    }

    #[test]
    fn classifies_failures() {
        let exec = aws(Some("dev"), &[]);
        let AuthError::SignInRequired(sign_in) = classify(&exec, failed(EXPIRED), None) else {
            panic!("an expired sign-in");
        };
        assert_eq!(sign_in.command_line(), "aws sso login --profile dev");
        assert_eq!(sign_in.profile.as_deref(), Some("dev"));
        assert_eq!(
            sign_in.env,
            vec![("AWS_PROFILE".to_owned(), "dev".to_owned())]
        );
        assert!(
            sign_in.message.contains("Token has expired"),
            "{}",
            sign_in.message
        );
        assert!(matches!(
            classify(&exec, failed(NETWORK), None),
            AuthError::ExecFailed { .. }
        ));
        assert!(matches!(
            classify(&exec, AuthError::Join("lost".into()), None),
            AuthError::Join(_)
        ));
    }

    #[test]
    fn signs_in_before_failing() {
        let exec = aws(Some("dev"), &[]);
        let sign_in = for_plugin(&exec, None, "expires soon").unwrap();
        assert_eq!(sign_in.command_line(), "aws sso login --profile dev");
        let other = ExecConfig {
            command: "kubelogin".into(),
            ..ExecConfig::default()
        };
        assert_eq!(for_plugin(&other, None, ""), None);
        let login = ["kubelogin", "login"].map(str::to_owned);
        assert_eq!(for_plugin(&other, Some(&login), "").unwrap().command, login);
    }

    #[test]
    fn debug_names_env_variables_only() {
        let sign_in = SignInRequired {
            message: "expired".into(),
            command: vec!["login".into()],
            profile: None,
            env: vec![("TOKEN".into(), "hunter2".into())],
        };
        let debug = format!("{sign_in:?}");
        assert!(
            debug.contains("TOKEN") && !debug.contains("hunter2"),
            "{debug}"
        );
    }

    #[test]
    fn quotes_arguments_with_spaces() {
        let argv = ["sh", "-c", "echo hi"].map(str::to_owned);
        assert_eq!(command_line(&argv), "sh -c 'echo hi'");
    }
}
