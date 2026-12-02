# symgraft

**Transactional AST edit engine and multi-agent symbol-lease daemon in Rust.**

`symgraft` replaces fragile line/string patching (`str_replace` / `apply_patch`) and heavy `git worktree` duplication with a single static Rust binary that works across **Claude Code**, **OpenAI Codex CLI**, **Antigravity / Gemini CLI**, **OpenCode**, **DeepSeek harness**, **Kimi**, **Qwen**, and **GLM**.

## Why it exists

1. **Zero `str_replace` whitespace/line-drift failures:** Every function, method, struct, class, interface, and impl block is addressed by a stable, content-addressed AST ID (`src/auth.rs::verify_token@a3f9c2d1`) powered by `tree-sitter`.
2. **Concurrent multi-agent editing in the same file (no `git worktree`):** A local daemon (`0600` Unix domain socket on macOS/Linux; token-authenticated `127.0.0.1` loopback on Windows) coordinates sub-millisecond AST symbol leases. Multiple agents can edit sibling functions in the same file concurrently without clobbering each other or duplicating `target/` / `node_modules/`.
3. **In-memory syntax gate & dry-run diff preview:** Every edit is spliced and re-parsed with `tree-sitter` in memory before touching disk—catching truncated or syntactically broken model output before it corrupts your working tree. Pass `--dry-run` to inspect the diff first.
4. **Surgical symbol-level rollback:** Every edit is journaled in `.symgraft/` (`0700` on Unix) with O(1) sequence tracking and content-addressed blobs so you can roll back a single symbol (or transaction ID) without reverting sibling edits in the same file.
5. **Hardened by default:** Canonical symlink-escape protection, 16 MiB bounded IPC reads, poison-safe mutex recovery, bounded daemon concurrency (64 concurrent workers), parallel multi-core workspace indexing, and zero telemetry or outbound network calls.

## Supported languages

- Rust (`.rs`)
- Python (`.py`, `.pyi`)
- TypeScript / TSX (`.ts`, `.mts`, `.cts`, `.tsx`)
- JavaScript (`.js`, `.mjs`, `.cjs`, `.jsx`)
- Go (`.go`)

## Build & Test

```bash
cargo test
cargo clippy --all-targets -- -D warnings
cargo build --release
```

Install locally onto your `PATH`:

```bash
cargo install --path .
```

## Quick Start

### 1. Check workspace & daemon health
```bash
symgraft doctor
```

### 2. Index symbols with content-addressed IDs
```bash
symgraft index src/
```

### 3. Preview & apply a transactional symbol edit
```bash
symgraft read src/auth.rs::verify_token
symgraft edit src/auth.rs::verify_token@a3f9c2d1 --dry-run --code 'pub fn verify_token(t: &str) -> bool { t.len() >= 16 }'
symgraft edit src/auth.rs::verify_token@a3f9c2d1 --agent claude-code --code 'pub fn verify_token(t: &str) -> bool { t.len() >= 16 }'
```

### 4. Manage the local multi-agent symbol-lease daemon
```bash
symgraft daemon start
symgraft daemon status
symgraft daemon stop
```

Concurrent sibling leases in the same file:
```bash
symgraft lease acquire src/auth.rs login --agent claude-code
symgraft lease acquire src/auth.rs logout --agent deepseek-v4
symgraft lease list
```

### 5. Surgically roll back one symbol (preserving sibling edits)
```bash
symgraft history
symgraft rollback src/auth.rs::verify_token --dry-run
symgraft rollback src/auth.rs::verify_token
```

## Agent Integrations (MCP + `AGENTS.md`)

Print ready-to-use configs for any coding agent:
```bash
symgraft init --agent all
```

Or write `.mcp.json` and `AGENTS.md` directly into your repository:
```bash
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
Run `symgraft mcp --agent <name>` as a local stdio MCP server, or invoke `symgraft` directly from any shell-capable agent harness using `--json` output.

## MCP Tools Exposed

| Tool | Purpose |
| :--- | :--- |
| `ast_index` | List symbols in a file or workspace with `<file>::<symbol>@<hash>` IDs |
| `ast_read` | Read one symbol's exact source without loading the entire file |
| `ast_edit` | Replace a symbol with hash check, in-memory syntax gate, lease check, and journal |
| `ast_insert` | Insert new code immediately after an anchor symbol |
| `ast_rollback` | Surgically roll back one symbol or transaction ID |
| `ast_lease_acquire` | Acquire an exclusive AST symbol lease from the local daemon |
| `ast_lease_release` | Release a held symbol lease |
| `ast_lease_list` | Inspect all active leases across concurrent agents |

## License

MIT
