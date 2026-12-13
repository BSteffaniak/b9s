#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

//! `b9s`: a terminal client for Kubernetes. `main()` only.

fn main() -> std::process::ExitCode {
    b9s_cli::run()
}
