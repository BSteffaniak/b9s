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

Not in scope: k9s's benchmark (`hey`) and popeye; building kustomizations
(`b9s apply` reads plain manifests).

## Reaching the cluster

**kubeconfig.** `$KUBECONFIG` (a list, merged with kubectl's rules) or
`~/.kube/config`; `--kubeconfig`, `--cluster` and `--user` override them as
kubectl's flags do (`b9s_kube::kubeconfig::Overrides`, set once per
process, so the TUI, the commands, the assistant and your commands'
`KUBECONFIG` all see them). Contexts, clusters and users as kubectl reads them, file
paths relative to the file that names them.

**Auth.** Bearer tokens and token files, client certificates, the exec
credential plugin (`client.authentication.k8s.io/v1` and `v1beta1`; this is
how EKS, GKE and AKS contexts sign in), cached until shortly before it
expires and refreshed once on a 401, and in-cluster service accounts.
A plugin whose sign-in expired (the AWS CLI's SSO messages, or any failure
of another plugin with `[sign_in] command` set) becomes
`AuthError::SignInRequired` with the command to run (`aws sso login
--profile <the plugin's>`, an argv) and the plugin's `env`; the plugin is
not run again until `Client::signed_in` / `invalidate` (`b9s_kube::sign_in`).
`b9s_kube::aws_sso` reads when the profile's SSO sign-in expires: an
in-house INI reader over `~/.aws/config`, then `expiresAt` (only) from
`~/.aws/sso/cache/<sha1>.json`, hashed from the sso-session name, else the
legacy start URL, as AWS CLI v2's `SSOTokenLoader._generate_cache_key`
does; a cache with a refresh token has no known end.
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
  logs/          b9s_logs           log records, levels, formats, the logs query
  config/models/ b9s_config_models  config types
  config/        b9s_config         layered loading
  graph/         b9s_graph          resource index, relations, selection, layout
  assistant/models/ b9s_assistant_models  the app ⇄ assistant contract
  assistant/     b9s_assistant      Bcode sessions with b9s's Kubernetes tools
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
Node), with Gateway API routes (GatewayClass → Gateway → routes →
Services) where their CRDs are served, and Helm releases owning what they
manage. Zones are namespace / app (`app.kubernetes.io/name`, else the top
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
`resolve_profile_cached`), and `node_shell` (off unless set: k9s's feature
gate for the node shell); `[context."*prod*"]` patterns apply before exact
names and can only add guards. Plus aliases, `[keys]`, `[ui]` and declared
filters, and `[assistant]` with each context's `assistant` access level
(neither from project files), `[views."<kind>"]` custom columns (project
files may set them), and `[hotkeys]` (not from project files; neither are
`[ui] node_shell_image` and `node_shell_namespace`). Values keep their origin (file, environment, profile) for
`b9s config show --origins` and located errors. `[sign_in]` (`when` =
`ask`/`auto`/`never`, `command`, `warn_before`) and each context's
`sign_in` (patterns first, the most specific key wins) are not read from
project files. State is in the `AppDirs`
state dir (`~/.local/state/b9s`).

## UX

**Header.** Context (protected contexts stand out), namespace, cluster
version, reachability, and what b9s keeps going: followed rollouts and
port-forwards.

**Palette.** `:` is k9s's command bar and bdag's palette in one: `:po`,
`:deploy`, any kind by name, short name or alias, `:ctx`, `:ns`, actions by
name, saved filters, your commands.

**Tables.** A namespace sidebar, the filter box with terms (`name:*api*`,
`label:app=web`, `status:crashloop`, `node:x`, `restarts:>3`, `age:<1h`,
`ns:x`, `!term`, `@saved`) and suggestions from live values, sorting, and
multi-select.

**Detail.** Describe, YAML, Events, Logs (pods and what runs or selects
pods) and Shell (pods) as tabs, shown only where they apply; later Related,
Metrics, and a diff against the last-applied configuration.

