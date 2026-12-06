# Project State — `symgraft`

*Last verified against repository source: 2026-12-07 (v0.4.0).*

## Current Version & Distribution

- **Rust crate:** `symgraft` `0.4.0` (`Cargo.toml`, Edition 2021, MSRV 1.85, MIT license).
- **npm wrapper:** `symgraft@0.4.0` (`npm/package.json`, Node >=18, zero runtime dependencies, SHA-256 verified binary downloader for `darwin-arm64`, `darwin-x64`, `linux-x64`, `win32-x64`).
- **GitHub Releases:** `v0.4.0` tag with automated 4-platform binary + `SHA256SUMS.txt` upload (`.github/workflows/release.yml`).
- **CI:** Cross-OS test, clippy (`-D warnings`), and release build matrix on Ubuntu, macOS, and Windows (`.github/workflows/ci.yml`), plus weekly Dependabot updates (`.github/dependabot.yml`).

## Implemented Components (Verified in `src/`)

| Module | Responsibility |
| :--- | :--- |
| `src/lang.rs` | Language detection and `tree-sitter` grammar loading for Rust, Python, TypeScript, TSX, JavaScript, and Go. |
| `src/ast.rs` | Symbol extraction (`<file>::<symbol>@<hash>`), cohesive Python `decorated_definition`, TS/JS `export_statement`, and contiguous Rust `#[attribute]` / outer `///` doc-comment spans, in-memory syntax validation, and zero-LSP AST-aware identifier reference scanning skipping comments/strings. |
| `src/config.rs` | Zero-dependency `.symgraft.toml` parser (`default_verify`, `allow_verify`, `verify_timeout_secs`, `default_lease_ttl_secs`, `ignore_dirs`) and exact-match allowlist check. |
| `src/journal.rs` | Content-addressed blob store (`.symgraft/blobs/`), append-only JSONL ledger, O(1) `.symgraft/seq` counter, cross-OS `.journal.lock` with 15s stale recovery, integrity check, and `compact(keep_last)` blob GC. |
| `src/engine.rs` | `GateEngine`: canonical symlink-safe path resolution, parallel multi-core indexing & reference search, read, dry-run diff previews, edit, insert, delete, atomic cross-file `batch`, surgical symbol/tx/batch rollback, and timeout-guarded `verify_cmd` execution with auto-rollback. |
| `src/lease.rs` | `LeaseTable` (hierarchical conflict checks, opaque 48-bit SHA-256 lease handles, TTL expiry, renewal), deadlock-free sorted multi-file locking, bounded 64-worker concurrency, 16 MiB IPC cap, poison-safe mutex recovery, and cross-OS transport (`0600` Unix socket / token-authenticated Windows `127.0.0.1` TCP). |
| `src/service.rs` | `GateService` facade unifying daemon-vs-local routing, `.symgraft.toml` verify allowlist enforcement for MCP callers, and generic `Page<T>` pagination. |
| `src/mcp.rs` | Native MCP JSON-RPC 2.0 stdio server exposing 12 tools (including `ast_lease_renew`) with MCP tool annotations (`readOnlyHint`, `destructiveHint`, `idempotentHint`) and paginated `ast_index`/`ast_refs`. |
| `src/main.rs` | `clap` CLI (`index`, `refs`, `read`, `edit`, `batch`, `delete`, `insert`, `rollback`, `history`, `compact`, `daemon`, `lease` including `renew`, `mcp`, `init`, `doctor`). |
| `src/integrate.rs` | Config snippet generator for Claude Code, Codex CLI, Antigravity, OpenCode, and DeepSeek/Kimi/Qwen/GLM (`init --write` scaffolds `.mcp.json`, `AGENTS.md`, and `.symgraft.toml`). |
| `src/error.rs` | Structured `GateError` enum with actionable hints (`HashMismatch`, `LeaseConflict`, `SymbolNotFound`, `VerifyNotAllowed`, `VerifyTimeout`, `PathEscape`, etc.). |

## Known Current Limitations

- **Formatting check not enforced in CI:** `.github/workflows/ci.yml` runs `cargo test`, `cargo clippy`, and `cargo build --release`, but does not yet run `cargo fmt --all -- --check`.
- **Rust attributes & doc comments:** Leading sibling `#[attribute]` and `///` doc-comment nodes in `tree-sitter-rust` are siblings rather than parent wrappers, so they are not yet included in Rust symbol spans.
- **No daemon-side AST cache:** Every request re-parses target files from disk (fast for typical repos, potential bottleneck on 10k+ file monorepos).
- **No `symgraft init` template for `.symgraft.toml`:** `symgraft init --write` scaffolds `.mcp.json` and `AGENTS.md` (and note: `AGENTS.md` in `symgraft`'s own repo is now comprehensive, while `integrate.rs` still writes a short snippet for target repos).
- **Uncommitted local `Cargo.lock`:** Local working tree currently has `M Cargo.lock` from the user's `0.4.0` release build.
