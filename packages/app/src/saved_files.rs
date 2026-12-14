//! Saved tables and logs.
//!
//! * Save a table (`alt+x` on Resources): the rows shown (after the
//!   filter, in their order, with the columns shown) as CSV in the state
//!   directory's `dumps/<context>/`. A Secret's values never reach the
//!   file: a `JSONPath` column that reads them gets `<redacted, N bytes>`, as
//!   the assistant sees them.
//! * Saved files (`ctrl+x`, `:dumps`, `:sd`): the tables saved for this
//!   context and the logs saved (`ctrl+s` in the logs), newest first;
//!   `enter` views one in b9s's pager, `o` opens it in `$PAGER` (else
//!   `less`), `x` deletes it (after a yes), `y` copies its path.

use std::path::{Path, PathBuf};

use b9s_kube::models::Timestamp;
use b9s_theme::Tone;
use bmux_tui_components::uniform_list::UniformListState;
use bmux_tui_runtime::{Command, CommandKey, Update};

use crate::actions::AppAction;
use crate::logs::{Choice, ChoicePurpose};
use crate::msg::Msg;
use crate::state::{App, Modal, Screen};

/// Lines the built-in pager shows of a file at most.
const PAGER_LINES: usize = 20_000;

/// A file the panel lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedFile {
    /// Where it is.
    pub path: PathBuf,
    /// A table (CSV), else logs.
    pub table: bool,
    /// Its size in bytes.
    pub size: u64,
    /// When it was written (seconds since the epoch).
    pub modified: i64,
}

/// One CSV field: quoted when it holds a comma, a quote or a line break.
fn csv_field(text: &str) -> String {
    if text.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text.to_owned()
    }
}

/// Rows as CSV (RFC 4180), the header first.
#[must_use]
pub fn csv(header: &[String], rows: &[Vec<String>]) -> String {
    let mut out = String::new();
    for row in std::iter::once(header).chain(rows.iter().map(Vec::as_slice)) {
        let line: Vec<String> = row.iter().map(|c| csv_field(c)).collect();
        out.push_str(&line.join(","));
        out.push_str("\r\n");
    }
    out
}

/// A file name part: letters, digits, `.`, `_` and `-`.
fn clean(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .collect()
}

/// Where a table is saved: `<root>/dumps/<context>/<kind>-<namespace>-<time>.csv`.
#[must_use]
pub fn table_path(
    root: &Path,
    context: &str,
    kind: &str,
    namespace: &str,
    now: Timestamp,
) -> PathBuf {
    let time: String = now
        .to_rfc3339()
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect();
    root.join("dumps").join(clean(context)).join(format!(
        "{}-{}-{time}.csv",
        clean(kind),
        clean(namespace)
    ))
}

/// Files in `dir` with extension `ext`.
fn files_in(dir: &Path, ext: &str, table: bool) -> Vec<SavedFile> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter(|e| e.path().extension().is_some_and(|x| x == ext))
        .filter_map(|e| {
            let meta = e.metadata().ok()?;
            let modified = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .and_then(|d| i64::try_from(d.as_secs()).ok())
                .unwrap_or(0);
            Some(SavedFile {
                path: e.path(),
                table,
                size: meta.len(),
                modified,
            })
        })
        .collect()
}

/// The saved tables of `context` and every saved log, newest first.
#[must_use]
pub fn list(root: &Path, context: &str) -> Vec<SavedFile> {
    let mut out = files_in(&root.join("dumps").join(clean(context)), "csv", true);
    out.extend(files_in(&root.join("logs"), "log", false));
    out.sort_by(|a, b| b.modified.cmp(&a.modified).then(a.path.cmp(&b.path)));
    out
}

impl App {
    /// Where saved tables and logs go: the state directory (or the test's).
    #[must_use]
    pub fn files_root(&self) -> Option<PathBuf> {
        self.files_dir.clone().or_else(b9s_config::state_dir)
    }

