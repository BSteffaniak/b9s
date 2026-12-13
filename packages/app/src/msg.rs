//! Runtime messages: results of background work and notifications.
//!
//! Adapted from bdag's `msg.rs`. Cluster results join as the client lands.

/// A message delivered to the program.
#[derive(Debug)]
pub enum Msg {
    /// Kick off initial work (the config watcher).
    Start,
    /// The appearance watcher has a new appearance.
    Appearance,
    /// Terminal input failed.
    InputError(std::io::Error),
    /// The config files changed and were loaded again.
    ConfigReloaded(Result<Box<b9s_config::Loaded>, String>),
}
