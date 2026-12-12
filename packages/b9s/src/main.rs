#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

//! The `b9s` executable: `main()` only.

fn main() {
    println!("b9s {}", env!("CARGO_PKG_VERSION"));
}
