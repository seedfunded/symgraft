# Known Issues & Tracked Technical Debt — `symgraft`

## Open

1. **No daemon-side AST cache for very large monorepos**
   - **Impact:** Repeated `index` / `refs` calls re-parse files from disk. Fast for typical repositories (<1k files), slower on 10k+ file monorepos.
   - **Next step:** Track for v0.6.0+ once incremental `tree-sitter` cache invalidation is designed.

2. **Local uncommitted `Cargo.lock` sync**
   - **Impact:** Local working tree contains an uncommitted `Cargo.lock` update from the `0.4.0` release build.
   - **Next step:** Commit cleanly when preparing the next release bump.

## Recently Resolved (2026-12-07)

- **Rust leading `#[attribute]` and `///` doc-comment siblings:** Resolved in `src/ast.rs::leading_attached_span` (attaches contiguous leading `attribute_item` and outer doc comments without blank-line bridging).
- **Formatting check missing from CI:** Resolved in `.github/workflows/ci.yml` (`cargo fmt --all -- --check`).
- **Lease renewal not exposed in CLI/MCP:** Resolved via `symgraft lease renew` (`src/main.rs`) and `ast_lease_renew` (`src/mcp.rs`).
- **`symgraft init --write` missing `.symgraft.toml` template:** Resolved in `src/integrate.rs::write_default_files`.
