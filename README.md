# b9s

A terminal client for Kubernetes, built on the bmux TUI stack: everything
k9s does, with a real graph of how your resources connect.

Work in progress; see `docs/PLAN.md` for the design and milestones.

```
b9s                  # the TUI (current kubeconfig context)
b9s --context prod   # another context
```

## Development

See `AGENTS.md`. `nix develop`, then `cargo test --workspace`.
