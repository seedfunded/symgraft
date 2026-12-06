use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::ast::SymbolTarget;
use crate::engine::{BatchEditSpec, BatchReceipt, EditReceipt, GateEngine};
use crate::error::{GateError, Result};
use crate::journal::now_ms;

/// Maximum IPC message size accepted by the daemon (16 MiB) to prevent OOM DoS.
pub const MAX_IPC_BYTES: usize = 16 * 1024 * 1024;
/// Maximum concurrent client handler threads served by the daemon.
pub const MAX_CONCURRENT_CONNS: usize = 64;

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

struct ActiveConnGuard {
    counter: Arc<AtomicUsize>,
}

impl ActiveConnGuard {
    fn try_acquire(counter: &Arc<AtomicUsize>) -> Option<Self> {
        loop {
            let current = counter.load(Ordering::Acquire);
            if current >= MAX_CONCURRENT_CONNS {
                return None;
            }
            if counter
                .compare_exchange(current, current + 1, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
            {
                return Some(Self {
                    counter: Arc::clone(counter),
                });
            }
        }
    }
}

impl Drop for ActiveConnGuard {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::Release);
    }
}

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

        for existing in self.leases.values_mut() {
            if existing.file != norm_file {
                continue;
            }
            if symbols_conflict(&existing.symbol, symbol) {
                if existing.agent_id == agent_id && existing.symbol == symbol {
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
        let seed = format!(
            "{}-{}-{}-{}-{}-{:?}",
            std::process::id(),
            now,
            self.counter,
            norm_file,
            agent_id,
            std::time::Instant::now()
        );
        let lease_id = format!("lease-{}", &crate::ast::full_sha256(seed.as_bytes())[..12]);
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
        self.leases
            .remove(lease_id)
            .ok_or_else(|| GateError::LeaseNotFound(lease_id.to_string()))
    }

    pub fn list(&mut self) -> Vec<Lease> {
        self.prune_expired(now_ms());
        let mut out: Vec<Lease> = self.leases.values().cloned().collect();
        out.sort_by(|a, b| a.lease_id.cmp(&b.lease_id));
        out
    }
}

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
    Shutdown,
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
        #[serde(default)]
        verify_cmd: Option<String>,
    },
    ApplyBatch {
        edits: Vec<BatchEditSpec>,
        agent_id: String,
        allow_syntax_error: bool,
        #[serde(default)]
        verify_cmd: Option<String>,
    },
    DeleteSymbol {
        target: String,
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
    RollbackBatch {
        batch_id: String,
        agent_id: String,
    },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum DaemonResponse {
    Pong {
        pid: u32,
        uptime_ms: u64,
        active_leases: usize,
    },
    ShuttingDown,
    Lease {
        lease: Lease,
    },
    Leases {
        leases: Vec<Lease>,
    },
    Receipt {
        receipt: EditReceipt,
    },
    BatchReceipt {
        receipt: BatchReceipt,
    },
    Receipts {
        receipts: Vec<EditReceipt>,
    },
    Error {
        message: String,
    },
}

#[derive(Debug, Serialize, Deserialize)]
struct WireEnvelope {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    token: Option<String>,
    request: DaemonRequest,
}

pub fn socket_path(workspace_root: &Path) -> PathBuf {
    workspace_root.join(".symgraft").join("daemon.sock")
}

#[cfg(windows)]
fn port_file_path(workspace_root: &Path) -> PathBuf {
    workspace_root.join(".symgraft").join("daemon.port")
}

#[cfg(windows)]
fn token_file_path(workspace_root: &Path) -> PathBuf {
    workspace_root.join(".symgraft").join("daemon.token")
}

struct DaemonState {
    engine: GateEngine,
    leases: Mutex<LeaseTable>,
    file_locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    started_at_ms: AtomicU64,
    shutdown: Arc<AtomicBool>,
    expected_token: Option<String>,
}

impl DaemonState {
    fn file_mutex(&self, file: &str) -> Arc<Mutex<()>> {
        let mut map = lock_unpoisoned(&self.file_locks);
        map.entry(file.replace('\\', "/"))
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    fn handle_envelope(&self, env: WireEnvelope) -> DaemonResponse {
        if let Some(expected) = &self.expected_token {
            if env.token.as_deref() != Some(expected.as_str()) {
                return DaemonResponse::Error {
                    message: "unauthorized daemon request".to_string(),
                };
            }
        }
        self.handle(env.request)
    }

    fn handle(&self, req: DaemonRequest) -> DaemonResponse {
        match req {
            DaemonRequest::Ping => {
                let active_leases = lock_unpoisoned(&self.leases).list().len();
                DaemonResponse::Pong {
                    pid: std::process::id(),
                    uptime_ms: now_ms().saturating_sub(self.started_at_ms.load(Ordering::Relaxed)),
                    active_leases,
                }
            }
            DaemonRequest::Shutdown => {
                self.shutdown.store(true, Ordering::SeqCst);
                DaemonResponse::ShuttingDown
            }
            DaemonRequest::Acquire {
                file,
                symbol,
                agent_id,
                ttl_secs,
            } => {
                let mut table = lock_unpoisoned(&self.leases);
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
                let mut table = lock_unpoisoned(&self.leases);
                match table.renew(&lease_id, &agent_id, ttl_secs) {
                    Ok(lease) => DaemonResponse::Lease { lease },
                    Err(e) => DaemonResponse::Error {
                        message: e.to_string(),
                    },
                }
            }
            DaemonRequest::Release { lease_id, agent_id } => {
                let mut table = lock_unpoisoned(&self.leases);
                match table.release(&lease_id, &agent_id) {
                    Ok(lease) => DaemonResponse::Lease { lease },
                    Err(e) => DaemonResponse::Error {
                        message: e.to_string(),
                    },
                }
            }
            DaemonRequest::List => {
                let mut table = lock_unpoisoned(&self.leases);
                DaemonResponse::Leases {
                    leases: table.list(),
                }
            }
            DaemonRequest::ApplyEdit {
                target,
                replacement,
                agent_id,
                allow_syntax_error,
                verify_cmd,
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
                    let mut table = lock_unpoisoned(&self.leases);
                    if let Err(e) =
                        table.check_write_allowed(&parsed.file, &parsed.symbol, &agent_id)
                    {
                        return DaemonResponse::Error {
                            message: e.to_string(),
                        };
                    }
                }
                let file_lock = self.file_mutex(&parsed.file);
                let _guard = lock_unpoisoned(&file_lock);
                let res = if let Some(cmd) = verify_cmd {
                    self.engine.edit_symbol_verified(
                        &target,
                        &replacement,
                        &agent_id,
                        allow_syntax_error,
                        &cmd,
                    )
                } else {
                    self.engine
                        .edit_symbol(&target, &replacement, &agent_id, allow_syntax_error)
                };
                match res {
                    Ok(receipt) => DaemonResponse::Receipt { receipt },
                    Err(e) => DaemonResponse::Error {
                        message: e.to_string(),
                    },
                }
            }
            DaemonRequest::ApplyBatch {
                edits,
                agent_id,
                allow_syntax_error,
                verify_cmd,
            } => {
                let mut parsed_targets = Vec::with_capacity(edits.len());
                for spec in &edits {
                    match SymbolTarget::parse(&spec.target) {
                        Ok(p) => parsed_targets.push(p),
                        Err(e) => {
                            return DaemonResponse::Error {
                                message: e.to_string(),
                            }
                        }
                    }
                }
                {
                    let mut table = lock_unpoisoned(&self.leases);
                    for p in &parsed_targets {
                        if let Err(e) = table.check_write_allowed(&p.file, &p.symbol, &agent_id) {
                            return DaemonResponse::Error {
                                message: e.to_string(),
                            };
                        }
                    }
                }
                // Acquire per-file locks in sorted order to guarantee deadlock freedom
                let mut unique_files: Vec<String> =
                    parsed_targets.iter().map(|p| p.file.clone()).collect();
                unique_files.sort();
                unique_files.dedup();
                let locks: Vec<Arc<Mutex<()>>> =
                    unique_files.iter().map(|f| self.file_mutex(f)).collect();
                let _guards: Vec<MutexGuard<'_, ()>> =
                    locks.iter().map(|m| lock_unpoisoned(m)).collect();

                let res = if let Some(cmd) = verify_cmd {
                    self.engine
                        .edit_batch_verified(&edits, &agent_id, allow_syntax_error, &cmd)
                } else {
                    self.engine
                        .edit_batch(&edits, &agent_id, allow_syntax_error)
                };
                match res {
                    Ok(receipt) => DaemonResponse::BatchReceipt { receipt },
                    Err(e) => DaemonResponse::Error {
                        message: e.to_string(),
                    },
                }
            }
            DaemonRequest::DeleteSymbol {
                target,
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
                    let mut table = lock_unpoisoned(&self.leases);
                    if let Err(e) =
                        table.check_write_allowed(&parsed.file, &parsed.symbol, &agent_id)
                    {
                        return DaemonResponse::Error {
                            message: e.to_string(),
                        };
                    }
                }
                let file_lock = self.file_mutex(&parsed.file);
                let _guard = lock_unpoisoned(&file_lock);
                match self
                    .engine
                    .delete_symbol(&target, &agent_id, allow_syntax_error)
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
                    let mut table = lock_unpoisoned(&self.leases);
                    if let Err(e) =
                        table.check_write_allowed(&parsed.file, &parsed.symbol, &agent_id)
                    {
                        return DaemonResponse::Error {
                            message: e.to_string(),
                        };
                    }
                }
                let file_lock = self.file_mutex(&parsed.file);
                let _guard = lock_unpoisoned(&file_lock);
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
                let _guard = lock_unpoisoned(&file_lock);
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
            DaemonRequest::RollbackBatch { batch_id, agent_id } => {
                match self.engine.rollback_batch(&batch_id, &agent_id) {
                    Ok(receipts) => DaemonResponse::Receipts { receipts },
                    Err(e) => DaemonResponse::Error {
                        message: e.to_string(),
                    },
                }
            }
        }
    }
}

