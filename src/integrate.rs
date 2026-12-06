use std::fs;
use std::path::Path;

use crate::error::Result;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentPlatform {
    Claude,
    Codex,
    Antigravity,
    OpenCode,
    DeepSeek,
    All,
}

impl AgentPlatform {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.to_ascii_lowercase().as_str() {
            "claude" | "claude-code" => Some(Self::Claude),
            "codex" | "chatgpt" => Some(Self::Codex),
            "antigravity" | "gemini" => Some(Self::Antigravity),
            "opencode" => Some(Self::OpenCode),
            "deepseek" | "kimi" | "qwen" | "glm" => Some(Self::DeepSeek),
            "all" => Some(Self::All),
            _ => None,
        }
    }
}

pub fn render_mcp_json() -> String {
    r#"{
  "mcpServers": {
    "symgraft": {
      "command": "symgraft",
      "args": ["mcp", "--agent", "claude-code"]
    }
  }
}
"#
    .to_string()
}

pub fn render_codex_toml() -> String {
    r#"[mcp_servers.symgraft]
command = "symgraft"
args = ["mcp", "--agent", "codex-cli"]
"#
    .to_string()
}

pub fn render_opencode_json() -> String {
    r#"{
  "mcp": {
    "symgraft": {
      "type": "local",
      "command": ["symgraft", "mcp", "--agent", "opencode"]
    }
  }
}
"#
    .to_string()
}

pub fn render_agents_md_snippet() -> String {
    r#"## AST-Safe Editing with symgraft

When editing Rust, Python, TypeScript, JavaScript, or Go files in this repository:
1. Run `ast_index` (or `symgraft index <path>`) to get stable `<file>::<symbol>@<hash>` IDs instead of guessing line numbers.
2. When collaborating with other coding agents (Claude Code, Codex CLI, Antigravity, OpenCode, DeepSeek, Kimi, Qwen, GLM), call `ast_lease_acquire` on the target symbol before editing and `ast_lease_release` when done.
3. Apply changes with `ast_edit` passing `<file>::<symbol>@<hash>`. Syntax errors and stale hashes are rejected in memory before touching disk.
4. If an edit breaks a test or contract, roll back only that symbol via `ast_rollback` without touching sibling edits in the same file.
"#
    .to_string()
}

pub fn render_config(platform: AgentPlatform) -> String {
    match platform {
        AgentPlatform::Claude => format!(
            "# Claude Code (.mcp.json)\n{}\n# CLAUDE.md / AGENTS.md snippet\n{}",
            render_mcp_json(),
            render_agents_md_snippet()
        ),
        AgentPlatform::Codex => format!(
            "# OpenAI Codex CLI (~/.codex/config.toml)\n{}\n# AGENTS.md snippet\n{}",
            render_codex_toml(),
            render_agents_md_snippet()
        ),
        AgentPlatform::Antigravity => format!(
            "# Antigravity / Gemini CLI (settings.json mcpServers block)\n{}\n# GEMINI.md / AGENTS.md snippet\n{}",
            render_mcp_json().replace("claude-code", "antigravity"),
            render_agents_md_snippet()
        ),
        AgentPlatform::OpenCode => format!(
            "# OpenCode (opencode.json)\n{}\n# AGENTS.md snippet\n{}",
            render_opencode_json(),
            render_agents_md_snippet()
        ),
        AgentPlatform::DeepSeek => format!(
            "# DeepSeek Harness / Kimi / Qwen / GLM (MCP stdio or CLI)\n{}\n# Universal AGENTS.md instructions\n{}",
            render_mcp_json().replace("claude-code", "deepseek-harness"),
            render_agents_md_snippet()
        ),
        AgentPlatform::All => format!(
            "=== Claude Code (.mcp.json) ===\n{}\n=== Codex CLI (~/.codex/config.toml) ===\n{}\n=== Antigravity / Gemini CLI (settings.json) ===\n{}\n=== OpenCode (opencode.json) ===\n{}\n=== DeepSeek / Kimi / Qwen / GLM (AGENTS.md) ===\n{}",
            render_mcp_json(),
            render_codex_toml(),
            render_mcp_json().replace("claude-code", "antigravity"),
            render_opencode_json(),
            render_agents_md_snippet()
        ),
    }
}

pub fn render_symgraft_toml_template() -> String {
    r#"# symgraft workspace policy
# Uncomment commands that MCP coding agents (LLMs) are allowed to run via verify_cmd.
# default_verify = "cargo check"
allow_verify = []
verify_timeout_secs = 30
default_lease_ttl_secs = 60
ignore_dirs = []
"#
    .to_string()
}

pub fn write_default_files(workspace: &Path) -> Result<Vec<String>> {
    let mut written = Vec::new();
    let mcp_path = workspace.join(".mcp.json");
    if !mcp_path.exists() {
        fs::write(&mcp_path, render_mcp_json())?;
        written.push(".mcp.json".to_string());
    }
    let agents_path = workspace.join("AGENTS.md");
    if !agents_path.exists() {
        fs::write(&agents_path, render_agents_md_snippet())?;
        written.push("AGENTS.md".to_string());
    }
    let policy_path = workspace.join(".symgraft.toml");
    if !policy_path.exists() {
        fs::write(&policy_path, render_symgraft_toml_template())?;
        written.push(".symgraft.toml".to_string());
    }
    Ok(written)
}