**Logs, shell, port-forwards.** Logs and shells live in the detail's tabs.
The Logs tab follows the selection, debounced (~300 ms after the last move)
so scrolling does not open a stream a row, and stops when left; it follows,
wraps, queries and merges a workload's pods. Each line is read once as it
arrives (`b9s_logs`): JSON (every common level key: `level`, `severity`,
ECS `log.level`, OpenTelemetry `severityText`/`severityNumber`, Serilog
`@l`, bunyan and pino numbers), logfmt with a level key, and klog are
detected exactly; `[[logs.formats]]` declares an app's format (a regex with
named groups, extra level spellings) per namespace, pod, container or
labels. Plain lines get no level: nothing is guessed. A level gutter
colors each line, errors tint their message, JSON and logfmt show compactly
(`v` raw) and `enter` expands a line into its fields. `w` cycles off
(cut, sideways scroll), soft and hard wrapping (`[logs] wrap`); scrolling
and follow work in rows. The query box takes words, phrases, `/regex/`,
`level:`, `pod:`, `container:`, `f.<key>:` with globs and comparisons,
`!`, `|` and `@saved` (`[filters.logs]`), with suggestions from what the
buffer has seen; matches are kept per line as lines arrive. Later: split
stdout/stderr once `PodLogsQuerySplitStreams` (alpha, off by default) is
common, and saving logs queries from the TUI. The Shell tab shows the
selected pod's sessions (they keep running as the selection moves), or which
keys open one; opening one stays explicit and goes through the confirmation
path. `alt+o` pops either out into its own pane beside the detail, pinned to
its object; closing that pane ends it. Shells run in a terminal inside b9s;
port-forwards are listed and stoppable.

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

**Writes.** Delete (and force-delete), scale, rollout restart, edit (in
`$EDITOR`, round-tripped as YAML and replaced at the version read, a
conflict offering to reopen), set image, label and annotate, trigger a
CronJob, cordon/uncordon/drain, evict, reveal a Secret (60 s, this Secret
only). Every write is preview → confirm → execute through
`b9s_app::actions`: b9s asks the server for a dry run (`dryRun=All`) and the
confirmation shows its answer (`replicas 3 → 5`, the pods a delete cascades
to, a drain's plan and what blocks it, an edit's diff); a refusal blocks
confirming, and destructive writes add a warning. A confirmation's options
change in place (a delete's propagation and grace period, force, a drain's
emptyDir data) and ask for a new dry run. On marked rows one confirmation
lists every object and the writes run concurrently, each reported. In a
protected context the context's name must be typed (a shell too, since
anything can run in it); `--read-only` or a context's `read_only` refuses
writes and shells with a toast saying why. Rollouts and jobs a write starts
are followed until they finish (counted in the header), with a desktop
notification when the terminal is in the background.

**Helm.** `:helm` is a synthetic kind: a reflector on Helm's storage
(Secrets of type `helm.sh/release.v1`, or ConfigMaps, labelled
`owner=helm`) as metadata only, grouped by release, latest revision
first; nothing is decoded to list. Opening a release decodes its
revisions in memory (base64, gzip through `bmux_deflate`, JSON), never
persisted or logged: Summary, History, Values (user or computed), Manifest
and a Diff between revisions. Uninstall deletes the manifest's objects
(`resource-policy: keep` excepted), then the storage. Rollback follows
`helm rollback`'s bookkeeping: a `pending-rollback` revision recorded,
the chosen manifest server-side applied with force (each object's diff
previewed), objects only the current revision had deleted, then the old
revisions `superseded` and the new one `deployed` (`failed` on error);
hooks are not run. The graph adds a Release node per release found among
the Secrets and ConfigMaps it lists, owning what carries Helm's label and
annotations.

**RBAC.** `:rbac` flattens Roles and ClusterRoles into rules with the
bindings and subjects that grant them. Who can / what can evaluate the
four RBAC kinds in-house (`b9s_graph::rbac`: wildcards, subresources,
resource names, binding scopes, ServiceAccount groups, aggregated roles as
materialized). Can I asks the server (`SelfSubjectAccessReview`,
`SelfSubjectRulesReview`); reviews store nothing, so they need no
confirmation.

**Apply.** `:apply <path>` and `b9s apply <path> [--dry-run]`: files or a
directory's `.yaml`/`.yml`/`.json` (multi-document, `List`s flattened),
each object's resource from discovery, server-side apply as `b9s`
(`force=false`). The preview is the dry run: create, configure with the
diff against the live object, or unchanged; conflicts name the managers
and fields and offer force. The CLI follows the same guards
(`--read-only`, `--confirm-context` for protected contexts).

**Overview.** Tab `4` (the first three keep their keys): the context and
namespace at a glance from one feed of reflectors (nodes, pods,
deployments, statefulsets, daemonsets, jobs, claims, Warning events by
field selector), folded into a summary off the UI thread: server version,
nodes ready, cordoned and not ready, pods by phase, cluster and per-node
CPU and memory (used beside requested, of allocatable) with sparklines, the
problems worst first (workloads not fully available, crash-looping or
image-pulling pods with restarts, failed jobs, pending claims, nodes not
ready) as a list that jumps to the object's table (`enter`) or graph (`V`),
and the latest Warning events. Forbidden kinds are left out and named.

**Metrics.** `metrics.k8s.io` polled every `[ui] metrics_secs` through one
keyed subscription, only while the overview or a pods or nodes table shows
them. Tables add `CPU MEM %CPU/R %CPU/L %MEM/R %MEM/L` (pods) and `CPU MEM
%CPU %MEM` (nodes) before Age, sortable, tinted at `[ui] cpu_warn` /
`mem_warn`. Without `metrics-server`, no columns, and the overview says
"metrics unavailable".

