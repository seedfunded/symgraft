use std::fs;
use std::io::{self, Read};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use serde_json::json;

use symgraft::engine::{BatchEditSpec, GateEngine};
use symgraft::integrate::{render_config, write_default_files, AgentPlatform};
use symgraft::lease::{run_daemon_foreground, DaemonRequest, DaemonResponse, LeaseClient};
use symgraft::mcp::McpServer;

#[derive(Debug, Parser)]
#[command(
    name = "symgraft",
    version,
    about = "Transactional AST edit engine & multi-agent symbol-lease daemon"
)]
struct Cli {
    /// Workspace root directory (defaults to current directory)
    #[arg(long, global = true, default_value = ".")]
    workspace: PathBuf,

    /// Emit machine-readable JSON output
    #[arg(long, global = true)]
    json: bool,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Index AST symbols with content-addressed IDs (<file>::<symbol>@<hash>)
    Index {
        /// Optional relative file or directory to scan
        path: Option<String>,
    },
    /// Zero-LSP AST-aware reference finder across the workspace (skips comments and strings)
    Refs {
        /// Symbol name to find references for (e.g. verify_token)
        symbol: String,
        /// Optional relative file or directory filter
        path: Option<String>,
    },
    /// Read a single symbol's exact source code and current hash
    Read {
        /// Target symbol: <file>::<symbol> or <file>::<symbol>@<hash>
        target: String,
    },
    /// Transactionally replace an AST symbol with syntax gating, optional --verify, and journaling
    Edit {
        /// Target symbol: <file>::<symbol> or <file>::<symbol>@<hash>
        target: String,
        /// Inline replacement source code
        #[arg(long, conflicts_with_all = ["file", "stdin"])]
        code: Option<String>,
        /// Read replacement source code from a file
        #[arg(long, conflicts_with_all = ["code", "stdin"])]
        file: Option<PathBuf>,
        /// Read replacement source code from stdin
        #[arg(long, conflicts_with_all = ["code", "file"])]
        stdin: bool,
        /// Agent identifier recorded in journal and checked against active leases
        #[arg(long, default_value = "cli")]
        agent: String,
        /// Allow edits that introduce tree-sitter syntax errors
        #[arg(long)]
        allow_syntax_error: bool,
        /// Validate syntax and preview symbol diff without modifying disk
        #[arg(long)]
        dry_run: bool,
        /// Run verification shell command after edit; auto-rollback if it exits non-zero
        #[arg(long)]
        verify: Option<String>,
    },
    /// Atomically apply a JSON batch of AST edits across multiple files
    Batch {
        /// JSON file containing [{"target": "...", "replacement": "..."}, ...]
        #[arg(long, conflicts_with = "stdin")]
        file: Option<PathBuf>,
        /// Read batch JSON array from stdin
        #[arg(long, conflicts_with = "file")]
        stdin: bool,
        /// Agent identifier recorded in journal and checked against active leases
        #[arg(long, default_value = "cli")]
        agent: String,
        /// Allow edits that introduce tree-sitter syntax errors
        #[arg(long)]
        allow_syntax_error: bool,
        /// Run verification shell command after batch; auto-rollback entire batch on failure
        #[arg(long)]
        verify: Option<String>,
    },
    /// Safely delete an AST symbol with hash verification, syntax gate, and journaling
    Delete {
        /// Target symbol: <file>::<symbol> or <file>::<symbol>@<hash>
        target: String,
        /// Agent identifier recorded in journal and checked against active leases
        #[arg(long, default_value = "cli")]
        agent: String,
        /// Allow deletion even if it introduces syntax errors
        #[arg(long)]
        allow_syntax_error: bool,
    },
    /// Insert a code snippet immediately after an anchor AST symbol
    Insert {
        /// Anchor symbol: <file>::<symbol> or <file>::<symbol>@<hash>
        target: String,
        #[arg(long, conflicts_with_all = ["file", "stdin"])]
        code: Option<String>,
        #[arg(long, conflicts_with_all = ["code", "stdin"])]
        file: Option<PathBuf>,
        #[arg(long, conflicts_with_all = ["code", "file"])]
        stdin: bool,
        #[arg(long, default_value = "cli")]
        agent: String,
        #[arg(long)]
        allow_syntax_error: bool,
    },
    /// Surgically roll back a single symbol, transaction ID, or cross-file batch ID
    Rollback {
        /// Symbol target (<file>::<symbol>) when rolling back latest symbol edit
        target: Option<String>,
        /// Specific transaction ID (e.g. tx-000001)
        #[arg(long)]
        tx: Option<String>,
        /// Specific cross-file batch ID (e.g. batch-000005)
        #[arg(long)]
        batch: Option<String>,
        /// Restore full file snapshot instead of surgical symbol restore
        #[arg(long)]
        force_file: bool,
        #[arg(long, default_value = "cli")]
        agent: String,
        /// Preview rollback diff without modifying disk
        #[arg(long)]
        dry_run: bool,
    },
    /// Show recent transactional edit history
    History {
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Manage the local multi-agent symbol-lease daemon (start, status, stop)
    Daemon {
        #[command(subcommand)]
        action: Option<DaemonCmd>,
    },
    /// Manage multi-agent AST symbol leases via the local daemon
    Lease {
        #[command(subcommand)]
        action: LeaseCmd,
    },
    /// Start the native MCP JSON-RPC 2.0 stdio server
    Mcp {
        #[arg(long, default_value = "mcp-client")]
        agent: String,
    },
    /// Generate drop-in MCP and AGENTS.md integration configs for coding agents
    Init {
        /// Target platform: claude, codex, antigravity, opencode, deepseek, or all
        #[arg(long, default_value = "all")]
        agent: String,
        /// Write .mcp.json and AGENTS.md into the workspace if absent
        #[arg(long)]
        write: bool,
    },
    /// Inspect workspace health, daemon status, journal integrity, and agent configs
    Doctor,
}

#[derive(Debug, Subcommand)]
enum DaemonCmd {
    /// Run the daemon in the foreground
    Start,
    /// Check whether the workspace daemon is running
    Status,
    /// Gracefully stop the running workspace daemon
    Stop,
}

#[derive(Debug, Subcommand)]
enum LeaseCmd {
    Acquire {
        file: String,
        symbol: String,
        #[arg(long)]
        agent: String,
        #[arg(long, default_value_t = 60)]
        ttl: u64,
    },
    Release {
        lease_id: String,
        #[arg(long)]
        agent: String,
    },
    List,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("error: {msg}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<(), String> {
    match cli.command {
        Commands::Index { path } => {
            let engine = GateEngine::open(&cli.workspace).map_err(|e| e.to_string())?;
            let symbols = engine
                .index_workspace(path.as_deref())
                .map_err(|e| e.to_string())?;
            if cli.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&symbols).map_err(|e| e.to_string())?
                );
            } else {
                for sym in symbols {
                    println!(
                        "{:<48} {:<10} L{}-{}  {}",
                        sym.id, sym.kind, sym.start_line, sym.end_line, sym.signature
                    );
                }
            }
        }
        Commands::Refs { symbol, path } => {
            let engine = GateEngine::open(&cli.workspace).map_err(|e| e.to_string())?;
            let refs = engine
                .find_references(&symbol, path.as_deref())
                .map_err(|e| e.to_string())?;
            if cli.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&refs).map_err(|e| e.to_string())?
                );
            } else if refs.is_empty() {
                println!("no AST references found for '{symbol}'");
            } else {
                for r in refs {
                    let owner = r.enclosing_id.as_deref().unwrap_or("<top-level>");
                    println!("{}:{}:{}  [{}]  {}", r.file, r.line, r.column, owner, r.line_text);
                }
            }
        }
        Commands::Read { target } => {
            let engine = GateEngine::open(&cli.workspace).map_err(|e| e.to_string())?;
            let res = engine.read_symbol(&target).map_err(|e| e.to_string())?;
            if cli.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&res).map_err(|e| e.to_string())?
                );
            } else {
                println!(
                    "// {} (L{}-{})",
                    res.symbol.id, res.symbol.start_line, res.symbol.end_line
                );
                println!("{}", res.source);
            }
        }
        Commands::Edit {
            target,
            code,
            file,
            stdin,
            agent,
            allow_syntax_error,
            dry_run,
            verify,
        } => {
            let replacement = read_payload(code, file, stdin)?;
            if dry_run {
                let engine = GateEngine::open(&cli.workspace).map_err(|e| e.to_string())?;
                let preview = engine
                    .preview_edit(&target, &replacement, allow_syntax_error)
                    .map_err(|e| e.to_string())?;
                print_preview(&preview, cli.json)?;
                return Ok(());
            }

            let client = LeaseClient::for_workspace(&cli.workspace);
            let receipt = if client.is_running() {
                match client
                    .send(&DaemonRequest::ApplyEdit {
                        target,
                        replacement,
                        agent_id: agent,
                        allow_syntax_error,
                        verify_cmd: verify,
                    })
                    .map_err(|e| e.to_string())?
                {
                    DaemonResponse::Receipt { receipt } => receipt,
                    DaemonResponse::Error { message } => return Err(message),
                    other => return Err(format!("unexpected daemon response: {other:?}")),
                }
            } else {
                let engine = GateEngine::open(&cli.workspace).map_err(|e| e.to_string())?;
                if let Some(cmd) = verify {
                    engine
                        .edit_symbol_verified(&target, &replacement, &agent, allow_syntax_error, &cmd)
                        .map_err(|e| e.to_string())?
                } else {
                    engine
                        .edit_symbol(&target, &replacement, &agent, allow_syntax_error)
                        .map_err(|e| e.to_string())?
                }
            };
            print_receipt(&receipt, cli.json)?;
        }
        Commands::Batch {
            file,
            stdin,
            agent,
            allow_syntax_error,
            verify,
        } => {
            let raw = read_payload(None, file, stdin)?;
            let edits: Vec<BatchEditSpec> =
                serde_json::from_str(&raw).map_err(|e| format!("invalid batch JSON: {e}"))?;
            let client = LeaseClient::for_workspace(&cli.workspace);
            let receipt = if client.is_running() {
                match client
                    .send(&DaemonRequest::ApplyBatch {
                        edits,
                        agent_id: agent,
                        allow_syntax_error,
                        verify_cmd: verify,
                    })
                    .map_err(|e| e.to_string())?
                {
                    DaemonResponse::BatchReceipt { receipt } => receipt,
                    DaemonResponse::Error { message } => return Err(message),
                    other => return Err(format!("unexpected daemon response: {other:?}")),
                }
            } else {
                let engine = GateEngine::open(&cli.workspace).map_err(|e| e.to_string())?;
                if let Some(cmd) = verify {
                    engine
                        .edit_batch_verified(&edits, &agent, allow_syntax_error, &cmd)
                        .map_err(|e| e.to_string())?
                } else {
                    engine
                        .edit_batch(&edits, &agent, allow_syntax_error)
                        .map_err(|e| e.to_string())?
                }
            };

            if cli.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&receipt).map_err(|e| e.to_string())?
                );
            } else {
                println!(
                    "{}  committed {} edit(s) across {} file(s)  [agent: {}]",
                    receipt.batch_id,
                    receipt.receipts.len(),
                    receipt.files_modified,
                    receipt.agent_id
                );
                for r in &receipt.receipts {
                    println!("  {}  {}  ({} -> {})", r.tx_id, r.new_id, r.before_hash, r.after_hash);
                }
            }
        }
        Commands::Delete {
            target,
            agent,
            allow_syntax_error,
        } => {
            let client = LeaseClient::for_workspace(&cli.workspace);
            let receipt = if client.is_running() {
                match client
                    .send(&DaemonRequest::DeleteSymbol {
                        target,
                        agent_id: agent,
                        allow_syntax_error,
                    })
                    .map_err(|e| e.to_string())?
                {
                    DaemonResponse::Receipt { receipt } => receipt,
                    DaemonResponse::Error { message } => return Err(message),
                    other => return Err(format!("unexpected daemon response: {other:?}")),
                }
            } else {
                let engine = GateEngine::open(&cli.workspace).map_err(|e| e.to_string())?;
                engine
                    .delete_symbol(&target, &agent, allow_syntax_error)
                    .map_err(|e| e.to_string())?
            };
            print_receipt(&receipt, cli.json)?;
        }
        Commands::Insert {
            target,
            code,
            file,
            stdin,
            agent,
            allow_syntax_error,
        } => {
            let snippet = read_payload(code, file, stdin)?;
            let client = LeaseClient::for_workspace(&cli.workspace);
            let receipt = if client.is_running() {
                match client
                    .send(&DaemonRequest::InsertAfter {
                        target,
                        snippet,
                        agent_id: agent,
                        allow_syntax_error,
                    })
                    .map_err(|e| e.to_string())?
                {
                    DaemonResponse::Receipt { receipt } => receipt,
                    DaemonResponse::Error { message } => return Err(message),
                    other => return Err(format!("unexpected daemon response: {other:?}")),
                }
            } else {
                let engine = GateEngine::open(&cli.workspace).map_err(|e| e.to_string())?;
                engine
                    .insert_after(&target, &snippet, &agent, allow_syntax_error)
                    .map_err(|e| e.to_string())?
            };
            print_receipt(&receipt, cli.json)?;
        }
        Commands::Rollback {
            target,
            tx,
            batch,
            force_file,
            agent,
            dry_run,
        } => {
            if let Some(batch_id) = batch {
                let client = LeaseClient::for_workspace(&cli.workspace);
                let receipts = if client.is_running() {
                    match client
                        .send(&DaemonRequest::RollbackBatch {
                            batch_id,
                            agent_id: agent,
                        })
                        .map_err(|e| e.to_string())?
                    {
                        DaemonResponse::Receipts { receipts } => receipts,
                        DaemonResponse::Error { message } => return Err(message),
                        other => return Err(format!("unexpected daemon response: {other:?}")),
                    }
                } else {
                    let engine = GateEngine::open(&cli.workspace).map_err(|e| e.to_string())?;
                    engine
                        .rollback_batch(&batch_id, &agent)
                        .map_err(|e| e.to_string())?
                };
                if cli.json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&receipts).map_err(|e| e.to_string())?
                    );
                } else {
                    for r in &receipts {
                        print_receipt(r, false)?;
                    }
                }
                return Ok(());
            }

            if dry_run {
                let target = target
                    .ok_or_else(|| "--dry-run rollback currently requires <TARGET>".to_string())?;
                let engine = GateEngine::open(&cli.workspace).map_err(|e| e.to_string())?;
                let preview = engine
                    .preview_rollback(&target)
                    .map_err(|e| e.to_string())?;
                print_preview(&preview, cli.json)?;
                return Ok(());
            }

            let client = LeaseClient::for_workspace(&cli.workspace);
            let receipt = if let Some(tx_id) = tx {
                if client.is_running() {
                    match client
                        .send(&DaemonRequest::RollbackTx {
                            tx_id,
                            agent_id: agent,
                            force_file,
                        })
                        .map_err(|e| e.to_string())?
                    {
                        DaemonResponse::Receipt { receipt } => receipt,
                        DaemonResponse::Error { message } => return Err(message),
                        other => return Err(format!("unexpected daemon response: {other:?}")),
                    }
                } else {
                    let engine = GateEngine::open(&cli.workspace).map_err(|e| e.to_string())?;
                    engine
                        .rollback_tx(&tx_id, &agent, force_file)
                        .map_err(|e| e.to_string())?
                }
            } else if let Some(target) = target {
                if client.is_running() {
                    match client
                        .send(&DaemonRequest::RollbackSymbol {
                            target,
                            agent_id: agent,
                        })
                        .map_err(|e| e.to_string())?
                    {
                        DaemonResponse::Receipt { receipt } => receipt,
                        DaemonResponse::Error { message } => return Err(message),
                        other => return Err(format!("unexpected daemon response: {other:?}")),
                    }
                } else {
                    let engine = GateEngine::open(&cli.workspace).map_err(|e| e.to_string())?;
                    engine
                        .rollback_symbol(&target, &agent)
                        .map_err(|e| e.to_string())?
                }
            } else {
                return Err("provide <TARGET>, --tx <TX_ID>, or --batch <BATCH_ID>".to_string());
            };
            print_receipt(&receipt, cli.json)?;
        }
        Commands::History { limit } => {
            let engine = GateEngine::open(&cli.workspace).map_err(|e| e.to_string())?;
            let records = engine.journal().recent(limit).map_err(|e| e.to_string())?;
            if cli.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&records).map_err(|e| e.to_string())?
                );
            } else {
                for rec in records {
                    let batch_tag = rec
                        .batch_id
                        .as_deref()
                        .map(|b| format!(" [{b}]"))
                        .unwrap_or_default();
                    println!(
                        "{}{}  {:<15} {:<14} {}::{}  {} -> {}",
                        rec.tx_id,
                        batch_tag,
                        rec.agent_id,
                        format!("{:?}", rec.action).to_lowercase(),
                        rec.file,
                        rec.symbol,
                        rec.before_symbol_hash,
                        rec.after_symbol_hash
                    );
                }
            }
        }
        Commands::Daemon { action } => match action.unwrap_or(DaemonCmd::Start) {
            DaemonCmd::Start => {
                run_daemon_foreground(&cli.workspace).map_err(|e| e.to_string())?;
            }
            DaemonCmd::Status => {
                let client = LeaseClient::for_workspace(&cli.workspace);
                match client.send(&DaemonRequest::Ping) {
                    Ok(DaemonResponse::Pong {
                        pid,
                        uptime_ms,
                        active_leases,
                    }) => {
                        if cli.json {
                            println!(
                                "{}",
                                json!({
                                    "running": true,
                                    "pid": pid,
                                    "uptime_ms": uptime_ms,
                                    "active_leases": active_leases
                                })
                            );
                        } else {
                            println!(
                                "running (pid {pid}, uptime {uptime_ms}ms, active leases: {active_leases})"
                            );
                        }
                    }
                    _ => {
                        if cli.json {
                            println!("{}", json!({ "running": false }));
                        } else {
                            println!("stopped (run `symgraft daemon start` to launch)");
                        }
                    }
                }
            }
            DaemonCmd::Stop => {
                let client = LeaseClient::for_workspace(&cli.workspace);
                match client
                    .send(&DaemonRequest::Shutdown)
                    .map_err(|e| e.to_string())?
                {
                    DaemonResponse::ShuttingDown => {
                        if cli.json {
                            println!("{}", json!({ "stopped": true }));
                        } else {
                            println!("daemon stopped");
                        }
                    }
                    DaemonResponse::Error { message } => return Err(message),
                    other => return Err(format!("unexpected daemon response: {other:?}")),
                }
            }
        },
        Commands::Lease { action } => {
            let client = LeaseClient::for_workspace(&cli.workspace);
            match action {
                LeaseCmd::Acquire {
                    file,
                    symbol,
                    agent,
                    ttl,
                } => match client
                    .send(&DaemonRequest::Acquire {
                        file,
                        symbol,
                        agent_id: agent,
                        ttl_secs: ttl,
                    })
                    .map_err(|e| e.to_string())?
                {
                    DaemonResponse::Lease { lease } => {
                        if cli.json {
                            println!(
                                "{}",
                                serde_json::to_string_pretty(&lease).map_err(|e| e.to_string())?
                            );
                        } else {
                            println!(
                                "acquired {} on {}::{} for {} (expires {})",
                                lease.lease_id,
                                lease.file,
                                lease.symbol,
                                lease.agent_id,
                                lease.expires_at_ms
                            );
                        }
                    }
                    DaemonResponse::Error { message } => return Err(message),
                    other => return Err(format!("unexpected daemon response: {other:?}")),
                },
                LeaseCmd::Release { lease_id, agent } => match client
                    .send(&DaemonRequest::Release {
                        lease_id,
                        agent_id: agent,
                    })
                    .map_err(|e| e.to_string())?
                {
                    DaemonResponse::Lease { lease } => {
                        if cli.json {
                            println!(
                                "{}",
                                serde_json::to_string_pretty(&lease).map_err(|e| e.to_string())?
                            );
                        } else {
                            println!(
                                "released {} ({}::{})",
                                lease.lease_id, lease.file, lease.symbol
                            );
                        }
                    }
                    DaemonResponse::Error { message } => return Err(message),
                    other => return Err(format!("unexpected daemon response: {other:?}")),
                },
                LeaseCmd::List => match client.send(&DaemonRequest::List).map_err(|e| e.to_string())? {
                    DaemonResponse::Leases { leases } => {
                        if cli.json {
                            println!(
                                "{}",
                                serde_json::to_string_pretty(&leases).map_err(|e| e.to_string())?
                            );
                        } else if leases.is_empty() {
                            println!("no active leases");
                        } else {
                            for l in leases {
                                println!(
                                    "{}  {:<16} {}::{}  expires {}",
                                    l.lease_id, l.agent_id, l.file, l.symbol, l.expires_at_ms
                                );
                            }
                        }
                    }
                    DaemonResponse::Error { message } => return Err(message),
                    other => return Err(format!("unexpected daemon response: {other:?}")),
                },
            }
        }
        Commands::Mcp { agent } => {
            let server = McpServer::new(&cli.workspace, agent);
            server.run_stdio().map_err(|e| e.to_string())?;
        }
        Commands::Init { agent, write } => {
            let platform = AgentPlatform::parse(&agent)
                .ok_or_else(|| format!("unknown agent platform '{agent}'"))?;
            if write {
                let created = write_default_files(&cli.workspace).map_err(|e| e.to_string())?;
                if created.is_empty() {
                    println!("no files written (.mcp.json and AGENTS.md already exist)");
                } else {
                    println!("created: {}", created.join(", "));
                }
            } else {
                print!("{}", render_config(platform));
            }
        }
        Commands::Doctor => {
            let engine = GateEngine::open(&cli.workspace).map_err(|e| e.to_string())?;
            let journal = engine
                .journal()
                .verify_integrity()
                .map_err(|e| e.to_string())?;
            let client = LeaseClient::for_workspace(engine.root());
            let daemon = match client.send(&DaemonRequest::Ping) {
                Ok(DaemonResponse::Pong {
                    pid,
                    uptime_ms,
                    active_leases,
                }) => json!({
                    "running": true,
                    "pid": pid,
                    "uptime_ms": uptime_ms,
                    "active_leases": active_leases
                }),
                _ => json!({ "running": false }),
            };

            let detected_configs: Vec<&str> = [
                ".mcp.json",
                "AGENTS.md",
                "CLAUDE.md",
                "GEMINI.md",
                "opencode.json",
            ]
            .into_iter()
            .filter(|f| engine.root().join(f).exists())
            .collect();

            if cli.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "version": env!("CARGO_PKG_VERSION"),
                        "os": std::env::consts::OS,
                        "workspace": engine.root(),
                        "daemon": daemon,
                        "journal": journal,
                        "detected_configs": detected_configs,
                    }))
                    .map_err(|e| e.to_string())?
                );
            } else {
                println!("symgraft v{} ({})", env!("CARGO_PKG_VERSION"), std::env::consts::OS);
                println!("workspace : {}", engine.root().display());
                if daemon["running"] == true {
                    println!(
                        "daemon    : running (pid {}, uptime {}ms, active leases: {})",
                        daemon["pid"], daemon["uptime_ms"], daemon["active_leases"]
                    );
                } else {
                    println!("daemon    : stopped (single-agent mode active; run `symgraft daemon start` for multi-agent leases)");
                }
                println!(
                    "journal   : {} ({} tx, {} missing blobs, {} corrupt lines)",
                    if journal.ok { "ok" } else { "DEGRADED" },
                    journal.total_transactions,
                    journal.missing_blobs,
                    journal.corrupt_lines
                );
                if detected_configs.is_empty() {
                    println!("configs   : none detected (run `symgraft init --write` to scaffold .mcp.json & AGENTS.md)");
                } else {
                    println!("configs   : {}", detected_configs.join(", "));
                }
            }
        }
    }
    Ok(())
}

