use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::ast::full_sha256;
use crate::error::{GateError, Result};

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TxAction {
    Replace,
    InsertAfter,
    Delete,
    RollbackSymbol,
    RollbackFile,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TxRecord {
    pub tx_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch_id: Option<String>,
    pub timestamp_ms: u64,
    pub agent_id: String,
    pub file: String,
    pub symbol: String,
    pub action: TxAction,
    pub before_symbol_hash: String,
    pub after_symbol_hash: String,
    pub before_symbol_blob: String,
    pub after_symbol_blob: String,
    pub before_file_blob: String,
    pub after_file_blob: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JournalHealth {
    pub total_transactions: usize,
    pub missing_blobs: usize,
    pub corrupt_lines: usize,
    pub ok: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompactReceipt {
    pub kept_transactions: usize,
    pub pruned_transactions: usize,
    pub pruned_blobs: usize,
    pub reclaimed_bytes: u64,
}

/// Cross-OS advisory lockfile guard using atomic `create_new(true)` with stale-lock recovery.
struct JournalLock {
    path: PathBuf,
}

impl JournalLock {
    fn acquire(state_dir: &Path) -> Result<Self> {
        let path = state_dir.join(".journal.lock");
        let deadline = now_ms() + 5_000;
        loop {
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(mut f) => {
                    let _ = writeln!(f, "{} {}", std::process::id(), now_ms());
                    return Ok(Self { path });
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    // Recover from a crashed process leaving a stale lock older than 15 seconds
                    if let Ok(meta) = fs::metadata(&path) {
                        if let Ok(modified) = meta.modified() {
                            if modified
                                .elapsed()
                                .map(|d| d > Duration::from_secs(15))
                                .unwrap_or(false)
                            {
                                let _ = fs::remove_file(&path);
                                continue;
                            }
                        }
                    }
                    if now_ms() >= deadline {
                        return Err(GateError::Daemon(
                            "timed out waiting for .symgraft/.journal.lock".to_string(),
                        ));
                    }
                    thread::sleep(Duration::from_millis(5));
                }
                Err(e) => return Err(e.into()),
            }
        }
    }
}

impl Drop for JournalLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

#[derive(Debug, Clone)]
pub struct Journal {
    state_dir: PathBuf,
    blobs_dir: PathBuf,
    ledger_path: PathBuf,
    seq_path: PathBuf,
}

impl Journal {
    pub fn open(workspace_root: &Path) -> Result<Self> {
        let state_dir = workspace_root.join(".symgraft");
        let blobs_dir = state_dir.join("blobs");
        let ledger_path = state_dir.join("journal.jsonl");
        let seq_path = state_dir.join("seq");
        fs::create_dir_all(&blobs_dir)?;
        set_owner_only_dir(&state_dir);
        set_owner_only_dir(&blobs_dir);
        Ok(Self {
            state_dir,
            blobs_dir,
            ledger_path,
            seq_path,
        })
    }

    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    pub fn store_blob(&self, bytes: &[u8]) -> Result<String> {
        let hash = full_sha256(bytes);
        let path = self.blobs_dir.join(&hash);
        if !path.exists() {
            let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let tmp = self.blobs_dir.join(format!(
                ".tmp-{hash}-{}-{}-{seq}",
                std::process::id(),
                now_ms()
            ));
            fs::write(&tmp, bytes)?;
            fs::rename(&tmp, &path)?;
        }
        Ok(hash)
    }

    pub fn read_blob(&self, hash: &str) -> Result<String> {
        let path = self.blobs_dir.join(hash);
        let bytes = fs::read(&path)?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    /// O(1) monotonic sequence counter (caller must hold `JournalLock`).
    fn next_tx_number_locked(&self) -> Result<u64> {
        let current = if self.seq_path.exists() {
            fs::read_to_string(&self.seq_path)?
                .trim()
                .parse::<u64>()
                .unwrap_or(0)
        } else {
            self.list_all()?.len() as u64
        };
        let next = current + 1;
        let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp = self
            .state_dir
            .join(format!(".tmp-seq-{}-{seq}", std::process::id()));
        fs::write(&tmp, next.to_string())?;
        fs::rename(&tmp, &self.seq_path)?;
        Ok(next)
    }

    pub fn append(&self, mut record: TxRecord) -> Result<TxRecord> {
        let _lock = JournalLock::acquire(&self.state_dir)?;
        if record.tx_id.is_empty() {
            let num = self.next_tx_number_locked()?;
            record.tx_id = format!("tx-{num:06}");
        }
        if record.timestamp_ms == 0 {
            record.timestamp_ms = now_ms();
        }
        let line = serde_json::to_string(&record)?;
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.ledger_path)?;
        writeln!(file, "{line}")?;
        file.flush()?;
        Ok(record)
    }

    pub fn list_all(&self) -> Result<Vec<TxRecord>> {
        if !self.ledger_path.exists() {
            return Ok(Vec::new());
        }
        let file = fs::File::open(&self.ledger_path)?;
        let reader = BufReader::new(file);
        let mut records = Vec::new();
        for line in reader.lines() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            let rec: TxRecord = serde_json::from_str(&line)?;
            records.push(rec);
        }
        Ok(records)
    }

    pub fn recent(&self, limit: usize) -> Result<Vec<TxRecord>> {
        let mut all = self.list_all()?;
        all.reverse();
        all.truncate(limit);
        Ok(all)
    }

    pub fn find_tx(&self, tx_id: &str) -> Result<TxRecord> {
        self.list_all()?
            .into_iter()
            .find(|r| r.tx_id == tx_id)
            .ok_or_else(|| GateError::TransactionNotFound(tx_id.to_string()))
    }

    pub fn latest_edit_for_symbol(&self, file: &str, symbol: &str) -> Result<TxRecord> {
        let norm_file = file.replace('\\', "/");
        self.list_all()?
            .into_iter()
            .rev()
            .find(|r| {
                r.file == norm_file
                    && r.symbol == symbol
                    && matches!(
                        r.action,
                        TxAction::Replace | TxAction::InsertAfter | TxAction::Delete
                    )
            })
            .ok_or_else(|| {
                GateError::TransactionNotFound(format!("no edit found for {norm_file}::{symbol}"))
            })
    }

    pub fn next_batch_id(&self) -> Result<String> {
        let _lock = JournalLock::acquire(&self.state_dir)?;
        let n = self.next_tx_number_locked()?;
        Ok(format!("batch-{n:06}"))
    }

    pub fn find_batch(&self, batch_id: &str) -> Result<Vec<TxRecord>> {
        let records: Vec<TxRecord> = self
            .list_all()?
            .into_iter()
            .filter(|r| r.batch_id.as_deref() == Some(batch_id))
            .collect();
        if records.is_empty() {
            return Err(GateError::TransactionNotFound(format!(
                "batch '{batch_id}' not found"
            )));
        }
        Ok(records)
    }

    /// Retains the most recent `keep_last` transactions and garbage-collects any
    /// unreferenced content-addressed blobs under `.symgraft/blobs/`.
    pub fn compact(&self, keep_last: usize) -> Result<CompactReceipt> {
        let _lock = JournalLock::acquire(&self.state_dir)?;
        let all = self.list_all()?;
        let total = all.len();
        let kept: Vec<TxRecord> = if total > keep_last {
            all[total - keep_last..].to_vec()
        } else {
            all
        };
        let pruned_transactions = total.saturating_sub(kept.len());

        let mut referenced = HashSet::new();
        let mut ledger_buf = String::new();
        for rec in &kept {
            referenced.insert(rec.before_symbol_blob.clone());
            referenced.insert(rec.after_symbol_blob.clone());
            referenced.insert(rec.before_file_blob.clone());
            referenced.insert(rec.after_file_blob.clone());
            ledger_buf.push_str(&serde_json::to_string(rec)?);
            ledger_buf.push('\n');
        }

        let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_ledger = self
            .state_dir
            .join(format!(".tmp-ledger-{}-{seq}", std::process::id()));
        fs::write(&tmp_ledger, ledger_buf.as_bytes())?;
        fs::rename(&tmp_ledger, &self.ledger_path)?;

        let mut pruned_blobs = 0usize;
        let mut reclaimed_bytes = 0u64;
        if let Ok(entries) = fs::read_dir(&self.blobs_dir) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.starts_with(".tmp-") || referenced.contains(&name) {
                    continue;
                }
                if let Ok(meta) = entry.metadata() {
                    reclaimed_bytes += meta.len();
                }
                if fs::remove_file(entry.path()).is_ok() {
                    pruned_blobs += 1;
                }
            }
        }

        Ok(CompactReceipt {
            kept_transactions: kept.len(),
            pruned_transactions,
            pruned_blobs,
            reclaimed_bytes,
        })
    }

    pub fn verify_integrity(&self) -> Result<JournalHealth> {
        if !self.ledger_path.exists() {
            return Ok(JournalHealth {
                total_transactions: 0,
                missing_blobs: 0,
                corrupt_lines: 0,
                ok: true,
            });
        }
        let file = fs::File::open(&self.ledger_path)?;
        let reader = BufReader::new(file);
        let mut total = 0usize;
        let mut missing_blobs = 0usize;
        let mut corrupt_lines = 0usize;

        for line in reader.lines() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            match serde_json::from_str::<TxRecord>(&line) {
                Ok(rec) => {
                    total += 1;
                    for blob in [
                        &rec.before_symbol_blob,
                        &rec.after_symbol_blob,
                        &rec.before_file_blob,
                        &rec.after_file_blob,
                    ] {
                        if !self.blobs_dir.join(blob).exists() {
                            missing_blobs += 1;
                        }
                    }
                }
                Err(_) => corrupt_lines += 1,
            }
        }

        Ok(JournalHealth {
            total_transactions: total,
            missing_blobs,
            corrupt_lines,
            ok: missing_blobs == 0 && corrupt_lines == 0,
        })
    }
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(unix)]
fn set_owner_only_dir(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
}

#[cfg(not(unix))]
fn set_owner_only_dir(_path: &Path) {}
