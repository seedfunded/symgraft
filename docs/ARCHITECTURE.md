# Architecture — `symgraft`

## High-Level Data Flow

```text
  CLI (src/main.rs)          MCP stdio (src/mcp.rs)
         │                            │
         │ enforce_allowlist=false    │ enforce_allowlist=true
         └──────────┬─────────────────┘
                    ▼
          GateService (src/service.rs)
            ├── daemon running? ──► LeaseClient ──► IPC (Unix 0600 sock / Win token TCP)
            │                                            │
            │                                            ▼
            │                                  DaemonState (src/lease.rs)
            │                                    ├── LeaseTable (hierarchical + opaque IDs)
            │                                    ├── Sorted per-file Mutexes (deadlock-free)
            │                                    └── GateEngine
            └── daemon stopped? ───────────────► GateEngine (src/engine.rs)
                                                   ├── ProjectConfig (.symgraft.toml)
                                                   ├── AST / tree-sitter (src/ast.rs, src/lang.rs)
                                                   └── Journal + Blobs (src/journal.rs)
```

## Module Boundaries & Design Rules

1. **Presentation adapters (`src/main.rs`, `src/mcp.rs`):** Parse CLI flags or JSON-RPC frames, format human/JSON output, and delegate all mutations and policy checks to `GateService`. Never add direct `LeaseClient` fallback logic here.
2. **Application service (`src/service.rs`):** Owns the boundary between trusted local CLI callers and untrusted LLM MCP callers (`enforce_verify_allowlist`), transparent daemon routing, and response pagination (`Page<T>`).
3. **Domain engine (`src/engine.rs`, `src/ast.rs`, `src/lang.rs`):** Pure workspace file operations with zero IPC knowledge. Enforces canonical symlink containment, optimistic `@hash` checks, full-file in-memory syntax validation, atomic temp-file renames, and timeout-guarded verification with automatic rollback.
4. **Concurrency & IPC (`src/lease.rs`):** Owns lease lifecycles, hierarchical symbol conflict checks (`AuthService` conflicts with `AuthService::login`, while `login` and `logout` run concurrently), bounded 64-worker connection handling, 16 MiB IPC frame limits, and OS-specific transport isolation (`#[cfg(unix)]` vs `#[cfg(windows)]`).
5. **Persistence (`src/journal.rs`, `src/config.rs`):** Content-addressed blobs under `.symgraft/blobs/`, append-only `.symgraft/journal.jsonl`, O(1) `.symgraft/seq`, cross-OS `.symgraft/.journal.lock`, and zero-dependency `.symgraft.toml` policy parsing.

## Extension Points

- **Adding a new language:** Add the `tree-sitter-*` grammar crate to `Cargo.toml`, add an enum variant in `src/lang.rs`, and add AST node classification rules in `src/ast.rs::classify_node`.
- **Adding a new mutation:** Implement on `GateEngine`, expose a `DaemonRequest`/`DaemonResponse` variant in `src/lease.rs`, wire once in `GateService`, and expose in `src/main.rs` and `src/mcp.rs` with accurate MCP tool annotations.
- **Adding a new workspace policy setting:** Add the field and parser branch in `src/config.rs::ProjectConfig` with a safe default and unit test.