    /// Save the table shown as CSV.
    pub fn save_table(&mut self) -> Update<Msg> {
        if self.tab != Screen::Resources || self.graph_active() {
            self.toast(Tone::Info, "Save a table from the Resources table");
            return Update::redraw();
        }
        let Some(table) = self.resources.table.as_ref() else {
            self.toast(Tone::Info, "No table to save yet");
            return Update::redraw();
        };
        let Some(root) = self.files_root() else {
            self.toast(Tone::Error, "No state directory to save to");
            return Update::redraw();
        };
        let columns = self.columns();
        let header: Vec<String> = columns.iter().map(|c| self.column_name(*c)).collect();
        let rows: Vec<Vec<String>> = self
            .resources
            .visible
            .iter()
            .map(|i| {
                let row = &table.rows[*i];
                columns.iter().map(|c| self.cell(*i, row, *c)).collect()
            })
            .collect();
        let path = table_path(
            &root,
            self.context_label(),
            &self.resources.kind,
            self.namespace.as_deref().unwrap_or("all"),
            self.now(),
        );
        let written = path
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::write(&path, csv(&header, &rows)));
        match written {
            Ok(()) => self.toast(
                Tone::Success,
                format!(
                    "Saved {} to {}",
                    crate::ui::plural(rows.len(), "row", "rows"),
                    path.display()
                ),
            ),
            Err(e) => self.toast(Tone::Error, format!("{}: {e}", path.display())),
        }
        Update::redraw()
    }

    /// The saved files panel.
    pub fn open_saved_files(&mut self) -> Update<Msg> {
        let Some(root) = self.files_root() else {
            self.toast(Tone::Error, "No state directory");
            return Update::redraw();
        };
        let files = list(&root, self.context_label());
        let now = self.now().unix_seconds();
        let items = if files.is_empty() {
            let key = |action| {
                self.keymap
                    .key(action)
                    .unwrap_or_else(|| "the palette".to_owned())
            };
            vec![(
                "(nothing saved yet)".to_owned(),
                format!(
                    "save a table with {}, logs with {}",
                    key(crate::keymap::Action::SaveTable),
                    key(crate::keymap::Action::LogsSave)
                ),
            )]
        } else {
            files
                .iter()
                .map(|f| {
                    let name = f
                        .path
                        .file_name()
                        .map_or_default(|n| n.to_string_lossy().into_owned());
                    let age = b9s_kube::models::time::format_age((now - f.modified).max(0));
                    let kind = if f.table { "table" } else { "logs" };
                    (
                        name,
                        format!("{kind} · {} · {age} ago", crate::forwards::bytes(f.size)),
                    )
                })
                .collect()
        };
        let title = format!("Saved files · {}", self.context_label());
        self.modal = Some(Modal::Choice(Choice {
            title,
            items,
            rows: UniformListState::default(),
            purpose: ChoicePurpose::SavedFiles(files.into_iter().map(|f| f.path).collect()),
        }));
        Update::redraw()
    }

    /// The highlighted saved file.
    fn highlighted_file(&self) -> Option<PathBuf> {
        match &self.modal {
            Some(Modal::Choice(Choice {
                purpose: ChoicePurpose::SavedFiles(paths),
                rows,
                ..
            })) => paths.get(rows.selected).cloned(),
            _ => None,
        }
    }

    /// The saved files panel's keys.
    pub(crate) fn saved_file_action(&mut self, action: crate::keymap::Action) -> Update<Msg> {
        use crate::keymap::Action as A;
        let Some(path) = self.highlighted_file() else {
            return Update::none();
        };
        match action {
            A::SavedFileView => self.view_file(&path),
            A::SavedFileOpen => self.page_file(path),
            A::SavedFileCopyPath => {
                match crate::outside::copy(&path.display().to_string()) {
                    Ok(()) => self.toast(Tone::Success, format!("Copied {}", path.display())),
                    Err(e) => self.toast(Tone::Error, format!("Clipboard: {e}")),
                }
                Update::redraw()
            }
            A::SavedFileDelete => {
                self.modal = None;
                self.request_action(AppAction::DeleteFile { path }, None)
            }
            _ => Update::none(),
        }
    }

    /// The file in b9s's pager.
    fn view_file(&mut self, path: &Path) -> Update<Msg> {
        match std::fs::read_to_string(path) {
            Ok(text) => {
                let mut lines: Vec<String> =
                    text.lines().take(PAGER_LINES).map(str::to_owned).collect();
                if text.lines().count() > PAGER_LINES {
                    lines.push(format!(
                        "… (the first {PAGER_LINES} lines; o opens it whole)"
                    ));
                }
                self.modal = Some(Modal::Text {
                    title: path.display().to_string(),
                    lines,
                    scroll: 0,
                });
            }
            Err(e) => self.toast(Tone::Error, format!("{}: {e}", path.display())),
        }
        Update::redraw()
    }

    /// The file in `$PAGER` (else `less`), the terminal lent to it.
    fn page_file(&mut self, path: PathBuf) -> Update<Msg> {
        self.modal = None;
        let terminal = self.terminal.get().cloned();
        let command = std::env::var("PAGER")
            .ok()
            .filter(|p| !p.trim().is_empty())
            .unwrap_or_else(|| "less".to_owned());
        Update::none().with_command(Command::replace(CommandKey::new("pager"), async move {
            let result = crate::writes::run_foreground(terminal, command, path).await;
            Some(Msg::Paged { result })
        }))
    }

    /// The pager closed.
    pub fn on_paged(&mut self, result: Result<(), String>) -> Update<Msg> {
        if let Err(e) = result {
            self.toast(Tone::Error, format!("Pager: {e}"));
        }
        Update::reset()
    }

    /// Delete a saved file (confirmed), and list the rest again.
    pub(crate) fn delete_file(&mut self, path: &Path) -> Update<Msg> {
        match std::fs::remove_file(path) {
            Ok(()) => self.toast(Tone::Success, format!("Deleted {}", path.display())),
            Err(e) => self.toast(Tone::Error, format!("{}: {e}", path.display())),
        }
        self.open_saved_files()
    }
}

