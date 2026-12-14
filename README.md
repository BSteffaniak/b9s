# b9s

A terminal client for Kubernetes, built on the bmux TUI stack: everything
k9s does, with a real graph of how your resources connect. It talks to the
API server directly (its own client: kubeconfig, exec credential plugins,
TLS, discovery, watches, the exec and port-forward protocols), so it works
with any cluster kubectl reaches, and needs no kubectl.

```
b9s                       # the TUI (default context from your config, else the kubeconfig's)
b9s --context staging     # another context; protected contexts need the name typed for writes
b9s -n shop --read-only   # a namespace, and refuse every write this session
b9s doctor                # check each step of reaching the cluster (and which Bcode the assistant uses)
b9s get pods -A           # the server's columns, scriptable
```

## Install

With Nix (the flake's `packages.default` and `apps.default`):

```
nix run github:BSteffaniak/b9s                  # try it without installing
nix run github:BSteffaniak/b9s -- --help        # arguments after --
nix profile install github:BSteffaniak/b9s      # install it
```

From a release: each `v*` tag publishes `b9s-<tag>-<target>.tar.gz` (with a
`.sha256` beside it, and `SHA256SUMS`) for `aarch64-apple-darwin`,
`x86_64-unknown-linux-gnu` and `aarch64-unknown-linux-gnu` (glibc 2.35 or
newer):

```sh
TAG=v0.1.0 TARGET=x86_64-unknown-linux-gnu
curl -LO "https://github.com/BSteffaniak/b9s/releases/download/$TAG/b9s-$TAG-$TARGET.tar.gz"
curl -LO "https://github.com/BSteffaniak/b9s/releases/download/$TAG/b9s-$TAG-$TARGET.tar.gz.sha256"
shasum -a 256 -c "b9s-$TAG-$TARGET.tar.gz.sha256"
tar -xzf "b9s-$TAG-$TARGET.tar.gz"
install -m 755 "b9s-$TAG-$TARGET/b9s" ~/.local/bin/
```

The binaries are not signed: on macOS, `xattr -d com.apple.quarantine b9s`
once.

With cargo:

```sh
cargo install --locked --git https://github.com/BSteffaniak/b9s b9s
```

Upstream crates (bmux, bcode, switchy) are git dependencies on their
repositories' `master` branches; `--locked` builds the revisions pinned in
`Cargo.lock`, and is required for now (see AGENTS.md on the switchy pin).
From a checkout, inside `nix develop`: `cargo install --locked --path
packages/b9s`.

## Configuration

Clusters, users and contexts come from your kubeconfig (`$KUBECONFIG`, a
list merged as kubectl merges it, else `~/.kube/config`; `--kubeconfig
<path>` reads that file instead, and `--cluster <name>` and `--user <name>`
replace the context's cluster and user, as kubectl's flags do, for the TUI
and every command); b9s's own configuration only adds what kubectl has no
place for. It is layered TOML,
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
   `filters`, `logs`, `theme`, `ui` and `views`; anything else (guards, key
   bindings, hotkeys, your commands, `[assistant]`, a context's `assistant`
   level and `node_shell`) is ignored with a warning, and so are `[ui]
   node_shell_image` and `node_shell_namespace`, so a checked-out repository
   can't loosen a guard, add a command, name a program for the assistant to
   run, or pick the image of a privileged pod.
5. `$B9S_CONFIG_TOML`: TOML text, so any key can come from the environment
6. `--config FILE`, repeatable

Tables merge recursively and scalars and arrays replace, so a fragment can add
one context or change one field. `b9s config show` prints the merged result
and the layers it came from; `b9s config show --origins` prints which layer
(or profile) set each value. The TUI watches these files and applies changes
as you save them (key bindings, your commands, `[ui]`, a context's guards).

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
assistant = "off"       # the assistant here: "off", "read" or "full"

[context.dev]
node_shell = true       # allow the node shell (a privileged pod; off by default)

# `*` and `?` match context names. Matching patterns apply before the exact
# entry, and a guard a pattern turns on stays on.
[context."*prod*"]
extends = ["guarded"]

[aliases]
dp = "deployments"

[ui]
color = "256"           # auto, truecolor, 256, 16, none
log_lines = 50000
metrics_secs = 15       # how often CPU and memory are sampled
cpu_warn = 70           # tint CPU use at or above this % (of request, limit, allocatable)
mem_warn = 90           # the same for memory
metrics_history = 60    # samples the overview's sparklines keep
node_shell_image = "busybox:1.36"   # the node shell's image (not from project files)
node_shell_namespace = "default"    # where its pod runs (not from project files)
auto_port_forwards = false          # `f` starts the forwards a pod's annotation declares

[logs]
wrap = "soft"           # long lines: "off" (cut), "soft" (at words), "hard"

[keys.resources]
x = "delete"            # `b9s config keys` lists every action

# Custom columns per kind (k9s's views.yaml): a kind by name, short name or
# plural.group. Named columns (the server's or b9s's) are kept in this
# order, HEADER:jsonpath adds one; |R right-aligns, |N sorts as numbers,
# |W shows it only in wide mode, |H hides it.
[views.pods]
columns = ["NAME", "READY", "IMAGE:.spec.containers[*].image", "TEAM:.metadata.labels.team|R", "AGE"]

# Keys that jump somewhere (global, never from project files): a kind with
# an optional -n <namespace> (or -A) and a filter, or a palette command.
[hotkeys.shop-web]
key = "shift+1"
command = "po -n shop name:web*"
description = "The shop's web pods"

# Your own commands (k9s's plugins); see "Your commands" below.
[commands.top-pod]
key = "ctrl+t"
kinds = ["pods"]
description = "kubectl top for the pod"
command = ["kubectl", "top", "pod", "{name}", "-n", "{namespace}", "--context", "{context}"]
mode = "background"
confirm = false
```

From the environment:

```sh
B9S_CONFIG_TOML='ui.color = "16"' b9s
B9S_CONFIG_TOML='context.dev.namespace = "shop"' b9s get pods
B9S_CONFIG=~/work/b9s.toml b9s     # another user file (its config.d/ too)
```

`B9S_CONFIG` and `B9S_CONFIG_TOML` follow bmux's and bcode's
`<APP>_CONFIG`/`<APP>_CONFIG_TOML` convention (`B9S_CONTEXT` is `--context`);
no other `B9S_*` variable is read as configuration. State (saved filters,
window layout, sessions, saved logs) lives in `~/.local/state/b9s`
(`$XDG_STATE_HOME/b9s`).

## The TUI

| Tab | What |
|---|---|
| 1 Resources | any kind (CRDs included) as a live table with the server's own columns, a namespace sidebar, and a detail pane (Describe, YAML, Events, and Logs and Shell where they apply); `V` turns it into the graph |
| 2 Events | the namespace's events, newest first, with a detail |
| 3 Port forwards | the forwards started from b9s: traffic, uptime, stop, restart, copy or open the URL |
| 4 Overview | the context and namespace at a glance: server, nodes (ready, cordoned), pods by phase, CPU and memory, and what is wrong |

The first three tabs kept their keys when the overview arrived, so `1`–`3`
are where they have always been; `0` is k9s's "every namespace".

Tables update as the cluster changes (a reflector per open kind: list, then
watch, relisting on a 410, reconnecting with backoff) and show the kind,
the namespace, how many rows match, and how old the data is in the title.
`:` (or the header's ☰ button) is k9s's command bar and bdag's palette in
one: `:po`, `:deploy`, any kind by name, short name or alias, `ctx ` for
contexts, `ns ` for namespaces, saved filters, your commands, and every
action that works on the current screen, with its key alongside. `C` and
`N` open it at `ctx ` and `ns `.

**Filters.** `/` filters the table with terms: `name:*api*`,
`label:app=web`, `status:crashloop`, `node:node-1`, `restarts:>3`,
`age:<1h`, `ns:shop`, `!term` to negate, plain words to fuzzy-match names,
`@label` for a saved filter. While you type, a helper above the box shows
how many rows match, anything it can't use (flagged ⚠ instead of being
ignored), and suggestions from live values with their counts (namespaces,
statuses, nodes, labels); `↓`/`↑` choose, `tab` completes, `enter` keeps the
filter. The events screen has its own terms (`type:warning`,
`reason:BackOff`, `kind:Pod`, `obj:web`).

**Saved filters.** `ctrl+s` saves the filter under a label (★), in an
editor with the label, the filter and a description, previewing what it
selects; the filter row shows ★ and the label whenever the filter is a
saved one. `alt+f` opens the saved filters: `enter` applies one, `e` edits,
`n` makes a new one, `d` twice deletes. Saved filters are kept in the state
file and shared by every context; to declare them (in dotfiles, or a
project's `b9s.toml`), write `filters.toml`:

```toml
[resources.crashing]
filter = "status:crashloop restarts:>3"
description = "pods that keep restarting"

[events.prod-warnings]
filter = "type:warning"
contexts = ["prod"]            # only in these contexts
```

`b9s filters` lists them; `@label` uses one inside another filter.

**Keys.** Every key is configurable and nothing is hard-wired: the hints,
the help screen and the palette all show what is bound, and `?` opens help
at the section for what is on screen. `b9s config keys` prints every scope
and action with its keys. Defaults follow k9s where they do not clash with
bdag's shell: `d` describes, `Y` shows YAML (`y` copies), `E` events, `o`
sorts by the next column (`alt+o` reverses; a header click sorts by it),
`w` shows every column, `l` logs, `s` a shell, `a` attaches, `f` forwards a
port, `r` refreshes.

```toml
[keys.resources]
x = "describe"           # x describes; d no longer does
V = ""                   # unbind V (uppercase means shift)
"alt+t" = "command.top-pod"   # bind one of your commands

[keys.global]
"ctrl+w m" = "pane-maximize"
```

**Marks.** `space` marks a row (or ctrl+click), `S` extends a range from the
anchor (or alt+click), ctrl+drag marks a run of rows, `O` shows only the
marked rows, `y` copies their names, `esc` clears them. Writes, logs and
your commands act on the marked rows when there are any.

**Metrics.** With `metrics-server` in the cluster, pod tables add `CPU MEM
%CPU/R %CPU/L %MEM/R %MEM/L` (use against the containers' summed requests
and limits) and node tables `CPU MEM %CPU %MEM` (against allocatable),
before Age, as k9s has them. They sort like any column, and percentages at
or above `[ui] cpu_warn` / `mem_warn` are tinted (a limit at 100% in red).
Metrics are polled every `[ui] metrics_secs`, only while a pods or nodes
table or the overview is on screen. Without `metrics-server` the columns are
left out.

**The overview.** `4` summarizes the current context and namespace: the
server's version, nodes (how many are ready, cordoned, not ready), pods by
phase as bars, cluster CPU and memory (used beside requested, of
allocatable) with sparklines of the last samples, and each node the same
way. The problems list beside it has workloads that are not fully available,
pods crash-looping or failing to pull their image (with their restarts),
failed jobs, pending claims and nodes that are not ready, worst first;
`enter` (or a double-click) shows the object in its table, `V` in the graph,
and the filter box narrows the list. Below it are the latest Warning
events. It reads through the same reflectors as the tables (Warning events
only); kinds the server forbids are left out and named, and without
`metrics-server` it says "metrics unavailable".

**The graph.** `V` on any table swaps it for a graph of what the scope and
filter select: what owns, selects, routes to and uses what (owner
references, Service, PDB, NetworkPolicy and HPA selectors, Ingress and
Gateway API routes, ConfigMaps, Secrets, claims and accounts a pod uses, and
Helm releases owning what they manage), laid out by app within each
namespace. Where the Gateway API's CRDs are installed, a GatewayClass routes
to its Gateways, a Gateway to the HTTP, gRPC, TCP, TLS and UDP routes whose
`parentRefs` name it, and each route to its backend Services. The filter box reads as a selection:
empty, it shows the table's kind and everything connected to it;
`+deploy/web+` shows everything upstream and downstream of it. Zoom is
continuous (scroll or `+`/`-`), and nodes go from a density map to pills to
cards; failing objects tint their edges. `hjkl` moves to the nearest object,
`HJKL` pans, `0` fits, `.` focuses the selection, `F` fits its lineage, `t`
dims everything else, `z` folds an app (`alt+z` a namespace, `Z`
everything), `ctrl+f` finds an object. `ctrl+g` then `o`/`s`/`r`/`u`
toggles an edge kind and `ctrl+g n` the Nodes layer. Secrets and ConfigMaps
are listed as metadata only, so their contents never reach the graph.

**Logs, shells, port-forwards.** Logs and shells are tabs of the detail
pane, beside Describe, YAML and Events: Logs for pods and what runs or
selects pods (deployments, statefulsets, daemonsets, replicasets, jobs,
cronjobs, services), Shell for pods; a CronJob's logs are its most recent
Job's pods. `l` shows the Logs tab (opening the detail if it
was closed) and streams the selection: a pod, a workload's pods merged by
timestamp (each line prefixed with its pod), or the marked rows. The tab
follows the selection: once it has stayed on a row for a moment, the tab
streams that row's logs, so scrolling through a table does not open a
stream a row; leaving the tab, the screen or closing the detail stops the
stream. With the tab focused, `f` follows (scrolling up pauses), `w` cycles
long lines between cut (`shift+←`/`shift+→` scroll sideways), wrapped at
words and wrapped at the edge, `t` shows times, `p` the previous container,
`c` picks the container, `s` how far back, `/` queries (`n`/`N`, `m` only
matching lines), `ctrl+s` saves and `y` copies. See **Logs** below for
levels, structured lines and the query language. When one container restarts, only its stream is
opened again (from its last line, with a note); the others go on. `s` opens
a shell in the pod and `a` attaches, in the Shell tab, a terminal inside b9s
(bash where the image has it, else sh; `[ui] shell` changes it): every key
goes to it but `ctrl+]`, which gives the keyboard back, and `alt+[`/`alt+]`
switch between the pod's sessions. Sessions keep running when the selection
moves on; the tab shows the selected pod's session, or which keys open one.
`alt+o` pops the logs or a session out into its own pane beside the detail,
pinned to what it shows (the detail goes on following the selection);
`alt+o` there puts it back, and closing that pane ends it. The Shell pane
(popped-out shells, your commands' panes, the assistant's execs) stays on
every screen while it has sessions. Every terminal keeps a scrollback
(`[ui] shell_scrollback`, 5000 rows): `shift+pageup` (or the wheel) enters
scroll mode, where keys go to b9s again: `pageup`/`pagedown`, `j`/`k`, `g`/`G`
scroll, `/` searches the history (`n`/`N` the next and previous match,
highlighted), `y` copies the rows on screen, and `esc` or `q` goes back to
the live screen. `f` forwards a
local port to a pod, a Service or a workload (with a dialog for the ports);
forwards are listed on tab 3 and in the header, and stop when b9s quits or
the context changes.

**Logs.** Each line is read once, as it arrives. Its level comes only from
formats that state it exactly: JSON lines (`level`, `lvl`, `severity`,
`log.level`, `severityText`, `@l`, `levelname`; OpenTelemetry
`severityNumber`; bunyan and pino numeric `level`), logfmt lines with a
`level` or `lvl` key, and klog (`E1213 10:00:00.000001 1 file.go:42] …`, as
every Kubernetes component writes). A line in no known format gets no
level; b9s never guesses from words like `ERROR` in plain text. Each line
gets a level gutter (`ERR`, `WRN`, `INF`, `DBG`, `TRC`, `FTL`); errors tint
their message and warnings subtly. JSON, logfmt and klog lines show
compactly, `time message key=value …` (a klog line's `file:line` last and
dim; `v` shows them as written), and `enter` (or a
double click) expands a line into its fields, objects pretty-printed. The
title counts errors and warnings (`E 3 · W 12`); `}` and `{` go to the next
and previous one. ANSI colors from the app still show.

The query box (`/`) takes:

| Term | Matches lines |
|---|---|
| `timeout` | containing it (ignoring case unless it has an uppercase letter) |
| `"connection reset"` | containing the phrase |
| `/5\d\d/` | the regex matches (regex 1.x syntax, linear time; `(?i)` ignores case) |
| `level:warn` | warn and above; `level:=warn` exactly; `level:error,fatal` either; `level:<info` |
| `pod:web-*`, `container:app` | from matching pods or containers (`*`, `?`; without either, containing it) |
| `f.status:5*` | whose field matches the glob (exactly, ignoring case, without wildcards); `f.user:*` has the field |
| `f.ms:>100` | whose field compares (`<`, `<=`, `>`, `>=`; numbers when both are) |
| `!term` | not matching the term |
| `a b \| c` | `a` and `b`, or `c` (`\|` with spaces around it) |
| `@label` | a saved query from `[filters.logs.<label>]` |

Matches are highlighted; `n`/`N` jump between them and `m` shows only
them. A bad regex says where (`unclosed group at column 3`) and the rest
of the query still applies. Suggestions come from the levels, pods,
containers, field keys and values the buffer has seen.

An app whose lines are in another format can declare it; rules match in
order and the first decides for a container (project `b9s.toml` files may
set them too, since they only change how lines are shown):

```toml
[[logs.formats]]
namespace = "shop"          # globs, all optional
pod = "web-*"
container = "app"
labels = { app = "web" }
format = "regex"            # "auto", "json", "logfmt", "klog", "regex", "none"
pattern = '^(?<time>\S+) \[(?<level>\w+)\] (?<msg>.*)$'   # level, time, msg; other named groups are fields
levels = { error = ["ERR", "E"], warn = ["WRN"] }          # extra spellings

[filters.logs.slow]
filter = "f.ms:>500 | timeout"
```

A rule that cannot be used (a bad pattern, an unknown level) is reported
with its file and position (`b9s config show` lists the warnings) and
skipped.

**Helm releases.** `:helm` (or `:releases`) lists every Helm 3 release in
the namespace (or all of them) live: name, revision, status, chart, app
version and when it was last updated. b9s reads Helm's own storage, the
`sh.helm.release.v1.*` Secrets (or ConfigMaps, with the configmap driver),
as metadata only, so listing never reads a release's contents; Chart and
App Version fill in once a release's detail has been opened. Opening the
detail decodes every revision it keeps (in memory only: values and
manifests can hold secrets, so they are never written to disk or the
session, never logged, and dropped when the selection moves). Its tabs:
Summary (`d`: status, chart, times, notes), History (`alt+h`: every
revision), Values (`v`: what was supplied; `alt+v` every value, computed
with the chart's defaults), Manifest (`M`, highlighted) and Diff (`D`: the
latest revision against the one before; `alt+m` switches between manifests
and values, `alt+b` picks the other revision). `X` uninstalls a release:
the objects its manifest lists (except those annotated
`helm.sh/resource-policy: keep`), then its storage, each delete dry-run and
listed first; its history is kept if anything fails. `alt+r` rolls back to
a revision you choose, as Helm does: it records the next revision
(`pending-rollback`, "Rollback to N"), applies that revision's manifest by
server-side apply as b9s (taking fields other managers hold, as Helm's
update does) with each object's diff in the preview, deletes what the
current revision has and that one does not, then marks the old revision
`superseded` and the new one `deployed` (or `failed`). Hooks are not run,
as with `--no-hooks`. In the graph, a release owns what it manages (label
`app.kubernetes.io/managed-by=Helm` and the `meta.helm.sh/release-*`
annotations) and uses its storage Secrets.

**Argo CD and Argo Rollouts.** Where discovery finds their CRDs
(`argoproj.io`), b9s reads them through the Kubernetes API (never Argo
CD's own API server); without them nothing below shows. Every write is
previewed with the server's dry run and confirmed like any other
(protected contexts need the name typed, `--read-only` refuses).

- `:applications` (`:apps`) shows each app's sync, health, revision (a
  chart's version for Helm sources), last sync, policy (`auto · heal ·
  prune`, or `manual`), project, destination and how many of its objects
  are out of sync, tinted. Its detail has Summary (`I`: sources,
  destination, sync policy, conditions, the operation and each object's
  last sync result), Resources (`M`: what the app manages, with sync and
  health, hooks and prune candidates marked; `enter` jumps to the object's
  row, `space` marks rows for a sync of those alone) and History (`alt+h`:
  newest first). An ApplicationSet's Summary lists its generators and its
  apps with their sync and health.
- Any table whose rows Argo CD manages gets an `ARGO` column (`web ·
  OutOfSync`). b9s works out which app manages an object as Argo CD does:
  the `argocd.argoproj.io/tracking-id` annotation, or the
  `app.kubernetes.io/instance` label when `argocd-cm`'s
  `application.resourceTrackingMethod` is `label` (b9s reads `argocd-cm`
  once per connection; without it, Argo CD's default, the annotation).
- A write to a managed object says what Argo CD will do about it: with
  self-heal on, Argo reverts it; otherwise the app shows OutOfSync until
  git matches; a delete without automated prune comes back on the next
  sync. A bulk confirmation names each app once.
- In the graph, an Application owns what it manages and uses its
  AppProject; an app folds into a zone like a namespace.
- The overview lists apps that are Degraded, Missing or Unknown, whose
  operation failed, or that are OutOfSync (with automated sync on, only
  after five minutes, so a sync in flight is not noise), and
  ApplicationSets with errors.
- `alt+g` refreshes (the `argocd.argoproj.io/refresh` annotation; `alt+h`
  in the confirmation makes it hard). `alt+y` syncs as `argocd app sync`
  does, by setting the app's `operation` (refused while one is running);
  the preview lists what is out of sync and what pruning would delete, and
  `alt+r` (prune), `alt+d` (Argo CD's dry run), `alt+a` (apply only),
  `alt+f` (force) and `alt+v` (a revision) change it. With rows marked in
  the Resources tab, only those sync. b9s follows the sync to its end (the
  header counts it, a notification says how it ended). `alt+r` rolls back
  to a history entry you pick, as `argocd app rollback` does; Argo CD
  refuses that while automated sync is on, so b9s offers to turn auto-sync
  off first, as a separate confirmed write. `alt+t`, `alt+e` and `alt+p`
  turn auto-sync, self-heal and auto-prune on or off (merge patches of
  `spec.syncPolicy`, the diff shown). `alt+q` terminates a running sync
  (the operation's phase set to `Terminating`, as Argo CD's API server
  does).
- `:rollouts` shows each Rollout's strategy, status and message, step
  `x/y` and canary weight, replicas, the stable and canary pod hashes and
  images. Its detail has Steps (`I`: the canary steps with the current one
  marked, or a blue-green rollout's active and preview Services; the
  traffic routing) and Analysis (`K`: its AnalysisRuns with each metric's
  phase, counts, last values and message). In the graph, a Rollout owns
  its ReplicaSets and AnalysisRuns, routes through its stable, canary,
  active and preview Services, and uses its traffic routing (the NGINX or
  ALB Ingress, Istio VirtualServices and DestinationRules, an SMI
  TrafficSplit, Gateway API routes and the other routers' objects) and its
  AnalysisTemplates.
- On a Rollout (or several marked), each does what `kubectl argo rollouts`
  does: `p` promotes (the next step, or past the pause), `P` promotes
  fully, `alt+q` aborts, `alt+y` retries an aborted update, `ctrl+z`
  pauses, `ctrl+r` resumes a rollout paused by hand, `alt+r` undoes to the
  previous revision, `R` restarts (`spec.restartAt`) and `i` sets an
  image. Status changes go through the status subresource (falling back
  to the object where the CRD has none), as the plugin does. Rollouts
  started or promoted from b9s are followed to Healthy, Degraded or
  Aborted. The overview lists rollouts paused for promotion, degraded or
  aborted, and failed AnalysisRuns.
- `l` on a Rollout merges its pods' logs; `revision:canary` (or `stable`,
  `preview`, `old`) in the logs query keeps one side.
- Not yet: diffing an app against git (that needs Argo CD's API server).

**RBAC.** `:rbac` lists every rule of every Role and ClusterRole (in the
namespace, and every ClusterRole), one row per rule: its API groups,
resources and verbs, the subjects it is granted to and the bindings that
grant it; its detail is the role. `alt+w` asks who can (`verb resource
[name] [-n ns | -A]`, such as `delete pods -n shop` or `get pods/log`):
b9s reads every role and binding and lists each subject with the binding,
role and rule that allow it, following the API server's rules (wildcards,
`*/subresource`, `resourceNames`, a RoleBinding granting only in its
namespace, aggregated ClusterRoles as the server materializes them).
`alt+c` asks what a subject can do (`User alice`, `Group devs`,
`ServiceAccount shop/web`, prefilled from a ServiceAccount or `:rbac` row),
counting the groups a ServiceAccount is in. `alt+i` asks the server "can
I" (a `SelfSubjectAccessReview`, and with `-n` a
`SelfSubjectRulesReview` of everything you may do there). Reviews store
nothing, so they run without a confirmation, even read-only. Who-can and
what-can see RBAC only: webhook authorizers and `system:masters` are
outside it, and the answer says so.

**Apply.** `A` (or `:apply <path>`) applies a manifest file or a directory
(its `.yaml`, `.yml` and `.json` files, recursively; `---` documents and
`kind: List` are read; kustomize is not built) by server-side apply as
`b9s`. The preview is the server's dry run of every object: `create`,
`configure` with its diff against the live object, or `unchanged`. A field
another manager owns is a conflict: the preview names the manager and the
field and blocks confirming until `alt+f` forces it.

**Containers.** `enter` on a pod lists its containers: init (and
sidecar), regular and ephemeral ones, marked as such, with the image,
ready, state (reason and exit code), restarts, the last termination,
probes (`L:http:8080/healthz R:tcp:5432 S:exec`), ports, requests and
limits, and CPU and memory (and their % of requests and limits) where
metrics-server answers. `l`, `s`, `a` and `f` act on the row's container
with no picker; the detail shows the pod. Entering it is a step in
history: `esc` (once nothing else is left to clear), `[` or `1` go back
to the table it came from, at the pod, and `]` goes in again. `enter`
elsewhere still opens the detail (on a container row too).

**Workloads.** `:workloads` (`:wk`) lists Deployments, StatefulSets,
DaemonSets, ReplicaSets no one owns, Jobs and CronJobs together: kind,
name (namespace across every namespace), ready of wanted, a status
(healthy, progressing, degraded, failed, suspended) and age, filterable like
any table. `enter` jumps to the row's own kind at it, `V` shows the graph
of every workload kind and what connects to them, and the writes of the
row's kind work from here.

**Custom columns.** `[views."<kind>"]` (see above) chooses a kind's
columns. A `JSONPath` column reads each row's object (fields, `[n]`, `[*]`,
`..`); the rows carry their objects already, so it costs no request. A
named column the table lacks is left out, with a warning that says where
the view was set. A Secret's values reach a column only as
`<redacted, N bytes>`.

**Used by.** `U` on a Secret, ConfigMap, claim, ServiceAccount,
PriorityClass or StorageClass lists what uses it: the pods, and the
workloads whose pod templates reference it, with how (env, envFrom,
volume, projected volume, imagePullSecrets, serviceAccountName,
priorityClassName, volumeClaimTemplates, storageClassName). `enter` jumps
to one; the first entry shows it in the graph (`+secret/web-tls`).

**Saved tables and logs.** `alt+x` saves the table shown (the filtered
rows in their order, with the columns shown) as CSV under the state
directory's `dumps/<context>/`; the toast says where. Secret values never
reach a file. `ctrl+x` (`:dumps`, `:sd`) lists the saved tables and logs:
`enter` views one in b9s, `o` opens it in `$PAGER` (else `less`), `x`
deletes it (after a yes), `y` copies its path.

**Hotkeys.** `[hotkeys.<name>]` binds a global key to a palette command:
a kind with an optional namespace and filter (`po -n shop name:web*`,
`deploy -A`) or a command by name (`overview`, `dumps`). They are listed in
help and the palette, and are never read from project files.

**Port-forwards from annotations.** A pod or Service may declare its
forwards, as k9s reads them: `k9scli.io/auto-port-forwards` (or
`b9s.io/port-forwards`) set to `[container::][local:]remote,...`. `f` then
opens the dialog filled in from the first (the toast lists the rest); with
`[ui] auto_port_forwards = true` it starts every one at once and says which
started (a protected context still asks, with the dialog).

**Node shell.** `s` on a Node starts a root shell on it, as k9s's node
shell does: a privileged pod on that node (`hostPID`, `hostNetwork`,
`hostIPC`, `privileged`, running `nsenter -t 1 -m -u -i -n -p -- sh`, image
`[ui] node_shell_image`, default `busybox:1.36`, in `[ui]
node_shell_namespace`, default `default`), attached in b9s's terminal. It
is off unless the context allows it (`node_shell = true`; `s` says how). It
is a write: the confirmation says it creates a privileged pod on the node
and shows the pod as the server's dry run of the create returns it;
protected contexts need the name typed and read-only refuses it. The
assistant cannot start one. The pod (labelled `b9s.dev/node-shell=true`)
is deleted when the shell ends or closes, and when b9s exits (best effort:
`kubectl get pods -A -l b9s.dev/node-shell=true` finds a leftover).

**Signing in.** Contexts that sign in through an exec plugin (EKS's
`aws eks get-token` with `AWS_PROFILE` in the kubeconfig user's `env`) stop
working when the AWS SSO session expires. b9s recognizes the AWS CLI's
message ("Token has expired and refresh failed", "The SSO session
associated with this profile has expired", "Error loading SSO Token", …)
and stops running the failing plugin until you have signed in, so the
reconnecting tables don't start it on every retry. Then, once per expiry:

* **The question.** "Sign in again?" says which context and AWS profile,
  what failed, and what signing in runs (`aws sso login --profile <the
  plugin's profile>`). `enter` signs in, `esc` is "not now", `alt+a` signs
  in and says how never to be asked (`when = "auto"`; b9s writes nothing).
* **The pane.** The command runs in a tab of the Shell pane (`⟲ sign in ·
  dev · aws sso login …`), as an argv without a shell, with your
  environment plus the plugin's `env` (so `AWS_PROFILE` matches), so the
  device code, the URL and any prompt are visible. When it exits 0, b9s
  runs the plugin again, reconnects (or restarts its tables), says "Signed
  in to dev", and closes the tab after 2 s unless you are scrolling it.
  Otherwise the tab keeps its status line (`enter` signs in again) and the
  badge stays. Signing in is not a cluster write: it works read-only and
  in protected contexts without typing the name.
* **The badge.** Until then the header shows `⚠ sign in` (a click, the
  palette's "sign in" or `W` asks again), and "Can't reach" and failing
  tables get a Sign in button.
* **Before it expires.** Once a minute b9s reads when the profile's SSO
  sign-in expires (`~/.aws/config` or `$AWS_CONFIG_FILE`: the profile's
  `sso_session`, or a legacy `sso_start_url`; then `expiresAt` only from
  `~/.aws/sso/cache/<sha1 of the session name or start URL>.json`, never the
  token). Within `warn_before` the header says `⚠ SSO expires in 12m`;
  past it, signing in is needed before the plugin fails. A session with a
  refresh token (every `sso_session` profile) renews its access token
  itself until the session ends, and that end is not recorded locally, so
  b9s shows nothing for it and relies on the plugin's failure; `b9s
  doctor` prints what is known either way.

```toml
[sign_in]                 # every context (not from project files)
when = "ask"              # "ask", "auto" (sign in at once) or "never" (only say how)
warn_before = "15m"       # "0" turns the warning off

[context.prod.sign_in]    # per context; patterns work as for the other settings
command = ["aws", "sso", "login", "--sso-session", "shop-prod"]
```

A configured `command` replaces `aws sso login`; for a plugin other than
the AWS CLI (whose failures b9s can't read) any plugin failure then offers
it. `b9s get`, `apply` and `doctor` do the same on a terminal (`ask`
asks `[Y/n]`, `auto` signs in, then they retry once); without a terminal,
or with `never`, they print the error, which names the command.

**Writes and protected contexts.** Delete (`ctrl+d`, `alt+k` to force),
edit in `$EDITOR` (`e`), scale (`alt+s`), rollout restart (`R`), set image
(`i`), label and annotate (`alt+l`, `alt+a`), trigger a CronJob (`t`),
suspend and resume CronJobs (`ctrl+z`, `ctrl+r`: a merge patch of
`spec.suspend`, each to the CronJobs it changes on the marked rows; a
suspended CronJob's Suspend cell is tinted),
cordon, uncordon and drain a node (`c`, `u`, `alt+d`), evict a pod
(`alt+e`), reveal a Secret for 60 s (`x`). Every write shows what it will do
first: b9s asks the server for a dry run and the confirmation shows its
answer (`replicas 3 → 5`, the pods a delete cascades to, a drain's plan and
what blocks it, an edit's diff); a refusal blocks confirming. On the marked
rows, one confirmation lists every object and the writes run together. In a
protected context the context's name must be typed; `--read-only` or
`read_only = true` refuses writes and shells outright. Rollouts and jobs you
start are followed in the header (`⟳ 1 rollout`) and announced when they
finish, with a desktop notification when the terminal is in the background
(`[ui] notify = false` turns that off).

**Your commands.** `[commands.<name>]` adds a command (k9s's plugins). It is
in the palette, in help under "Your commands", and in the right-click menu
of the kinds it applies to, and runs on its `key` when it has one:

```toml
[commands.describe-less]
key = "ctrl+l"                       # optional; resources scope unless `scope` says
kinds = ["pods", "deploy"]           # kinds, short names, plural.group; "*" (the default) is every kind
description = "kubectl describe, paged"
command = ["sh", "-c", "kubectl describe {resource} {name} -n {namespace} --context {context} | less"]
mode = "foreground"                  # foreground (the default), background, pane
confirm = true                       # ask first (the default)
protected = "typed"                  # in protected contexts: typed (the default) or deny

[commands.rollout-status]
kinds = ["deploy"]
description = "Watch the marked rollouts"
command = ["kubectl", "rollout", "status", "{selection}", "-n", "{namespace}"]
mode = "pane"                        # in a terminal pane inside b9s
```

Arguments take `{context}`, `{namespace}`, `{name}`, `{kind}`, `{group}`,
`{version}`, `{resource}` (the plural), `{uid}`, `{labels.<key>}` and
`{selection}` (the marked rows as `plural[.group]/name`; an argument that is
exactly `{selection}` becomes one argument per row); `{{` and `}}` are
braces. Unknown variables are reported when the config loads, and a broken
command is not offered. Commands run without a shell (use `sh -c` for
pipes), with `KUBECONFIG`, `B9S_CONTEXT` and `B9S_NAMESPACE` set.
`foreground` hands the terminal to the command until it exits. `pane` runs
it on a local pseudo-terminal in a tab of the Shell pane, beside the
screen, drawn as a pod shell is: it has the keyboard while it runs (`ctrl+]`
gives it back), follows the pane's size, and `alt+o` maximizes the pane.
When it exits, the pane keeps its screen and scrollback with a status line
(`exited (code 3)`): `enter` runs it again (asking again, as configured)
in the same tab, and `esc` closes it. `background` runs it without a
terminal and toasts how it ended with its first lines of output; `alt+u`
(the palette's "Command runs") lists the past runs, newest first, with
their target, start time, duration and exit status, and `enter` shows one's
output in the pager (stdout and stderr as they came, colors kept, the last
5000 lines). Runs are kept in memory only, the last 50. A command asks first unless
`confirm = false`; in a protected context it needs the context's name typed
(or never runs, with `protected = "deny"`); a read-only context runs only
commands with `confirm = false`, which are declared safe. Commands are never
read from project files.

**The assistant.** `ctrl+k` docks an assistant on the right of every
screen: Bcode conversations (the Bcode built into b9s, or an installed one)
with b9s's Kubernetes tools. Ask "why is web crash-looping?" and it reads
what you are looking at, then the objects, events, logs and graph it needs,
and answers; when it proposes a fix, the fix goes through b9s's own
preview → confirm → execute, with the context's name typed where the
context is protected.

- Keys (all rebindable, scopes `assistant` and `permission`): `ctrl+k`
  opens and closes the dock (inside a text box `ctrl+k` still deletes to the
  end; Kill moved to `alt+k`); `enter` sends; `esc` stops the answer, or
  leaves the dock; `alt+n` a new conversation; `alt+h` past conversations
  (`alt+d` twice deletes one); `alt+m` the model (`tab` there steps its
  reasoning effort); `shift+tab` the effort; `alt+t` shows the model's
  reasoning; `pageup`/`pagedown` scroll; `alt+←`/`alt+→` resize. When Bcode
  asks permission for one of its own tools, the dock opens on the prompt:
  `y`/`enter` allows once, `a` always, `n`/`esc` denies, `d` never.
- Reads (`b9s.*`, Bcode never asks for these): the screen, open (take your
  screen to a kind, an object's Detail tab, the graph with a selection; never
  another context), list kinds, list (with selectors or a b9s filter), get
  (YAML, `managedFields` dropped), describe, events (warnings first), logs
  (a pod, a workload's or CronJob's pods; levels parsed as the Logs tab
  parses them, with a logs query), related (graph selection syntax,
  `+deploy/web+`), used by (what uses a Secret, ConfigMap, claim,
  ServiceAccount, PriorityClass or StorageClass, and how; names only),
  problems (the overview's), metrics, who can / what can / can I, Helm
  releases and their history, saved filters, port-forwards, and where Argo
  is installed, Argo CD apps (one in detail: managed objects, history) and
  Argo Rollouts (steps, AnalysisRuns).
- Writes, each previewed with the server's dry run and confirmed by you in
  b9s (several of the same write asked for together share one
  confirmation): delete, scale, rollout restart, set image, label, annotate,
  patch (a JSON merge patch, shown as a diff), apply, trigger, suspend and
  resume a CronJob, cordon, uncordon, drain, evict, start and stop a port-forward, Helm
  rollback and uninstall, Argo CD refresh, sync, rollback and auto-sync,
  Argo Rollouts promote, abort, retry, pause and resume, and running a command in a container (asked every
  time, like a shell; its output goes back to the assistant). While it
  runs, b9s shows it live in a read-only tab of the Shell pane titled with
  the pod, container and command, which keeps the output and exit status
  when it ends (display only: closing the tab does not stop it;
  `[assistant] show_exec = false` turns the tab off).
- What the model sees: a short summary of the screen with each message (the
  context and whether it is protected, the namespace, tab, kind and filter,
  the selected object, the Detail tab, the logs' query and level counts,
  marked rows, what you did recently), the log lines in view when the Logs
  tab is open, and what its tools return. **Never sent:** Secret values
  (keys stay; each value becomes `<redacted, N bytes>`, in every tool's
  result and in what the app describes), a Secret you revealed in the
  detail, Helm release values and manifests, and dry-run diffs of Secrets
  and Helm releases. The variables your kubeconfig's exec plugins get, and
  any whose name marks a credential (`*_TOKEN`, `*SECRET*`, `*PASSWORD*`,
  cloud keys), are withheld from Bcode and every command it runs. **Sent:**
  ConfigMaps, logs, events and every other object as the API returns it,
  and a command's output when you confirmed running it.
- Access per context: `[context.<name>] assistant = "off" | "read" |
  "full"` (patterns too; like the other guards a narrower entry can only
  narrow it). Protected contexts default to `read`, others to `full`. At
  `read` every write is refused; at `off` every tool is, so nothing from
  that context reaches the model. b9s checks the level twice: in the tools,
  and again in the app before it shows a confirmation.

```toml
[assistant]
disabled = false
runtime = "auto"            # "auto" (an installed Bcode you name, else the built-in one), "installed", "embedded"
bcode = "~/bin/bcode"       # an installed Bcode (over it: --bcode, then BCODE_BIN)
instructions = "Namespaces ending in -canary take 5% of traffic."
instructions_file = "~/notes/clusters.md"
show_exec = true            # show the assistant's exec_command live in a Shell pane tab

[assistant.tools]           # Bcode's own tools beside b9s's (Bcode's permission rules still apply)
file_reads = true           # read the working directory (manifests, charts)
file_writes = false
shell = false               # kubectl in a shell would skip b9s's confirmations
web = true
extra = []                  # more Bcode tools by name

[context."*prod*"]
assistant = "read"
```

Conversations are Bcode sessions: they are kept by Bcode (`alt+h` lists
b9s's), open in `bcode tui` too, and use Bcode's models and sign-in. The
model and effort you choose are remembered. `b9s doctor` says which Bcode the
assistant would use. Built without the `assistant` feature
(`--no-default-features`), b9s has no dock.

**Panes.** Every panel is a window: drag the border between two to resize,
use the title-row controls (`┤ ▾ ⤢ × ├`: minimize to a strip, maximize,
close), or double-click a title to maximize. `ctrl+w o` maximizes, `z`
minimizes, `c` closes, `<`/`>` resize, `h`/`l` move focus, `=` resets, `r`
opens the layout menu to bring closed panes back. Sizes and window state
are saved in the state file. The mouse works everywhere: tabs, rows
(double-click opens), column headers (sort), palette entries, key hints, the
context badge; right-click opens what can be done with what is under the
pointer; the wheel scrolls whatever is under it.

**Appearance.** b9s uses bcode's themes: its palettes and profiles, your own
theme files, and b9s's own. `T` (or "appearance" in `:`) opens a live
picker: the whole UI restyles as you move, `enter` keeps it, `esc` restores,
`tab` reaches bcode's contrast and color controls. Until you choose, b9s
follows bcode's choice; `theme = "…"` pins a palette.

**Terminals.** b9s draws in as many colors as the terminal reports
(`COLORTERM`, `TERM`), honors `NO_COLOR` (highlights become reverse video),
and draws plain ASCII when the locale is not UTF-8 or on the Linux console.
`[ui] color = "auto" | "truecolor" | "256" | "16" | "none"` and
`glyphs = "auto" | "unicode" | "ascii"` override the detection.

b9s starts each context where you left it (screen, kind, namespace,
filters, the selected row).

## Scriptable commands

| Command | What |
|---|---|
| `b9s contexts` | the kubeconfig's contexts, the one b9s opens marked `*` (`--json`) |
| `b9s doctor` | which Bcode the assistant uses, the kubeconfig overrides given, then each step of reaching the cluster: kubeconfig, the context's cluster and user, when its AWS SSO sign-in expires, sign-in, version, discovery |
| `b9s get <kind> [name]` | like `kubectl get`: `-A`, `-l app=web`, `--field-selector`, `-o table\|wide\|json\|yaml\|name` |
| `b9s apply <path>` | server-side apply as b9s after printing the dry run (create, configure with its diff, unchanged); `--dry-run` stops there, `--force-conflicts` takes other managers' fields; `--read-only` refuses, and a protected context needs `--confirm-context <name>` |
| `b9s filters` | saved filters for the context (`--all`, `--json`) |
| `b9s config path\|init\|show\|keys` | the config's paths, a starter config, the merged config (`--origins`), every key binding and your commands |

Every command takes `--context`, `-n`, `--read-only`, `--config`,
`--kubeconfig <path>`, `--cluster <name>`, `--user <name>` (kubectl's
meanings) and `--bcode` (an installed Bcode for the assistant).

## Development

See `AGENTS.md` (the rules) and `docs/PLAN.md` (the design). `nix develop`,
then `cargo test --workspace`. Golden frames are in
`packages/app/snapshots` (`B9S_UPDATE_SNAPSHOTS=1` rewrites them); the
graph's and the table's performance baselines are in `packages/app/perf`
(`B9S_UPDATE_PERF=1` rewrites them, `B9S_PERF_NO_TIMING=1` skips the
timing check). A reachable context can be previewed headlessly, read-only:

```
B9S_PREVIEW_CONTEXT=<context> cargo test -p b9s_app live_preview -- --ignored --nocapture
```

(`B9S_PREVIEW_KIND=workloads` lists the workloads; `B9S_PREVIEW_CONTAINERS=1`
also opens the first pod's containers.)
