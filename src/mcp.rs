use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::engine::BatchEditSpec;
use crate::error::Result;
use crate::lease::{DaemonRequest, DaemonResponse};
use crate::service::{paginate, GateService};

const DEFAULT_MCP_PAGE_LIMIT: usize = 50;

pub struct McpServer {
    service: GateService,
    default_agent: String,
}

impl McpServer {
    pub fn new(workspace: impl AsRef<Path>, default_agent: impl Into<String>) -> Self {
        Self {
            // MCP callers are untrusted LLMs: strictly enforce `.symgraft.toml` verify_cmd allowlist
            service: GateService::new(workspace, true),
            default_agent: default_agent.into(),
        }
    }

    pub fn workspace(&self) -> PathBuf {
        self.service
            .engine()
            .map(|e| e.root().to_path_buf())
            .unwrap_or_default()
    }

    pub fn run_stdio(&self) -> Result<()> {
        let stdin = io::stdin();
        let stdout = io::stdout();
        let mut out = stdout.lock();

        for line in stdin.lock().lines() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            if let Some(response) = self.handle_line(&line) {
                writeln!(out, "{response}")?;
                out.flush()?;
            }
        }
        Ok(())
    }

    pub fn handle_line(&self, line: &str) -> Option<String> {
        let req: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(e) => {
                return Some(
                    json!({
                        "jsonrpc": "2.0",
                        "id": Value::Null,
                        "error": { "code": -32700, "message": format!("Parse error: {e}") }
                    })
                    .to_string(),
                );
            }
        };

        let id = req.get("id").cloned();
        let method = req.get("method").and_then(Value::as_str).unwrap_or("");

        if id.is_none() && method.starts_with("notifications/") {
            return None;
        }
        let id = id.unwrap_or(Value::Null);
        let params = req.get("params").cloned().unwrap_or_else(|| json!({}));

        let resp = match method {
            "initialize" => {
                let protocol = params
                    .get("protocolVersion")
                    .and_then(Value::as_str)
                    .unwrap_or("2025-11-25");
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "protocolVersion": protocol,
                        "capabilities": {
                            "tools": { "listChanged": false }
                        },
                        "serverInfo": {
                            "name": "symgraft",
                            "version": env!("CARGO_PKG_VERSION")
                        }
                    }
                })
            }
            "ping" => json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
            "tools/list" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": { "tools": tool_definitions() }
            }),
            "tools/call" => {
                let name = params.get("name").and_then(Value::as_str).unwrap_or("");
                let args = params
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                match self.dispatch_tool(name, &args) {
                    Ok(value) => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "content": [{
                                "type": "text",
                                "text": serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string())
                            }],
                            "isError": false
                        }
                    }),
                    Err(err_msg) => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "content": [{
                                "type": "text",
                                "text": err_msg
                            }],
                            "isError": true
                        }
                    }),
                }
            }
            _ => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32601, "message": format!("Method not found: {method}") }
            }),
        };

        Some(resp.to_string())
    }

    fn dispatch_tool(&self, name: &str, args: &Value) -> std::result::Result<Value, String> {
        let agent_id = args
            .get("agent_id")
            .and_then(Value::as_str)
            .unwrap_or(&self.default_agent)
            .to_string();

        match name {
            "ast_index" => {
                let engine = self.service.engine().map_err(|e| e.to_string())?;
                let path = args.get("path").and_then(Value::as_str);
                let query = args
                    .get("query")
                    .and_then(Value::as_str)
                    .map(|q| q.to_ascii_lowercase());
                let limit = args
                    .get("limit")
                    .and_then(Value::as_u64)
                    .map(|n| (n as usize).clamp(1, 500))
                    .unwrap_or(DEFAULT_MCP_PAGE_LIMIT);
                let offset = args.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;

                let mut symbols = engine.index_workspace(path).map_err(|e| e.to_string())?;
                if let Some(q) = query {
                    symbols.retain(|s| {
                        s.qualified_name.to_ascii_lowercase().contains(&q)
                            || s.file.to_ascii_lowercase().contains(&q)
                    });
                }
                let page = paginate(symbols, Some(limit), offset);
                serde_json::to_value(page).map_err(|e| e.to_string())
            }
            "ast_refs" => {
                let engine = self.service.engine().map_err(|e| e.to_string())?;
                let symbol = req_str(args, "symbol")?;
                let path = args.get("path").and_then(Value::as_str);
                let limit = args
                    .get("limit")
                    .and_then(Value::as_u64)
                    .map(|n| (n as usize).clamp(1, 500))
                    .unwrap_or(DEFAULT_MCP_PAGE_LIMIT);
                let offset = args.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;

                let refs = engine
                    .find_references(symbol, path)
                    .map_err(|e| e.to_string())?;
                let page = paginate(refs, Some(limit), offset);
                serde_json::to_value(page).map_err(|e| e.to_string())
            }
            "ast_read" => {
                let engine = self.service.engine().map_err(|e| e.to_string())?;
                let target = req_str(args, "target")?;
                let res = engine.read_symbol(target).map_err(|e| e.to_string())?;
                serde_json::to_value(res).map_err(|e| e.to_string())
            }
            "ast_edit" => {
                let target = req_str(args, "target")?;
                let replacement = req_str(args, "replacement")?;
                let allow_syntax_error = args
                    .get("allow_syntax_error")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let verify_cmd = args
                    .get("verify_cmd")
                    .and_then(Value::as_str)
                    .map(|s| s.to_string());

                let receipt = self
                    .service
                    .edit(
                        target,
                        replacement,
                        &agent_id,
                        allow_syntax_error,
                        verify_cmd,
                    )
                    .map_err(|e| e.to_string())?;
                serde_json::to_value(receipt).map_err(|e| e.to_string())
            }
            "ast_batch" => {
                let raw_edits = args
                    .get("edits")
                    .ok_or_else(|| "missing required array argument 'edits'".to_string())?;
                let edits: Vec<BatchEditSpec> =
                    serde_json::from_value(raw_edits.clone()).map_err(|e| e.to_string())?;
                let allow_syntax_error = args
                    .get("allow_syntax_error")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let verify_cmd = args
                    .get("verify_cmd")
                    .and_then(Value::as_str)
                    .map(|s| s.to_string());

                let receipt = self
                    .service
                    .batch(edits, &agent_id, allow_syntax_error, verify_cmd)
                    .map_err(|e| e.to_string())?;
                serde_json::to_value(receipt).map_err(|e| e.to_string())
            }
            "ast_delete" => {
                let target = req_str(args, "target")?;
                let allow_syntax_error = args
                    .get("allow_syntax_error")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let receipt = self
                    .service
                    .delete(target, &agent_id, allow_syntax_error)
                    .map_err(|e| e.to_string())?;
                serde_json::to_value(receipt).map_err(|e| e.to_string())
            }
            "ast_insert" => {
                let target = req_str(args, "target")?;
                let snippet = req_str(args, "snippet")?;
                let allow_syntax_error = args
                    .get("allow_syntax_error")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let receipt = self
                    .service
                    .insert_after(target, snippet, &agent_id, allow_syntax_error)
                    .map_err(|e| e.to_string())?;
                serde_json::to_value(receipt).map_err(|e| e.to_string())
            }
            "ast_rollback" => {
                let force_file = args
                    .get("force_file")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if let Some(batch_id) = args.get("batch_id").and_then(Value::as_str) {
                    let receipts = self
                        .service
                        .rollback_batch(batch_id, &agent_id)
                        .map_err(|e| e.to_string())?;
                    serde_json::to_value(receipts).map_err(|e| e.to_string())
                } else if let Some(tx_id) = args.get("tx_id").and_then(Value::as_str) {
                    let receipt = self
                        .service
                        .rollback_tx(tx_id, &agent_id, force_file)
                        .map_err(|e| e.to_string())?;
                    serde_json::to_value(receipt).map_err(|e| e.to_string())
                } else {
                    let target = req_str(args, "target")?;
                    let receipt = self
                        .service
                        .rollback_symbol(target, &agent_id)
                        .map_err(|e| e.to_string())?;
                    serde_json::to_value(receipt).map_err(|e| e.to_string())
                }
            }
            "ast_lease_acquire" => {
                let file = req_str(args, "file")?.to_string();
                let symbol = req_str(args, "symbol")?.to_string();
                let default_ttl = self
                    .service
                    .engine()
                    .map(|e| e.config().default_lease_ttl_secs)
                    .unwrap_or(60);
                let ttl_secs = args
                    .get("ttl_secs")
                    .and_then(Value::as_u64)
                    .unwrap_or(default_ttl);
                match self
                    .service
                    .client()
                    .send(&DaemonRequest::Acquire {
                        file,
                        symbol,
                        agent_id,
                        ttl_secs,
                    })
                    .map_err(|e| e.to_string())?
                {
                    DaemonResponse::Lease { lease } => {
                        serde_json::to_value(lease).map_err(|e| e.to_string())
                    }
                    DaemonResponse::Error { message } => Err(message),
                    other => Err(format!("unexpected daemon response: {other:?}")),
                }
            }
            "ast_lease_renew" => {
                let lease_id = req_str(args, "lease_id")?.to_string();
                let default_ttl = self
                    .service
                    .engine()
                    .map(|e| e.config().default_lease_ttl_secs)
                    .unwrap_or(60);
                let ttl_secs = args
                    .get("ttl_secs")
                    .and_then(Value::as_u64)
                    .unwrap_or(default_ttl);
                match self
                    .service
                    .client()
                    .send(&DaemonRequest::Renew {
                        lease_id,
                        agent_id,
                        ttl_secs,
                    })
                    .map_err(|e| e.to_string())?
                {
                    DaemonResponse::Lease { lease } => {
                        serde_json::to_value(lease).map_err(|e| e.to_string())
                    }
                    DaemonResponse::Error { message } => Err(message),
                    other => Err(format!("unexpected daemon response: {other:?}")),
                }
            }
            "ast_lease_release" => {
                let lease_id = req_str(args, "lease_id")?.to_string();
                match self
                    .service
                    .client()
                    .send(&DaemonRequest::Release { lease_id, agent_id })
                    .map_err(|e| e.to_string())?
                {
                    DaemonResponse::Lease { lease } => {
                        serde_json::to_value(lease).map_err(|e| e.to_string())
                    }
                    DaemonResponse::Error { message } => Err(message),
                    other => Err(format!("unexpected daemon response: {other:?}")),
                }
            }
            "ast_lease_list" => {
                let client = self.service.client();
                if !client.is_running() {
                    return Ok(json!({ "daemon_running": false, "leases": [] }));
                }
                match client
                    .send(&DaemonRequest::List)
                    .map_err(|e| e.to_string())?
                {
                    DaemonResponse::Leases { leases } => {
                        Ok(json!({ "daemon_running": true, "leases": leases }))
                    }
                    DaemonResponse::Error { message } => Err(message),
                    other => Err(format!("unexpected daemon response: {other:?}")),
                }
            }
            _ => Err(format!("unknown tool: {name}")),
        }
    }
}

