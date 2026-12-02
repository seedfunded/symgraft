use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::engine::{BatchEditSpec, GateEngine};
use crate::error::Result;
use crate::lease::{DaemonRequest, DaemonResponse, LeaseClient};

pub struct McpServer {
    workspace: PathBuf,
    default_agent: String,
}

impl McpServer {
    pub fn new(workspace: impl AsRef<Path>, default_agent: impl Into<String>) -> Self {
        Self {
            workspace: workspace.as_ref().to_path_buf(),
            default_agent: default_agent.into(),
        }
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
                let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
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
        let engine = GateEngine::open(&self.workspace).map_err(|e| e.to_string())?;
        let client = LeaseClient::for_workspace(&self.workspace);
        let agent_id = args
            .get("agent_id")
            .and_then(Value::as_str)
            .unwrap_or(&self.default_agent)
            .to_string();

        match name {
            "ast_index" => {
                let path = args.get("path").and_then(Value::as_str);
                let symbols = engine.index_workspace(path).map_err(|e| e.to_string())?;
                serde_json::to_value(symbols).map_err(|e| e.to_string())
            }
            "ast_refs" => {
                let symbol = req_str(args, "symbol")?;
                let path = args.get("path").and_then(Value::as_str);
                let refs = engine
                    .find_references(symbol, path)
                    .map_err(|e| e.to_string())?;
                serde_json::to_value(refs).map_err(|e| e.to_string())
            }
            "ast_read" => {
                let target = req_str(args, "target")?;
                let res = engine.read_symbol(target).map_err(|e| e.to_string())?;
                serde_json::to_value(res).map_err(|e| e.to_string())
            }
            "ast_edit" => {
                let target = req_str(args, "target")?.to_string();
                let replacement = req_str(args, "replacement")?.to_string();
                let allow_syntax_error = args
                    .get("allow_syntax_error")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let verify_cmd = args
                    .get("verify_cmd")
                    .and_then(Value::as_str)
                    .map(|s| s.to_string());

                if client.is_running() {
                    match client
                        .send(&DaemonRequest::ApplyEdit {
                            target,
                            replacement,
                            agent_id,
                            allow_syntax_error,
                            verify_cmd,
                        })
                        .map_err(|e| e.to_string())?
                    {
                        DaemonResponse::Receipt { receipt } => {
                            serde_json::to_value(receipt).map_err(|e| e.to_string())
                        }
                        DaemonResponse::Error { message } => Err(message),
                        other => Err(format!("unexpected daemon response: {other:?}")),
                    }
                } else {
                    let receipt = if let Some(cmd) = verify_cmd {
                        engine.edit_symbol_verified(
                            &target,
                            &replacement,
                            &agent_id,
                            allow_syntax_error,
                            &cmd,
                        )
                    } else {
                        engine.edit_symbol(&target, &replacement, &agent_id, allow_syntax_error)
                    }
                    .map_err(|e| e.to_string())?;
                    serde_json::to_value(receipt).map_err(|e| e.to_string())
                }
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

                if client.is_running() {
                    match client
                        .send(&DaemonRequest::ApplyBatch {
                            edits,
                            agent_id,
                            allow_syntax_error,
                            verify_cmd,
                        })
                        .map_err(|e| e.to_string())?
                    {
                        DaemonResponse::BatchReceipt { receipt } => {
                            serde_json::to_value(receipt).map_err(|e| e.to_string())
                        }
                        DaemonResponse::Error { message } => Err(message),
                        other => Err(format!("unexpected daemon response: {other:?}")),
                    }
                } else {
                    let receipt = if let Some(cmd) = verify_cmd {
                        engine.edit_batch_verified(&edits, &agent_id, allow_syntax_error, &cmd)
                    } else {
                        engine.edit_batch(&edits, &agent_id, allow_syntax_error)
                    }
                    .map_err(|e| e.to_string())?;
                    serde_json::to_value(receipt).map_err(|e| e.to_string())
                }
            }
            "ast_delete" => {
                let target = req_str(args, "target")?.to_string();
                let allow_syntax_error = args
                    .get("allow_syntax_error")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);

                if client.is_running() {
                    match client
                        .send(&DaemonRequest::DeleteSymbol {
                            target,
                            agent_id,
                            allow_syntax_error,
                        })
                        .map_err(|e| e.to_string())?
                    {
                        DaemonResponse::Receipt { receipt } => {
                            serde_json::to_value(receipt).map_err(|e| e.to_string())
                        }
                        DaemonResponse::Error { message } => Err(message),
                        other => Err(format!("unexpected daemon response: {other:?}")),
                    }
                } else {
                    let receipt = engine
                        .delete_symbol(&target, &agent_id, allow_syntax_error)
                        .map_err(|e| e.to_string())?;
                    serde_json::to_value(receipt).map_err(|e| e.to_string())
                }
            }
            "ast_insert" => {
                let target = req_str(args, "target")?.to_string();
                let snippet = req_str(args, "snippet")?.to_string();
                let allow_syntax_error = args
                    .get("allow_syntax_error")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);

                if client.is_running() {
                    match client
                        .send(&DaemonRequest::InsertAfter {
                            target,
                            snippet,
                            agent_id,
                            allow_syntax_error,
                        })
                        .map_err(|e| e.to_string())?
                    {
                        DaemonResponse::Receipt { receipt } => {
                            serde_json::to_value(receipt).map_err(|e| e.to_string())
                        }
                        DaemonResponse::Error { message } => Err(message),
                        other => Err(format!("unexpected daemon response: {other:?}")),
                    }
                } else {
                    let receipt = engine
                        .insert_after(&target, &snippet, &agent_id, allow_syntax_error)
                        .map_err(|e| e.to_string())?;
                    serde_json::to_value(receipt).map_err(|e| e.to_string())
                }
            }
            "ast_rollback" => {
                let force_file = args
                    .get("force_file")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if let Some(batch_id) = args.get("batch_id").and_then(Value::as_str) {
                    if client.is_running() {
                        match client
                            .send(&DaemonRequest::RollbackBatch {
                                batch_id: batch_id.to_string(),
                                agent_id,
                            })
                            .map_err(|e| e.to_string())?
                        {
                            DaemonResponse::Receipts { receipts } => {
                                serde_json::to_value(receipts).map_err(|e| e.to_string())
                            }
                            DaemonResponse::Error { message } => Err(message),
                            other => Err(format!("unexpected daemon response: {other:?}")),
                        }
                    } else {
                        let receipts = engine
                            .rollback_batch(batch_id, &agent_id)
                            .map_err(|e| e.to_string())?;
                        serde_json::to_value(receipts).map_err(|e| e.to_string())
                    }
                } else if let Some(tx_id) = args.get("tx_id").and_then(Value::as_str) {
                    if client.is_running() {
                        match client
                            .send(&DaemonRequest::RollbackTx {
                                tx_id: tx_id.to_string(),
                                agent_id,
                                force_file,
                            })
                            .map_err(|e| e.to_string())?
                        {
                            DaemonResponse::Receipt { receipt } => {
                                serde_json::to_value(receipt).map_err(|e| e.to_string())
                            }
                            DaemonResponse::Error { message } => Err(message),
                            other => Err(format!("unexpected daemon response: {other:?}")),
                        }
                    } else {
                        let receipt = engine
                            .rollback_tx(tx_id, &agent_id, force_file)
                            .map_err(|e| e.to_string())?;
                        serde_json::to_value(receipt).map_err(|e| e.to_string())
                    }
                } else {
                    let target = req_str(args, "target")?.to_string();
                    if client.is_running() {
                        match client
                            .send(&DaemonRequest::RollbackSymbol { target, agent_id })
                            .map_err(|e| e.to_string())?
                        {
                            DaemonResponse::Receipt { receipt } => {
                                serde_json::to_value(receipt).map_err(|e| e.to_string())
                            }
                            DaemonResponse::Error { message } => Err(message),
                            other => Err(format!("unexpected daemon response: {other:?}")),
                        }
                    } else {
                        let receipt = engine
                            .rollback_symbol(&target, &agent_id)
                            .map_err(|e| e.to_string())?;
                        serde_json::to_value(receipt).map_err(|e| e.to_string())
                    }
                }
            }
            "ast_lease_acquire" => {
                let file = req_str(args, "file")?.to_string();
                let symbol = req_str(args, "symbol")?.to_string();
                let ttl_secs = args.get("ttl_secs").and_then(Value::as_u64).unwrap_or(60);
                match client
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
            "ast_lease_release" => {
                let lease_id = req_str(args, "lease_id")?.to_string();
                match client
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
                if !client.is_running() {
                    return Ok(json!({ "daemon_running": false, "leases": [] }));
                }
                match client.send(&DaemonRequest::List).map_err(|e| e.to_string())? {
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
            "description": "Index AST symbols in a file or workspace, returning stable content-addressed IDs (<file>::<symbol>@<hash>) and compact signatures.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Optional relative file or directory path" }
                }
            }
        },
        {
            "name": "ast_refs",
            "description": "Zero-LSP AST-aware reference finder across the workspace. Skips comments and string literals and returns each call site with its enclosing <file>::<symbol>@<hash>.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "symbol": { "type": "string", "description": "Symbol name to find references for (e.g. verify_token or AuthService::verify_token)" },
                    "path": { "type": "string", "description": "Optional relative file or directory filter" }
                },
                "required": ["symbol"]
            }
        },
        {
            "name": "ast_read",
            "description": "Read a single AST symbol's exact source code and current hash without loading the whole file.",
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
            "description": "Transactionally replace an AST symbol by <file>::<symbol>@<hash>. Verifies hash freshness, validates full-file tree-sitter syntax in memory before writing, respects multi-agent symbol leases, optionally runs a verify_cmd with automatic rollback on failure, and journals the edit.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target": { "type": "string", "description": "Symbol target with optional optimistic hash: <file>::<symbol>@<hash>" },
                    "replacement": { "type": "string", "description": "Complete replacement source code for the symbol" },
                    "agent_id": { "type": "string" },
                    "allow_syntax_error": { "type": "boolean" },
                    "verify_cmd": { "type": "string", "description": "Optional shell command (e.g. 'cargo check') — auto-rolls back if it exits non-zero" }
                },
                "required": ["target", "replacement"]
            }
        },
        {
            "name": "ast_batch",
            "description": "Atomically apply multiple AST symbol edits across one or more files. Validates ALL hashes, leases, and full-file tree-sitter syntax in memory before touching disk; optionally runs verify_cmd and auto-rolls back the entire batch on failure.",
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
            "name": "ast_lease_release",
            "description": "Release an active AST symbol lease.",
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
            "inputSchema": {
                "type": "object",
                "properties": {}
            }
        }
    ])
}
