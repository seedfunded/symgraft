# Development Log — `symgraft`

## 2026-12-14 — Fix Issue #8 (`verify_cmd` Pipe Deadlock on Large Output)
- **Bug Fix (`src/engine.rs`):** Updated `GateEngine::run_verify_command` to take `stdout` and `stderr` pipes immediately after spawning and drain both concurrently on separate reader threads (`spawn_pipe_drain` / `drain_pipe_bounded`, capped at 2 MiB retained per stream while draining to EOF) while polling `try_wait()` against `verify_timeout_secs`. Eliminates OS pipe-buffer deadlocks (~16–64 KB) that caused noisy `cargo check`, `pytest -v`, or `tsc` commands to hang until timeout and roll back valid edits.
- **Tests (`tests/integration.rs`):** Added 2 regression tests (`verify_command_with_large_output_succeeds_without_deadlock` and `verify_command_with_large_output_failure_returns_verify_failed_and_rolls_back`) emitting >500 KB across stdout and stderr (26 integration tests + 1 unit test = 27 total; local `cargo test` execution pending in Mac Terminal).

## 2026-12-07 — Safeguards (Phase 1) & Transformation Upgrades (Phase 2)
- **Phase 1 (Safeguards):** Preserved original `agent.md` and `improve.md` verbatim under `docs/prompts/`. Established root `AGENTS.md`, `docs/PROJECT_STATE.md`, `docs/ARCHITECTURE.md`, `docs/ROADMAP.md`, `docs/DEVELOPMENT_LOG.md`, `docs/KNOWN_ISSUES.md`, and ADRs `0001` & `0002`. Preserved pre-existing uncommitted `Cargo.lock`.
- **Phase 2 (Upgrades):**
  - Attached contiguous leading Rust `#[attribute]` and outer `///`/`/**` doc-comment siblings to symbol spans (`src/ast.rs::leading_attached_span`).
  - Exposed `symgraft lease renew` (CLI) and `ast_lease_renew` (12th MCP tool) in `src/main.rs` and `src/mcp.rs`.
  - Added `.symgraft.toml` template scaffolding to `symgraft init --write` (`src/integrate.rs`).
  - Added `rustfmt` (`cargo fmt --all -- --check`) quality gate to `.github/workflows/ci.yml`.
  - Added 3 targeted regression tests in `tests/integration.rs` (24 integration tests + 1 unit test = 25 total; local `cargo test` execution pending in user's Mac Terminal because `~/.cargo/bin` is outside sandbox).

## 2026-12-05 — v0.4.0 Release (GitHub + npm)
- Audited v0.3.0, extracted `GateService` facade (`src/service.rs`), added `.symgraft.toml` verify allowlist + timeout kill guard, fixed Python decorator & TS/JS `export` spans, added `.journal.lock` + `symgraft compact`, switched lease IDs to opaque SHA-256 handles, added MCP tool annotations + pagination, and published `symgraft@0.4.0` on GitHub Releases & npm.

## 2026-12-03 — v0.1.0 → v0.3.0 Foundation
- Built and shipped `symgraft` from initial AST engine through cross-OS hardening, atomic multi-file batching, zero-LSP AST `refs`, `--verify`, 4-platform release automation, Dependabot, and `npm/` wrapper.