fn read_bounded_line<R: Read>(reader: R) -> Result<String> {
    let mut limited = BufReader::new(reader.take((MAX_IPC_BYTES + 1) as u64));
    let mut line = String::new();
    let n = limited.read_line(&mut line)?;
    if n > MAX_IPC_BYTES {
        return Err(GateError::PayloadTooLarge(MAX_IPC_BYTES));
    }
    Ok(line)
}

fn handle_stream<S: Read + Write>(mut stream: S, state: &DaemonState) -> Result<()> {
    let line = match read_bounded_line(&mut stream) {
        Ok(l) => l,
        Err(e) => {
            let resp = DaemonResponse::Error {
                message: e.to_string(),
            };
            let payload = serde_json::to_string(&resp)?;
            let _ = writeln!(stream, "{payload}");
            let _ = stream.flush();
            return Ok(());
        }
    };
    if line.trim().is_empty() {
        return Ok(());
    }

    // Accept either a wrapped WireEnvelope or a raw DaemonRequest (when no token is required)
    let resp = if let Ok(env) = serde_json::from_str::<WireEnvelope>(&line) {
        state.handle_envelope(env)
    } else if state.expected_token.is_none() {
        match serde_json::from_str::<DaemonRequest>(&line) {
            Ok(req) => state.handle(req),
            Err(e) => DaemonResponse::Error {
                message: format!("invalid daemon request: {e}"),
            },
        }
    } else {
        DaemonResponse::Error {
            message: "invalid or unauthenticated daemon request".to_string(),
        }
    };

    let payload = serde_json::to_string(&resp)?;
    writeln!(stream, "{payload}")?;
    stream.flush()?;
    Ok(())
}

