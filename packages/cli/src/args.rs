//! Command-line arguments.
//!
//! Adapted from bdag's `args.rs`. `doctor`, `contexts` and `get` come with
//! the Kubernetes client.

use std::path::PathBuf;

use clap::{Parser, Subcommand};

/// A terminal client for Kubernetes.
///
/// Run without a command to open the full-screen interface.
#[derive(Debug, Parser)]
#[command(name = "b9s", version, about = "A terminal client for Kubernetes", long_about = None)]
pub struct Cli {
    /// The kubeconfig context (else `default_context` from the config, else
    /// the kubeconfig's current context).
    #[arg(long, global = true, env = "B9S_CONTEXT")]
    pub context: Option<String>,
    /// The namespace to open (else the context's).
    #[arg(short, long, global = true)]
    pub namespace: Option<String>,
    /// Refuse every write for this session.
    #[arg(long, global = true)]
    pub read_only: bool,
    /// Apply this config file after the user file and `config.d/`
    /// (repeatable; later files win).
    #[arg(short = 'c', long = "config", value_name = "FILE", global = true)]
    pub config: Vec<PathBuf>,
    /// The command (none opens the TUI).
    #[command(subcommand)]
    pub command: Option<Command>,
}

/// `b9s` commands.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Configuration helpers.
    #[command(subcommand)]
    Config(ConfigCommand),
    /// Print the version.
    Version,
}

/// `b9s config …`.
#[derive(Debug, Subcommand)]
pub enum ConfigCommand {
    /// Print the config file and fragments directory paths.
    Path,
    /// Write a commented starter config if none exists.
    Init,
    /// Print the merged configuration and the files it came from.
    Show,
    /// Print every key binding: scopes, actions, and the keys bound to them
    /// (with your `[keys]` table applied).
    Keys,
}
