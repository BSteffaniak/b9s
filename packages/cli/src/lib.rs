#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

//! The `b9s` command line.
//!
//! `b9s` with no command opens the TUI; subcommands are scriptable, print
//! decoration to stderr, and keep stdout for their output. Adapted from
//! bdag's CLI.

mod args;
mod commands;
mod crash;
mod kube;
mod sign_in;

use std::process::ExitCode;

use anyhow::{Context as _, Result};
use clap::Parser as _;

pub use args::{ApplyArgs, Cli, Command, ConfigCommand, GetArgs, Output};

/// Parse arguments and run. Returns the process exit code.
pub fn run() -> ExitCode {
    let cli = Cli::parse();
    let tui = cli.command.is_none();
    let runtime = match switchy_async::runtime::Builder::new_multi_thread()
        .thread_name("b9s")
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => {
            eprintln!("error: cannot start the async runtime: {e}");
            return ExitCode::FAILURE;
        }
    };
    if tui {
        // A panic in the TUI would otherwise vanish with the screen.
        crash::install();
    }
    let outcome =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| runtime.block_on(main(cli))));
    drop(runtime);
    let Ok(result) = outcome else {
        // The terminal was restored as the panic unwound: say what happened.
        eprintln!("\x1b[31m{}\x1b[0m", crash::report());
        return ExitCode::from(101);
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("\x1b[31merror:\x1b[0m {e:#}");
            ExitCode::FAILURE
        }
    }
}

async fn main(cli: Cli) -> Result<()> {
    // kubectl's --kubeconfig, --cluster and --user, for everything that
    // reads the kubeconfig (the TUI, the commands, the assistant, your
    // commands' KUBECONFIG).
    b9s_kube::kubeconfig::set_overrides(b9s_kube::kubeconfig::Overrides {
        kubeconfig: cli.kubeconfig.clone(),
        cluster: cli.cluster.clone(),
        user: cli.user.clone(),
    });
    if matches!(cli.command, Some(Command::Version)) {
        println!("b9s {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    let options = b9s_config::LoadOptions::standard(cli.config.clone())?;
    let loaded = b9s_config::load_with(&options).context("loading configuration")?;
    match &cli.command {
        None => tui(&cli, loaded, options).await,
        Some(Command::Config(command)) => commands::config(&loaded, command),
        Some(Command::Contexts { json }) => kube::contexts(&cli, &loaded, *json),
        Some(Command::Doctor) => kube::doctor(&cli, &loaded).await,
        Some(Command::Filters { all, json }) => {
            let context = if *all {
                None
            } else {
                let current = kube::kubeconfig()
                    .ok()
                    .and_then(|config| config.current_context);
                loaded.context_name(cli.context.as_deref(), current.as_deref())
            };
            commands::filters(&loaded, context.as_deref(), *json)
        }
        Some(Command::Get(args)) => {
            kube::check_selector(args.selector.as_deref())?;
            kube::get(&cli, &loaded, args).await
        }
        Some(Command::Apply(args)) => kube::apply(&cli, &loaded, args).await,
        Some(Command::Version) => Ok(()),
    }
}

async fn tui(
    cli: &Cli,
    loaded: b9s_config::Loaded,
    options: b9s_config::LoadOptions,
) -> Result<()> {
    // The TUI still opens without a kubeconfig, and says why it can't connect.
    let mut warnings = loaded.warnings.clone();
    let current = match kube::kubeconfig() {
        Ok(config) => config.current_context,
        Err(e) => {
            warnings.push(format!("{e:#}"));
            None
        }
    };
    let context = loaded.context_name(cli.context.as_deref(), current.as_deref());
    let appearance = Some(b9s_app::appearance::Appearance::load(
        loaded.config.theme.as_deref(),
    ));
    let launch = b9s_app::Launch {
        config: loaded.config,
        context,
        namespace: cli.namespace.clone(),
        read_only: cli.read_only,
        warnings,
        appearance,
        panes: Some(b9s_app::panes::Panes::load()),
        config_source: Some(options),
        bcode: cli.bcode.clone(),
    };
    let app = b9s_app::App::new(launch);
    let result = Box::pin(b9s_app::run(app)).await;
    // Stop the embedded Bcode (if it started) once the TUI is gone.
    b9s_app::shutdown().await;
    result?;
    Ok(())
}
