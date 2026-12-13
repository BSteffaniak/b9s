//! The kubeconfig's `current-context`, read with a line scan until the
//! Kubernetes client (`b9s_kube`) is wired in.
//
// TODO(b9s_kube): replace with the client's kubeconfig loading (merged
// `$KUBECONFIG` lists, kubectl's rules).

use std::path::PathBuf;

/// The first kubeconfig file: `$KUBECONFIG`'s first entry, else
/// `~/.kube/config`.
fn kubeconfig_path() -> Option<PathBuf> {
    let separator = if cfg!(windows) { ';' } else { ':' };
    if let Some(list) = std::env::var_os("KUBECONFIG").filter(|v| !v.is_empty()) {
        let list = list.to_string_lossy().into_owned();
        if let Some(first) = list.split(separator).find(|p| !p.is_empty()) {
            return Some(PathBuf::from(first));
        }
    }
    b9s_config::home_dir().map(|home| home.join(".kube").join("config"))
}

/// The current context named in the first kubeconfig file, if any.
pub fn current_context() -> Option<String> {
    let text = std::fs::read_to_string(kubeconfig_path()?).ok()?;
    scan(&text)
}

/// `current-context:` at the top level of a kubeconfig's text.
fn scan(text: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let value = line.strip_prefix("current-context:")?;
        let value = value.split(" #").next().unwrap_or_default().trim();
        let value = value
            .strip_prefix('"')
            .and_then(|v| v.strip_suffix('"'))
            .or_else(|| value.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')))
            .unwrap_or(value);
        (!value.is_empty()).then(|| value.to_owned())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scans_the_top_level_current_context() {
        let text = "apiVersion: v1\nkind: Config\ncontexts:\n- name: dev\ncurrent-context: \"staging\" # used\n";
        assert_eq!(scan(text).as_deref(), Some("staging"));
        assert_eq!(scan("current-context: dev\n").as_deref(), Some("dev"));
        assert_eq!(scan("current-context: ''\n"), None);
        assert_eq!(scan("  current-context: nested\n"), None);
        assert_eq!(scan("kind: Config\n"), None);
    }

    #[test]
    fn reads_the_file() {
        let dir = b9s_test_support::TempDir::new();
        let path = dir.path().join("config");
        std::fs::write(&path, "current-context: shop\n").unwrap();
        assert_eq!(
            scan(&std::fs::read_to_string(&path).unwrap()).as_deref(),
            Some("shop")
        );
    }
}
