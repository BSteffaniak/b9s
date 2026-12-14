# AGENTS.md

Required workflow and conventions for coding agents in this repo.

## User Overrides

These are default conventions. A direct, explicit user instruction may change
or waive them within the scope the user authorizes.

## Toolchain (REQUIRED)

`flake.lock` owns the Rust version. Run commands inside `nix develop` (or the
direnv shell). Flakes only see git-tracked files: `git add` new files before
building.

## Upstream Crates (REQUIRED)

b9s builds on [bmux](https://github.com/BSteffaniak/bmux) (`bmux_*`),
[bcode](https://github.com/BSteffaniak/bcode) (`bcode_*`),
[MoosicBox](https://github.com/MoosicBox/MoosicBox) (`switchy_*`) and,
through bcode, [sshenv](https://github.com/BSteffaniak/sshenv). Root
`[workspace.dependencies]` references them as git dependencies on each
repository's `master` branch; `Cargo.lock` pins the verified revision.

- `[patch.crates-io]` redirects the crates.io versions the upstreams use among
  themselves to the same git sources, so each crate resolves once (patches do
  not propagate to dependents). When an upstream starts using another of its
  siblings, the build fails with "no matching package named ..." or the crate
  appears twice in `Cargo.lock` (once from git, once from crates.io); add its
  entry. Keep the table free of unused entries (`[[patch.unused]]` in
  `Cargo.lock`).
- Pick up upstream changes with `cargo update -p <crate>` once they are on that
  repository's `master`. Never point committed manifests at a fork, a feature
  branch, a `rev`, or a local path.
- MoosicBox is held at `21e8789`, the last switchy 0.5.0 revision: its
  `master` moved to 0.6.0 while bcode and bmux still use 0.5.0, so resolving
  it from `master` fails ("switchy_async = ^0.5.0 ... found 0.6.0"). Until
  they move to 0.6.0, update bcode, bmux or sshenv against a local copy of
  MoosicBox whose `master` is that revision:

  ```sh
  git clone -q --bare --no-tags https://github.com/MoosicBox/MoosicBox /tmp/mb.git
  git -C /tmp/mb.git update-ref refs/heads/master 21e87895763012c8f8913b6851ac26f30ed7c483
  GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=url.file:///tmp/mb.git.insteadOf \
    GIT_CONFIG_VALUE_0=https://github.com/MoosicBox/MoosicBox \
    CARGO_NET_GIT_FETCH_WITH_CLI=true cargo update -p bmux_tui -p bcode_keymap -p sshenv_vault
  ```

  (If cargo still sees 0.6.0, also point `refs/remotes/origin/master` of
  `~/.cargo/git/db/moosicbox-*` at that revision.) `Cargo.lock` keeps the
  GitHub URL. Check that every MoosicBox, bmux and bcode crate still has a
  single revision, then update `flake.nix`'s `outputHashes`. Once bcode and
  bmux use switchy 0.6.0, move b9s's `switchy_*` to `0.6.0`, run a plain
  `cargo update`, and drop this note.
- To develop across repositories, uncomment the matching
  `[patch."<repo url>"]` tables at the end of the root `Cargo.toml` and point
  that repository's `[patch.crates-io]` entries at the same sibling paths.
  Never commit them uncommented.
- Generic improvements belong upstream (TUI primitives in bmux, the HTTP
  client in switchy, themes and keymaps in bcode), not as local workarounds.
- NEVER commit, stash, or reset in upstream repositories; leave edits
  uncommitted for the maintainer.

## Architecture Boundaries (REQUIRED)

| Crate | Owns | Must not |
|---|---|---|
| `b9s_yaml` | YAML parsing (into `serde_json::Value`) and kubectl-style emitting | do I/O |
| `b9s_kube_models` | Kubernetes data types, quantities, ages, status summaries | do I/O |
| `b9s_kube` | kubeconfig, auth, TLS, discovery, list/watch, logs, exec/attach/port-forward | render anything |
| `b9s_logs` | reading log lines once into records (levels, formats, fields), `[[logs.formats]]` rules, the logs query language | do I/O, draw anything |
| `b9s_config_models` | config types | do I/O |
| `b9s_config` | layered loading (`bmux_config_composition`), project-file restrictions | talk to the cluster |
| `b9s_graph` | resource index, relations, selection syntax, what the graph lays out (through `bmux_arrange`) | do I/O, draw anything |
| `b9s_assistant_models` | the contract between the app and the assistant (screen, targets, actions, transcripts) | do I/O |
| `b9s_assistant` | Bcode's session bridge, the `b9s.ops` profile, the `b9s.*` tools, redaction | write to the cluster (writes go through the app's confirmation), render anything |
| `b9s_theme` | palettes and styles | depend on app state |
| `b9s_app` | TUI state, update, views, runtime loop, the assistant's dock and host side | await network work in `update` (use runtime commands) |
| `b9s_cli` | clap, dispatch, scriptable output | contain logic the TUI also needs |
| `b9s` | `main()` only | anything else |

- NEVER hardcode a key binding or a key hint. Every key is an `Action` in
  `b9s_app::keymap` (scope, name, hint, description, defaults), dispatched
  by `dispatch::run_action`; hints use `chrome::action_hints` and any other
  key text uses `app.keymap.key(action)`, so `[keys]` in `config.toml`
  rebinds everything. Palette availability lives in `commands.rs`.
- Anything clickable records its rectangle in `Regions` while drawing;
  key hints and buttons record the action they run.
- Panels are panes (`b9s_app::panes`), laid out by BMUX
  `panel_group`/`panel_window`; a view paints only inside the rectangle it gets.
- Every write goes through `b9s_app::actions`: preview → confirm modal →
  execute. Protected contexts need the context name typed; `--read-only`
  refuses writes. The CLI's `b9s apply` follows the same rules
  (`--read-only` refuses, a protected context needs `--confirm-context`).
- RBAC reviews (`SelfSubjectAccessReview`, `SelfSubjectRulesReview`) are
  POST `create`s that store nothing: they ask the server a question and
  change no cluster state, so they skip confirmation and run read-only.
  That is not an exception to the write rule; nothing else may skip it.
- A Helm release's decoded contents (values, manifests) stay in memory:
  never written to disk or the session, never logged (`Debug` impls name
  the release only).
- The assistant never receives Secret data: a Secret's `data`/`stringData`
  values (each becomes `<redacted, N bytes>`, keys kept), a Secret revealed in
  the detail, Helm release values and manifests, or a dry run's diff of
  either. Every tool result passes through
  `b9s_assistant::tools::redact`; the app redacts what it renders for the
  assistant and withholds such previews. Test new tools and context with a
  Secret holding `hunter2`.
- The assistant's writes go through `b9s_app::actions` like the user's
  (`request_action` with a reply), always ask, and are refused below the
  context's `assistant = "full"`; `off` refuses every tool. Both the tools
  and the app check the level.
- Views are pure functions of `App`; layout facts written back (visible row
  counts) are the only exception.
- Every theme must pass the contrast test in `b9s_theme`.
- Nothing deployment-specific belongs in this repository: contexts,
  hostnames and credentials come from the user's kubeconfig and
  configuration. Tests and examples use neutral names (`example.com`,
  namespace `shop`, deployment `web`).
- Live tests run only against a context named by an environment variable,
  read-only, and never against a protected context.

## Dependencies (REQUIRED)

In-house wherever it is not truly necessary to use someone else's code.
Allowed outside crates: `serde`, `serde_json`, `rustls`, `thiserror`,
`anyhow`, `clap`, `log`, `toml`, `schemars` (the assistant's tool schemas),
`tracing` (only for its `log` feature: Bcode reports through it), and
`tokio`, only in `b9s_assistant`, `b9s_assistant_models` (its reply
channel) and the app's assistant glue (`tasks::on_tokio`). Everything else
(YAML, base64, kubeconfig, the Kubernetes client, temp dirs in tests) is
written here or comes from the in-house `bmux_*`, `switchy_*` and `bcode_*`
crates (whatever those bring in themselves is fine, e.g.
`bmux_syntax_render`'s highlighter, Bcode's tree). Adding an outside crate
directly needs the user's approval. Async work runs on switchy's executor
through `switchy_http`'s client.

Temporary exception (docs/PLAN.md milestone 8d): with the `assistant`
feature (on by default), Bcode's crates turn on switchy's Tokio backend, so
switchy runs on Tokio for the whole binary; `--no-default-features` builds
stay on switchy's native runtime. Code must work on both (no
backend-specific switchy APIs; check `cargo test -p b9s_kube -p b9s_app
--no-default-features` as well as the workspace).

## Code Conventions (REQUIRED)

Every crate root starts with:

```rust
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]
```

- `fail-on-warnings` propagates to internal and upstream dependencies.
- No crate-level allows; item-level `#[allow]` needs a comment.
- `BTreeMap`/`BTreeSet` only. `thiserror` in libraries, `anyhow` in the CLI.
- All dependencies in root `[workspace.dependencies]` with
  `default-features = false`; packages use `workspace = true`.

## Required Checks

1. `cargo clippy --workspace --all-targets -- -D warnings` (and
   `cargo build -p b9s_app --no-default-features`: the build without the
   assistant)
2. `cargo nextest run --no-fail-fast` (or `cargo test --workspace`)
3. `cargo fmt --all -- --check`
4. `taplo fmt --check`
5. `bash scripts/check-workspace-dependencies.sh`
6. `cargo deny check`

Report as `command - PASS/FAIL`. For UI changes, also run the headless
frame tests and look at the frames; `B9S_PREVIEW_CONTEXT=<ctx> cargo test -p
b9s_app live_preview -- --ignored --nocapture` renders a reachable context.
