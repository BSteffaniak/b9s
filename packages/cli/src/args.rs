//! Command-line arguments.
//!
//! Adapted from bdag's `args.rs`.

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
    /// The kubeconfig file to read (in place of `$KUBECONFIG` and
    /// `~/.kube/config`), as kubectl's `--kubeconfig`.
    #[arg(long, value_name = "PATH", global = true)]
    pub kubeconfig: Option<PathBuf>,
    /// The kubeconfig cluster to talk to, in place of the context's.
    #[arg(long, value_name = "NAME", global = true)]
    pub cluster: Option<String>,
    /// The kubeconfig user to sign in as, in place of the context's.
    #[arg(long, value_name = "NAME", global = true)]
    pub user: Option<String>,
    /// Refuse every write for this session.
    #[arg(long, global = true)]
    pub read_only: bool,
    /// Apply this config file after the user file and `config.d/`
    /// (repeatable; later files win).
    #[arg(short = 'c', long = "config", value_name = "FILE", global = true)]
    pub config: Vec<PathBuf>,
    /// An installed Bcode for the assistant (over `BCODE_BIN` and
    /// `[assistant] bcode`).
    #[arg(long, value_name = "PATH", global = true)]
    pub bcode: Option<String>,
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
    /// List the kubeconfig's contexts (the one b9s opens is marked `*`).
    Contexts {
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Check each step of reaching the cluster: kubeconfig, sign-in,
    /// version, discovery; and which Bcode the assistant would use.
    Doctor,
    /// List saved filters (declared in configuration and saved in the TUI)
    /// for the context; `@label` uses one in another filter.
    Filters {
        /// Every context's, not only the current one's.
        #[arg(long)]
        all: bool,
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// List or show resources, like `kubectl get`.
    Get(GetArgs),
    /// Apply manifests (a file, or a directory's `.yaml`, `.yml` and
    /// `.json` files) by server-side apply as `b9s`, after a dry run that
    /// shows what each object would become. Kustomize is not built.
    Apply(ApplyArgs),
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
    /// Print the merged configuration and the layers it came from.
    Show {
        /// Print where each value was set (file, `$B9S_CONFIG_TOML`, or a
        /// profile) instead of the configuration.
        #[arg(long)]
        origins: bool,
    },
    /// Print every key binding: scopes, actions, and the keys bound to them
    /// (with your `[keys]` table applied).
    Keys,
}

/// `b9s get …`.
#[derive(Debug, clap::Args)]
pub struct GetArgs {
    /// The resource type: plural, singular, kind, short name, `plural.group`
    /// or an alias from `[aliases]`.
    pub resource: String,
    /// One object's name (else list them).
    pub name: Option<String>,
    /// Across every namespace.
    #[arg(short = 'A', long)]
    pub all_namespaces: bool,
    /// Only objects matching this label selector (`app=web,tier!=db`).
    #[arg(short = 'l', long = "selector")]
    pub selector: Option<String>,
    /// Only objects matching this field selector (`status.phase=Running`).
    #[arg(long)]
    pub field_selector: Option<String>,
    /// How to print.
    #[arg(short, long, value_enum, default_value_t = Output::Table)]
    pub output: Output,
}

/// `b9s apply …`.
#[derive(Debug, clap::Args)]
pub struct ApplyArgs {
    /// A manifest file or a directory of them.
    pub path: PathBuf,
    /// Only the server's dry run: show what would change, change nothing.
    #[arg(long)]
    pub dry_run: bool,
    /// Take fields other field managers own (server-side apply's `force`).
    #[arg(long)]
    pub force_conflicts: bool,
    /// The context's name, required to write to a protected context.
    #[arg(long, value_name = "CONTEXT")]
    pub confirm_context: Option<String>,
}

/// `-o` formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Output {
    /// The server's columns.
    Table,
    /// Every column the server offers.
    Wide,
    /// JSON.
    Json,
    /// YAML.
    Yaml,
    /// `kind/name` per object.
    Name,
}
