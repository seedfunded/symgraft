# Roadmap — `symgraft`

## Completed

- **v0.1.0:** Core `tree-sitter` symbol indexer (Rust, Python, TS/TSX, JS, Go), optimistic `@hash` edits, in-memory syntax gate, surgical symbol rollback, Unix-socket daemon, MCP stdio server (8 tools).
- **v0.2.0:** Cross-OS transport (Unix socket + Windows token-authenticated loopback), canonical symlink-escape guard, 16 MiB IPC cap, 64-worker concurrency cap, poison-safe locking, O(1) journal sequence, parallel workspace indexing, `doctor`, `--dry-run`, and 3-OS GitHub Actions CI.
- **v0.3.0:** Zero-LSP parallel AST `refs`, atomic cross-file `batch` + batch rollback, `--verify <cmd>` auto-rollback, `delete` symbol, 11 MCP tools, editorial hero visual, Dependabot, 4-platform GitHub Release binary builder, and `npm` wrapper.
- **v0.4.0:** `GateService` facade, `.symgraft.toml` policy (`allow_verify`, `verify_timeout_secs`, `ignore_dirs`), cohesive Python decorator & TS/JS `export` spans, opaque 48-bit SHA-256 lease handles, MCP tool annotations & pagination, `.journal.lock`, `symgraft compact`, and `symgraft@0.4.0` published on npm.
- **2026-12-07 (Phase 1 & Phase 2):**
  - Permanent safeguards: `docs/prompts/` (verbatim `agent.md` & `improve.md`), root `AGENTS.md`, `docs/PROJECT_STATE.md`, `docs/ARCHITECTURE.md`, `docs/ROADMAP.md`, `docs/DEVELOPMENT_LOG.md`, `docs/KNOWN_ISSUES.md`, ADRs `0001` & `0002`.
  - Upgrades: Rust contiguous `#[attribute]` & outer `///`/`/**` doc-comment spans, `symgraft lease renew` + `ast_lease_renew` (12 MCP tools), `.symgraft.toml` scaffolding in `symgraft init --write`, `rustfmt` CI gate, and 3 new regression tests (25 tests total; pending local `cargo test` run).

## Pending / Future Opportunities

- Incremental `tree-sitter` syntax-tree caching in the daemon for 10k+ file monorepos.
- `crates.io` publication alongside npm and GitHub Releases.
- Automated npm Trusted Publishing (OIDC) inside `.github/workflows/release.yml`.