**Your commands.** `[commands.<name>]` (k9s's plugins): an argv with
variables (`{context} {namespace} {name} {kind} {group} {version}
{resource} {uid} {labels.<k>} {selection}`), the kinds it applies to, an
optional key (registered in the keymap as an action, `resources` scope by
default), `mode` foreground (the terminal is lent, as to `$EDITOR`) or
background (a toast with how it ended and its first lines), `confirm`
(default true; false declares it safe, so it also runs read-only) and
`protected = "typed" | "deny"`. In the palette, help and the right-click
menus of its kinds; never from project files. A `pane` mode (a terminal
pane, as shells have) is later.

## Testing

- `b9s_yaml`: the supported YAML, round trips, error positions.
- `b9s_kube`: kubeconfig and auth units, and a fake API server for lists,
  watches (including 410s), streams and token expiry; a fake `aws` exec
  plugin (a `sh` script counting its runs) for an expired SSO sign-in, and
  fixture AWS config and cache files under a temp home (never the real
  `~/.aws`, never a real AWS command).
- `b9s_app`: headless frames and styled snapshots, as in bdag.
- `b9s_graph`: layout snapshots; a performance baseline at about 3k
  objects (`packages/app/tests/graph_perf.rs`).
- The resource table: a performance baseline of 5000 pods through a
  snapshot, frames, filter typing and sorting
  (`packages/app/tests/table_perf.rs`), allocations checked strictly.
- `b9s_logs`: every format, the level mappings (OpenTelemetry and bunyan
  numbers), rules, and the query parser and evaluator.
- The logs: a performance baseline of 50 000 mixed lines arriving, a
  wrapped frame, typing a query and scrolling
  (`packages/app/tests/logs_perf.rs`).
- Live tests are `#[ignore]` and read-only, against a context named in the
  environment.

## Milestones

1. ✓ Scaffold: workspace, flake, CI, the app shell from bdag.
2. ✓ Client foundations: YAML, kubeconfig, auth, TLS, discovery, tables;
   `b9s doctor`, `b9s contexts`, `b9s get`.
3. ✓ Live browser: reflector tables for any kind, `:` jumps, context and
   namespace switching, filters, Describe/YAML/Events, session restore.
4. ✓ Graph.
5. ✓ Logs, shell, port-forward.
6. ✓ Writes and protected contexts.
7. ✓ Overview and metrics, user commands, performance baseline.
8. ✓ Parity: Helm releases (list, detail, diff, uninstall, rollback),
   RBAC (`:rbac`, who can, what can, can I), apply (`:apply`, `b9s
   apply`), the Gateway API in the graph, CronJob logs, compact klog, and
   packaging (the flake's package and app, release binaries).
8a. ✓ The assistant (`ctrl+k`): Bcode sessions (embedded or installed,
   through Bcode's session bridge) with b9s's Kubernetes tools, copied from
   bdag's. Reads go to the cluster through a seam the tests fake; writes go
   through `actions.rs` (preview with the dry run, b9s's confirmation, the
   reply), several of the same write in one confirmation. Per-context
   access (`off`/`read`/`full`, protected contexts `read`), checked in the
   tools and again in the app. Secret values, revealed Secrets and Helm
   release contents never reach the model (`<redacted, N bytes>`).
8b. A shared shell: the panes, keymap, palette, appearance and assistant
   glue extracted from bdag and b9s into one crate (both copy today).
8c. ✓ Command panes: your commands with `mode = "pane"` on a local
   pseudo-terminal (`bmux_pty`) in the Shell pane, drawn and keyed as pod
   shells are (a session is a terminal behind a transport: the exec
   stream, a local terminal, or the assistant's `exec_command` shown live
   and read-only, `[assistant] show_exec`); the screen, scrollback and exit
   status stay when it ends, `enter` reruns it through the same
   confirmation. Background commands keep their runs (in memory, the last
   5000 lines of each) in a list (`alt+u`). Every terminal has scroll mode
   (`shift+pageup`): page, search (`/`, `n`/`N`), copy (`y`), bounded by
   `[ui] shell_scrollback`.
8d. The assistant without switching b9s to Tokio. Today Bcode's
   `bcode_workflow` (through `bcode_bundled_plugins`) and its agent runtime
   (through the embedded daemon) turn on `switchy`'s `async-tokio`, so with
   the `assistant` feature switchy runs on its Tokio backend for the whole
   binary (b9s's client, watches, streams and the TUI runtime included);
   `--no-default-features` stays on switchy's native runtime. To do: gate
   that `async-tokio` behind a feature upstream in Bcode, and/or let
   `switchy_async` host Tokio-backed dependencies from a native host; then
   confine Tokio to `b9s_assistant` again (its own runtime, awaited through
   a `JoinHandle`). Also upstream: switchy's Tokio `CancellationToken` lacks
   `run_until_cancelled` (b9s_kube's port-forward carries a local
   equivalent). The embedded Bcode also links its whole bundled plugin
   set, which brings `nvim-rs` (LGPL-3.0, a `deny.toml` exception) and 13
   advisories (`rsa`, `crypto-bigint`, `curve25519-dalek`, `lopdf`,
   `libsqlite3-sys`, `zip` 8.6; ignored in `deny.toml` with reasons): pick
   the plugins explicitly, and drop each ignore once Bcode and sshenv move
   past it.
8e. ✓ Parity 2: a pod's containers (`enter` on a pod, a drill-down in
   history: init, sidecar, regular and ephemeral containers with state,
   probes, ports, resources and per-container metrics; `l`/`s`/`a`/`f` on
   the row's container), CronJob suspend and resume (writes and assistant
   tools), custom columns (`[views]`, an in-house `JSONPath` subset in
   `b9s_kube_models::jsonpath`), the node shell (a privileged pod behind a
   per-context gate, previewed with a dry-run create, deleted after),
   `:workloads`, used by (`U`, `b9s_graph::used_by`, the assistant's
   `used_by`), saving tables as CSV and the saved files panel (`:dumps`),
   `--kubeconfig`/`--cluster`/`--user`, hotkeys, and port-forwards from
   `k9scli.io/auto-port-forwards` annotations.
8f. ✓ Argo: Argo CD and Argo Rollouts through the Kubernetes API only,
   wherever discovery finds their CRDs (invisible otherwise). Pure logic in
   `b9s_kube_models::{argo, rollouts}` (each payload cites the upstream
   file it mirrors), the app side in `b9s_app::{argo, argo_writes}`.
   Applications (sync, health, revision, last sync, policy markers,
   project, destination, out-of-sync count; Summary, Resources with marks
   and jumps, History), ApplicationSets (generators, their apps),
   tracking (annotation or label, per `argocd-cm`) feeding the `ARGO`
   column of every table and the warnings in write confirmations, graph
   edges (an app owns what it manages, uses its AppProject, folds as a
   zone; a Rollout owns its ReplicaSets and AnalysisRuns, routes to its
   Services, uses its traffic routing and AnalysisTemplates), overview
   problems (OutOfSync after a grace with auto-sync, Degraded, Missing,
   Unknown, failed operations, ApplicationSet errors, paused, degraded or
   aborted rollouts, failed AnalysisRuns). Writes through `actions.rs`:
   refresh, sync (prune, dry run, revision, apply only, force, selected
   resources; followed to the end), rollback (auto-sync off offered as its
   own write), the sync policy toggles, terminate; promote, promote
   fully, abort, retry, pause, resume, restart, set image and undo, as
   `kubectl argo rollouts` does them (status subresource first). Rollout
   logs with `revision:` (stable/canary). Assistant tools `argo_apps`,
   `argo_app`, `rollouts` and the host-confirmed `argo_refresh`,
   `argo_sync`, `argo_rollback`, `argo_autosync`, `rollout_promote`,
   `rollout_abort`, `rollout_retry`, `rollout_pause`, `rollout_resume`.
8g. ✓ Signing in again: an exec plugin's expired AWS SSO sign-in is
   recognized once (the auth layer stops running the plugin until signed
   in) and, per `[sign_in] when`, asked about ("Sign in again?", `enter`,
   `esc`, `alt+a`), started at once, or only named in the error. The
   sign-in (`aws sso login --profile …` or `[sign_in] command`) runs in a
   tab of the Shell pane on a local terminal with the plugin's `env`; exit
   0 lets the plugin run again and reconnects. It is not a cluster write
   (no `actions.rs`, allowed read-only and protected). The header's `⚠
   sign in` badge (and `W`, the palette, the error notices' button) asks
   again; `⚠ SSO expires in 12m` warns within `warn_before` for sessions
   without a refresh token. `b9s get/apply/doctor` ask on a terminal and
   retry once; `doctor` prints the SSO session's expiry. The assistant's
   tools return `SIGN_IN_REQUIRED` and never sign in themselves.
9. Later: Helm hooks on rollback and uninstall; kustomize. Argo: diffing
   an app against git (needs Argo CD's API server and its auth; the CRD
   has only per-object sync status), sync windows in the sync preview
   (the controller still enforces them: the operation waits), a sync's
   `syncPolicy.manualDefaults` (newer Argo CD), resource health where
   Argo CD keeps it out of `status.resources` (3.x stores it in Redis by
   default), and Experiments (no instances to build against yet).
