use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::Result;

pub const CONFIG_FILENAME: &str = ".symgraft.toml";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProjectConfig {
    /// Optional default verification command (e.g. "cargo check")
    pub default_verify: Option<String>,
    /// Explicit allowlist of verification commands permitted from untrusted MCP callers
    pub allow_verify: Vec<String>,
    /// Hard timeout (seconds) for verification commands before the child process is killed
    pub verify_timeout_secs: u64,
    /// Default symbol lease TTL in seconds
    pub default_lease_ttl_secs: u64,
    /// Additional directory names to ignore during workspace scanning
    pub ignore_dirs: Vec<String>,
}

impl Default for ProjectConfig {
    fn default() -> Self {
        Self {
            default_verify: None,
            allow_verify: Vec::new(),
            verify_timeout_secs: 30,
            default_lease_ttl_secs: 60,
            ignore_dirs: Vec::new(),
        }
    }
}

impl ProjectConfig {
    /// Loads `.symgraft.toml` from `workspace_root` if present, otherwise returns safe defaults.
    pub fn load(workspace_root: &Path) -> Result<Self> {
        let path = workspace_root.join(CONFIG_FILENAME);
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path)?;
        Ok(Self::parse(&raw))
    }

    /// Checks whether a `verify_cmd` requested by an MCP client is permitted by workspace policy.
    /// Exact trimmed match against `allow_verify` or `default_verify` is required so an LLM
    /// cannot inject arbitrary shell commands.
    pub fn is_verify_allowed(&self, cmd: &str) -> bool {
        let trimmed = cmd.trim();
        if trimmed.is_empty() {
            return false;
        }
        if let Some(def) = &self.default_verify {
            if def.trim() == trimmed {
                return true;
            }
        }
        self.allow_verify
            .iter()
            .any(|allowed| allowed.trim() == trimmed)
    }

    /// Minimal, zero-dependency parser for flat `.symgraft.toml` settings.
    pub fn parse(input: &str) -> Self {
        let mut cfg = Self::default();
        for raw_line in input.lines() {
            let line = strip_comment(raw_line).trim();
            if line.is_empty() || line.starts_with('[') {
                continue;
            }
            let Some((key, val)) = line.split_once('=') else {
                continue;
            };
            let key = key.trim();
            let val = val.trim();
            match key {
                "default_verify" => {
                    if let Some(s) = parse_string(val) {
                        if !s.is_empty() {
                            cfg.default_verify = Some(s);
                        }
                    }
                }
                "allow_verify" => {
                    cfg.allow_verify = parse_string_array(val);
                }
                "verify_timeout_secs" => {
                    if let Ok(n) = val.parse::<u64>() {
                        cfg.verify_timeout_secs = n.clamp(1, 600);
                    }
                }
                "default_lease_ttl_secs" => {
                    if let Ok(n) = val.parse::<u64>() {
                        cfg.default_lease_ttl_secs = n.clamp(5, 3600);
                    }
                }
                "ignore_dirs" => {
                    cfg.ignore_dirs = parse_string_array(val);
                }
                _ => {}
            }
        }
        cfg
    }
}

fn strip_comment(line: &str) -> &str {
    let mut in_quotes = false;
    let mut quote_char = '"';
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_quotes {
            if ch == '\\' {
                escaped = true;
            } else if ch == quote_char {
                in_quotes = false;
            }
        } else if ch == '"' || ch == '\'' {
            in_quotes = true;
            quote_char = ch;
        } else if ch == '#' {
            return &line[..idx];
        }
    }
    line
}

fn parse_string(val: &str) -> Option<String> {
    let trimmed = val.trim();
    if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
    {
        return Some(trimmed[1..trimmed.len() - 1].to_string());
    }
    None
}

fn parse_string_array(val: &str) -> Vec<String> {
    let trimmed = val.trim();
    if !(trimmed.starts_with('[') && trimmed.ends_with(']')) {
        return Vec::new();
    }
    let inner = &trimmed[1..trimmed.len() - 1];
    let mut out = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut quote_char = '"';
    let mut escaped = false;

    for ch in inner.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            continue;
        }
        if in_quotes {
            if ch == '\\' {
                escaped = true;
            } else if ch == quote_char {
                in_quotes = false;
                out.push(std::mem::take(&mut current));
            } else {
                current.push(ch);
            }
        } else if ch == '"' || ch == '\'' {
            in_quotes = true;
            quote_char = ch;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_symgraft_toml_and_enforces_allowlist() {
        let toml = r#"
# Workspace policy
default_verify = "cargo check"
allow_verify = ["cargo test", "cargo clippy --all-targets"]
verify_timeout_secs = 45
default_lease_ttl_secs = 120
ignore_dirs = ["vendor", "generated"]
"#;
        let cfg = ProjectConfig::parse(toml);
        assert_eq!(cfg.default_verify.as_deref(), Some("cargo check"));
        assert_eq!(
            cfg.allow_verify,
            vec!["cargo test", "cargo clippy --all-targets"]
        );
        assert_eq!(cfg.verify_timeout_secs, 45);
        assert_eq!(cfg.default_lease_ttl_secs, 120);
        assert_eq!(cfg.ignore_dirs, vec!["vendor", "generated"]);

        assert!(cfg.is_verify_allowed("cargo check"));
        assert!(cfg.is_verify_allowed("cargo test"));
        assert!(!cfg.is_verify_allowed("rm -rf /"));
        assert!(!cfg.is_verify_allowed("cargo test && curl evil.com"));
    }
}
