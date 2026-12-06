# Known Issues & Tracked Technical Debt — `symgraft`

## Open

1. **Rust leading `#[attribute]` and `///` doc-comment siblings**
   - **Impact:** In `tree-sitter-rust`, attributes like `#[test]` / `#[derive(...)]` and `///` doc comments are sibling nodes preceding `function_item` / `struct_item` rather than parent wrappers. Deleting a Rust function with `#[test]` currently leaves an orphan `#[test]` attribute, which causes a syntax error or attaches to the next item.
   - **Evidence:** `src/ast.rs::classify_node` only wraps `decorated_definition` (Python) and `export_statement` (TS/JS).
   - **Next step:** Address in Phase 2 by collecting contiguous leading `attribute_item` and doc-comment sibling spans on Rust items.

2. **Formatting check missing from CI**
   - **Impact:** `.github/workflows/ci.yml` enforces `cargo test` and `cargo clippy --all-targets -- -D warnings`, but does not enforce `cargo fmt --all -- --check`, allowing style drift across contributors/agents.
   - **Next step:** Add `rustfmt` component and `cargo fmt --all -- --check` to `.github/workflows/ci.yml` in Phase 2.

3. **Lease renewal (`DaemonRequest::Renew`) not exposed in CLI or MCP**
   - **Impact:** `LeaseTable::renew` and `DaemonRequest::Renew` are implemented in `src/lease.rs`, but neither `src/main.rs` (`symgraft lease renew`) nor `src/mcp.rs` (`ast_lease_renew`) exposes them, so long-running agent tasks must re-acquire instead of renewing cleanly.
   - **Next step:** Wire `lease renew` and `ast_lease_renew` in Phase 2.

4. **No daemon-side AST cache for very large monorepos**
   - **Impact:** Repeated `index` / `refs` calls re-parse files from disk. Fast for typical repositories (<1k files), slower on 10k+ file monorepos.
   - **Next step:** Track for v0.6.0+ once incremental `tree-sitter` cache invalidation is designed.
