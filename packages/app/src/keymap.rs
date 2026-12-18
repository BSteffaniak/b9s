// Copied from bdag (packages/app/src/keymap.rs); keep in sync until the shared shell is extracted.
//! Every key binding, configurable.
//!
//! Each bindable behavior is an [`Action`] in a [`Scope`], with a short hint
//! label, a description, words the command palette matches, and default
//! keys. They are registered in a [`bcode_keymap`] registry with the user's
//! `[keys]` table from `config.toml`, so dispatch, key hints, the help
//! screen and the palette all read the same resolved bindings; nothing else
//! in b9s names a key.
//!
//! ```toml
//! [keys.resources]
//! x = "describe"      # x describes (and d no longer does)
//! v = ""              # unbind v
//!
//! [keys.global]
//! "ctrl+w m" = "pane-maximize"
//! ```
//!
//! A scope's name is `global`, `navigation`, `resources`, …; an action is
//! its short name (or its full id, `b9s.resources.describe`). A key bound to
//! an action replaces that action's default keys. Sequences (`ctrl+w o`) are
//! keys separated by spaces; a lone uppercase letter means it with shift
//! (`G` is `shift+g`). `b9s config keys` lists everything.
//!
//! Defaults follow k9s where they do not clash with bdag's shell:
//!
//! * `:` is k9s's command bar: the palette jumps to any kind (`:po`,
//!   `:deploy`), `:ctx` lists contexts and `:ns` namespaces. `C` and `N`
//!   open the palette at `ctx ` and `ns `.
//! * `d` describes, `Y` shows YAML (`y` copies, as in bdag), `E` shows the
//!   selected object's events (k9s's `e` is edit, kept for writes).
//! * `0` shows every namespace, as in k9s.
//! * `o` sorts by the next column and `alt+o` reverses the sort (k9s's
//!   `shift+<letter>` sorts would take the letters writes and logs need);
//!   clicking a column header sorts by it.
//! * Several rows, as in bdag: `space` marks a row, `S` extends a range
//!   from the anchor, `O` shows only the marked rows, `esc` clears them.
//! * `w` toggles the wide columns (`kubectl get -o wide`).
//! * `l` shows logs (a pod, a workload's pods merged, or the marked rows)
//!   in the detail pane's Logs tab, which then follows the selection; `s`
//!   opens a shell and `a` attaches, in the detail's Shell tab; `f`
//!   forwards a port (k9s's `shift+f` is the graph's lineage here). `l`
//!   takes the place of Navigation's `l` (right) on the table: the arrow
//!   and `ctrl+w l` still move right. In the graph, `hjkl` move, so logs
//!   come from the palette, the right-click menu or the detail's tab there.
//! * In the logs (the Logs tab focused, or a popped-out logs pane): `f`
//!   follows, `w` cycles wrapping (off, soft, hard; `shift+←`/`shift+→`
//!   scroll cut lines), `v` shows JSON and logfmt lines raw, `enter`
//!   expands a line into its fields, `{`/`}` go to the previous and next
//!   warning or error, `t` shows times, `p` shows the previous container,
//!   `c` picks the container, `s` how far back, `/` queries (`n`/`N` next
//!   and previous, `m` only matching lines), `ctrl+l` clears, `ctrl+s`
//!   saves (`alt+s` to a path), `y` copies, `alt+o` pops them out into
//!   their own pane pinned to what they show (and back).
//! * A running shell takes every key except `ctrl+]` (as in telnet), which
//!   gives the keyboard back to b9s; `alt+[` and `alt+]` switch sessions,
//!   `alt+o` pops the session out into its own pane (and back).
//! * On the port-forwards screen: `x` stops, `R` restarts, `y` copies the
//!   URL, `o` opens it in the browser.
//! * `4` is the overview (the first three tabs keep their keys); on its
//!   problems, `enter` shows the object in its table and `V` in the graph.
//! * Your commands (`[commands.<name>]`) are actions too, in the
//!   `resources` scope unless they say otherwise, bound to their `key`;
//!   `alt+u` shows the last background command's whole output.
//! * Writes (each previews the server's dry run and asks first; see
//!   `actions`), on the marked rows or graph marks when there are any:
//!   `ctrl+d` (or `delete`) deletes and `alt+k` kills (force, grace 0; k9s's
//!   `ctrl+k` opens the assistant here); `e` edits in `$EDITOR`; `alt+s` scales (k9s's `s` is the shell
//!   here, `S` the mark range); `R` restarts a rollout; `i` sets an image;
//!   `alt+l` labels and `alt+a` annotates; `t` runs a `CronJob` now (in the
//!   graph `t` traces, so it comes from the palette or the right-click menu
//!   there); `c` cordons and `u` uncordons a Node, `alt+d` drains it;
//!   `alt+e` evicts a pod; `x` reveals a Secret (k9s's decode). The
//!   resources scope wins over moving around, so `ctrl+d` deletes on a
//!   table instead of moving half a page (`pgdn` still pages; elsewhere
//!   `ctrl+d` still moves half a page). In a confirmation, `alt+p` cycles a
//!   delete's propagation, `alt+g` its grace period, `alt+f` toggles force
//!   (a delete's or a drain's), `alt+e` a drain's emptyDir data, and the
//!   arrows and page keys scroll a long list.
//! * Helm releases (`:helm`): `d` shows the Summary, `alt+h` the
//!   History, `v` the Values (`alt+v` computed), `M` the Manifest, `D` a
//!   Diff between revisions (`alt+m` manifest or values, `alt+b` another
//!   revision); `X` uninstalls and `alt+r` rolls back (both previewed and
//!   confirmed like any write).
//! * Argo CD (`Applications`, `ApplicationSets`, `AppProjects`, scope
//!   `argocd`, on their tables and detail): `shift+i` the Summary,
//!   `shift+m` the Resources tab (`space` marks rows for a sync, `enter`
//!   jumps to the object's row), `alt+h` the History; `alt+y` syncs,
//!   `alt+g` refreshes, `alt+r` rolls back, `alt+t` toggles auto-sync,
//!   `alt+e` self-heal, `alt+p` auto-prune, `alt+q` terminates the running
//!   sync. In a sync's confirmation `alt+r` toggles prune, `alt+d` Argo
//!   CD's dry run, `alt+a` apply only, `alt+f` force and `alt+v` asks for
//!   a revision; a refresh's `alt+h` makes it hard.
//! * Argo Rollouts (scope `rollouts`): `shift+i` the Steps, `shift+k` the
//!   Analysis; `p` promotes, `P` promotes fully, `alt+q` aborts, `alt+y`
//!   retries, `ctrl+z` pauses, `ctrl+r` resumes, `alt+r` undoes; `R`
//!   restarts and `i` sets an image, as on a Deployment. Each scope sits
//!   above Resources only on its kinds, so its keys take those of
//!   kind-specific actions (Helm's, a `CronJob`'s, a pod's) there.
//! * RBAC: `alt+w` who can, `alt+c` what can (a subject), `alt+i` can I
//!   (asks the server); `:rbac` lists every rule. `A` applies a manifest
//!   file or directory (`:apply <path>`).
//! * `ctrl+k` opens the assistant's dock (as in bdag) and focuses it; in the
//!   dock `enter` sends, `esc` stops the answer (or leaves the dock),
//!   `alt+n` starts a new conversation, `alt+h` picks a saved one, `alt+m`
//!   the model, `shift+tab` the reasoning effort, `alt+t` shows reasoning,
//!   `pageup`/`pagedown` scroll. While Bcode asks permission: `y`/`enter`
//!   allows once, `a` always, `n`/`esc` denies, `d` never. Inside text
//!   boxes `ctrl+k` still deletes to the end.
//! * `enter` on a pod lists its containers (a step in history: `esc`, `[`
//!   or `1` go back); on a workload in `:workloads` it jumps to the
//!   object's own kind; elsewhere it opens the detail. `ctrl+z` suspends
//!   and `ctrl+r` resumes a `CronJob`; `U` lists what uses a Secret,
//!   `ConfigMap`, claim, account or class; `s` on a Node is the node shell
//!   (where the context allows it); `alt+x` saves the table as CSV (k9s's
//!   `ctrl+s` saves the filter here) and `ctrl+x` (`:dumps`, `:sd`) lists
//!   what was saved (`enter` views, `o` pages, `x` deletes, `y` copies the
//!   path). `[hotkeys]` add global keys that run a palette command.
//! * `r` refreshes now, and retries after an error. `W` signs in again
//!   (an expired AWS SSO session: "Sign in again?", where `enter` signs in,
//!   `esc` is not now and `alt+a` signs in and says how not to be asked).
//! * `V` switches between the table and the graph. In the graph, as in
//!   bdag: `hjkl` move to the nearest object, `HJKL` pan, `+`/`-` zoom,
//!   `0` fits (in the graph, not every namespace), `.` focuses, `F` fits the
//!   lineage, `t` dims what is outside it, `z` folds an app (`alt+z` a
//!   namespace, `Z` everything), `ctrl+f` finds an object. `ctrl+g` then
//!   `o`, `s`, `r`, `u` shows or hides owns, selects, routes and uses edges,
//!   and `ctrl+g n` the Nodes layer.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use bcode_keymap::{KeymapAction, KeymapError, KeymapRegistry, SequenceMatch};
use bmux_keyboard::{KeyCode, KeyStroke};

