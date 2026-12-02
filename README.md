# symgraft

**Transactional AST edit engine and multi-agent symbol-lease daemon in Rust.**

`symgraft` replaces fragile text patching (`str_replace` / `apply_patch`) and heavy `git worktree` duplication with a single static Rust binary that works across **Claude Code**, **OpenAI Codex CLI**, **Antigravity / Gemini CLI**, **OpenCode**, **DeepSeek harness**, **Kimi**, **Qwen**, and **GLM**.

<p align="center">
  <img src="./assets/hero-architecture.svg" alt="symgraft architecture diagram" width="100%" />
</p>

## Why symgraft

<p align="center">
  <img src="./assets/before-after.svg" alt="Traditional str_replace and git worktrees versus symgraft" width="100%" />
</p>

- **Content-addressed AST editing:** Targets symbols by `<file>::<symbol>@<hash>` using `tree-sitter` instead of brittle line numbers or whitespace-sensitive diffs.
- **Same-file multi-agent concurrency:** A local daemon (`0600` Unix socket on macOS/Linux; token-authenticated `127.0.0.1` loopback on Windows) grants sub-millisecond AST symbol leases so multiple agents edit sibling functions in the same file concurrently.
- **In-memory syntax gate & dry-run diffs:** Every edit is spliced and parsed with `tree-sitter` in memory before touching disk. Use `--dry-run` to preview the exact diff first.
- **Surgical symbol rollback:** Every transaction is stored in `.symgraft/` (`0700` on Unix) with O(1) sequence tracking and content-addressed blobs so you can roll back one symbol without touching sibling edits.
- **Hardened by default:** Canonical symlink-escape blocking, 16 MiB bounded IPC reads, poison-safe locking, bounded daemon concurrency (64 workers), multi-core parallel indexing, and zero telemetry or outbound network calls.

## Supported Languages

| Language | Extensions | Indexed Constructs |
| :--- | :--- | :--- |
| Rust | `.rs` | `fn`, `struct`, `enum`, `trait`, `impl`, `mod`, `type`, `const`, `static` |
| Python | `.py`, `.pyi` | `def`, `class`, class methods |
| TypeScript / TSX | `.ts`, `.mts`, `.cts`, `.tsx` | `function`, `class`, methods, `interface`, `type`, `enum`, top-level arrow functions |
| JavaScript | `.js`, `.mjs`, `.cjs`, `.jsx` | `function`, `class`, methods, top-level arrow functions |
| Go | `.go` | `func`, receiver methods (`Receiver::Method`), `type` |

## Installation

```bash
cargo install --path .
```

Or build and verify from source:

```bash
cargo test
cargo clippy --all-targets -- -D warnings
cargo build --release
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

### 4. Run the local multi-agent symbol-lease daemon
```bash
symgraft daemon start
symgraft daemon status
symgraft daemon stop
```

Coordinate sibling edits in the same file across different agents:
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

Print configs for every supported coding agent:
```bash
symgraft init --agent all
```

Scaffold `.mcp.json` and `AGENTS.md` in your workspace:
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
Run `symgraft mcp --agent <name>` as a local stdio MCP server, or invoke `symgraft` directly from any shell-capable agent harness with `--json` output.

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

Licensed under the [MIT License](./LICENSE). Copyright (c) 2026 seedfunded.