fn req_str<'a>(args: &'a Value, key: &str) -> std::result::Result<&'a str, String> {
    args.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("missing required string argument '{key}'"))
}

fn tool_definitions() -> Value {
    json!([
        {
            "name": "ast_index",
            "description": "Index AST symbols in a file or workspace, returning paginated content-addressed IDs (<file>::<symbol>@<hash>) and compact signatures.",
            "annotations": { "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false },
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Optional relative file or directory path" },
                    "query": { "type": "string", "description": "Optional case-insensitive substring filter on symbol name or path" },
                    "limit": { "type": "integer", "default": 50, "description": "Max symbols to return (1-500, default 50)" },
                    "offset": { "type": "integer", "default": 0, "description": "Pagination offset" }
                }
            }
        },
        {
            "name": "ast_refs",
            "description": "Zero-LSP AST-aware reference finder across the workspace. Skips comments and string literals and returns paginated call sites with their enclosing <file>::<symbol>@<hash>.",
            "annotations": { "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false },
            "inputSchema": {
                "type": "object",
                "properties": {
                    "symbol": { "type": "string", "description": "Symbol name to find references for (e.g. verify_token)" },
                    "path": { "type": "string", "description": "Optional relative file or directory filter" },
                    "limit": { "type": "integer", "default": 50, "description": "Max references to return (1-500, default 50)" },
                    "offset": { "type": "integer", "default": 0, "description": "Pagination offset" }
                },
                "required": ["symbol"]
            }
        },
        {
            "name": "ast_read",
            "description": "Read a single AST symbol's exact source code and current hash without loading the whole file.",
            "annotations": { "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false },
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target": { "type": "string", "description": "Symbol target: <file>::<symbol> or <file>::<symbol>@<hash>" }
                },
                "required": ["target"]
            }
        },
        {
            "name": "ast_edit",
            "description": "Transactionally replace an AST symbol by <file>::<symbol>@<hash>. Verifies hash freshness, validates full-file tree-sitter syntax in memory before writing, respects multi-agent symbol leases, optionally runs an allowlisted verify_cmd (.symgraft.toml) with automatic rollback on failure, and journals the edit.",
            "annotations": { "readOnlyHint": false, "destructiveHint": false, "idempotentHint": false, "openWorldHint": false },
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target": { "type": "string", "description": "Symbol target with optional optimistic hash: <file>::<symbol>@<hash>" },
                    "replacement": { "type": "string", "description": "Complete replacement source code for the symbol" },
                    "agent_id": { "type": "string" },
                    "allow_syntax_error": { "type": "boolean" },
                    "verify_cmd": { "type": "string", "description": "Optional verification command allowlisted in .symgraft.toml; auto-rolls back if non-zero" }
                },
                "required": ["target", "replacement"]
            }
        },
        {
            "name": "ast_batch",
            "description": "Atomically apply multiple AST symbol edits across one or more files. Validates ALL hashes, leases, and full-file tree-sitter syntax in memory before touching disk; optionally runs an allowlisted verify_cmd (.symgraft.toml) and auto-rolls back the entire batch on failure.",
            "annotations": { "readOnlyHint": false, "destructiveHint": false, "idempotentHint": false, "openWorldHint": false },
            "inputSchema": {
                "type": "object",
                "properties": {
                    "edits": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "target": { "type": "string" },
                                "replacement": { "type": "string" }
                            },
                            "required": ["target", "replacement"]
                        }
                    },
                    "agent_id": { "type": "string" },
                    "allow_syntax_error": { "type": "boolean" },
                    "verify_cmd": { "type": "string" }
                },
                "required": ["edits"]
            }
        },
        {
            "name": "ast_delete",
            "description": "Safely delete an AST symbol with hash verification, in-memory syntax gating, lease checks, and journaling.",
            "annotations": { "readOnlyHint": false, "destructiveHint": true, "idempotentHint": false, "openWorldHint": false },
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target": { "type": "string" },
                    "agent_id": { "type": "string" },
                    "allow_syntax_error": { "type": "boolean" }
                },
                "required": ["target"]
            }
        },
        {
            "name": "ast_insert",
            "description": "Insert a new code snippet immediately after an existing AST symbol with in-memory syntax validation and journaling.",
            "annotations": { "readOnlyHint": false, "destructiveHint": false, "idempotentHint": false, "openWorldHint": false },
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target": { "type": "string" },
                    "snippet": { "type": "string" },
                    "agent_id": { "type": "string" },
                    "allow_syntax_error": { "type": "boolean" }
                },
                "required": ["target", "snippet"]
            }
        },
        {
            "name": "ast_rollback",
            "description": "Surgically roll back a single symbol, transaction ID, or entire cross-file batch ID.",
            "annotations": { "readOnlyHint": false, "destructiveHint": true, "idempotentHint": false, "openWorldHint": false },
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target": { "type": "string" },
                    "tx_id": { "type": "string" },
                    "batch_id": { "type": "string" },
                    "force_file": { "type": "boolean" },
                    "agent_id": { "type": "string" }
                }
            }
        },
        {
            "name": "ast_lease_acquire",
            "description": "Acquire an exclusive AST symbol lease from the local symgraft daemon so concurrent agents can edit sibling symbols in the same file without conflicts.",
            "annotations": { "readOnlyHint": false, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false },
            "inputSchema": {
                "type": "object",
                "properties": {
                    "file": { "type": "string" },
                    "symbol": { "type": "string" },
                    "agent_id": { "type": "string" },
                    "ttl_secs": { "type": "integer", "default": 60 }
                },
                "required": ["file", "symbol"]
            }
        },
        {
            "name": "ast_lease_renew",
            "description": "Extend the TTL of an active AST symbol lease held by the caller agent.",
            "annotations": { "readOnlyHint": false, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false },
            "inputSchema": {
                "type": "object",
                "properties": {
                    "lease_id": { "type": "string" },
                    "agent_id": { "type": "string" },
                    "ttl_secs": { "type": "integer", "default": 60 }
                },
                "required": ["lease_id"]
            }
        },
        {
            "name": "ast_lease_release",
            "description": "Release an active AST symbol lease.",
            "annotations": { "readOnlyHint": false, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false },
            "inputSchema": {
                "type": "object",
                "properties": {
                    "lease_id": { "type": "string" },
                    "agent_id": { "type": "string" }
                },
                "required": ["lease_id"]
            }
        },
        {
            "name": "ast_lease_list",
            "description": "List all currently active AST symbol leases across agents.",
            "annotations": { "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false },
            "inputSchema": {
                "type": "object",
                "properties": {}
            }
        }
    ])
}