/// Where an action applies. Input is resolved against a stack of scopes,
/// most specific first (see `App::scopes`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Scope {
    /// Everywhere outside text fields and dialogs.
    Global,
    /// Moving through lists and panes.
    Navigation,
    /// The resources screen (tables and the graph).
    Resources,
    /// The resource graph's canvas.
    Graph,
    /// The logs pane.
    Logs,
    /// The shell pane (only its release keys while a session runs: every
    /// other key goes to the shell).
    Shell,
    /// A shell session in scroll mode (with the pager's keys).
    ShellScroll,
    /// The port-forwards screen.
    PortForwards,
    /// The overview screen.
    Overview,
    /// Argo CD `Applications`, `ApplicationSets` and `AppProjects` (their
    /// table and detail).
    ArgoCd,
    /// Argo `Rollouts` (their table and detail).
    Rollouts,
    /// Pickers and menus (the palette, layout, appearance).
    Menu,
    /// Menus without a text box (j/k move).
    ListMenu,
    /// Yes/no confirmations.
    Confirm,
    /// Every confirmation (typed ones too): a write's options, scrolling.
    ConfirmOptions,
    /// "Sign in again?" (an expired AWS SSO session).
    SignIn,
    /// Dialogs with several fields (the port-forward dialog).
    Dialog,
    /// Scrollable text (help, descriptions).
    Pager,
    /// The appearance picker.
    Appearance,
    /// Text boxes (filters, the palette, prompts).
    Input,
    /// Filter and search boxes.
    Filter,
    /// The saved filters panel.
    SavedFilters,
    /// The saved filter editor.
    FilterEditor,
    /// The saved files panel (tables and logs saved).
    Files,
    /// The assistant's dock (its composer).
    Assistant,
    /// A Bcode permission prompt in the assistant's dock.
    Permission,
    /// Always active, even in text boxes and dialogs.
    Always,
}

impl Scope {
    /// Every scope, in help order.
    pub const ALL: [Self; 27] = [
        Self::Global,
        Self::Navigation,
        Self::Resources,
        Self::Graph,
        Self::Logs,
        Self::Shell,
        Self::ShellScroll,
        Self::PortForwards,
        Self::Overview,
        Self::ArgoCd,
        Self::Rollouts,
        Self::Menu,
        Self::ListMenu,
        Self::Confirm,
        Self::ConfirmOptions,
        Self::SignIn,
        Self::Dialog,
        Self::Pager,
        Self::Appearance,
        Self::Input,
        Self::Filter,
        Self::SavedFilters,
        Self::FilterEditor,
        Self::Files,
        Self::Assistant,
        Self::Permission,
        Self::Always,
    ];

    /// The scope's name in `[keys.<name>]`.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Navigation => "navigation",
            Self::Resources => "resources",
            Self::Graph => "graph",
            Self::Logs => "logs",
            Self::Shell => "shell",
            Self::ShellScroll => "shell-scroll",
            Self::PortForwards => "port-forwards",
            Self::Overview => "overview",
            Self::ArgoCd => "argocd",
            Self::Rollouts => "rollouts",
            Self::Menu => "menu",
            Self::ListMenu => "list-menu",
            Self::Confirm => "confirm",
            Self::ConfirmOptions => "confirm-options",
            Self::SignIn => "sign-in",
            Self::Dialog => "dialog",
            Self::Pager => "pager",
            Self::Appearance => "appearance",
            Self::Input => "input",
            Self::Filter => "filter",
            Self::SavedFilters => "saved-filters",
            Self::FilterEditor => "filter-editor",
            Self::Files => "files",
            Self::Assistant => "assistant",
            Self::Permission => "permission",
            Self::Always => "always",
        }
    }

    /// Help section title.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Global => "Global",
            Self::Navigation => "Moving around",
            Self::Resources => "Resources",
            Self::Graph => "Graph",
            Self::Logs => "Logs",
            Self::Shell => "Shell (while a session runs, every other key goes to it)",
            Self::ShellScroll => "Shell scroll mode (with the scrollable text keys)",
            Self::PortForwards => "Port forwards",
            Self::Overview => "Overview",
            Self::ArgoCd => "Argo CD (Applications, ApplicationSets, AppProjects)",
            Self::Rollouts => "Argo Rollouts",
            Self::Menu => "Menus and pickers",
            Self::ListMenu => "Menus without a text box",
            Self::Confirm => "Confirmations",
            Self::ConfirmOptions => "Confirmation options (typed confirmations too)",
            Self::SignIn => "Sign in again (an expired AWS SSO session)",
            Self::Dialog => "Dialogs",
            Self::Pager => "Scrollable text",
            Self::Appearance => "Appearance picker",
            Self::Input => "Text boxes",
            Self::Filter => "Filters",
            Self::SavedFilters => "Saved filters",
            Self::FilterEditor => "Saved filter editor",
            Self::Files => "Saved files",
            Self::Assistant => "Assistant",
            Self::Permission => "Assistant permissions",
            Self::Always => "Always",
        }
    }

    /// The registry's scope id.
    fn id(self) -> String {
        format!("b9s.{}", self.name())
    }

    /// The scope named `name` (`resources` or `b9s.resources`).
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        let name = name.strip_prefix("b9s.").unwrap_or(name);
        Self::ALL.into_iter().find(|scope| scope.name() == name)
    }
}

macro_rules! actions {
    ($($variant:ident => $scope:ident, $name:literal, $hint:literal, $description:literal,
        $keywords:literal, $palette:literal, [$($key:literal),*];)*) => {
        /// A bindable behavior: b9s's own, or one of your commands
        /// ([`Action::User`], registered from `[commands]`).
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub enum Action {
            $(
                #[doc = $description]
                $variant,
            )*
            /// One of your commands (`[commands.<name>]`).
            User(UserAction),
            /// One of your hotkeys (`[hotkeys.<name>]`), by index in name
            /// order.
            Hotkey(u16),
        }

        impl Action {
            /// Every built-in action, in help order (your commands are the
            /// keymap's: [`Keymap::user_actions`]).
            pub const ALL: &'static [Self] = &[$(Self::$variant),*];

            /// Where the action applies.
            #[must_use]
            pub const fn scope(self) -> Scope {
                match self { $(Self::$variant => Scope::$scope,)* Self::User(user) => user.scope, Self::Hotkey(_) => Scope::Global }
            }

            /// Short name, unique within its scope (`describe`; `command`
            /// for your commands, whose names the keymap has).
            #[must_use]
            pub const fn name(self) -> &'static str {
                match self { $(Self::$variant => $name,)* Self::User(_) => "command", Self::Hotkey(_) => "hotkey" }
            }

            /// A label for key hints (`describe`).
            #[must_use]
            pub const fn hint(self) -> &'static str {
                match self { $(Self::$variant => $hint,)* Self::User(_) => "command", Self::Hotkey(_) => "hotkey" }
            }

            /// What it does (help and the palette; your commands' own
            /// descriptions are the keymap's: [`Keymap::label`]).
            #[must_use]
            pub const fn label(self) -> &'static str {
                match self {
                    $(Self::$variant => $description,)*
                    Self::User(_) => "Run one of your commands",
                    Self::Hotkey(_) => "Go where one of your hotkeys goes",
                }
            }

            /// Extra words the palette matches.
            #[must_use]
            pub const fn keywords(self) -> &'static str {
                match self { $(Self::$variant => $keywords,)* Self::User(_) | Self::Hotkey(_) => "" }
            }

            /// Whether the palette offers it (commands, not movement or
            /// editing; your commands are offered by name).
            #[must_use]
            pub const fn in_palette(self) -> bool {
                match self { $(Self::$variant => $palette,)* Self::User(_) | Self::Hotkey(_) => false }
            }

            /// Default keys.
            #[must_use]
            pub const fn defaults(self) -> &'static [&'static str] {
                match self { $(Self::$variant => &[$($key),*],)* Self::User(_) | Self::Hotkey(_) => &[] }
            }
        }
    };
}

/// One of your commands as an action: its scope and its index among
/// `[commands]` (in name order).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UserAction {
    /// The scope its key is bound in.
    pub scope: Scope,
    /// Its index among the commands, in name order.
    pub index: u16,
}

/// A user command as the keymap registers it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserEntry {
    /// Its name (`[commands.<name>]`).
    pub name: String,
    /// What it does.
    pub description: String,
    /// The action.
    pub action: Action,
}

