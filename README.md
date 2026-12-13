# b9s

A terminal client for Kubernetes, built on the bmux TUI stack: everything
k9s does, with a real graph of how your resources connect.

Work in progress; see `docs/PLAN.md` for the design and milestones.

```
b9s                  # the TUI (current kubeconfig context)
b9s --context prod   # another context
```

## Configuration

Clusters, users and contexts come from your kubeconfig; b9s's own
configuration only adds what kubectl has no place for. It is layered TOML,
lowest first:

1. `~/.config/b9s/config.toml` (`$XDG_CONFIG_HOME/b9s`, macOS included;
   `%APPDATA%\b9s` on Windows), or `$B9S_CONFIG`. `b9s config init` writes
   a commented starter.
2. `config.d/*.toml` next to it, in filename order
3. `filters.toml` next to it: saved filters (`[resources.<label>]`,
   `[events.<label>]`)
4. `b9s.toml` in every directory from the git repository's root down to the
   working directory, nearest last (outside a repository, only the working
   directory's). A project file may set only `aliases`, `default_context`,
   `filters`, `theme` and `ui`; anything else is ignored with a warning, so a
   checked-out repository can't loosen a guard.
5. `$B9S_CONFIG_TOML`: TOML text, so any key can come from the environment
6. `--config FILE`, repeatable

Tables merge recursively and scalars and arrays replace, so a fragment can add
one context or change one field. `b9s config show` prints the merged result
and the layers it came from; `b9s config show --origins` prints which layer
(or profile) set each value. The TUI watches these files and applies changes
as you save them.

```toml
default_context = "dev"
theme = "nord"

# Settings several contexts share. A profile may extend others; parents
# apply left to right, then the context's own keys.
[profiles.guarded]
protected = true        # writes need the context name typed
[profiles.locked]
extends = ["guarded"]
read_only = true        # refuse every write

[context.prod-eu]
extends = ["locked"]
namespace = "shop"      # open in this namespace

# `*` and `?` match context names. Matching patterns apply before the exact
# entry, and a guard a pattern turns on stays on.
[context."*prod*"]
extends = ["guarded"]

[aliases]
dp = "deployments"

[ui]
color = "256"           # auto, truecolor, 256, 16, none
log_lines = 50000

[keys.resources]
x = "delete"            # `b9s config keys` lists every action
```

From the environment:

```sh
B9S_CONFIG_TOML='ui.color = "16"' b9s
B9S_CONFIG_TOML='context.dev.namespace = "shop"' b9s get pods
B9S_CONFIG=~/work/b9s.toml b9s     # another user file (its config.d/ too)
```

`B9S_CONFIG` and `B9S_CONFIG_TOML` follow bmux's and bcode's
`<APP>_CONFIG`/`<APP>_CONFIG_TOML` convention; no other `B9S_*` variable is
read as configuration. State (saved filters, window layout, logs) lives in
`~/.local/state/b9s` (`$XDG_STATE_HOME/b9s`).

## Development

See `AGENTS.md`. `nix develop`, then `cargo test --workspace`.
