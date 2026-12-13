//! Background work as runtime commands and subscriptions.
//!
//! Adapted from bdag's `tasks.rs`. The UI never awaits I/O directly: each
//! request is a [`bmux_tui_runtime::Command`] (keyed `replace` commands
//! cancel stale work) or a [`Subscription`] whose future reports back with a
//! [`Msg`]. Everything runs on switchy's executor (bmux's runtime), never
//! Tokio. This module has the config watcher; connecting is in
//! [`crate::cluster`], the lists' feeds in [`crate::source`], and the
//! detail's fetches in `browse`.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use bmux_tui_runtime::{Subscription, SubscriptionKey};

use crate::msg::Msg;

/// How often the config files are checked for changes.
const CONFIG_POLL: Duration = Duration::from_secs(2);

/// The config watcher's subscription key.
pub const CONFIG_WATCH: &str = "config-watch";

/// Watch the config files `options` names; when any changes (or appears,
/// or goes), load them again and send [`Msg::ConfigReloaded`].
pub fn watch_config(options: b9s_config::LoadOptions) -> Subscription<Msg> {
    Subscription::new(
        SubscriptionKey::new(CONFIG_WATCH),
        move |sender| async move {
            let mut last = config_fingerprint(&options);
            loop {
                switchy_async::time::sleep(CONFIG_POLL).await;
                let polled = options.clone();
                let Ok(now) =
                    switchy_async::task::spawn_blocking(move || config_fingerprint(&polled)).await
                else {
                    return;
                };
                if now == last {
                    continue;
                }
                last = now;
                let loading = options.clone();
                let result = switchy_async::task::spawn_blocking(move || {
                    b9s_config::load_with(&loading)
                        .map(Box::new)
                        .map_err(|e| e.to_string())
                })
                .await
                .unwrap_or_else(|e| Err(e.to_string()));
                if sender.send(Msg::ConfigReloaded(result)).await.is_err() {
                    return;
                }
            }
        },
    )
}

/// Lay out a large graph off the UI thread (its key says which layout it
/// is, so a stale one is dropped when it arrives).
pub fn graph_layout(
    graph: std::sync::Arc<b9s_graph::ResourceGraph>,
    members: std::collections::BTreeSet<b9s_graph::NodeIndex>,
    folded: std::collections::BTreeSet<b9s_graph::Cluster>,
    options: b9s_graph::LayoutOptions,
) -> bmux_tui_runtime::Command<Msg> {
    bmux_tui_runtime::Command::replace(
        bmux_tui_runtime::CommandKey::new("graph-layout"),
        async move {
            switchy_async::task::spawn_blocking(move || {
                let layout = b9s_graph::layout(&graph, &members, &folded, &options);
                Msg::GraphLayout {
                    graph,
                    layout: std::sync::Arc::new(layout),
                }
            })
            .await
            .ok()
        },
    )
}

/// Modification times of every config file (and fragment) that exists.
fn config_fingerprint(options: &b9s_config::LoadOptions) -> Vec<(PathBuf, Option<SystemTime>)> {
    let stamp = |path: &Path| {
        (
            path.to_owned(),
            std::fs::metadata(path).and_then(|m| m.modified()).ok(),
        )
    };
    let mut out: Vec<_> = options
        .user
        .iter()
        .chain(options.filters.iter())
        .chain(options.project.iter())
        .chain(options.explicit.iter())
        .map(|p| stamp(p))
        .collect();
    if let Some(dir) = &options.fragments {
        let mut fragments: Vec<_> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| stamp(&entry.path()))
            .collect();
        fragments.sort();
        out.extend(fragments);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprints_change_when_a_file_appears() {
        let dir = b9s_test_support::TempDir::new();
        let user = dir.path().join("config.toml");
        let options = b9s_config::LoadOptions {
            user: Some(user.clone()),
            ..b9s_config::LoadOptions::default()
        };
        let before = config_fingerprint(&options);
        std::fs::write(&user, "theme = \"vault\"\n").unwrap();
        assert_ne!(config_fingerprint(&options), before);
    }
}