actions! {
    // Always
    Interrupt => Always, "quit-now", "quit", "Quit b9s (even while typing)", "exit", false, ["ctrl+c"];

    // Global
    Quit => Global, "quit", "quit", "Quit b9s", "exit close", true, ["q"];
    TabResources => Global, "tab-resources", "resources", "Go to Resources", "tab screen pods deployments tables", true, ["1"];
    TabEvents => Global, "tab-events", "events", "Go to Events", "tab screen warnings", true, ["2"];
    TabPortForwards => Global, "tab-port-forwards", "port-forwards", "Go to Port forwards", "tab screen pf tunnels", true, ["3"];
    TabOverview => Global, "tab-overview", "overview", "Go to Overview: nodes, pods, what is wrong", "tab screen pulse cluster summary dashboard health problems", true, ["4"];
    Palette => Global, "palette", "commands", "Open the command palette", "jump search actions", false, [":", "ctrl+p"];
    Help => Global, "help", "help", "Show every key", "keys shortcuts bindings", true, ["?"];
    Context => Global, "context", "context", "Switch the Kubernetes context", "ctx cluster kubeconfig", true, ["shift+c"];
    Namespace => Global, "namespace", "namespace", "Switch the namespace", "ns scope", true, ["shift+n"];
    Appearance => Global, "appearance", "appearance", "Choose the appearance", "theme colors palette profile contrast", true, ["shift+t"];
    Refresh => Global, "refresh", "refresh", "Refresh now (reconnect after an error)", "reload update retry", true, ["r"];
    HistoryBack => Global, "back", "back", "Go back", "history previous", true, ["[", "ctrl+o"];
    HistoryForward => Global, "forward", "forward", "Go forward", "history next", true, ["]"];
    Copy => Global, "copy", "copy", "Copy the selected name (or the marked rows)", "yank clipboard", true, ["y"];
    ContextMenu => Global, "context-menu", "menu", "What can be done with the selection (right click)", "actions context right click", false, ["shift+f10"];
    NextPane => Global, "next-pane", "focus", "Focus the next pane", "switch panel", true, ["tab"];
    PreviousPane => Global, "previous-pane", "focus back", "Focus the previous pane", "switch panel", true, ["shift+tab"];
    Filter => Global, "filter", "filter", "Filter the list", "search find", true, ["/"];
    PaneMaximize => Global, "pane-maximize", "maximize", "Maximize or restore the focused pane", "zoom fullscreen window panel", true, ["ctrl+w o"];
    PaneMinimize => Global, "pane-minimize", "minimize", "Minimize or restore the focused pane", "collapse window panel", true, ["ctrl+w z"];
    PaneClose => Global, "pane-close", "close", "Close the focused pane", "hide window panel", true, ["ctrl+w c"];
    PaneLayout => Global, "pane-layout", "layout", "Layout: show or hide panes", "reopen closed windows panels", true, ["ctrl+w r"];
    PaneReset => Global, "pane-reset", "reset", "Reset the pane layout", "default sizes windows", true, ["ctrl+w ="];
    PaneWider => Global, "pane-wider", "wider", "Widen the focused pane", "resize grow", true, ["ctrl+w >"];
    PaneNarrower => Global, "pane-narrower", "narrower", "Narrow the focused pane", "resize shrink", true, ["ctrl+w <"];
    PaneTaller => Global, "pane-taller", "taller", "Make the focused pane taller", "resize grow", true, ["ctrl+w +"];
    PaneShorter => Global, "pane-shorter", "shorter", "Make the focused pane shorter", "resize shrink", true, ["ctrl+w -"];
    PaneLeft => Global, "pane-left", "focus left", "Focus the pane to the left", "window move", true, ["ctrl+w h"];
    PaneRight => Global, "pane-right", "focus right", "Focus the pane to the right", "window move", true, ["ctrl+w l"];
    PaneUp => Global, "pane-up", "focus up", "Focus the pane above", "window move", true, ["ctrl+w k"];
    PaneDown => Global, "pane-down", "focus down", "Focus the pane below", "window move", true, ["ctrl+w j"];
    PaneNextTab => Global, "pane-next-tab", "next tab", "Show the next tab of the focused pane's stack (logs, shells)", "window stack tabs", true, ["ctrl+w t"];
    SaveFilter => Global, "save-filter", "save filter", "Save the filter under a label (★)", "favorite bookmark star", true, ["ctrl+s"];
    SavedFilters => Global, "saved-filters", "saved filters", "Apply a saved filter (or save, or delete)", "favorites bookmarks stars", true, ["alt+f"];
    AllNamespaces => Global, "all-namespaces", "all namespaces", "Show every namespace", "ns scope cluster", true, ["0"];
    CommandOutput => Global, "command-output", "command runs", "Command runs: your background commands, how they ended and their output", "plugin user command stdout result output history runs", true, ["alt+u"];
    WhoCan => Global, "who-can", "who can", "Who can: the subjects RBAC lets do something (verb resource [-n ns])", "rbac access permissions authorization kubectl auth who-can", true, ["alt+w"];
    WhatCan => Global, "what-can", "what can", "What can a user, group or `ServiceAccount` do (RBAC)", "rbac access permissions subject rules", true, ["alt+c"];
    CanI => Global, "can-i", "can I", "Can I: ask the server what you may do (kubectl auth can-i)", "rbac access permissions self review authorization", true, ["alt+i"];
    Assistant => Global, "assistant", "ask", "Open or close the assistant (Bcode, with b9s's tools)", "ask chat ai agent bcode llm", true, ["ctrl+k"];
    SavedFiles => Global, "saved-files", "saved files", "Saved files: the tables and logs saved (view, open, delete)", "dumps sd screen dumps csv logs exports", true, ["ctrl+x"];
    SignIn => Global, "sign-in", "sign in", "Sign in again: run the context's sign-in (aws sso login) in a terminal pane, then reconnect", "login sso aws expired session credentials reauthenticate", true, ["shift+w"];
    Apply => Global, "apply", "apply", "Apply a manifest file or directory (server-side apply as b9s)", "kubectl apply manifest yaml create update", true, ["shift+a"];

    // Navigation
    Up => Navigation, "up", "up", "Move up", "", false, ["k", "up"];
    Down => Navigation, "down", "down", "Move down", "", false, ["j", "down"];
    PageUp => Navigation, "page-up", "page up", "Move up a page", "", false, ["pageup"];
    PageDown => Navigation, "page-down", "page down", "Move down a page", "", false, ["pagedown"];
    HalfPageUp => Navigation, "half-page-up", "½ page up", "Move up half a page", "", false, ["ctrl+u"];
    HalfPageDown => Navigation, "half-page-down", "½ page down", "Move down half a page", "", false, ["ctrl+d"];
    Top => Navigation, "top", "top", "Go to the top", "", false, ["g", "home"];
    Bottom => Navigation, "bottom", "bottom", "Go to the bottom", "", false, ["shift+g", "end"];
    Left => Navigation, "left", "left", "Left: the previous pane", "", false, ["h", "left"];
    Right => Navigation, "right", "right", "Right: the next pane", "", false, ["l", "right"];
    Open => Navigation, "open", "open", "Open the selected item (a pod: its containers; others: the detail)", "", false, ["enter"];
    Escape => Navigation, "escape", "back", "Back out: leave a pane, clear the marks, then the filter, then a pod's containers", "", false, ["escape"];

    // Resources
    ToggleGraph => Resources, "graph", "graph", "Switch between the table and the graph", "view map relations owners", true, ["shift+v"];
    Describe => Resources, "describe", "describe", "Describe the resource", "detail info kubectl describe", true, ["d"];
    Yaml => Resources, "yaml", "yaml", "Show the resource's YAML", "manifest spec kubectl get -o yaml", true, ["shift+y"];
    ObjectEvents => Resources, "events", "events", "Show the resource's events", "warnings history kubectl events", true, ["shift+e"];
    SortNext => Resources, "sort", "sort", "Sort by the next column", "order column", true, ["o"];
    SortReverse => Resources, "sort-reverse", "reverse", "Reverse the sort", "order descending ascending", true, ["alt+o"];
    ToggleWide => Resources, "wide", "wide", "Show every column (wide) or the default ones", "columns -o wide", true, ["w"];
    MarkToggle => Resources, "select", "select", "Mark the row, or unmark it", "multi select mark toggle ctrl+click", true, ["space"];
    MarkRange => Resources, "select-range", "range", "Mark the rows from the anchor to here", "range span alt+click multi", true, ["shift+s"];
    ShowMarked => Resources, "show-selection", "only these", "Show only the marked rows (again: every row)", "filter narrow only marked", true, ["shift+o"];
    Logs => Resources, "logs", "logs", "Show the logs (a pod, a workload's pods, or the marked ones)", "tail follow stdout kubectl logs", true, ["l"];
    Shell => Resources, "shell", "shell", "Open a shell in the pod (kubectl exec -it), or on a Node (node shell)", "exec terminal bash sh console node shell nsenter", true, ["s"];
    Attach => Resources, "attach", "attach", "Attach to the pod's main process (kubectl attach -it)", "console tty stdin", true, ["a"];
    PortForward => Resources, "port-forward", "forward", "Forward a local port to the pod, service or workload", "pf tunnel kubectl port-forward", true, ["f"];
    Delete => Resources, "delete", "delete", "Delete the resource (or the marked ones)", "remove rm destroy kubectl delete", true, ["ctrl+d", "delete"];
    Kill => Resources, "kill", "kill", "Force-delete: grace period 0, without waiting for it to stop", "force delete kill now", true, ["alt+k"];
    Edit => Resources, "edit", "edit", "Edit the resource in $EDITOR (kubectl edit)", "change modify vim yaml kubectl edit", true, ["e"];
    Scale => Resources, "scale", "scale", "Scale the workload (replicas)", "replicas size kubectl scale", true, ["alt+s"];
    RolloutRestart => Resources, "restart", "restart", "Restart the workload's pods (kubectl rollout restart; an Argo Rollout too)", "rollout redeploy bounce argo restartAt", true, ["shift+r"];
    SetImage => Resources, "set-image", "set image", "Set a container's image (kubectl set image; on an Argo Rollout, the plugin's)", "image tag version deploy rollout", true, ["i"];
    Label => Resources, "label", "label", "Add or remove labels (key=value, key-)", "labels tag kubectl label", true, ["alt+l"];
    Annotate => Resources, "annotate", "annotate", "Add or remove annotations (key=value, key-)", "annotations note kubectl annotate", true, ["alt+a"];
    SuspendCronJob => Resources, "suspend", "suspend", "Suspend the `CronJob` (no new runs until resumed)", "cronjob pause stop schedule spec.suspend", true, ["ctrl+z"];
    ResumeCronJob => Resources, "resume", "resume", "Resume the suspended `CronJob`", "cronjob unpause start schedule spec.suspend", true, ["ctrl+r"];
    TriggerCronJob => Resources, "trigger", "trigger", "Run the `CronJob` now (kubectl create job --from=cronjob)", "cronjob run job now", true, ["t"];
    Cordon => Resources, "cordon", "cordon", "Cordon the node (unschedulable)", "node unschedulable kubectl cordon", true, ["c"];
    Uncordon => Resources, "uncordon", "uncordon", "Uncordon the node (schedulable again)", "node schedulable kubectl uncordon", true, ["u"];
    Drain => Resources, "drain", "drain", "Drain the node: cordon it and evict its pods", "node evict maintenance kubectl drain", true, ["alt+d"];
    Evict => Resources, "evict", "evict", "Evict the pod (its disruption budgets allowing)", "pod eviction pdb", true, ["alt+e"];
    RevealSecret => Resources, "reveal", "reveal", "Show the Secret's values for 60 s (this Secret only)", "decode secret base64 show unmask", true, ["x"];
    SaveTable => Resources, "save-table", "save table", "Save the table shown (filtered, these columns) as CSV under the state directory", "export csv dump write spreadsheet", true, ["alt+x"];
    UsedBy => Resources, "used-by", "used by", "What uses it: the pods and workloads (a Secret, `ConfigMap`, claim, `ServiceAccount`, `PriorityClass` or `StorageClass`)", "references consumers mounts who uses dependents", true, ["shift+u"];
    HelmHistory => Resources, "helm-history", "history", "Show the Helm release's revisions", "helm history revisions releases", true, ["alt+h"];
    HelmValues => Resources, "helm-values", "values", "Show the Helm release's values", "helm get values config", true, ["v"];
    HelmManifest => Resources, "helm-manifest", "manifest", "Show the Helm release's manifest", "helm get manifest yaml rendered", true, ["shift+m"];
    HelmDiff => Resources, "helm-diff", "diff", "Diff two revisions of the Helm release", "helm diff compare revisions changes", true, ["shift+d"];
    HelmComputedValues => Resources, "helm-computed-values", "computed", "Values: the user's, or every value (computed with the chart's defaults)", "helm get values --all defaults", true, ["alt+v"];
    HelmDiffValues => Resources, "helm-diff-values", "diff values", "Diff: the manifests, or the values", "helm diff values manifest", true, ["alt+m"];
    HelmDiffRevision => Resources, "helm-diff-revision", "compare with", "Diff: choose the revision to compare the latest with", "helm diff revision base", true, ["alt+b"];
    HelmUninstall => Resources, "helm-uninstall", "uninstall", "Uninstall the Helm release (what it manages, then its history)", "helm uninstall delete release remove", true, ["shift+x"];
    HelmRollback => Resources, "helm-rollback", "rollback", "Roll the Helm release back to an earlier revision", "helm rollback revert undo revision", true, ["alt+r"];

    // Graph
    GraphLeft => Graph, "left", "move", "Move to the nearest object to the left", "", false, ["h", "left"];
    GraphRight => Graph, "right", "move", "Move to the nearest object to the right", "", false, ["l", "right"];
    GraphUp => Graph, "up", "move", "Move to the nearest object above", "", false, ["k", "up"];
    GraphDown => Graph, "down", "move", "Move to the nearest object below", "", false, ["j", "down"];
    PanLeft => Graph, "pan-left", "pan", "Pan left", "", false, ["shift+h", "shift+left"];
    PanRight => Graph, "pan-right", "pan", "Pan right", "", false, ["shift+l", "shift+right"];
    PanUp => Graph, "pan-up", "pan", "Pan up", "", false, ["shift+k", "shift+up", "pageup"];
    PanDown => Graph, "pan-down", "pan", "Pan down", "", false, ["shift+j", "shift+down", "pagedown"];
    ZoomIn => Graph, "zoom-in", "zoom in", "Zoom in", "closer", true, ["+", "="];
    ZoomOut => Graph, "zoom-out", "zoom out", "Zoom out", "farther", true, ["-", "_"];
    GraphFit => Graph, "fit", "fit", "Fit the whole graph", "zoom out overview", true, ["0"];
    GraphFocus => Graph, "focus", "focus", "Focus the selection (again for full detail); with none, fit the marked objects or everything", "zoom in center fit", true, ["."];
    GraphLineage => Graph, "fit-lineage", "lineage", "Fit the selection's lineage", "upstream downstream frame", true, ["shift+f"];
    GraphTrace => Graph, "trace", "trace", "Dim everything outside the selection's lineage", "highlight trace", true, ["t"];
    GraphDetails => Graph, "details", "details", "Open the detail pane (unfold a folded app or namespace)", "inspect describe", true, ["enter"];
    GraphFold => Graph, "fold", "fold", "Fold the object's app into one node, or unfold it", "collapse expand app cluster", true, ["z"];
    GraphFoldNamespace => Graph, "fold-namespace", "fold namespace", "Fold the object's namespace into one node, or unfold it", "collapse expand namespace cluster", true, ["alt+z"];
    GraphFoldAll => Graph, "fold-all", "fold all", "Fold every app, or unfold everything", "collapse expand apps overview", true, ["shift+z"];
    FindNode => Graph, "find", "find", "Find an object in the graph and go to it", "search jump fly locate", true, ["ctrl+f"];
    GraphEdgesOwns => Graph, "edges-owns", "owns", "Show or hide owner edges (Deployment → `ReplicaSet` → Pod)", "edge kind ownerReferences links", true, ["ctrl+g o"];
    GraphEdgesSelects => Graph, "edges-selects", "selects", "Show or hide selector edges (Service, PDB, `NetworkPolicy`, HPA)", "edge kind selector links", true, ["ctrl+g s"];
    GraphEdgesRoutes => Graph, "edges-routes", "routes", "Show or hide traffic edges (Ingress, Gateway API routes)", "edge kind ingress traffic links", true, ["ctrl+g r"];
    GraphEdgesUses => Graph, "edges-uses", "uses", "Show or hide uses edges (`ConfigMaps`, Secrets, claims, accounts)", "edge kind volumes mounts links", true, ["ctrl+g u"];
    GraphNodes => Graph, "nodes", "nodes", "Show or hide the Nodes layer (Pods → the Nodes they run on)", "machines kubelet layer runs on", true, ["ctrl+g n"];

    // Logs
    LogsFollow => Logs, "follow", "follow", "Follow new lines (scrolling up pauses)", "autoscroll tail live", true, ["f"];
    LogsWrap => Logs, "wrap", "wrap", "Long lines: cut, wrapped at words, wrapped at the edge (cycles)", "line wrap soft hard truncate", true, ["w"];
    LogsRaw => Logs, "raw", "raw", "Show JSON, logfmt and klog lines as written, or compact", "json logfmt klog structured original", true, ["v"];
    LogsExpand => Logs, "expand", "expand", "Expand the line into its fields (again: fold it)", "fields json pretty details", true, ["enter"];
    LogsNextProblem => Logs, "next-problem", "next error", "The next warning or error", "level error warn jump", true, ["}"];
    LogsPreviousProblem => Logs, "previous-problem", "previous error", "The previous warning or error", "level error warn jump", true, ["{"];
    LogsScrollLeft => Logs, "scroll-left", "scroll left", "Scroll cut lines left", "horizontal sideways", true, ["shift+left", "shift+h"];
    LogsScrollRight => Logs, "scroll-right", "scroll right", "Scroll cut lines right", "horizontal sideways", true, ["shift+right", "shift+l"];
    LogsTimestamps => Logs, "timestamps", "timestamps", "Show or hide each line's time", "time date", true, ["t"];
    LogsPrevious => Logs, "previous", "previous", "The previous container's logs (before its last restart), or the current", "crash restart kubectl logs -p", true, ["p"];
    LogsContainer => Logs, "container", "container", "Choose the container (or every container)", "pick select", true, ["c"];
    LogsSince => Logs, "since", "since", "How far back: the last 100 or 1000 lines, everything, 5 minutes, an hour", "tail range time window", true, ["s"];
    LogsNextMatch => Logs, "next-match", "next", "The next line matching the query", "find search", true, ["n"];
    LogsPreviousMatch => Logs, "previous-match", "previous", "The previous line matching the query", "find search", true, ["shift+n"];
    LogsOnlyMatching => Logs, "only-matching", "only matching", "Show only the lines matching the query (again: every line)", "grep filter", true, ["m"];
    LogsClear => Logs, "clear", "clear", "Clear the lines shown so far", "empty reset", true, ["ctrl+l"];
    LogsSave => Logs, "save", "save", "Save the lines to a file (under the state directory)", "write export dump", true, ["ctrl+s"];
    LogsSaveAs => Logs, "save-as", "save as", "Save the lines to a file you name", "write export path", true, ["alt+s"];
    LogsCopy => Logs, "copy", "copy", "Copy the lines on screen", "yank clipboard", true, ["y"];
    LogsPopOut => Logs, "pop-out", "pop out", "Pop the logs out into their own pane, pinned to what they show (popped out: back into Detail)", "pin detach window pane pop in", true, ["alt+o"];

    // Shell
    ShellRelease => Shell, "release", "release", "Give the keyboard back to b9s (the shell keeps running)", "escape detach unfocus", true, ["ctrl+]"];
    ShellNextSession => Shell, "next-session", "next session", "The next shell session", "tab switch", true, ["alt+]"];
    ShellPreviousSession => Shell, "previous-session", "previous session", "The previous shell session", "tab switch", true, ["alt+["];
    ShellPopOut => Shell, "pop-out", "pop out", "Pop the session out into its own pane (popped out: back into Detail; your commands and the assistant's execs: maximize the pane)", "pin detach window pane pop in maximize", true, ["alt+o"];
    ShellScroll => Shell, "scroll", "scrollback", "Scroll mode: the session's history (scroll, search, copy)", "scrollback history copy mode search", true, ["shift+pageup"];
    ShellReconnect => Shell, "reconnect", "reconnect", "Start the ended session again (your command: run it again)", "restart retry rerun", false, ["enter"];
    ShellClose => Shell, "close", "close", "Close the ended session", "", false, ["escape"];
    // Shell scroll mode (the pager's keys scroll, copy and leave)
    ShellScrollSearch => ShellScroll, "search", "search", "Search the session's scrollback", "find", true, ["/"];
    ShellScrollNext => ShellScroll, "next-match", "next", "The next match (down)", "find search", true, ["n"];
    ShellScrollPrevious => ShellScroll, "previous-match", "previous", "The previous match (up)", "find search", true, ["shift+n"];

    // Port forwards
    ForwardStop => PortForwards, "stop", "stop", "Stop the port-forward", "kill delete end", true, ["x", "delete"];
    ForwardRestart => PortForwards, "restart", "restart", "Start the port-forward again (on a fresh pod)", "reconnect retry", true, ["shift+r"];
    ForwardCopyUrl => PortForwards, "copy-url", "copy URL", "Copy the forward's URL (`http://127.0.0.1:<port>`)", "yank clipboard link", true, ["y"];
    ForwardOpen => PortForwards, "open", "open", "Open the forward's URL in the browser", "browser web http", true, ["o"];

    // Overview
    ProblemOpen => Overview, "open", "show", "Show the problem's object in its table", "jump go table", true, ["enter"];
    ProblemGraph => Overview, "graph", "graph", "Show the problem's object in the graph", "jump go relations map", true, ["shift+v"];

    // Argo CD
    ArgoSummary => ArgoCd, "summary", "summary", "Argo CD: the Summary tab (sources, destination, policy, conditions, the last operation; an `ApplicationSet`'s generators and apps)", "argocd application status overview", true, ["shift+i"];
    ArgoResources => ArgoCd, "resources", "resources", "Argo CD: the Resources tab (what the app manages, with sync and health; enter jumps, space marks for a sync)", "argocd application managed objects tree", true, ["shift+m"];
    ArgoHistory => ArgoCd, "history", "history", "Argo CD: the History tab (deployments, newest first)", "argocd application deployments revisions", true, ["alt+h"];
    ArgoSync => ArgoCd, "sync", "sync", "Argo CD: sync the app (prune, dry run, revision, apply only, force; the marked resources only)", "argocd app sync deploy operation", true, ["alt+y"];
    ArgoRefresh => ArgoCd, "refresh", "refresh", "Argo CD: refresh the app (compare with git again; hard refresh in the confirmation)", "argocd app get --refresh hard reconcile", true, ["alt+g"];
    ArgoRollback => ArgoCd, "rollback", "rollback", "Argo CD: roll the app back to a history entry (auto-sync must be off)", "argocd app rollback revert history", true, ["alt+r"];
    ArgoAutoSync => ArgoCd, "auto-sync", "auto-sync", "Argo CD: turn automated sync on or off", "argocd app set --sync-policy automated none", true, ["alt+t"];
    ArgoSelfHeal => ArgoCd, "self-heal", "self-heal", "Argo CD: turn self-heal on or off", "argocd app set --self-heal", true, ["alt+e"];
    ArgoAutoPrune => ArgoCd, "auto-prune", "auto-prune", "Argo CD: turn automated prune on or off", "argocd app set --auto-prune", true, ["alt+p"];
    ArgoTerminate => ArgoCd, "terminate", "terminate", "Argo CD: terminate the running sync", "argocd app terminate-op stop cancel operation", true, ["alt+q"];

    // Argo Rollouts
    RolloutSteps => Rollouts, "steps", "steps", "Rollouts: the Steps tab (the canary steps, the current one marked; blue-green services)", "argo rollouts canary steps weight pause", true, ["shift+i"];
    RolloutAnalysis => Rollouts, "analysis", "analysis", "Rollouts: the Analysis tab (its `AnalysisRuns` and their metrics)", "argo rollouts analysisrun metrics", true, ["shift+k"];
    RolloutPromote => Rollouts, "promote", "promote", "Rollouts: promote (on to the next step: kubectl argo rollouts promote)", "argo rollouts promote next step continue", true, ["p"];
    RolloutPromoteFull => Rollouts, "promote-full", "promote full", "Rollouts: promote fully (skip the remaining steps and analysis: promote --full)", "argo rollouts promote --full skip", true, ["shift+p"];
    RolloutAbort => Rollouts, "abort", "abort", "Rollouts: abort the update (back to the stable revision)", "argo rollouts abort stop cancel", true, ["alt+q"];
    RolloutRetry => Rollouts, "retry", "retry", "Rollouts: retry an aborted update", "argo rollouts retry again", true, ["alt+y"];
    RolloutPause => Rollouts, "pause", "pause", "Rollouts: pause (spec.paused)", "argo rollouts pause hold", true, ["ctrl+z"];
    RolloutResume => Rollouts, "resume", "resume", "Rollouts: resume a rollout paused by hand (promote's unpause)", "argo rollouts resume unpause continue", true, ["ctrl+r"];
    RolloutUndo => Rollouts, "undo", "undo", "Rollouts: undo (back to the previous revision's template)", "argo rollouts undo rollback revert revision", true, ["alt+r"];

    // Saved files
    SavedFileView => Files, "view", "view", "View the file in b9s", "pager read", false, ["enter"];
    SavedFileOpen => Files, "open", "open", "Open the file in $PAGER (else less)", "pager less editor", false, ["o"];
    SavedFileDelete => Files, "delete", "delete", "Delete the file (asks first)", "remove rm", false, ["x", "delete"];
    SavedFileCopyPath => Files, "copy-path", "copy path", "Copy the file's path", "yank clipboard", false, ["y"];

    // Menus
    MenuUp => Menu, "up", "up", "Previous entry", "", false, ["up", "ctrl+p"];
    MenuDown => Menu, "down", "down", "Next entry", "", false, ["down", "ctrl+n"];
    MenuPageUp => Menu, "page-up", "page up", "Up a page", "", false, ["pageup"];
    MenuPageDown => Menu, "page-down", "page down", "Down a page", "", false, ["pagedown"];
    MenuConfirm => Menu, "confirm", "choose", "Choose the entry", "", false, ["enter"];
    MenuClose => Menu, "close", "close", "Close", "", false, ["escape"];
    MenuEffort => Menu, "effort", "effort", "Next reasoning effort (the assistant's model picker)", "", false, ["tab"];
    MenuDelete => Menu, "delete", "delete", "Delete the entry (an assistant conversation; press twice)", "", false, ["alt+d"];
    ListMenuUp => ListMenu, "up", "up", "Previous entry", "", false, ["k"];
    ListMenuDown => ListMenu, "down", "down", "Next entry", "", false, ["j"];
    ListMenuToggle => ListMenu, "toggle", "toggle", "Toggle the entry", "", false, ["space"];

    // Confirmations
    ConfirmYes => Confirm, "yes", "confirm", "Confirm", "", false, ["y", "enter"];
    ConfirmNo => Confirm, "no", "cancel", "Cancel", "", false, ["n", "escape", "q"];
    ConfirmScrollUp => ConfirmOptions, "up", "scroll", "Scroll the list up", "", false, ["up"];
    ConfirmScrollDown => ConfirmOptions, "down", "scroll", "Scroll the list down", "", false, ["down"];
    ConfirmPageUp => ConfirmOptions, "page-up", "page up", "Scroll the list up a page", "", false, ["pageup"];
    ConfirmPageDown => ConfirmOptions, "page-down", "page down", "Scroll the list down a page", "", false, ["pagedown"];
    ConfirmPropagation => ConfirmOptions, "propagation", "propagation", "A delete's propagation: Background, Foreground, Orphan", "", false, ["alt+p"];
    ConfirmGrace => ConfirmOptions, "grace", "grace", "A delete's grace period: the object's own, 1 s, 10 s, 30 s, 120 s", "", false, ["alt+g"];
    ConfirmForce => ConfirmOptions, "force", "force", "Force: a delete with grace period 0, or a drain of unmanaged pods", "", false, ["alt+f"];
    ConfirmEmptyDir => ConfirmOptions, "empty-dir", "emptyDir", "A drain: evict pods with emptyDir volumes (their data is lost)", "", false, ["alt+e"];
    ConfirmPrune => ConfirmOptions, "prune", "prune", "An Argo CD sync or rollback: prune what git no longer has", "", false, ["alt+r"];
    ConfirmDryRun => ConfirmOptions, "dry-run", "dry run", "An Argo CD sync or rollback: Argo CD's own dry run (nothing applied)", "", false, ["alt+d"];
    ConfirmApplyOnly => ConfirmOptions, "apply-only", "apply only", "An Argo CD sync: apply only, without hooks", "", false, ["alt+a"];
    ConfirmHard => ConfirmOptions, "hard", "hard", "An Argo CD refresh: hard (the manifests generated again)", "", false, ["alt+h"];
    ConfirmRevision => ConfirmOptions, "revision", "revision", "An Argo CD sync: the revision to sync to", "", false, ["alt+v"];
    SignInConfirm => SignIn, "confirm", "sign in", "Sign in now (in a terminal pane)", "", false, ["enter", "y"];
    SignInLater => SignIn, "later", "not now", "Not now (the header's ⚠ sign in badge stays)", "", false, ["escape", "n"];
    SignInAlways => SignIn, "always", "always", "Sign in now, and say how to sign in without asking (when = \"auto\")", "", false, ["alt+a"];
    DialogNextField => Dialog, "next-field", "next field", "The next field", "", false, ["tab"];
    DialogPreviousField => Dialog, "previous-field", "previous field", "The previous field", "", false, ["shift+tab"];

    // Scrollable text
    ScrollUp => Pager, "up", "scroll", "Scroll up", "", false, ["k", "up"];
    ScrollDown => Pager, "down", "scroll", "Scroll down", "", false, ["j", "down"];
    ScrollPageUp => Pager, "page-up", "page up", "Scroll up a page", "", false, ["pageup", "ctrl+u"];
    ScrollPageDown => Pager, "page-down", "page down", "Scroll down a page", "", false, ["pagedown", "ctrl+d", "space"];
    ScrollTop => Pager, "top", "top", "Scroll to the top", "", false, ["g", "home"];
    ScrollBottom => Pager, "bottom", "bottom", "Scroll to the bottom", "", false, ["shift+g", "end"];
    PagerCopy => Pager, "copy", "copy", "Copy the text", "", false, ["y"];
    PagerClose => Pager, "close", "close", "Close", "", false, ["escape", "q"];

    // Appearance picker
    FollowBcode => Appearance, "follow-bcode", "follow Bcode", "Follow Bcode's appearance", "", false, ["f"];
    ContrastNext => Appearance, "next-control", "contrast & color", "The next contrast and color control", "", false, ["tab"];
    ContrastPrevious => Appearance, "previous-control", "previous control", "The previous contrast and color control", "", false, ["shift+tab"];
    ContrastLower => Appearance, "lower", "adjust", "Lower the focused control", "", false, ["left", "h"];
    ContrastRaise => Appearance, "raise", "adjust", "Raise the focused control", "", false, ["right", "l"];
    ContrastReset => Appearance, "reset", "reset", "Reset the focused control", "", false, ["0"];

    // Text boxes
    InputSubmit => Input, "submit", "done", "Submit", "", false, ["enter"];
    InputCancel => Input, "cancel", "clear", "Cancel (a filter clears)", "", false, ["escape"];
    InputLeft => Input, "left", "left", "Cursor left", "", false, ["left"];
    InputRight => Input, "right", "right", "Cursor right", "", false, ["right"];
    InputStart => Input, "start", "start", "Cursor to the start", "", false, ["ctrl+a", "home"];
    InputEnd => Input, "end", "end", "Cursor to the end", "", false, ["ctrl+e", "end"];
    InputBackspace => Input, "delete-back", "delete", "Delete before the cursor", "", false, ["backspace"];
    InputDelete => Input, "delete-forward", "delete", "Delete after the cursor", "", false, ["delete"];
    InputDeleteWord => Input, "delete-word", "delete word", "Delete the word before the cursor", "", false, ["ctrl+w", "alt+backspace"];
    InputDeleteToStart => Input, "delete-to-start", "delete to start", "Delete to the start", "", false, ["ctrl+u"];
    InputDeleteToEnd => Input, "delete-to-end", "delete to end", "Delete to the end", "", false, ["ctrl+k"];
    FilterComplete => Filter, "complete", "complete", "Complete with the highlighted suggestion (or the first)", "", false, ["tab"];
    FilterNextSuggestion => Filter, "next-suggestion", "choose", "Highlight the next suggestion (without any, leave the filter)", "", false, ["down", "ctrl+n"];
    FilterPreviousSuggestion => Filter, "previous-suggestion", "choose", "Highlight the previous suggestion", "", false, ["up", "ctrl+p", "shift+tab"];
    SavedFilterEdit => SavedFilters, "edit", "edit", "Edit the saved filter (label, filter, description)", "", false, ["e"];
    SavedFilterNew => SavedFilters, "new", "new", "A new saved filter (from the current filter)", "", false, ["n"];
    SavedFilterDelete => SavedFilters, "delete", "delete", "Delete the saved filter (press twice)", "", false, ["d"];
    EditorNextField => FilterEditor, "next-field", "next field", "The next field", "", false, ["tab"];
    EditorPreviousField => FilterEditor, "previous-field", "previous field", "The previous field", "", false, ["shift+tab"];
    EditorDelete => FilterEditor, "delete", "delete", "Delete this saved filter", "", false, ["alt+d"];

    // Assistant
    AssistantSend => Assistant, "send", "send", "Send the message", "", false, ["enter"];
    AssistantEscape => Assistant, "escape", "stop / leave", "Stop the answer, or leave the dock", "", false, ["escape"];
    AssistantNew => Assistant, "new", "new", "Start a new conversation", "", false, ["alt+n"];
    AssistantHistory => Assistant, "history", "conversations", "Open or delete a past conversation", "", false, ["alt+h"];
    AssistantModel => Assistant, "model", "model", "Choose the model", "", false, ["alt+m"];
    AssistantThinking => Assistant, "thinking", "thinking", "Show or hide the model's reasoning", "", false, ["alt+t"];
    AssistantEffort => Assistant, "effort", "effort", "Next reasoning effort for the model", "", false, ["shift+tab"];
    AssistantOpen => Assistant, "open", "open", "Open the conversation whose id is typed", "", false, ["alt+o"];
    AssistantWider => Assistant, "wider", "wider", "Widen the dock", "", false, ["alt+left"];
    AssistantNarrower => Assistant, "narrower", "narrower", "Narrow the dock", "", false, ["alt+right"];
    AssistantScrollUp => Assistant, "scroll-up", "scroll", "Scroll the conversation up", "", false, ["pageup"];
    AssistantScrollDown => Assistant, "scroll-down", "scroll", "Scroll the conversation down", "", false, ["pagedown"];
    PermissionAllow => Permission, "allow", "allow", "Allow once", "", false, ["y", "enter"];
    PermissionAlways => Permission, "always", "always", "Always allow", "", false, ["a"];
    PermissionDeny => Permission, "deny", "deny", "Deny once", "", false, ["n", "escape"];
    PermissionNever => Permission, "never", "never", "Never allow", "", false, ["d"];
}

