use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::ast::SymbolTarget;
use crate::engine::{EditReceipt, GateEngine};
use crate::error::{GateError, Result};
use crate::journal::now_ms;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Lease {
    pub lease_id: String,
    pub file: String,
    pub symbol: String,
    pub agent_id: String,
    pub acquired_at_ms: u64,
    pub expires_at_ms: u64,
}

#[derive(Debug, Default)]
pub struct LeaseTable {
    leases: HashMap<String, Lease>,
    counter: u64,
}

impl LeaseTable {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn prune_expired(&mut self, now: u64) {
        self.leases.retain(|_, lease| lease.expires_at_ms > now);
    }

    pub fn acquire(
        &mut self,
        file: &str,
        symbol: &str,
        agent_id: &str,
        ttl_secs: u64,
    ) -> Result<Lease> {
        let now = now_ms();
        self.prune_expired(now);

        let norm_file = file.replace('\\', "/");
        let ttl_ms = ttl_secs.clamp(5, 3600) * 1000;

        // Check hierarchical conflicts in the same file
        for existing in self.leases.values_mut() {
            if existing.file != norm_file {
                continue;
            }
            if symbols_conflict(&existing.symbol, symbol) {
                if existing.agent_id == agent_id && existing.symbol == symbol {
                    // Idempotent re-acquire / renew by same agent
                    existing.expires_at_ms = now + ttl_ms;
                    return Ok(existing.clone());
                }
                return Err(GateError::LeaseConflict {
                    file: norm_file,
                    symbol: symbol.to_string(),
                    holder: existing.agent_id.clone(),
                    lease_id: existing.lease_id.clone(),
                    expires_at_ms: existing.expires_at_ms,
                });
            }
        }

        self.counter += 1;
        let lease_id = format!("lease-{:06}", self.counter);
        let lease = Lease {
            lease_id: lease_id.clone(),
            file: norm_file,
            symbol: symbol.to_string(),
            agent_id: agent_id.to_string(),
            acquired_at_ms: now,
            expires_at_ms: now + ttl_ms,
        };
        self.leases.insert(lease_id, lease.clone());
        Ok(lease)
    }

    pub fn check_write_allowed(&mut self, file: &str, symbol: &str, agent_id: &str) -> Result<()> {
        let now = now_ms();
        self.prune_expired(now);
        let norm_file = file.replace('\\', "/");

        for existing in self.leases.values() {
            if existing.file != norm_file {
                continue;
            }
            if existing.agent_id != agent_id && symbols_conflict(&existing.symbol, symbol) {
                return Err(GateError::LeaseConflict {
                    file: norm_file,
                    symbol: symbol.to_string(),
                    holder: existing.agent_id.clone(),
                    lease_id: existing.lease_id.clone(),
                    expires_at_ms: existing.expires_at_ms,
                });
            }
        }
        Ok(())
    }

    pub fn renew(&mut self, lease_id: &str, agent_id: &str, ttl_secs: u64) -> Result<Lease> {
        let now = now_ms();
        self.prune_expired(now);
        let ttl_ms = ttl_secs.clamp(5, 3600) * 1000;
        let lease = self
            .leases
            .get_mut(lease_id)
            .ok_or_else(|| GateError::LeaseNotFound(lease_id.to_string()))?;
        if lease.agent_id != agent_id {
            return Err(GateError::LeaseConflict {
                file: lease.file.clone(),
                symbol: lease.symbol.clone(),
                holder: lease.agent_id.clone(),
                lease_id: lease.lease_id.clone(),
                expires_at_ms: lease.expires_at_ms,
            });
        }
        lease.expires_at_ms = now + ttl_ms;
        Ok(lease.clone())
    }