// ---------- Unix Transport (macOS & Linux) ----------

#[cfg(unix)]
mod transport {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::{UnixListener, UnixStream};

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

    fn bind_checked(engine: &GateEngine) -> Result<(UnixListener, PathBuf)> {
        let sock = socket_path(engine.root());
        if sock.exists() {
            let client = LeaseClient::for_workspace(engine.root());
            if client.is_running() {
                return Err(GateError::Daemon(format!(
                    "daemon is already running at {}",
                    sock.display()
                )));
            }
            let _ = fs::remove_file(&sock);
        }
        let listener = UnixListener::bind(&sock)?;
        fs::set_permissions(&sock, fs::Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;
        Ok((listener, sock))
    }

    pub fn spawn_daemon(workspace_root: &Path) -> Result<DaemonHandle> {
        let engine = GateEngine::open(workspace_root)?;
        let (listener, sock) = bind_checked(&engine)?;
        let shutdown = Arc::new(AtomicBool::new(false));
        let active_conns = Arc::new(AtomicUsize::new(0));

        let state = Arc::new(DaemonState {
            engine,
            leases: Mutex::new(LeaseTable::new()),
            file_locks: Mutex::new(HashMap::new()),
            started_at_ms: AtomicU64::new(now_ms()),
            shutdown: Arc::clone(&shutdown),
            expected_token: None,
        });
        let shutdown_clone = Arc::clone(&shutdown);
        let sock_clone = sock.clone();

        let join = thread::spawn(move || {
            accept_loop(listener, state, shutdown_clone, active_conns);
            let _ = fs::remove_file(&sock_clone);
        });

        Ok(DaemonHandle {
            shutdown,
            sock,
            join: Some(join),
        })
    }

    pub fn run_daemon_foreground(workspace_root: &Path) -> Result<()> {
        let engine = GateEngine::open(workspace_root)?;
        let (listener, sock) = bind_checked(&engine)?;
        eprintln!(
            "symgraft daemon listening on {} (workspace: {})",
            sock.display(),
            engine.root().display()
        );

        let shutdown = Arc::new(AtomicBool::new(false));
        let active_conns = Arc::new(AtomicUsize::new(0));
        let state = Arc::new(DaemonState {
            engine,
            leases: Mutex::new(LeaseTable::new()),
            file_locks: Mutex::new(HashMap::new()),
            started_at_ms: AtomicU64::new(now_ms()),
            shutdown: Arc::clone(&shutdown),
            expected_token: None,
        });

        accept_loop(listener, state, shutdown, active_conns);
        let _ = fs::remove_file(&sock);
        Ok(())
    }

    fn accept_loop(
        listener: UnixListener,
        state: Arc<DaemonState>,
        shutdown: Arc<AtomicBool>,
        active_conns: Arc<AtomicUsize>,
    ) {
        while !shutdown.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
                    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
                    if let Some(guard) = ActiveConnGuard::try_acquire(&active_conns) {
                        let st = Arc::clone(&state);
                        thread::spawn(move || {
                            let _guard = guard;
                            let _ = handle_stream(stream, &st);
                        });
                    } else {
                        let resp = DaemonResponse::Error {
                            message: GateError::DaemonBusy(MAX_CONCURRENT_CONNS).to_string(),
                        };
                        if let Ok(payload) = serde_json::to_string(&resp) {
                            let _ = writeln!(stream, "{payload}");
                            let _ = stream.flush();
                        }
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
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
            self.sock.exists()
                && matches!(
                    self.send(&DaemonRequest::Ping),
                    Ok(DaemonResponse::Pong { .. })
                )
        }

        pub fn send(&self, req: &DaemonRequest) -> Result<DaemonResponse> {
            let mut stream = UnixStream::connect(&self.sock).map_err(|e| {
                GateError::Daemon(format!("cannot connect to {}: {e}", self.sock.display()))
            })?;
            stream.set_read_timeout(Some(Duration::from_secs(10)))?;
            stream.set_write_timeout(Some(Duration::from_secs(5)))?;

            let line = serde_json::to_string(req)?;
            writeln!(stream, "{line}")?;
            stream.flush()?;

            let resp_line = read_bounded_line(&mut stream)?;
            let resp: DaemonResponse = serde_json::from_str(&resp_line)?;
            Ok(resp)
        }
    }
}

// ---------- Windows Transport (Authenticated Localhost TCP) ----------

#[cfg(windows)]
mod transport {
    use super::*;
    use crate::ast::full_sha256;
    use std::net::{TcpListener, TcpStream};

