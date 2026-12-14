//! Signing in again from the command line when the context's exec plugin says its
//! sign-in expired (an AWS SSO session), as `[sign_in] when` says: on a terminal, `ask`
//! asks ("Sign in again with `aws sso login --profile dev`? [Y/n]") and `auto` signs in
//! at once, then the request is tried once more; `never`, or no terminal, reports the
//! error, which names the command (the exit code is unchanged).
//!
//! The command runs on the terminal (inheriting it, so the device code and URL show),
//! as an argv without a shell, with the exec plugin's `env` added.

use std::io::{BufRead as _, IsTerminal as _, Write as _};

use anyhow::{Result, anyhow};
use b9s_config::{Loaded, SignInWhen};
use b9s_kube::aws_sso::SsoExpiry;
use b9s_kube::models::Timestamp;
use b9s_kube::models::time::format_age;
use b9s_kube::{Client, Kubeconfig, SignInRequired};

/// What to do about an expired sign-in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Ask on the terminal first.
    Ask,
    /// Sign in at once.
    Run,
    /// Only report it (the error says how to sign in).
    Report,
}

/// What `when` means with (`tty`) or without a terminal to ask on.
#[must_use]
pub const fn decide(when: SignInWhen, tty: bool) -> Decision {
    match (when, tty) {
        (SignInWhen::Never, _) | (_, false) => Decision::Report,
        (SignInWhen::Ask, true) => Decision::Ask,
        (SignInWhen::Auto, true) => Decision::Run,
    }
}

/// A client for `name` that signs in with the configured command, if one is set.
///
/// # Errors
///
/// * The context cannot be resolved, or its settings are unusable
pub fn client(loaded: &Loaded, config: &Kubeconfig, name: &str) -> Result<Client> {
    let client = Client::from_kubeconfig(config, name)?;
    let settings = loaded.config.sign_in(&loaded.config.context_settings(name));
    client.set_sign_in_command(settings.command);
    Ok(client)
}

/// Run `request`; when it fails because the sign-in expired, sign in again (asking
/// first, as configured) and run it once more.
///
/// # Errors
///
/// * The request fails (again), or signing in fails or is declined
pub async fn retrying<T, F, Fut>(loaded: &Loaded, client: &Client, request: F) -> Result<T>
where
    F: Fn() -> Fut,
    Fut: Future<Output = Result<T, b9s_kube::Error>>,
{
    let error = match request().await {
        Ok(value) => return Ok(value),
        Err(error) => error,
    };
    let Some(sign_in) = error.sign_in().cloned() else {
        return Err(error.into());
    };
    let settings = loaded
        .config
        .sign_in(&loaded.config.context_settings(client.context()));
    let tty = std::io::stdin().is_terminal() && std::io::stderr().is_terminal();
    match decide(settings.when, tty) {
        Decision::Report => return Err(error.into()),
        Decision::Ask if !ask(&sign_in)? => return Err(error.into()),
        Decision::Ask | Decision::Run => {}
    }
    let run = sign_in.clone();
    switchy_async::task::spawn_blocking(move || run_sign_in(&run))
        .await
        .map_err(|e| anyhow!("signing in: {e}"))??;
    client.invalidate_credentials().await;
    Ok(request().await?)
}

/// Ask on stderr, read the answer from stdin (empty is yes).
fn ask(sign_in: &SignInRequired) -> Result<bool> {
    eprintln!("{}", sign_in.message);
    eprint!("Sign in again with `{}`? [Y/n] ", sign_in.command_line());
    std::io::stderr().flush()?;
    let mut answer = String::new();
    std::io::stdin().lock().read_line(&mut answer)?;
    let answer = answer.trim().to_ascii_lowercase();
    Ok(answer.is_empty() || answer == "y" || answer == "yes")
}

/// Run the sign-in on this terminal and wait for it.
fn run_sign_in(sign_in: &SignInRequired) -> Result<()> {
    let Some((program, args)) = sign_in.command.split_first() else {
        return Err(anyhow!("no sign-in command"));
    };
    let status = std::process::Command::new(program)
        .args(args)
        .envs(sign_in.env.iter().map(|(k, v)| (k, v)))
        .status()
        .map_err(|e| anyhow!("running `{}`: {e}", sign_in.command_line()))?;
    if status.success() {
        Ok(())
    } else {
        Err(anyhow!("`{}` {status}", sign_in.command_line()))
    }
}