    pub fn release(&mut self, lease_id: &str, agent_id: &str) -> Result<Lease> {
        let now = now_ms();
        self.prune_expired(now);
        let existing = self
            .leases
            .get(lease_id)
            .ok_or_else(|| GateError::LeaseNotFound(lease_id.to_string()))?;
        if existing.agent_id != agent_id {
            return Err(GateError::LeaseConflict {
                file: existing.file.clone(),
                symbol: existing.symbol.clone(),
                holder: existing.agent_id.clone(),
                lease_id: existing.lease_id.clone(),
                expires_at_ms: existing.expires_at_ms,
            });
        }
        Ok(self.leases.remove(lease_id).expect("checked above"))
    }

    pub fn list(&mut self) -> Vec<Lease> {
        self.prune_expired(now_ms());
        let mut out: Vec<Lease> = self.leases.values().cloned().collect();
        out.sort_by(|a, b| a.lease_id.cmp(&b.lease_id));
        out
    }
}

/// Two symbols in the same file conflict if they are identical or one is nested inside the other
/// (e.g. `AuthService` and `AuthService::verify_token`). Sibling symbols like `login` and `logout`
/// do NOT conflict and can be edited concurrently.
pub fn symbols_conflict(a: &str, b: &str) -> bool {
    if a == b || a == "*" || b == "*" {
        return true;
    }
    let a_prefix = format!("{a}::");
    let b_prefix = format!("{b}::");
    b.starts_with(&a_prefix) || a.starts_with(&b_prefix)
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum DaemonRequest {
    Ping,
    Acquire {
        file: String,
        symbol: String,
        agent_id: String,
        ttl_secs: u64,
    },
    Renew {
        lease_id: String,
        agent_id: String,
        ttl_secs: u64,
    },
    Release {
        lease_id: String,
        agent_id: String,
    },
    List,
    ApplyEdit {
        target: String,
        replacement: String,
        agent_id: String,
        allow_syntax_error: bool,
    },
    InsertAfter {
        target: String,
        snippet: String,
        agent_id: String,
        allow_syntax_error: bool,
    },
    RollbackSymbol {
        target: String,
        agent_id: String,
    },
    RollbackTx {
        tx_id: String,
        agent_id: String,
        force_file: bool,
    },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum DaemonResponse {
    Pong { pid: u32, uptime_ms: u64 },
    Lease { lease: Lease },
    Leases { leases: Vec<Lease> },
    Receipt { receipt: EditReceipt },
    Error { message: String },
}

pub fn socket_path(workspace_root: &Path) -> PathBuf {
    workspace_root.join(".symgraft").join("daemon.sock")
}

struct DaemonState {
    engine: GateEngine,
    leases: Mutex<LeaseTable>,
    file_locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    started_at_ms: AtomicU64,
}

impl DaemonState {
    fn file_mutex(&self, file: &str) -> Arc<Mutex<()>> {
        let mut map = self.file_locks.lock().expect("file_locks poisoned");
        map.entry(file.replace('\\', "/"))
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    fn handle(&self, req: DaemonRequest) -> DaemonResponse {
        match req {
            DaemonRequest::Ping => DaemonResponse::Pong {
                pid: std::process::id(),
                uptime_ms: now_ms().saturating_sub(self.started_at_ms.load(Ordering::Relaxed)),
            },
            DaemonRequest::Acquire {
                file,
                symbol,
                agent_id,
                ttl_secs,
            } => {
                let mut table = self.leases.lock().expect("leases poisoned");
                match table.acquire(&file, &symbol, &agent_id, ttl_secs) {
                    Ok(lease) => DaemonResponse::Lease { lease },
                    Err(e) => DaemonResponse::Error {
                        message: e.to_string(),
                    },
                }
            }
            DaemonRequest::Renew {
                lease_id,
                agent_id,
                ttl_secs,
            } => {
                let mut table = self.leases.lock().expect("leases poisoned");
                match table.renew(&lease_id, &agent_id, ttl_secs) {
                    Ok(lease) => DaemonResponse::Lease { lease },
                    Err(e) => DaemonResponse::Error {
                        message: e.to_string(),
                    },
                }
            }
            DaemonRequest::Release { lease_id, agent_id } => {
                let mut table = self.leases.lock().expect("leases poisoned");
                match table.release(&lease_id, &agent_id) {
                    Ok(lease) => DaemonResponse::Lease { lease },
                    Err(e) => DaemonResponse::Error {
                        message: e.to_string(),
                    },
                }
            }
            DaemonRequest::List => {
                let mut table = self.leases.lock().expect("leases poisoned");
                DaemonResponse::Leases {
                    leases: table.list(),
                }
            }
            DaemonRequest::ApplyEdit {
                target,
                replacement,
                agent_id,
                allow_syntax_error,
            } => {
                let parsed = match SymbolTarget::parse(&target) {
                    Ok(p) => p,
                    Err(e) => {
                        return DaemonResponse::Error {
                            message: e.to_string(),
                        }
                    }
                };
                {
                    let mut table = self.leases.lock().expect("leases poisoned");
                    if let Err(e) =
                        table.check_write_allowed(&parsed.file, &parsed.symbol, &agent_id)
                    {
                        return DaemonResponse::Error {
                            message: e.to_string(),
                        };
                    }
                }
                let file_lock = self.file_mutex(&parsed.file);
                let _guard = file_lock.lock().expect("file mutex poisoned");
                match self
                    .engine
                    .edit_symbol(&target, &replacement, &agent_id, allow_syntax_error)
                {
                    Ok(receipt) => DaemonResponse::Receipt { receipt },
                    Err(e) => DaemonResponse::Error {
                        message: e.to_string(),
                    },
                }
            }
            DaemonRequest::InsertAfter {
                target,
                snippet,
                agent_id,
                allow_syntax_error,
            } => {
                let parsed = match SymbolTarget::parse(&target) {
                    Ok(p) => p,
                    Err(e) => {
                        return DaemonResponse::Error {
                            message: e.to_string(),
                        }
                    }
                };
                {
                    let mut table = self.leases.lock().expect("leases poisoned");
                    if let Err(e) =
                        table.check_write_allowed(&parsed.file, &parsed.symbol, &agent_id)
                    {
                        return DaemonResponse::Error {
                            message: e.to_string(),
                        };
                    }
                }
                let file_lock = self.file_mutex(&parsed.file);
                let _guard = file_lock.lock().expect("file mutex poisoned");
                match self
                    .engine
                    .insert_after(&target, &snippet, &agent_id, allow_syntax_error)
                {
                    Ok(receipt) => DaemonResponse::Receipt { receipt },
                    Err(e) => DaemonResponse::Error {
                        message: e.to_string(),
                    },
                }
            }
            DaemonRequest::RollbackSymbol { target, agent_id } => {
                let parsed = match SymbolTarget::parse(&target) {
                    Ok(p) => p,
                    Err(e) => {
                        return DaemonResponse::Error {
                            message: e.to_string(),
                        }
                    }
                };
                let file_lock = self.file_mutex(&parsed.file);
                let _guard = file_lock.lock().expect("file mutex poisoned");
                match self.engine.rollback_symbol(&target, &agent_id) {
                    Ok(receipt) => DaemonResponse::Receipt { receipt },
                    Err(e) => DaemonResponse::Error {
                        message: e.to_string(),
                    },
                }
            }
            DaemonRequest::RollbackTx {
                tx_id,
                agent_id,
                force_file,
            } => match self.engine.rollback_tx(&tx_id, &agent_id, force_file) {
                Ok(receipt) => DaemonResponse::Receipt { receipt },
                Err(e) => DaemonResponse::Error {
                    message: e.to_string(),
                },
            },
        }
    }
}

pub struct DaemonHandle {
    shutdown: Arc<AtomicBool>,
    sock: PathBuf,
    join: Option<thread::JoinHandle<()>>,
}

impl DaemonHandle {
    pub fn socket_path(&self) -> &Path {
        &self.sock
    }

    pub fn stop(mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        let _ = UnixStream::connect(&self.sock);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
        let _ = fs::remove_file(&self.sock);
    }
}

impl Drop for DaemonHandle {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        let _ = UnixStream::connect(&self.sock);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
        let _ = fs::remove_file(&self.sock);
    }
}

pub fn spawn_daemon(workspace_root: &Path) -> Result<DaemonHandle> {
    let engine = GateEngine::open(workspace_root)?;
    let sock = socket_path(engine.root());
    if sock.exists() {
        let _ = fs::remove_file(&sock);
    }
    let listener = UnixListener::bind(&sock)?;
    fs::set_permissions(&sock, fs::Permissions::from_mode(0o600))?;
    listener.set_nonblocking(true)?;

    let state = Arc::new(DaemonState {
        engine,
        leases: Mutex::new(LeaseTable::new()),
        file_locks: Mutex::new(HashMap::new()),
        started_at_ms: AtomicU64::new(now_ms()),
    });
    let shutdown = Arc::new(AtomicBool::new(false));
    let shutdown_clone = Arc::clone(&shutdown);

    let join = thread::spawn(move || {
        while !shutdown_clone.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((stream, _)) => {
                    let st = Arc::clone(&state);
                    thread::spawn(move || {
                        let _ = handle_client(stream, &st);
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });

    Ok(DaemonHandle {
        shutdown,
        sock,
        join: Some(join),
    })
}

pub fn run_daemon_foreground(workspace_root: &Path) -> Result<()> {
    let engine = GateEngine::open(workspace_root)?;
    let sock = socket_path(engine.root());
    if sock.exists() {
        let _ = fs::remove_file(&sock);
    }
    let listener = UnixListener::bind(&sock)?;
    fs::set_permissions(&sock, fs::Permissions::from_mode(0o600))?;

    eprintln!(
        "symgraft daemon listening on {} (workspace: {})",
        sock.display(),
        engine.root().display()
    );

    let state = Arc::new(DaemonState {
        engine,
        leases: Mutex::new(LeaseTable::new()),
        file_locks: Mutex::new(HashMap::new()),
        started_at_ms: AtomicU64::new(now_ms()),
    });

    for incoming in listener.incoming() {
        match incoming {
            Ok(stream) => {
                let st = Arc::clone(&state);
                thread::spawn(move || {
                    let _ = handle_client(stream, &st);
                });
            }
            Err(e) => {
                eprintln!("symgraft daemon accept error: {e}");
            }
        }
    }
    Ok(())
}

fn handle_client(stream: UnixStream, state: &DaemonState) -> Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    let n = reader.read_line(&mut line)?;
    if n == 0 {
        return Ok(());
    }
    let resp = match serde_json::from_str::<DaemonRequest>(&line) {
        Ok(req) => state.handle(req),
        Err(e) => DaemonResponse::Error {
            message: format!("invalid daemon request: {e}"),
        },
    };
    let mut writer = stream;
    let payload = serde_json::to_string(&resp)?;
    writeln!(writer, "{payload}")?;
    writer.flush()?;
    Ok(())
}

pub struct LeaseClient {
    sock: PathBuf,
}

impl LeaseClient {
    pub fn for_workspace(workspace_root: &Path) -> Self {
        let root = workspace_root
            .canonicalize()
            .unwrap_or_else(|_| workspace_root.to_path_buf());
        Self {
            sock: socket_path(&root),
        }
    }

    pub fn is_running(&self) -> bool {
        self.sock.exists() && matches!(self.send(&DaemonRequest::Ping), Ok(DaemonResponse::Pong { .. }))
    }

    pub fn send(&self, req: &DaemonRequest) -> Result<DaemonResponse> {
        let mut stream = UnixStream::connect(&self.sock)
            .map_err(|e| GateError::Daemon(format!("cannot connect to {}: {e}", self.sock.display())))?;
        stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        stream.set_write_timeout(Some(Duration::from_secs(5)))?;

        let line = serde_json::to_string(req)?;
        writeln!(stream, "{line}")?;
        stream.flush()?;

        let mut reader = BufReader::new(stream);
        let mut resp_line = String::new();
        reader.read_line(&mut resp_line)?;
        let resp: DaemonResponse = serde_json::from_str(&resp_line)?;
        Ok(resp)
    }
}
