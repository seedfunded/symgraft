# Known Issues & Tracked Technical Debt — `symgraft`

## Open

1. **No daemon-side AST cache for very large monorepos**
   - **Impact:** Repeated `index` / `refs` calls re-parse files from disk. Fast for typical repositories (<1k files), slower on 10k+ file monorepos.
   - **Next step:** Track for v0.6.0+ once incremental `tree-sitter` cache invalidation is designed.

2. **Post-v0.4.0 fixes not yet released to npm / GitHub Releases**
   - **Impact:** Users installing via `npx symgraft@0.4.0` do not yet have the Issue #8 `verify_cmd` pipe-deadlock fix or `ast_lease_renew` / Rust attribute span upgrades.
   - **Next step:** Cut `v0.4.1` GitHub Release and publish `symgraft@0.4.1` on npm.

## Recently Resolved (2026-12-14)

- **Issue #8 (`verify_cmd` pipe-buffer deadlock on large output):** Resolved in `dfd7801` (`src/engine.rs::run_verify_command` drains `stdout` and `stderr` concurrently on bounded 2 MiB reader threads while polling `try_wait()`), with 2 regression tests in `396cd4e`.

## Recently Resolved (2026-12-07)

- **Local uncommitted `Cargo.lock` sync:** Resolved and synced on `main` (`99f26d1`).
- **Rust leading `#[attribute]` and `///` doc-comment siblings:** Resolved in `src/ast.rs::leading_attached_span` (attaches contiguous leading `attribute_item` and outer doc comments without blank-line bridging).
- **Formatting check missing from CI:** Resolved in `.github/workflows/ci.yml` (`cargo fmt --all -- --check`).
- **Lease renewal not exposed in CLI/MCP:** Resolved via `symgraft lease renew` (`src/main.rs`) and `ast_lease_renew` (`src/mcp.rs`).
- **`symgraft init --write` missing `.symgraft.toml` template:** Resolved in `src/integrate.rs::write_default_files`.