impl Action {
    /// Stable id (`b9s.resources.describe`; a user command's is the
    /// keymap's, `b9s.resources.command.<name>`).
    #[must_use]
    pub fn id(self) -> String {
        format!("{}.{}", self.scope().id(), self.name())
    }

    /// The registry declaration.
    fn definition(self) -> KeymapAction {
        KeymapAction {
            id: self.id(),
            scope: self.scope().id(),
            description: self.label().to_owned(),
            defaults: self.defaults().iter().map(|k| (*k).to_owned()).collect(),
        }
    }

    /// The built-in action with id `id`.
    #[must_use]
    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|a| a.id() == id)
    }
}

/// A user command's id in the registry.
fn user_id(scope: Scope, name: &str) -> String {
    format!("{}.command.{name}", scope.id())
}

/// A hotkey's id in the registry.
fn hotkey_id(name: &str) -> String {
    format!("{}.hotkey.{name}", Scope::Global.id())
}

/// A hotkey as the keymap registers it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HotkeyEntry {
    /// Its name (`[hotkeys.<name>]`).
    pub name: String,
    /// What it runs, as typed after `:` (`po -n shop name:web*`).
    pub command: String,
    /// What it does (its description, else the command).
    pub description: String,
    /// The action.
    pub action: Action,
}

