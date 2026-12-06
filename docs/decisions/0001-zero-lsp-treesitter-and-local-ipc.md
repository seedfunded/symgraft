# ADR 0001: Embedded Tree-sitter CSTs and Local IPC Over External LSPs / Git Worktrees

- **Status:** Accepted
- **Date:** 2026-12-03

## Context

Coding agents suffer from two recurring failure modes: fragile text-matching edits (`str_replace` / `apply_patch`) and multi-agent same-file conflicts that otherwise require duplicating entire repositories via `git worktree` (wasting gigabytes of `target/` or `node_modules/`).

## Alternatives Considered

1. **External Language Servers (LSP):** Provides full type resolution, but requires heavy runtime setup per language, slow cold-start warmup, and fragile daemon synchronization across multiple agents.
2. **Git worktrees per agent:** Provides filesystem isolation, but duplicates build caches, breaks single-workspace LSPs, and defers conflicts to noisy manual git merges.
3. **Embedded `tree-sitter` + local symbol-lease IPC (chosen):** Single static Rust binary with sub-millisecond CST parsing and hierarchical symbol leases over a local `0600` Unix socket (macOS/Linux) or token-authenticated `127.0.0.1` loopback (Windows).

## Consequences

- **Positive:** Zero external runtime setup, sub-millisecond cold start, deterministic in-memory syntax gating, and concurrent same-file editing across 20+ agents with zero worktrees.
- **Trade-off:** Tree-sitter provides syntax structure without compiler type inference. Type/test verification is therefore delegated to the optional transactional `--verify <cmd>` gate.
