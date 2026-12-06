# Roadmap — `symgraft`

## Completed

- **v0.1.0:** Core `tree-sitter` symbol indexer (Rust, Python, TS/TSX, JS, Go), optimistic `@hash` edits, in-memory syntax gate, surgical symbol rollback, Unix-socket daemon, MCP stdio server (8 tools).
- **v0.2.0:** Cross-OS transport (Unix socket + Windows token-authenticated loopback), canonical symlink-escape guard, 16 MiB IPC cap, 64-worker concurrency cap, poison-safe locking, O(1) journal sequence, parallel workspace indexing, `doctor`, `--dry-run`, and 3-OS GitHub Actions CI.
- **v0.3.0:** Zero-LSP parallel AST `refs`, atomic cross-file `batch` + batch rollback, `--verify <cmd>` auto-rollback, `delete` symbol, 11 MCP tools, editorial hero visual, Dependabot, 4-platform GitHub Release binary builder, and `npm` wrapper.
- **v0.4.0:** `GateService` facade, `.symgraft.toml` policy (`allow_verify`, `verify_timeout_secs`, `ignore_dirs`), cohesive Python decorator & TS/JS `export` spans, opaque 48-bit SHA-256 lease handles, MCP tool annotations & pagination, `.journal.lock`, `symgraft compact`, and `symgraft@0.4.0` published on npm.

## In Progress

- Phase 1: Permanent engineering safeguards (`AGENTS.md`, `docs/`, ADRs, preserved `docs/prompts/`).
- Phase 2: Targeted v0.5.0 engineering upgrades (Rust attribute/doc-comment span fidelity, `symgraft init` `.symgraft.toml` scaffolding, CI `cargo fmt --check` gate, and `ast_lease_renew` MCP/CLI parity).

## Pending / Future Opportunities

- Incremental `tree-sitter` syntax-tree caching in the daemon for 10k+ file monorepos.
- `crates.io` publication alongside npm and GitHub Releases.
- Automated npm Trusted Publishing (OIDC) inside `.github/workflows/release.yml`.
