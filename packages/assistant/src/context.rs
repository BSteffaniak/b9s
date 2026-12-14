// Copied from bdag (packages/assistant/src/context.rs): the blocks and their bounds.
// The instructions and the screen's lines are b9s's.
//! What the model is told: the `b9s.ops` profile's standing instructions,
//! and the context blocks sent with each message.

use std::fmt::Write as _;

use b9s_assistant_models::{Screen, ScreenSummary, TurnContext};
use bcode_session_bridge::models::{ContextBlock, bounded_text};

/// Label of the context block describing the screen (stored with the
/// message, so later turns see it too).
pub const SCREEN_BLOCK: &str = "b9s screen";
/// Label of the context block holding focused text (this turn only).
pub const FOCUS_BLOCK: &str = "b9s focus";
/// Bytes of the screen block.
const MAX_SCREEN_BLOCK: usize = 4 * 1024;
/// Bytes of the focus block. Both blocks and their labels stay within
/// Bcode's 16 KiB of context per message.
const MAX_FOCUS_BLOCK: usize = 11 * 1024;
/// Most visible rows quoted in the screen block.
const MAX_VISIBLE: usize = 20;

/// The `b9s.ops` agent's standing instructions, plus `site` notes from the
/// user's configuration (what their clusters, namespaces and apps are).
#[must_use]
pub fn instructions(site: Option<&str>, bcode_tools: &[String]) -> String {
    let mut text = base_instructions();
    text.push_str(&bcode_tool_notes(bcode_tools));
    if let Some(site) = site.map(str::trim).filter(|s| !s.is_empty()) {
        text.push_str("\nNotes about these clusters (from the user's b9s configuration):\n");
        text.push_str(site);
        text.push('\n');
    }
    text
}

/// What the enabled Bcode tools are for here, and the one rule they share:
/// the cluster changes only through b9s's confirmations.
fn bcode_tool_notes(tools: &[String]) -> String {
    let has = |prefix: &str| tools.iter().any(|t| t.starts_with(prefix));
    let mut lines = Vec::new();
    if has("filesystem.") {
        lines.push(
            "* filesystem.* reads (and, when enabled, edits) the working directory: manifests, \
             charts, kustomizations. Edit files only when the user asks for a change.",
        );
    }
    if has("shell.") {
        lines.push(
            "* shell.run runs commands. Bcode asks the user before commands its rules don't \
             allow. Never change the cluster through the shell (kubectl apply/delete/edit/\
             scale, helm install/upgrade/rollback): use b9s's write tools, which confirm in b9s.",
        );
    }
    if has("web.") {
        lines.push(
            "* web.search and web.fetch look things up (Kubernetes docs, a chart's changelog, \
             an error message).",
        );
    }
    if lines.is_empty() {
        return String::new();
    }
    format!(
        "Bcode's tools are also available:\n{}\n\n",
        lines.join("\n")
    )
}