/// What input resolved to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resolved {
    /// An action.
    Action(Action),
    /// The start of a sequence: more keys are needed.
    Pending,
    /// Nothing is bound (text boxes take printable keys).
    Unbound,
}

/// The effective key bindings.
#[derive(Debug, Clone)]
pub struct Keymap {
    registry: KeymapRegistry,
    pending: Vec<KeyStroke>,
    pending_scopes: Vec<Scope>,
    /// Your commands, by index (in name order).
    user: Vec<UserEntry>,
    /// Your hotkeys, by index (in name order).
    hotkeys: Vec<HotkeyEntry>,
}

impl Default for Keymap {
    fn default() -> Self {
        Self::new(&BTreeMap::new()).unwrap_or_else(|_| Self::defaults_only())
    }
}

impl Keymap {
    /// Bindings from b9s's `[keys]` table over the defaults.
    ///
    /// # Errors
    ///
    /// * [`KeymapError`] for an unknown scope or action, a malformed key, or
    ///   conflicting bindings
    pub fn new(config: &BTreeMap<String, BTreeMap<String, String>>) -> Result<Self, KeymapError> {
        Self::with_commands(config, &BTreeMap::new())
    }

    /// Bindings from `[keys]` over the defaults, with each of your
    /// `[commands]` registered as an action in its scope (`resources`
    /// unless it says otherwise). A command's `key` is bound like a `[keys]`
    /// entry: it takes the key from a built-in default in the same scope.
    /// `[keys.<scope>]` can bind a command too (`x = "command.<name>"`).
    ///
    /// # Errors
    ///
    /// * [`KeymapError`] as [`Keymap::new`], and for a command's unknown
    ///   scope or a key `[keys]` already binds in its scope
    pub fn with_commands(
        config: &BTreeMap<String, BTreeMap<String, String>>,
        commands: &BTreeMap<String, b9s_config::UserCommand>,
    ) -> Result<Self, KeymapError> {
        Self::build(config, commands, &BTreeMap::new())
    }

