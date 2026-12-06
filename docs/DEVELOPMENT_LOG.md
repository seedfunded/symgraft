# Development Log — `symgraft`

## 2026-12-07 — Permanent Engineering Safeguards (Phase 1)
- Preserved original prompt files verbatim in `docs/prompts/agent.md` and `docs/prompts/improve.md`.
- Established root `AGENTS.md` and compact `docs/` knowledge base (`PROJECT_STATE.md`, `ARCHITECTURE.md`, `ROADMAP.md`, `DEVELOPMENT_LOG.md`, `KNOWN_ISSUES.md`, ADRs `0001` and `0002`).
- Preserved pre-existing local uncommitted `Cargo.lock` change without modifying or discarding it.

## 2026-12-05 — v0.4.0 Release (GitHub + npm)
- Audited v0.3.0 and extracted `GateService` facade (`src/service.rs`) removing duplicated CLI/MCP daemon routing.
- Added `.symgraft.toml` policy (`src/config.rs`) enforcing MCP `verify_cmd` allowlisting and `verify_timeout_secs` kill+rollback.
- Fixed Python `decorated_definition` and TS/JS `export_statement` symbol spans, added cross-OS `.journal.lock` + `symgraft compact`, switched lease IDs to opaque 48-bit SHA-256 handles, and added MCP tool annotations + pagination.
- Verified 21 integration tests + 1 unit test passing, zero `clippy` warnings, 4-platform release binaries uploaded, and `symgraft@0.4.0` published & verified via `npx -y symgraft@0.4.0 doctor`.

## 2026-12-03 — v0.1.0 → v0.3.0 Foundation
- Built and shipped `symgraft` from initial AST engine through cross-OS hardening, atomic multi-file batching, zero-LSP AST `refs`, `--verify`, 4-platform release automation, Dependabot, and `npm/` wrapper.
