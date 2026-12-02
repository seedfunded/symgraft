# symgraft

**Transactional AST edit engine and multi-agent symbol-lease daemon in Rust.**

`symgraft` replaces fragile line/string patching (`str_replace` / `apply_patch`) and heavy `git worktree` duplication with a single static Rust binary that works across **Claude Code**, **OpenAI Codex CLI**, **Antigravity / Gemini CLI**, **OpenCode**, **DeepSeek harness**, **Kimi**, **Qwen**, and **GLM**.

## Why it exists

1. **Zero `str_replace` whitespace/line-drift failures:** Every function, method, struct, class, interface, and impl block is addressed by a stable, content-addressed AST ID (`src/auth.rs::verify_token@a3f9c2d1`) powered by `tree-sitter`.
2. **Concurrent multi-agent editing in the same file (no `git worktree`):** A local Unix-domain-socket daemon (`0600`, zero exposed TCP ports) coordinates sub-millisecond AST symbol leases. Two agents can edit sibling functions in the same file concurrently without clobbering each other or duplicating `target/` / `node_modules/`.
3. **In-memory syntax gate:** Every edit is spliced and re-parsed with `tree-sitter` in memory before touching disk—catching truncated or syntactically broken model output before it corrupts your working tree.
4. **Surgical symbol-level rollback:** Every edit is journaled in `.symgraft/` with content-addressed blobs so you can roll back a single symbol (or transaction ID) without reverting sibling edits in the same file.

## Supported languages

- Rust (`.rs`)
- Python (`.py`, `.pyi`)
- TypeScript / TSX (`.ts`, `.mts`, `.cts`, `.tsx`)
- JavaScript (`.js`, `.mjs`, `.cjs`, `.jsx`)
- Go (`.go`)

## Build & Test

```bash
cargo test
cargo build --release
```

Install locally onto your `PATH`:

```bash
cargo install --path .
```

## Quick Start

### 1. Index symbols with content-addressed IDs
```bash
symgraft index src/
```

### 2. Read & edit a single symbol transactionally
```bash
symgraft read src/auth.rs::verify_token
symgraft edit src/auth.rs::verify_token@a3f9c2d1 --agent claude-code --code 'pub fn verify_token(t: &str) -> bool { t.len() >= 16 }'
```

### 3. Start the local multi-agent symbol-lease daemon
```bash
symgraft daemon
```

Now two agents can acquire sibling leases in the same file concurrently:
```bash
symgraft lease acquire src/auth.rs login --agent claude-code
symgraft lease acquire src/auth.rs logout --agent deepseek-v4
```

### 4. Surgically roll back one symbol (preserving sibling edits)
```bash
symgraft history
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
