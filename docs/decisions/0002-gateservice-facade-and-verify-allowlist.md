# ADR 0002: Unified `GateService` Facade and `.symgraft.toml` Verify Allowlist

- **Status:** Accepted
- **Date:** 2026-12-05

## Context

In v0.3.0, both `src/main.rs` and `src/mcp.rs` duplicated daemon-vs-local routing logic (14 duplicated blocks), and MCP `ast_edit` / `ast_batch` allowed an LLM caller to pass arbitrary shell commands to `verify_cmd` without an allowlist or timeout.

## Decision

1. Extract `GateService` (`src/service.rs`) as the single routing and policy boundary between presentation layers (`main.rs`, `mcp.rs`) and runtime execution (`LeaseClient` / `GateEngine`).
2. Enforce `.symgraft.toml` `allow_verify` / `default_verify` exact-match allowlisting whenever `GateService` is constructed with `enforce_verify_allowlist = true` (all MCP callers), while keeping local CLI `--verify` unrestricted for the human developer.
3. Enforce a hard child-process kill timeout (`verify_timeout_secs`, default 30s) on every verification command with automatic transaction rollback on failure or timeout.

## Consequences

- **Positive:** Eliminates LLM command injection over MCP, prevents hung builds from stalling the daemon, and reduces duplicated routing code by ~93 net lines.
- **Trade-off:** Teams wanting MCP agents to run `verify_cmd` must explicitly list permitted commands in `.symgraft.toml`.