    pub struct DaemonHandle {
        shutdown: Arc<AtomicBool>,
        port_file: PathBuf,
        token_file: PathBuf,
        addr: String,
        join: Option<thread::JoinHandle<()>>,
    }

    impl DaemonHandle {
        pub fn socket_path(&self) -> &Path {
            &self.port_file
        }

        pub fn stop(mut self) {
            self.shutdown.store(true, Ordering::SeqCst);
            let _ = TcpStream::connect(&self.addr);
            if let Some(j) = self.join.take() {
                let _ = j.join();
            }
            let _ = fs::remove_file(&self.port_file);
            let _ = fs::remove_file(&self.token_file);
        }
    }

    impl Drop for DaemonHandle {
        fn drop(&mut self) {
            self.shutdown.store(true, Ordering::SeqCst);
            let _ = TcpStream::connect(&self.addr);
            if let Some(j) = self.join.take() {
                let _ = j.join();
            }
            let _ = fs::remove_file(&self.port_file);
            let _ = fs::remove_file(&self.token_file);
        }
    }

    fn generate_token(root: &Path) -> String {
        let seed = format!(
            "{}-{}-{}-{:?}",
            std::process::id(),
            now_ms(),
            root.display(),
            std::time::Instant::now()
        );
        full_sha256(seed.as_bytes())
    }

