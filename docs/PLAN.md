# b9s: design

b9s is a terminal client for Kubernetes: everything k9s does, built on the
bmux TUI stack with bdag's conventions (panes, a fully configurable keymap,
the command palette, a filter box with suggestions, saved filters, and
preview → confirm → execute for every write), plus a real graph of the
cluster: what owns, selects, routes to and uses what, with continuous zoom,
cards, folding and lineage.

## Goals

- Browse any resource kind, CRDs included, live: tables that update as the
  cluster changes, with the server's own printer columns.
- See how things connect: `V` turns any table into a graph of what the scope
  and filter select.
- Logs, shells and port-forwards inside the TUI, never suspending it.
- Writes that say what they will do first, and protected contexts that need
  their name typed.
- In-house: no Kubernetes client library, no YAML library, no tokio.

Not in scope: k9s's benchmark (`hey`) and popeye.

## Reaching the cluster

**kubeconfig.** `$KUBECONFIG` (a list, merged with kubectl's rules) or
`~/.kube/config`. Contexts, clusters and users as kubectl reads them, file
paths relative to the file that names them.

**Auth.** Bearer tokens and token files, client certificates, the exec
credential plugin (`client.authentication.k8s.io/v1` and `v1beta1`; this is
how EKS, GKE and AKS contexts sign in), cached until shortly before it
expires and refreshed once on a 401, and in-cluster service accounts.
Legacy `auth-provider` entries are reported as unsupported.

**TLS.** rustls with the kubeconfig's CA (or the platform verifier), client
certificates, and `tls-server-name`. `insecure-skip-tls-verify` works but the
header says so for as long as it is in use.

**Transport.** `switchy_http`'s native HTTP/1.1 client and WebSocket over
rustls, on switchy's executor (the one bmux runs commands on).

**Discovery.** Aggregated discovery (`apidiscovery.k8s.io/v2`) with a
fallback to the per-group lists, cached per context: every kind, its short
names, verbs and scope. It feeds `:` jumps and aliases.

**Tables.** Lists ask for `meta.k8s.io/v1` Tables, so every kind (CRDs
included) gets kubectl's columns; b9s adds its own (CPU/memory, ready,
restarts) on top.

**Live updates.** A reflector per open resource: list, then watch from the
list's `resourceVersion` with bookmarks; a 410 relists; reconnects back off.
Changes are coalesced before they reach the UI.

**Streams.** Logs are a streamed `GET …/log`. Exec and attach use the
`v5.channel.k8s.io` WebSocket protocol (falling back to v4); port-forward
uses `v4.channel.k8s.io` with a local listener.

## Workspace layout

```
packages/
  yaml/          b9s_yaml           YAML ⇄ serde_json::Value
  kube/models/   b9s_kube_models    objects, tables, quantities, ages
  kube/          b9s_kube           the client
  config/models/ b9s_config_models  config types
  config/        b9s_config         layered loading
  graph/         b9s_graph          resource index, relations, selection, layout
  theme/         b9s_theme          palettes and styles
  app/           b9s_app            the TUI
  cli/           b9s_cli            clap, scriptable commands
  b9s/           b9s                main()
```

**The resource graph.** `b9s_graph` indexes the objects the app holds and
derives edges: *owns* (`ownerReferences`, so operators and CRDs work with no
extra code), *selects* (Service, PDB, NetworkPolicy → Pods; HPA → target),
*routes* (Ingress → Service), *uses* (Pod → ConfigMap, Secret, PVC,
ServiceAccount; PVC → PV → StorageClass) and optionally *runs on* (Pod →
Node). Zones are namespace / app (`app.kubernetes.io/name`, else the top
owner), laid out by `bmux_arrange` and drawn by the bmux plane, as in bdag.

## Configuration

Composed with `bmux_config_composition`, like bmux's and bcode's: built-in
defaults, the user file (`AppDirs` config dir, `~/.config/b9s/config.toml`
on macOS too, or `$B9S_CONFIG`), `config.d/*.toml`, `filters.toml`, project
`b9s.toml` files from the git repository root down to the working directory
(a `SearchPolicy` with the `.git` boundary; limited to UI settings),
`$B9S_CONFIG_TOML` (any key from the environment), and `--config`. Per
context: `protected`, `read_only`, default namespace, and `extends` naming
`[profiles.<name>]` (inheritance, cycles and depth by the library's
`resolve_profile_cached`); `[context."*prod*"]` patterns apply before exact
names and can only add guards. Plus aliases, `[keys]`, `[ui]` and declared
filters. Values keep their origin (file, environment, profile) for
`b9s config show --origins` and located errors. State is in the `AppDirs`
state dir (`~/.local/state/b9s`).

## UX

**Header.** Context (protected contexts stand out), namespace, cluster
version, reachability.

**Palette.** `:` is k9s's command bar and bdag's palette in one: `:po`,
`:deploy`, any kind by name, short name or alias, `:ctx`, `:ns`, actions by
name, a named resource, user commands.

**Tables.** A namespace sidebar, the filter box with terms (`name:*api*`,
`label:app=web`, `status:crashloop`, `node:x`, `restarts:>3`, `age:<1h`,
`ns:x`, `!term`, `@saved`) and suggestions from live values, sorting, and
multi-select.

**Detail.** Describe, YAML, Events, Related, Metrics, and a diff against the
last-applied configuration.

**Logs, shell, port-forwards.** Logs follow, wrap, search and merge a
workload's pods; shells run in a terminal pane inside b9s; port-forwards are
listed and stoppable.

**Graph.** `V` on any table. Nodes go from dots to pills to cards as you
zoom; failing nodes tint their edges; `z` folds an app, `alt+z` a
namespace; `+deploy/web+` shows everything upstream and downstream of it.
While it shows, one feed lists every kind the graph relates in the
namespace shown (Secrets and ConfigMaps as metadata only, so their contents
never reach the graph; kinds the server forbids are left out and counted in
the title) and rebuilds the graph at most every 250 ms. The filter box is
read as a selection; empty, it shows the table's kind and everything
connected to it (`+kind:<kind>+`). `ctrl+g` then `o`/`s`/`r`/`u` toggles an
edge kind, `ctrl+g n` the Nodes layer.

**Writes.** Delete, scale, rollout restart, edit (in `$EDITOR`), set image,
label and annotate, trigger a CronJob, cordon/uncordon/drain, reveal a
Secret. Each shows what it will do and asks first.

## Testing

- `b9s_yaml`: the supported YAML, round trips, error positions.
- `b9s_kube`: kubeconfig and auth units, and a fake API server for lists,
  watches (including 410s), streams and token expiry.
- `b9s_app`: headless frames and styled snapshots, as in bdag.
- `b9s_graph`: layout snapshots; a performance baseline at about 5k pods.
- Live tests are `#[ignore]` and read-only, against a context named in the
  environment.

## Milestones

1. Scaffold: workspace, flake, CI, the app shell from bdag.
2. Client foundations: YAML, kubeconfig, auth, TLS, discovery, tables;
   `b9s doctor`, `b9s contexts`, `b9s get`.
3. Live browser: reflector tables for any kind, `:` jumps, context and
   namespace switching, filters, Describe/YAML/Events, session restore.
4. Graph.
5. Logs, shell, port-forward.
6. Writes and protected contexts.
7. Overview and metrics, user commands, performance baseline.
8. Later: the bcode assistant; a shared app shell extracted from bdag and
   b9s.