    /// [`Keymap::with_commands`], with each of your `[hotkeys]` registered
    /// as a global action bound to its `key` (it takes the key from a
    /// built-in default in the global scope; `[keys.global]` binding the
    /// same key is an error). Hotkeys without a key or command are left
    /// out (the config's warnings name them).
    ///
    /// # Errors
    ///
    /// * As [`Keymap::with_commands`], and for a hotkey's key `[keys]` or a
    ///   command already binds
    pub fn build(
        config: &BTreeMap<String, BTreeMap<String, String>>,
        commands: &BTreeMap<String, b9s_config::UserCommand>,
        hotkeys: &BTreeMap<String, b9s_config::Hotkey>,
    ) -> Result<Self, KeymapError> {
        let mut user = Vec::new();
        for (index, (name, command)) in commands.iter().enumerate() {
            let scope_name = command.scope.as_deref().unwrap_or("resources");
            let scope = Scope::from_name(scope_name).ok_or_else(|| {
                KeymapError(format!("commands.{name}: no such scope `{scope_name}`"))
            })?;
            let index =
                u16::try_from(index).map_err(|_| KeymapError("too many commands".to_owned()))?;
            let description = if command.description.trim().is_empty() {
                name.clone()
            } else {
                command.description.clone()
            };
            user.push(UserEntry {
                name: name.clone(),
                description,
                action: Action::User(UserAction { scope, index }),
            });
        }
        let mut overrides: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
        for (scope_name, bindings) in config {
            let scope = Scope::from_name(scope_name)
                .ok_or_else(|| KeymapError(format!("[keys.{scope_name}]: no such scope")))?;
            let table = overrides.entry(scope.id()).or_default();
            for (key, action) in bindings {
                let id = if action.is_empty() {
                    String::new()
                } else {
                    let id = if action.starts_with("b9s.") {
                        action.clone()
                    } else {
                        format!("{}.{action}", scope.id())
                    };
                    let builtin = Action::from_id(&id).is_some_and(|a| a.scope() == scope);
                    let mine = user
                        .iter()
                        .any(|u| user_id(u.action.scope(), &u.name) == id);
                    if !builtin && !mine {
                        return Err(KeymapError(format!(
                            "[keys.{scope_name}] {key} = \"{action}\": no such action in {scope_name}"
                        )));
                    }
                    id
                };
                table.insert(spelling(key), id);
            }
        }
        for (entry, command) in user.iter().zip(commands.values()) {
            let Some(key) = command.key.as_deref().filter(|k| !k.trim().is_empty()) else {
                continue;
            };
            let scope = entry.action.scope();
            let table = overrides.entry(scope.id()).or_default();
            let key = spelling(key);
            if table.contains_key(&key) {
                return Err(KeymapError(format!(
                    "commands.{}: {key} is already bound in [keys.{}]",
                    entry.name,
                    scope.name()
                )));
            }
            table.insert(key, user_id(scope, &entry.name));
        }
        let keyed = register_hotkeys(&mut overrides, hotkeys)?;
        let definitions = Action::ALL
            .iter()
            .map(|a| a.definition())
            .chain(user.iter().map(|u| KeymapAction {
                id: user_id(u.action.scope(), &u.name),
                scope: u.action.scope().id(),
                description: u.description.clone(),
                defaults: Vec::new(),
            }))
            .chain(keyed.iter().map(|h| KeymapAction {
                id: hotkey_id(&h.name),
                scope: Scope::Global.id(),
                description: h.description.clone(),
                defaults: Vec::new(),
            }));
        let registry = bcode_keymap::resolve_registry(definitions, overrides)?;
        Ok(Self {
            registry,
            pending: Vec::new(),
            pending_scopes: Vec::new(),
            user,
            hotkeys: keyed,
        })
    }