    fn bind_checked(
        engine: &GateEngine,
    ) -> Result<(TcpListener, String, String, PathBuf, PathBuf)> {
        let port_file = port_file_path(engine.root());
        let token_file = token_file_path(engine.root());
        if port_file.exists() {
            let client = LeaseClient::for_workspace(engine.root());
            if client.is_running() {
                return Err(GateError::Daemon(
                    "daemon is already running for this workspace".to_string(),
                ));
            }
            let _ = fs::remove_file(&port_file);
            let _ = fs::remove_file(&token_file);
        }

        let listener = TcpListener::bind("127.0.0.1:0")?;
        let port = listener.local_addr()?.port();
        let addr = format!("127.0.0.1:{port}");
        let token = generate_token(engine.root());
        fs::write(&port_file, port.to_string())?;
        fs::write(&token_file, &token)?;
        listener.set_nonblocking(true)?;
        Ok((listener, addr, token, port_file, token_file))
    }

    pub fn spawn_daemon(workspace_root: &Path) -> Result<DaemonHandle> {
        let engine = GateEngine::open(workspace_root)?;
        let (listener, addr, token, port_file, token_file) = bind_checked(&engine)?;
        let shutdown = Arc::new(AtomicBool::new(false));
        let active_conns = Arc::new(AtomicUsize::new(0));

        let state = Arc::new(DaemonState {
            engine,
            leases: Mutex::new(LeaseTable::new()),
            file_locks: Mutex::new(HashMap::new()),
            started_at_ms: AtomicU64::new(now_ms()),
            shutdown: Arc::clone(&shutdown),
            expected_token: Some(token),
        });
        let shutdown_clone = Arc::clone(&shutdown);
        let pf = port_file.clone();
        let tf = token_file.clone();

        let join = thread::spawn(move || {
            accept_loop(listener, state, shutdown_clone, active_conns);
            let _ = fs::remove_file(&pf);
            let _ = fs::remove_file(&tf);
        });

        Ok(DaemonHandle {
            shutdown,
            port_file,
            token_file,
            addr,
            join: Some(join),
        })
    }