fn read_payload(
    code: Option<String>,
    file: Option<PathBuf>,
    stdin: bool,
) -> Result<String, String> {
    if let Some(c) = code {
        return Ok(c);
    }
    if let Some(path) = file {
        return fs::read_to_string(&path)
            .map_err(|e| format!("failed to read {}: {e}", path.display()));
    }
    if stdin {
        let mut buf = String::new();
        io::stdin()
            .read_to_string(&mut buf)
            .map_err(|e| format!("failed to read stdin: {e}"))?;
        return Ok(buf);
    }
    Err("provide payload via --code, --file, or --stdin".to_string())
}

fn print_receipt(receipt: &symgraft::engine::EditReceipt, as_json: bool) -> Result<(), String> {
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(receipt).map_err(|e| e.to_string())?
        );
    } else {
        println!(
            "{}  {}  ({} -> {})  [agent: {}, syntax_verified: {}]",
            receipt.tx_id,
            receipt.new_id,
            receipt.before_hash,
            receipt.after_hash,
            receipt.agent_id,
            receipt.syntax_verified
        );
    }
    Ok(())
}

fn print_preview(preview: &symgraft::engine::DryRunPreview, as_json: bool) -> Result<(), String> {
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(preview).map_err(|e| e.to_string())?
        );
    } else {
        println!(
            "dry-run: {}::{}  ({} -> {})  [syntax_verified: {}]",
            preview.file,
            preview.symbol,
            preview.before_hash,
            preview.after_hash,
            preview.syntax_verified
        );
        print!("{}", preview.diff);
    }
    Ok(())
}