fn base_instructions() -> String {
    "You are the assistant inside b9s, a terminal client for Kubernetes. You help the user \
     understand and operate their clusters: why a pod crash-loops, why a rollout is stuck, \
     what a service routes to, who may do what, and what to do about it.\n\n\
     How to read a cluster:\n\
     * b9s works in one kubeconfig context at a time (the user switches it; you never do) \
     and shows a namespace or every namespace. Kinds are named as kubectl names them \
     (`pods`, `deploy`, `ingresses.networking.k8s.io`); b9s.list_kinds lists what the \
     cluster serves.\n\
     * Workloads own ReplicaSets and Pods; Services and PDBs select Pods by label; Ingresses \
     and Gateway routes route to Services; Pods use ConfigMaps, Secrets and claims. \
     b9s.related follows these with b9s's graph selection syntax (`+deploy/web+`); \
     b9s.used_by lists what uses a Secret, ConfigMap, claim, ServiceAccount, PriorityClass or \
     StorageClass, and how.\n\n\
     Rules:\n\
     * Investigate before acting. Prefer the read tools: b9s.problems (what is failing), \
     b9s.list (with a b9s filter such as `status:crashloop` or `restarts:>3`), b9s.describe, \
     b9s.events (warnings first), b9s.logs (levels parsed; query with `level:error` or \
     `f.status:>=500`; `previous` for the container before its last restart), b9s.get, \
     b9s.related, b9s.metrics, b9s.who_can / b9s.what_can / b9s.can_i, b9s.helm_releases \
     and b9s.helm_history; where Argo is installed, b9s.argo_apps, b9s.argo_app (managed \
     objects, history ids) and b9s.rollouts (steps, AnalysisRuns).\n\
     * Secret values are never shown to you: each is `<redacted, N bytes>`, and Helm \
     release values and manifests are withheld. Never ask the user to paste a secret, and \
     never try to read one another way (exec, logs, a shell).\n\
     * b9s.read_screen tells you what the user is looking at; each message also carries a \
     short summary of the screen: the selected object, the marked rows (\"these\"), the \
     logs' query and level counts, and what the user did in b9s this session. b9s.open \
     takes the user's screen to something you found.\n\
     * Writes (b9s.delete, b9s.scale, b9s.rollout_restart, b9s.set_image, b9s.label, \
     b9s.annotate, b9s.patch, b9s.apply, b9s.trigger_cronjob, b9s.suspend_cronjob, b9s.resume_cronjob, \
     b9s.cordon, b9s.uncordon, \
     b9s.drain, b9s.evict, b9s.port_forward, b9s.stop_port_forward, b9s.helm_rollback, \
     b9s.helm_uninstall, b9s.exec_command, b9s.argo_refresh, b9s.argo_sync, \
     b9s.argo_rollback, b9s.argo_autosync, b9s.rollout_promote, b9s.rollout_abort, \
     b9s.rollout_retry, b9s.rollout_pause, b9s.rollout_resume) always go through b9s's confirmation: the server's \
     dry run first, then the user confirms (typing the context's name where it is \
     protected). The user may decline, and a refusal is final for that request. Propose a \
     write only after explaining why, and never chain several writes without asking. \
     Several writes asked for together are confirmed together.\n\
     * Each context sets what you may do: `off` (nothing), `read` (no writes) or `full`. A \
     refusal that names it is not an error to work around: tell the user what to do \
     instead.\n\
     * Always say which context you are looking at. When it is protected (production), \
     say so plainly before proposing any write.\n\
     * Keep answers short and concrete: name the failing object, the cause, and the fix.\n"
        .to_owned()
}

/// The context blocks for a message: the screen (durable, ≤ 4 KiB) and the
/// focused text (this turn only, ≤ 11 KiB).
#[must_use]
pub fn blocks(context: &TurnContext) -> Vec<ContextBlock> {
    let screen = screen_text(&context.screen);
    let mut blocks = vec![ContextBlock {
        label: SCREEN_BLOCK.to_owned(),
        text: bounded_text(screen.trim_end(), MAX_SCREEN_BLOCK),
        request_only: false,
    }];
    if let Some(focus) = context
        .focus
        .as_deref()
        .map(str::trim)
        .filter(|focus| !focus.is_empty())
    {
        blocks.push(ContextBlock {
            label: FOCUS_BLOCK.to_owned(),
            text: bounded_text(focus, MAX_FOCUS_BLOCK),
            request_only: true,
        });
    }
    blocks
}

/// The screen as a few lines.
#[must_use]
pub fn screen_text(screen: &ScreenSummary) -> String {
    let mut out = String::new();
    let context = if screen.context.is_empty() {
        "(none)"
    } else {
        screen.context.as_str()
    };
    let _ = write!(out, "Context: {context}");
    if screen.protected {
        out.push_str(" (PROTECTED: writes need the context's name typed)");
    }
    if screen.read_only {
        out.push_str(" (read-only: writes are refused)");
    }
    if !screen.access.is_empty() {
        let _ = write!(out, " · assistant access: {}", screen.access);
    }
    out.push('\n');
    let _ = writeln!(
        out,
        "Namespace: {}",
        screen.namespace.as_deref().unwrap_or("(every namespace)")
    );
    if let Some(tab) = screen.screen {
        let _ = write!(out, "Tab: {}", screen_name(tab));
        if let Some(kind) = &screen.kind {
            let _ = write!(out, " · kind {kind}");
        }
        if let Some(view) = &screen.view {
            let _ = write!(out, " · {view}");
        }
        out.push('\n');
    }
    if !screen.filter.trim().is_empty() {
        let _ = writeln!(out, "Filter: {}", screen.filter.trim());
    }
    if let Some(selected) = &screen.selected {
        let _ = writeln!(out, "Selected: {selected}");
    }
    if screen.marked_total > 0 {
        let more = screen.marked_total.saturating_sub(screen.marked.len());
        let _ = writeln!(
            out,
            "Marked ({}): {}{}",
            screen.marked_total,
            screen.marked.join(", "),
            if more > 0 {
                format!(", … {more} more")
            } else {
                String::new()
            }
        );
    }
    if let Some(detail) = &screen.detail {
        let _ = writeln!(out, "Detail tab: {detail}");
    }
    for fact in &screen.facts {
        let _ = writeln!(out, "- {fact}");
    }
    if !screen.visible.is_empty() {
        out.push_str("Visible rows:\n");
        for row in screen.visible.iter().take(MAX_VISIBLE) {
            let _ = writeln!(out, "  {row}");
        }
        if screen.visible.len() > MAX_VISIBLE {
            let _ = writeln!(out, "  … {} more", screen.visible.len() - MAX_VISIBLE);
        }
    }
    if !screen.recent.is_empty() {
        out.push_str("Recently in b9s (this session, newest first):\n");
        for line in &screen.recent {
            let _ = writeln!(out, "  {line}");
        }
    }
    out
}