/// `b9s doctor`: when the AWS SSO sign-in behind the context's exec plugin expires.
pub fn doctor_sso(client: &Client) {
    const DIM: &str = "\x1b[2m";
    const GREEN: &str = "\x1b[32m";
    const RED: &str = "\x1b[31m";
    const RESET: &str = "\x1b[0m";
    let Some(exec) = client.exec_config() else {
        return;
    };
    let Some(files) = b9s_kube::aws_sso::AwsFiles::from_env() else {
        return;
    };
    match b9s_kube::aws_sso::plugin_expiry(exec, &files) {
        Some(sso) => {
            let now = Timestamp::now();
            let mark = if sso.expired_at(now) {
                format!("{RED}!{RESET}")
            } else {
                format!("{GREEN}✓{RESET}")
            };
            eprintln!("  {mark} {:<16} {}", "sso session", sso_line(&sso, now));
        }
        None => eprintln!(
            "  {DIM}-{RESET} {:<16} no AWS SSO sign-in found for this exec plugin",
            "sso session"
        ),
    }
}

/// `b9s doctor`'s line about an SSO sign-in's expiry.
#[must_use]
pub fn sso_line(sso: &SsoExpiry, now: Timestamp) -> String {
    let left = sso.seconds_left(now);
    let when = if left > 0 {
        format!("expires in {}", format_age(left))
    } else {
        format!("expired {} ago", format_age(-left))
    };
    let what = format!("`{}` (profile {})", sso.session.label(), sso.profile);
    if sso.refreshes {
        format!(
            "{what}: renews itself until the SSO session ends (its access token {when}; \
             the session's end is not recorded locally)"
        )
    } else if left > 0 {
        format!("{what}: {when}")
    } else {
        format!("{what}: {when}: sign in again")
    }
}

#[cfg(test)]
mod tests {
    use b9s_kube::aws_sso::SsoSession;

    use super::*;

    #[test]
    fn decides_by_setting_and_terminal() {
        assert_eq!(decide(SignInWhen::Ask, true), Decision::Ask);
        assert_eq!(decide(SignInWhen::Auto, true), Decision::Run);
        assert_eq!(decide(SignInWhen::Never, true), Decision::Report);
        for when in [SignInWhen::Ask, SignInWhen::Auto, SignInWhen::Never] {
            assert_eq!(
                decide(when, false),
                Decision::Report,
                "no terminal: {when:?}"
            );
        }
    }

    #[test]
    fn the_error_names_the_command() {
        let error = b9s_kube::Error::Auth(b9s_kube::auth::AuthError::SignInRequired(Box::new(
            SignInRequired {
                message: "exec plugin `aws` failed (exit status: 255): Token has expired".into(),
                command: ["aws", "sso", "login", "--profile", "shop-dev"]
                    .map(str::to_owned)
                    .to_vec(),
                profile: Some("shop-dev".into()),
                env: Vec::new(),
            },
        )));
        let printed = format!("{:#}", anyhow::Error::from(error));
        assert!(
            printed.contains("sign in again with `aws sso login --profile shop-dev`"),
            "{printed}"
        );
    }

    #[test]
    fn says_when_the_session_expires() {
        let at = |s: &str| Timestamp::parse(s).unwrap();
        let mut sso = SsoExpiry {
            profile: "shop-dev".into(),
            session: SsoSession::Named("shop".into()),
            expires_at: at("2026-01-02T03:04:05Z"),
            refreshes: false,
        };
        let now = at("2026-01-01T23:52:05Z");
        assert_eq!(
            sso_line(&sso, now),
            "`shop` (profile shop-dev): expires in 3h12m"
        );
        assert_eq!(
            sso_line(&sso, at("2026-01-02T08:04:05Z")),
            "`shop` (profile shop-dev): expired 5h ago: sign in again"
        );
        sso.refreshes = true;
        assert!(sso_line(&sso, now).contains("renews itself"));
    }
}
