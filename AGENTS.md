# AGENTS.md — Permanent Engineering Guide for `symgraft`

`symgraft` is a single-binary Rust transactional AST edit engine and multi-agent symbol-lease daemon (with a zero-dependency Node.js/npm launcher in `npm/`). It enables AI coding agents (Claude Code, Codex CLI, Antigravity, OpenCode, DeepSeek, Kimi, Qwen, GLM) and developers to read, lease, edit, batch-refactor, verify, and surgically roll back AST symbols without `str_replace` drift or `git worktree` duplication.

## Required Reading Before Editing

1. This file (`AGENTS.md`)
2. `docs/PROJECT_STATE.md` — verified current implementation and limitations
3. `docs/ARCHITECTURE.md` — module boundaries, invariants, and extension points
4. `docs/KNOWN_ISSUES.md` — tracked bugs, debt, and unresolved constraints
5. `docs/decisions/` — Architecture Decision Records (ADRs)
6. `docs/prompts/agent.md` — immutable permanent engineering constitution (never modify)

## Build, Test, and Quality Gates

- **MSRV / Edition:** Rust `1.85+`, Edition `2021` (`Cargo.toml`).
- **Node.js wrapper:** Node `>=18` (`npm/package.json`), zero runtime dependencies.
- **Validation commands:**
  ```bash
  cargo test --all-targets
  cargo clippy --all-targets -- -D warnings
  cargo fmt --all -- --check
  cargo build --release
  ```
- **Supported OS:** macOS (ARM64/x64), Linux (x64), Windows (x64). Any change to `src/lease.rs`, `src/journal.rs`, or `src/engine.rs` must preserve both `#[cfg(unix)]` and `#[cfg(windows)]` compilation.

## Architecture Boundaries & Invariants

- **Single routing layer:** All CLI (`src/main.rs`) and MCP (`src/mcp.rs`) mutations MUST go through `GateService` (`src/service.rs`). Do not duplicate daemon-vs-local routing in presentation modules.
- **No external LLM calls or telemetry:** `symgraft` is strictly offline-first and local-only.
- **Security invariants (non-negotiable):**
  - Every workspace path must be canonicalized inside `GateEngine::root()` (`resolve_rel_path` blocks both `..` traversal and symlinks escaping the workspace).
  - MCP `verify_cmd` calls MUST pass `.symgraft.toml` `ProjectConfig::is_verify_allowed` (never execute arbitrary LLM-supplied shell commands).
  - Verification child processes MUST enforce `verify_timeout_secs` and auto-rollback on failure or timeout.
  - Local IPC is `0600` Unix socket on Unix and token-authenticated `127.0.0.1` loopback on Windows, with a 16 MiB read cap (`MAX_IPC_BYTES`) and 64-worker cap (`MAX_CONCURRENT_CONNS`).
  - Lease handles MUST remain opaque, non-sequential hashes (`lease-<12 hex>`).
- **Attribution rule:** Never place personal real names in repository files, metadata, or commit messages—use `@seedfunded` / `seedfunded`.

## Git Safety & Commit Hygiene

- **Prohibited without explicit user authorization:** `git reset --hard`, `git clean -fd`, force pushes, history rewrites, deleting branches/tags, or discarding uncommitted user changes.
- **Atomic commits:** Stage and commit each logical concern separately (`security(...)`, `fix(...)`, `feat(...)`, `refactor(...)`, `test(...)`, `ci(...)`, `docs(...)`). Never bundle unrelated changes into one mega-commit.
- **Prompt preservation:** Never modify, overwrite, or move `docs/prompts/agent.md` or `docs/prompts/improve.md`.

## Mandatory Session-Start Procedure

1. Read `AGENTS.md`, `docs/PROJECT_STATE.md`, `docs/KNOWN_ISSUES.md`, and relevant ADRs.
2. Run `git status` and inspect recent commits (`git log -n 10`). Preserve any pre-existing uncommitted user edits.
3. Inspect the actual source files you plan to touch—never rely solely on prior chat summaries.
4. Identify discrepancies between docs and code before implementing.

## Mandatory Session-End Procedure

1. Inspect the full diff (`git diff`) to confirm every change is intentional and scoped.
2. Run `cargo test --all-targets`, `cargo clippy --all-targets -- -D warnings`, and `cargo fmt --all -- --check` (or explicitly report any check that could not be executed in the environment).
3. Update `docs/PROJECT_STATE.md`, `docs/ARCHITECTURE.md`, `docs/DEVELOPMENT_LOG.md`, `docs/ROADMAP.md`, `docs/KNOWN_ISSUES.md`, or `docs/decisions/` when implementation, decisions, or known risks change.
4. Clearly separate **Verified**, **Inferred**, and **Unverified** claims in your final report.