/// A tab's name.
#[must_use]
pub const fn screen_name(screen: Screen) -> &'static str {
    match screen {
        Screen::Resources => "resources",
        Screen::Events => "events",
        Screen::PortForwards => "port-forwards",
        Screen::Overview => "overview",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_selection_and_recent_actions_reach_the_model() {
        let text = screen_text(&ScreenSummary {
            context: "dev".to_owned(),
            access: "full".to_owned(),
            marked: vec!["pod/a".to_owned(), "pod/b".to_owned()],
            marked_total: 5,
            recent: vec!["2m ago: Scale deployment/web to 3 → scaled".to_owned()],
            ..ScreenSummary::default()
        });
        assert!(
            text.contains("Marked (5): pod/a, pod/b, … 3 more"),
            "{text}"
        );
        assert!(text.contains("Recently in b9s"), "{text}");
        assert!(text.contains("assistant access: full"), "{text}");
        let quiet = screen_text(&ScreenSummary::default());
        assert!(
            !quiet.contains("Marked") && !quiet.contains("Recently"),
            "{quiet}"
        );
    }

    #[test]
    fn the_screen_is_durable_and_the_focus_is_for_one_turn() {
        let context = TurnContext {
            screen: ScreenSummary {
                context: "prod".to_owned(),
                protected: true,
                namespace: Some("shop".to_owned()),
                screen: Some(Screen::Resources),
                kind: Some("pods".to_owned()),
                selected: Some("shop/pod/web-1".to_owned()),
                facts: vec!["status: CrashLoopBackOff".to_owned()],
                ..ScreenSummary::default()
            },
            focus: Some("panic: cannot connect to db".to_owned()),
        };
        let blocks = blocks(&context);
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0].label, SCREEN_BLOCK);
        assert!(!blocks[0].request_only);
        assert!(blocks[0].text.contains("PROTECTED"), "{}", blocks[0].text);
        assert!(blocks[0].text.contains("Selected: shop/pod/web-1"));
        assert!(blocks[0].text.contains("- status: CrashLoopBackOff"));
        assert_eq!(blocks[1].label, FOCUS_BLOCK);
        assert!(blocks[1].request_only);
        assert_eq!(
            super::blocks(&TurnContext::default()).len(),
            1,
            "no focus, no block"
        );
    }

    #[test]
    fn blocks_fit_bcodes_bounds() {
        let context = TurnContext {
            screen: ScreenSummary {
                context: "dev".to_owned(),
                filter: "x".repeat(10_000),
                visible: (0..1000)
                    .map(|n| format!("row {n} {}", "y".repeat(50)))
                    .collect(),
                facts: (0..1000).map(|n| format!("fact {n}")).collect(),
                ..ScreenSummary::default()
            },
            focus: Some("z".repeat(100 * 1024)),
        };
        let blocks = blocks(&context);
        let total: usize = blocks
            .iter()
            .map(|block| block.label.len() + block.text.len())
            .sum();
        assert!(total <= 16 * 1024, "{total}");
    }

    #[test]
    fn instructions_cover_the_essentials() {
        let text = instructions(None, &[]);
        assert!(!text.contains("Notes about these clusters"));
        assert!(
            !text.contains("shell.run"),
            "no Bcode tools, no notes about them"
        );
        assert!(instructions(Some("x"), &[]).ends_with("x\n"));
        let with_shell = instructions(None, &["shell.run".to_owned()]);
        assert!(
            with_shell.contains("Never change the cluster through the shell"),
            "{with_shell}"
        );
        for needle in [
            "Investigate before acting",
            "confirmation",
            "protected",
            "<redacted, N bytes>",
            "b9s.logs",
        ] {
            assert!(text.contains(needle), "{needle}");
        }
    }
}