    /// The defaults alone (when the defaults themselves fail, which a test
    /// rules out).
    fn defaults_only() -> Self {
        let mut registry = KeymapRegistry::default();
        let _ = registry.register_all(Action::ALL.iter().map(|a| a.definition()));
        Self {
            registry,
            pending: Vec::new(),
            pending_scopes: Vec::new(),
            user: Vec::new(),
            hotkeys: Vec::new(),
        }
    }

    /// Your hotkeys, in name order.
    #[must_use]
    pub fn hotkeys(&self) -> &[HotkeyEntry] {
        &self.hotkeys
    }

    /// One of your hotkeys.
    #[must_use]
    pub fn hotkey(&self, action: Action) -> Option<&HotkeyEntry> {
        match action {
            Action::Hotkey(index) => self.hotkeys.get(usize::from(index)),
            _ => None,
        }
    }

    /// Your commands, in name order.
    #[must_use]
    pub fn user_actions(&self) -> &[UserEntry] {
        &self.user
    }

    /// One of your commands.
    #[must_use]
    pub fn user(&self, action: Action) -> Option<&UserEntry> {
        match action {
            Action::User(user) => self.user.get(usize::from(user.index)),
            _ => None,
        }
    }

    /// What an action does (your command's description for yours).
    #[must_use]
    pub fn label(&self, action: Action) -> String {
        if let Some(hotkey) = self.hotkey(action) {
            return hotkey.description.clone();
        }
        self.user(action)
            .map_or_else(|| action.label().to_owned(), |u| u.description.clone())
    }

    /// An action's id in the registry.
    fn id_of(&self, action: Action) -> String {
        if let Some(hotkey) = self.hotkey(action) {
            return hotkey_id(&hotkey.name);
        }
        self.user(action)
            .map_or_else(|| action.id(), |u| user_id(u.action.scope(), &u.name))
    }

    /// The action (built-in or yours) with registry id `id`.
    fn action_for(&self, id: &str) -> Option<Action> {
        Action::from_id(id)
            .or_else(|| {
                self.user
                    .iter()
                    .find(|u| user_id(u.action.scope(), &u.name) == id)
                    .map(|u| u.action)
            })
            .or_else(|| {
                self.hotkeys
                    .iter()
                    .find(|h| hotkey_id(&h.name) == id)
                    .map(|h| h.action)
            })
    }

    /// Resolve a stroke against `scopes` (most specific first), continuing
    /// any pending sequence. A stroke that breaks a sequence is retried alone.
    pub fn feed(&mut self, scopes: &[Scope], stroke: KeyStroke) -> Resolved {
        let stroke = terminal_stroke(stroke);
        if self.pending_scopes.as_slice() != scopes {
            self.pending.clear();
            self.pending_scopes = scopes.to_vec();
        }
        self.pending.push(stroke);
        let mut waiting = false;
        for scope in scopes {
            match self.registry.resolve_sequence(&scope.id(), &self.pending) {
                SequenceMatch::Complete(id) => {
                    let action = self.action_for(id);
                    self.pending.clear();
                    return action.map_or(Resolved::Unbound, Resolved::Action);
                }
                SequenceMatch::Pending => waiting = true,
                SequenceMatch::NoMatch => {}
            }
        }
        if waiting {
            return Resolved::Pending;
        }
        let interrupted = self.pending.len() > 1;
        self.pending.clear();
        if interrupted {
            return self.feed(scopes, stroke);
        }
        Resolved::Unbound
    }

    /// Whether a sequence is waiting for more keys.
    #[must_use]
    pub const fn is_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    /// Abandon a pending sequence.
    pub fn reset(&mut self) {
        self.pending.clear();
    }

    /// The actions that complete the pending sequence, with the rest of
    /// their keys (for the hint bar).
    #[must_use]
    pub fn continuations(&self, scopes: &[Scope]) -> Vec<(String, Action)> {
        let prefix = self.pending.as_slice();
        let mut out = Vec::new();
        for scope in scopes {
            for binding in self.registry.continuations(&scope.id(), prefix) {
                if let Some(action) = self.action_for(&binding.action) {
                    let rest: Vec<&str> =
                        binding.key.split_whitespace().skip(prefix.len()).collect();
                    out.push((display_key(&rest.join(" ")), action));
                }
            }
        }
        out
    }

    /// The keys bound to an action, as written in configuration.
    #[must_use]
    pub fn keys(&self, action: Action) -> Vec<String> {
        self.registry
            .keys_for_action(&action.scope().id(), &self.id_of(action))
            .into_iter()
            .map(str::to_owned)
            .collect()
    }

    /// The first key bound to an action, for display (`None` when unbound).
    #[must_use]
    pub fn key(&self, action: Action) -> Option<String> {
        self.keys(action).first().map(|k| display_key(k))
    }

    /// The action's key, preferring one without modifiers (an arrow over
    /// `ctrl+n`), for hints.
    #[must_use]
    pub fn plain_key(&self, action: Action) -> Option<String> {
        let keys = self.keys(action);
        keys.iter()
            .find(|k| !k.contains('+'))
            .or_else(|| keys.first())
            .map(|k| display_key(k))
    }

    /// Whether configuration claims a stroke in a scope (so it must not be
    /// typed as text).
    #[must_use]
    pub fn is_overridden(&self, scope: Scope, stroke: KeyStroke) -> bool {
        self.registry
            .is_overridden_key(&scope.id(), terminal_stroke(stroke))
    }

    /// A reference of every scope, action and binding (`b9s config keys`).
    #[must_use]
    pub fn reference(&self) -> String {
        let mut out = String::new();
        for scope in Scope::ALL {
            let _ = writeln!(out, "[keys.{}]  # {}", scope.name(), scope.label());
            for action in Action::ALL.iter().filter(|a| a.scope() == scope) {
                let keys = self.keys(*action);
                let keys = if keys.is_empty() {
                    "(unbound)".to_owned()
                } else {
                    keys.join(", ")
                };
                let _ = writeln!(
                    out,
                    "  {:<20} {:<24} {}",
                    action.name(),
                    keys,
                    action.label()
                );
            }
            for user in self.user.iter().filter(|u| u.action.scope() == scope) {
                let keys = self.keys(user.action);
                let keys = if keys.is_empty() {
                    "(unbound)".to_owned()
                } else {
                    keys.join(", ")
                };
                let name = format!("command.{}", user.name);
                let _ = writeln!(out, "  {name:<20} {keys:<24} {}", user.description);
            }
            for hotkey in self.hotkeys.iter().filter(|_| scope == Scope::Global) {
                let keys = self.keys(hotkey.action).join(", ");
                let name = format!("hotkey.{}", hotkey.name);
                let _ = writeln!(
                    out,
                    "  {name:<20} {keys:<24} {} (:{})",
                    hotkey.description, hotkey.command
                );
            }
            out.push('\n');
        }
        out
    }
}

/// Bind each of your hotkeys (with a key and a command) in the global
/// scope's overrides, as a hotkey action.
fn register_hotkeys(
    overrides: &mut BTreeMap<String, BTreeMap<String, String>>,
    hotkeys: &BTreeMap<String, b9s_config::Hotkey>,
) -> Result<Vec<HotkeyEntry>, KeymapError> {
    let mut keyed = Vec::new();
    for (name, hotkey) in hotkeys
        .iter()
        .filter(|(_, h)| !h.key.trim().is_empty() && !h.command.trim().is_empty())
    {
        let index =
            u16::try_from(keyed.len()).map_err(|_| KeymapError("too many hotkeys".to_owned()))?;
        let table = overrides.entry(Scope::Global.id()).or_default();
        let key = spelling(&hotkey.key);
        if table.contains_key(&key) {
            return Err(KeymapError(format!(
                "hotkeys.{name}: {key} is already bound in [keys.global]"
            )));
        }
        table.insert(key, hotkey_id(name));
        keyed.push(HotkeyEntry {
            name: name.clone(),
            command: hotkey.command.trim().to_owned(),
            description: if hotkey.description.trim().is_empty() {
                format!(":{}", hotkey.command.trim())
            } else {
                hotkey.description.clone()
            },
            action: Action::Hotkey(index),
        });
    }
    Ok(keyed)
}

