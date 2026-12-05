# symgraft

**Transactional AST edit engine and multi-agent symbol-lease daemon in Rust.**

`symgraft` replaces fragile text patching (`str_replace` / `apply_patch`), heavy `git worktree` duplication, and slow LSP startups with a single static Rust binary that works across **Claude Code**, **OpenAI Codex CLI**, **Antigravity / Gemini CLI**, **OpenCode**, **DeepSeek harness**, **Kimi**, **Qwen**, and **GLM**.

<p align="center">
  <img src="./assets/hero-architecture.svg" alt="symgraft editorial overview" width="100%" />
</p>

## What Separates symgraft

| Capability | Raw `str_replace` / `apply_patch` | Heavy LSP Toolkits | `symgraft` (Rust) |
| :--- | :--- | :--- | :--- |
| **Edit addressing** | Fragile whitespace / line-number matching | Requires language server warmup | Content-addressed AST IDs (`file::symbol@hash`) in <1ms |
| **Same-file multi-agent edits** | Clobbers or requires full `git worktree` copies | No multi-agent locking | Sub-ms hierarchical AST symbol leases on one working tree |
| **Multi-file refactors** | Partial failures leave repo half-broken | Separate edits per file | **Atomic `batch`** (all-or-nothing across files + 1-command batch rollback) |
| **Type & test safety** | Broken code lands on disk | Diagnostics only | **In-memory `tree-sitter` gate + `--verify` auto-rollback** |
| **Reference discovery** | `grep` hits comments & strings | Heavy LSP process | **Zero-LSP parallel AST `refs`** skipping comments & strings |
| **Undo granularity** | Coarse `git checkout` nukes sibling work | File-level undo | **Surgical single-symbol & batch rollback** |

## Supported Languages

| Language | Extensions | Indexed Constructs |
| :--- | :--- | :--- |
| Rust | `.rs` | `fn`, `struct`, `enum`, `trait`, `impl`, `mod`, `type`, `const`, `static` |
| Python | `.py`, `.pyi` | `def`, `class`, class methods |
| TypeScript / TSX | `.ts`, `.mts`, `.cts`, `.tsx` | `function`, `class`, methods, `interface`, `type`, `enum`, top-level arrow functions |
| JavaScript | `.js`, `.mjs`, `.cjs`, `.jsx` | `function`, `class`, methods, top-level arrow functions |
| Go | `.go` | `func`, receiver methods (`Receiver::Method`), `type` |

## Build & Install

### Via Node.js / npm (no Rust toolchain required)
```bash
npx symgraft doctor
npm install -g symgraft
```

### Via Cargo (from source)
```bash
cargo test
cargo clippy --all-targets -- -D warnings
cargo install --path .
```

## Quick Start

### 1. Index symbols & find noise-free AST references
```bash
symgraft index src/
symgraft refs verify_token
```

### 2. Preview, edit & auto-verify with automatic rollback
```bash
symgraft read src/auth.rs::verify_token
symgraft edit src/auth.rs::verify_token@a3f9c2d1 --dry-run --code 'pub fn verify_token(t: &str) -> bool { t.len() >= 16 }'
symgraft edit src/auth.rs::verify_token@a3f9c2d1 --verify "cargo check" --agent claude-code --code 'pub fn verify_token(t: &str) -> bool { t.len() >= 16 }'
```

### 3. Atomic multi-file batch refactor (all-or-nothing)
```bash
symgraft batch --file refactor.json --verify "cargo test" --agent claude-code
symgraft rollback --batch batch-000014
```

### 4. Multi-agent symbol-lease daemon (same file, zero worktrees)
```bash
symgraft daemon start
symgraft lease acquire src/auth.rs login --agent claude-code
symgraft lease acquire src/auth.rs logout --agent deepseek-v4
symgraft doctor
```

### 5. Surgical single-symbol rollback & delete
```bash
symgraft delete src/util.rs::obsolete_helper@9c12ab00
symgraft rollback src/auth.rs::login
```

## Agent Integrations (MCP + `AGENTS.md`)

Print configs for every coding agent or scaffold `.mcp.json` and `AGENTS.md` directly:
```bash
symgraft init --agent all
symgraft init --write
```

### Claude Code (`.mcp.json`)
```json
{
  "mcpServers": {
    "symgraft": {
      "command": "symgraft",
      "args": ["mcp", "--agent", "claude-code"]
    }
  }
}
```

### OpenAI Codex CLI (`~/.codex/config.toml`)
```toml
[mcp_servers.symgraft]
command = "symgraft"
args = ["mcp", "--agent", "codex-cli"]
```

### Antigravity / Gemini CLI / OpenCode / DeepSeek / Kimi / Qwen / GLM
Run `symgraft mcp --agent <name>` as a local stdio MCP server, or call `symgraft` from any shell-capable agent harness with `--json` output.

## MCP Tools Exposed (11)

| Tool | Purpose |
| :--- | :--- |
| `ast_index` | List symbols in a file or workspace with `<file>::<symbol>@<hash>` IDs |
| `ast_refs` | Zero-LSP AST-aware reference finder skipping comments and string literals |
| `ast_read` | Read one symbol's exact source without loading the entire file |
| `ast_edit` | Replace a symbol with hash check, syntax gate, optional `verify_cmd` auto-rollback, and journal |
| `ast_batch` | Atomically edit multiple symbols across multiple files (all-or-nothing) with optional `verify_cmd` |
| `ast_delete` | Safely delete a symbol with hash check, syntax gate, and rollback journal |
| `ast_insert` | Insert new code immediately after an anchor symbol |
| `ast_rollback` | Surgically roll back one symbol, transaction ID, or cross-file batch ID |
| `ast_lease_acquire` | Acquire an exclusive AST symbol lease from the local daemon |
| `ast_lease_release` | Release a held symbol lease |
| `ast_lease_list` | Inspect all active leases across concurrent agents |

## Workspace Policy (`.symgraft.toml`)

Drop an optional `.symgraft.toml` at your repository root to configure verification security, timeouts, lease defaults, and custom ignored directories:

```toml
# Commands that untrusted MCP clients (LLMs) are allowed to invoke via verify_cmd
default_verify = "cargo check"
allow_verify = ["cargo check", "cargo test", "cargo clippy --all-targets"]
verify_timeout_secs = 30
default_lease_ttl_secs = 60
ignore_dirs = ["vendor", "generated"]
```

## Security & Reliability

- **MCP command-injection protection:** When called over MCP, `verify_cmd` is strictly checked against `.symgraft.toml` `allow_verify` / `default_verify`—arbitrary LLM shell commands are rejected before execution.
- **Verification timeouts:** Hung compiler or test processes are killed after `verify_timeout_secs` and the transaction is automatically rolled back.
- **Opaque lease handles:** Multi-agent lease IDs use 48-bit SHA-256 opaque handles (`lease-<12 hex>`) instead of predictable counters.
- **Symlink-escape guard:** Canonicalizes all paths strictly inside the workspace root.
- **Cross-OS local IPC & journal safety:** `0600` Unix domain socket on macOS/Linux, token-authenticated `127.0.0.1` loopback on Windows, cross-OS journal lockfile serialization, `symgraft compact --keep 100` blob garbage collection, 16 MiB IPC read cap, 64-worker concurrency cap, poison-safe locking, and zero telemetry or outbound network calls.

## License

Licensed under the [MIT License](./LICENSE). Copyright (c) 2026 seedfunded.