#[cfg(test)]
mod tests {
    use bmux_keyboard::KeyCode;

    use super::*;
    use crate::fixtures::live;
    use crate::tests::{app, ch, key};

    #[test]
    fn csv_quotes_what_needs_it() {
        let text = csv(
            &["Name".to_owned(), "Restarts".to_owned()],
            &[
                vec!["web".to_owned(), "7 (2m ago)".to_owned()],
                vec!["a,b".to_owned(), "say \"hi\"".to_owned()],
            ],
        );
        assert_eq!(
            text,
            "Name,Restarts\r\nweb,7 (2m ago)\r\n\"a,b\",\"say \"\"hi\"\"\"\r\n"
        );
    }

    fn saved_app() -> (App, b9s_test_support::TempDir) {
        let dir = b9s_test_support::TempDir::new();
        let mut app = app("staging");
        app.files_dir = Some(dir.path().to_owned());
        (app, dir)
    }

    #[test]
    fn a_table_saves_what_is_shown_and_the_panel_lists_it() {
        let (mut app, dir) = saved_app();
        live(&mut app);
        for c in "/name:web*".chars() {
            let _ = app.on_event(&ch(c));
        }
        let _ = app.on_event(&key(KeyCode::Enter));
        let _ = app.on_event(&crate::tests::alt('x'));
        let saved = list(dir.path(), "staging");
        assert_eq!(saved.len(), 1, "{saved:?}");
        assert!(saved[0].table);
        let path = &saved[0].path;
        assert!(
            path.starts_with(dir.path().join("dumps").join("staging")),
            "{}",
            path.display()
        );
        let text = std::fs::read_to_string(path).unwrap();
        assert_eq!(
            text,
            "Name,Ready,Status,Restarts,Age\r\nweb-7d9f-abcde,1/1,Running,0,3d\r\nweb-7d9f-fghij,0/1,CrashLoopBackOff,7 (2m ago),3d\r\n"
        );
        assert!(
            app.toasts
                .iter()
                .any(|t| t.text.starts_with("Saved 2 rows to"))
        );
        // A saved log beside it.
        std::fs::create_dir_all(dir.path().join("logs")).unwrap();
        std::fs::write(
            dir.path().join("logs").join("staging-shop-web.log"),
            "GET /\n",
        )
        .unwrap();
        let _ = app.on_event(&crate::tests::ctrl('x'));
        let Some(Modal::Choice(choice)) = &app.modal else {
            panic!("the panel");
        };
        assert_eq!(choice.items.len(), 2);
        assert!(
            choice
                .items
                .iter()
                .any(|(_, hint)| hint.starts_with("table"))
        );
        assert!(
            choice
                .items
                .iter()
                .any(|(_, hint)| hint.starts_with("logs"))
        );
        // enter: b9s's pager.
        let row = choice
            .items
            .iter()
            .position(|(name, _)| {
                std::path::Path::new(name)
                    .extension()
                    .is_some_and(|x| x.eq_ignore_ascii_case("log"))
            })
            .unwrap();
        if let Some(Modal::Choice(choice)) = app.modal.as_mut() {
            choice.rows.selected = row;
        }
        let _ = app.on_event(&key(KeyCode::Enter));
        let Some(Modal::Text { lines, .. }) = &app.modal else {
            panic!("the pager");
        };
        assert_eq!(lines, &["GET /"]);
        // x: asks, then deletes.
        let _ = app.on_event(&key(KeyCode::Escape));
        let _ = app.on_event(&crate::tests::ctrl('x'));
        if let Some(Modal::Choice(choice)) = app.modal.as_mut() {
            choice.rows.selected = row;
        }
        let _ = app.on_event(&ch('x'));
        let Some(Modal::Confirm(confirm)) = &app.modal else {
            panic!("a confirmation");
        };
        assert!(confirm.title.starts_with("Delete staging-shop-web.log"));
        let _ = app.on_event(&ch('y'));
        assert_eq!(list(dir.path(), "staging").len(), 1, "the log is gone");
        assert!(matches!(app.modal, Some(Modal::Choice(_))), "listed again");
    }