/// A key as configured, with a lone uppercase letter meaning that letter
/// with shift (`G` → `shift+g`), as terminals report it.
fn spelling(key: &str) -> String {
    key.split_whitespace()
        .map(|stroke| {
            let mut chars = stroke.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) if c.is_ascii_uppercase() => {
                    format!("shift+{}", c.to_ascii_lowercase())
                }
                _ => stroke.to_owned(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Terminals report the space bar as `' '`; bindings spell it `space`.
/// Without the kitty keyboard protocol, ctrl+\, ctrl+], ctrl+^ and ctrl+_
/// arrive as the bare control bytes 0x1c–0x1f; bindings spell them with
/// ctrl (`ctrl+]` releases a shell).
pub(crate) const fn terminal_stroke(mut stroke: KeyStroke) -> KeyStroke {
    match stroke.key {
        KeyCode::Char(' ') => stroke.key = KeyCode::Space,
        KeyCode::Char(c @ '\u{1c}'..='\u{1f}') => {
            stroke.key = KeyCode::Char(match c {
                '\u{1c}' => '\\',
                '\u{1d}' => ']',
                '\u{1e}' => '^',
                _ => '_',
            });
            stroke.modifiers.ctrl = true;
        }
        _ => {}
    }
    stroke
}

/// A configured key spelling for display (`shift+a` → `A`, `ctrl+k` → `^K`).
#[must_use]
pub fn display_key(key: &str) -> String {
    key.split_whitespace()
        .map(|stroke| {
            if let Some(letter) = stroke.strip_prefix("shift+")
                && letter.len() == 1
                && letter.chars().all(|c| c.is_ascii_lowercase())
            {
                return letter.to_ascii_uppercase();
            }
            if let Some(rest) = stroke.strip_prefix("ctrl+")
                && rest.len() == 1
            {
                return format!("^{}", rest.to_ascii_uppercase());
            }
            match stroke {
                "escape" => "esc".to_owned(),
                "space" => "space".to_owned(),
                "pageup" => "pgup".to_owned(),
                "pagedown" => "pgdn".to_owned(),
                "up" => "↑".to_owned(),
                "down" => "↓".to_owned(),
                "left" => "←".to_owned(),
                "right" => "→".to_owned(),
                "backspace" => "⌫".to_owned(),
                other => other.to_owned(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stroke(key: &str) -> KeyStroke {
        bmux_keyboard::parse_key_stroke(key).unwrap()
    }

    #[test]
    fn defaults_register_and_ids_round_trip() {
        let keymap = Keymap::new(&BTreeMap::new()).expect("defaults are valid");
        for action in Action::ALL {
            assert_eq!(Action::from_id(&action.id()), Some(*action));
            assert!(
                !keymap.keys(*action).is_empty(),
                "{} has no default key",
                action.id()
            );
        }
        assert_eq!(keymap.key(Action::Describe).as_deref(), Some("d"));
        assert_eq!(keymap.key(Action::ToggleGraph).as_deref(), Some("V"));
        assert_eq!(keymap.key(Action::Yaml).as_deref(), Some("Y"));
        assert_eq!(keymap.key(Action::Palette).as_deref(), Some(":"));
    }

    #[test]
    fn scopes_resolve_most_specific_first_and_sequences_wait() {
        let mut keymap = Keymap::default();
        let list = [Scope::Resources, Scope::Navigation, Scope::Global];
        assert_eq!(
            keymap.feed(&list, stroke("d")),
            Resolved::Action(Action::Describe)
        );
        let pager = [Scope::Always, Scope::Pager];
        assert_eq!(
            keymap.feed(&pager, stroke("y")),
            Resolved::Action(Action::PagerCopy),
            "the pager's y copies its text"
        );
        assert_eq!(keymap.feed(&list, stroke("ctrl+w")), Resolved::Pending);
        assert_eq!(
            keymap.feed(&list, stroke("o")),
            Resolved::Action(Action::PaneMaximize)
        );
        assert_eq!(keymap.feed(&list, stroke("ctrl+w")), Resolved::Pending);
        // An interrupted sequence retries the key alone.
        assert_eq!(
            keymap.feed(&list, stroke("d")),
            Resolved::Action(Action::Describe)
        );
        let menu = [Scope::ListMenu, Scope::Menu];
        assert_eq!(
            keymap.feed(
                &menu,
                KeyStroke {
                    key: KeyCode::Char(' '),
                    modifiers: bmux_keyboard::Modifiers::NONE
                }
            ),
            Resolved::Action(Action::ListMenuToggle)
        );
    }

    #[test]
    fn configuration_rebinds_and_unbinds() {
        let config: BTreeMap<String, BTreeMap<String, String>> = toml::from_str(
            r#"
            [resources]
            x = "describe"
            V = ""
            [global]
            "ctrl+w m" = "b9s.global.pane-maximize"
            "#,
        )
        .unwrap();
        let mut keymap = Keymap::new(&config).unwrap();
        let list = [Scope::Resources, Scope::Navigation, Scope::Global];
        assert_eq!(
            keymap.feed(&list, stroke("x")),
            Resolved::Action(Action::Describe)
        );
        assert_eq!(
            keymap.feed(&list, stroke("d")),
            Resolved::Unbound,
            "replaced"
        );
        assert_eq!(
            keymap.feed(&list, stroke("shift+v")),
            Resolved::Unbound,
            "unbound"
        );
        assert_eq!(keymap.key(Action::Describe).as_deref(), Some("x"));
        let _ = keymap.feed(&list, stroke("ctrl+w"));
        assert_eq!(
            keymap.feed(&list, stroke("m")),
            Resolved::Action(Action::PaneMaximize)
        );
    }

    #[test]
    fn configuration_errors_name_the_problem() {
        let bad = |text: &str| {
            let config: BTreeMap<String, BTreeMap<String, String>> = toml::from_str(text).unwrap();
            Keymap::new(&config).unwrap_err().0
        };
        assert!(bad("[nope]\nx = \"describe\"").contains("no such scope"));
        assert!(bad("[resources]\nx = \"fly\"").contains("no such action"));
        assert!(bad("[global]\nx = \"describe\"").contains("no such action"));
    }

    #[test]
    fn commands_register_as_actions_and_take_keys_from_defaults() {
        let commands: BTreeMap<String, b9s_config::UserCommand> = toml::from_str(
            r#"
            [top]
            key = "x"
            command = ["kubectl", "top", "pod", "{name}"]
            description = "Top the pod"
            [events]
            key = "ctrl+e"
            scope = "global"
            command = ["true"]
            [quiet]
            command = ["true"]
            "#,
        )
        .unwrap();
        let config: BTreeMap<String, BTreeMap<String, String>> =
            toml::from_str("[resources]\n\"alt+q\" = \"command.quiet\"\n").unwrap();
        let mut keymap = Keymap::with_commands(&config, &commands).unwrap();
        let users = keymap.user_actions().to_vec();
        assert_eq!(
            users.iter().map(|u| u.name.as_str()).collect::<Vec<_>>(),
            ["events", "quiet", "top"],
            "name order"
        );
        let top = users[2].action;
        assert_eq!(top.scope(), Scope::Resources);
        assert_eq!(keymap.label(top), "Top the pod");
        assert_eq!(
            keymap.label(users[1].action),
            "quiet",
            "the name without a description"
        );
        let list = [Scope::Resources, Scope::Navigation, Scope::Global];
        assert_eq!(keymap.feed(&list, stroke("x")), Resolved::Action(top));
        assert_eq!(
            keymap.key(Action::RevealSecret),
            None,
            "the command took x from reveal"
        );
        assert_eq!(
            keymap.feed(&list, stroke("ctrl+e")),
            Resolved::Action(users[0].action)
        );
        assert_eq!(users[0].action.scope(), Scope::Global);
        assert_eq!(
            keymap.feed(&list, stroke("alt+q")),
            Resolved::Action(users[1].action),
            "[keys] binds a command by name"
        );
        assert!(keymap.reference().contains("command.top"));
    }

    #[test]
    fn hotkeys_are_global_actions_bound_to_their_keys() {
        let hotkeys: BTreeMap<String, b9s_config::Hotkey> = toml::from_str(
            r#"
            [deploys]
            key = "shift+1"
            command = "deploy"
            [web-pods]
            key = "alt+1"
            command = "po -n shop name:web*"
            description = "The shop's web pods"
            [broken]
            key = ""
            command = "nodes"
            "#,
        )
        .unwrap();
        let mut keymap = Keymap::build(&BTreeMap::new(), &BTreeMap::new(), &hotkeys).unwrap();
        assert_eq!(keymap.hotkeys().len(), 2, "one without a key is left out");
        let deploys = keymap.hotkeys()[0].action;
        assert_eq!(deploys, Action::Hotkey(0));
        assert_eq!(deploys.scope(), Scope::Global);
        assert_eq!(keymap.label(deploys), ":deploy");
        assert_eq!(
            keymap.label(keymap.hotkeys()[1].action),
            "The shop's web pods"
        );
        assert_eq!(keymap.hotkey(deploys).unwrap().command, "deploy");
        let list = [Scope::Resources, Scope::Navigation, Scope::Global];
        assert_eq!(
            keymap.feed(&list, stroke("shift+1")),
            Resolved::Action(deploys)
        );
        assert_eq!(
            keymap.feed(&list, stroke("alt+1")),
            Resolved::Action(Action::Hotkey(1))
        );
        assert!(keymap.reference().contains("hotkey.web-pods"));
        // A key [keys.global] already binds is refused.
        let config: BTreeMap<String, BTreeMap<String, String>> =
            toml::from_str("[global]\n\"shift+1\" = \"help\"\n").unwrap();
        let error = Keymap::build(&config, &BTreeMap::new(), &hotkeys)
            .unwrap_err()
            .0;
        assert!(error.contains("hotkeys.deploys"), "{error}");
    }

    #[test]
    fn command_keys_and_scopes_are_checked() {
        let commands: BTreeMap<String, b9s_config::UserCommand> =
            toml::from_str("[a]\nkey = \"x\"\ncommand = [\"true\"]\n").unwrap();
        let config: BTreeMap<String, BTreeMap<String, String>> =
            toml::from_str("[resources]\nx = \"describe\"\n").unwrap();
        let error = Keymap::with_commands(&config, &commands).unwrap_err().0;
        assert!(error.contains("already bound"), "{error}");
        let commands: BTreeMap<String, b9s_config::UserCommand> =
            toml::from_str("[a]\nscope = \"nowhere\"\ncommand = [\"true\"]\n").unwrap();
        let error = Keymap::with_commands(&BTreeMap::new(), &commands)
            .unwrap_err()
            .0;
        assert!(error.contains("no such scope"), "{error}");
    }

    #[test]
    fn scope_names_take_the_prefix_or_not() {
        assert_eq!(Scope::from_name("resources"), Some(Scope::Resources));
        assert_eq!(Scope::from_name("b9s.list-menu"), Some(Scope::ListMenu));
        assert_eq!(Scope::from_name("assets"), None);
    }

    #[test]
    fn uppercase_letters_in_configuration_mean_shift() {
        assert_eq!(spelling("G"), "shift+g");
        assert_eq!(spelling("ctrl+w G"), "ctrl+w shift+g");
        assert_eq!(spelling("g g"), "g g");
    }

    #[test]
    fn keys_display_compactly() {
        assert_eq!(display_key("shift+g"), "G");
        assert_eq!(display_key("ctrl+w o"), "^W o");
        assert_eq!(display_key("escape"), "esc");
    }
}