    pub fn run_daemon_foreground(workspace_root: &Path) -> Result<()> {
        let engine = GateEngine::open(workspace_root)?;
        let (listener, addr, token, port_file, token_file) = bind_checked(&engine)?;
        eprintln!(
            "symgraft daemon listening on {addr} (workspace: {})",
            engine.root().display()
        );

        let shutdown = Arc::new(AtomicBool::new(false));
        let active_conns = Arc::new(AtomicUsize::new(0));
        let state = Arc::new(DaemonState {
            engine,
            leases: Mutex::new(LeaseTable::new()),
            file_locks: Mutex::new(HashMap::new()),
            started_at_ms: AtomicU64::new(now_ms()),
            shutdown: Arc::clone(&shutdown),
            expected_token: Some(token),
        });

        accept_loop(listener, state, shutdown, active_conns);
        let _ = fs::remove_file(&port_file);
        let _ = fs::remove_file(&token_file);
        Ok(())
    }

    fn accept_loop(
        listener: TcpListener,
        state: Arc<DaemonState>,
        shutdown: Arc<AtomicBool>,
        active_conns: Arc<AtomicUsize>,
    ) {
        while !shutdown.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
                    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
                    if let Some(guard) = ActiveConnGuard::try_acquire(&active_conns) {
                        let st = Arc::clone(&state);
                        thread::spawn(move || {
                            let _guard = guard;
                            let _ = handle_stream(stream, &st);
                        });
                    } else {
                        let resp = DaemonResponse::Error {
                            message: GateError::DaemonBusy(MAX_CONCURRENT_CONNS).to_string(),
                        };
                        if let Ok(payload) = serde_json::to_string(&resp) {
                            let _ = writeln!(stream, "{payload}");
                            let _ = stream.flush();
                        }
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    }

    pub struct LeaseClient {
        root: PathBuf,
    }

    impl LeaseClient {
        pub fn for_workspace(workspace_root: &Path) -> Self {
            let root = workspace_root
                .canonicalize()
                .unwrap_or_else(|_| workspace_root.to_path_buf());
            Self { root }
        }

        pub fn is_running(&self) -> bool {
            port_file_path(&self.root).exists()
                && matches!(
                    self.send(&DaemonRequest::Ping),
                    Ok(DaemonResponse::Pong { .. })
                )
        }

        pub fn send(&self, req: &DaemonRequest) -> Result<DaemonResponse> {
            let port = fs::read_to_string(port_file_path(&self.root))
                .map_err(|e| GateError::Daemon(format!("daemon not running: {e}")))?;
            let token = fs::read_to_string(token_file_path(&self.root))
                .map_err(|e| GateError::Daemon(format!("missing daemon token: {e}")))?;
            let addr = format!("127.0.0.1:{}", port.trim());
            let mut stream = TcpStream::connect(&addr)
                .map_err(|e| GateError::Daemon(format!("cannot connect to {addr}: {e}")))?;
            stream.set_read_timeout(Some(Duration::from_secs(10)))?;
            stream.set_write_timeout(Some(Duration::from_secs(5)))?;

            let env = serde_json::json!({
                "token": token.trim(),
                "request": req,
            });
            writeln!(stream, "{env}")?;
            stream.flush()?;

            let resp_line = read_bounded_line(&mut stream)?;
            let resp: DaemonResponse = serde_json::from_str(&resp_line)?;
            Ok(resp)
        }
    }
}

pub use transport::{run_daemon_foreground, spawn_daemon, DaemonHandle, LeaseClient};