    #[test]
    fn the_palette_opens_the_panel_as_dumps_and_sd() {
        let (mut app, _dir) = saved_app();
        for query in ["dumps", "sd"] {
            let items = crate::commands::palette_items(&app, query);
            assert!(
                matches!(
                    items.first().map(|i| &i.target),
                    Some(crate::state::PaletteTarget::Command(
                        crate::keymap::Action::SavedFiles
                    ))
                ),
                "{query}: {:?}",
                items.first()
            );
        }
        let _ = app.dispatch_action(crate::keymap::Action::SavedFiles);
        let Some(Modal::Choice(choice)) = &app.modal else {
            panic!("the panel");
        };
        assert_eq!(choice.items[0].1, "save a table with alt+x, logs with ^S");
    }

    #[test]
    fn snapshot_saved_files() {
        let (mut app, dir) = saved_app();
        crate::fixtures::live(&mut app);
        let dumps = dir.path().join("dumps").join("staging");
        std::fs::create_dir_all(&dumps).unwrap();
        std::fs::write(
            dumps.join("pods-shop-20261201T120000Z.csv"),
            "Name\r\nweb\r\n",
        )
        .unwrap();
        std::fs::create_dir_all(dir.path().join("logs")).unwrap();
        std::fs::write(
            dir.path()
                .join("logs")
                .join("staging-shop-pod-web-20261201T120000Z.log"),
            "GET / 200\n",
        )
        .unwrap();
        let _ = app.dispatch_action(crate::keymap::Action::SavedFiles);
        crate::snapshots::check("saved_files", &mut app);
    }
}
