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
mod kubeconfig;

use std::process::ExitCode;

use anyhow::{Context as _, Result};
use clap::Parser as _;

pub use args::{Cli, Command, ConfigCommand};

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
    if matches!(cli.command, Some(Command::Version)) {
        println!("b9s {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    let options = b9s_config::LoadOptions::standard(cli.config.clone())?;
    let loaded = b9s_config::load_with(&options).context("loading configuration")?;
    match &cli.command {
        None => tui(&cli, loaded, options).await,
        Some(Command::Config(command)) => commands::config(&loaded, command),
        Some(Command::Version) => Ok(()),
    }
}

async fn tui(
    cli: &Cli,
    loaded: b9s_config::Loaded,
    options: b9s_config::LoadOptions,
) -> Result<()> {
    // TODO(b9s_kube): the context list and current context from the client.
    let current = kubeconfig::current_context();
    let context = loaded.context_name(cli.context.as_deref(), current.as_deref());
    let appearance = Some(b9s_app::appearance::Appearance::load(
        loaded.config.theme.as_deref(),
    ));
    let launch = b9s_app::Launch {
        config: loaded.config,
        context,
        namespace: cli.namespace.clone(),
        read_only: cli.read_only,
        warnings: loaded.warnings,
        appearance,
        panes: Some(b9s_app::panes::Panes::load()),
        config_source: Some(options),
    };
    let app = b9s_app::App::new(launch);
    Box::pin(b9s_app::run(app)).await?;
    Ok(())
}
