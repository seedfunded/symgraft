use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::ast::full_sha256;
use crate::error::{GateError, Result};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TxAction {
    Replace,
    InsertAfter,
    RollbackSymbol,
    RollbackFile,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TxRecord {
    pub tx_id: String,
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

#[derive(Debug, Clone)]
pub struct Journal {
    state_dir: PathBuf,
    blobs_dir: PathBuf,
    ledger_path: PathBuf,
}

impl Journal {
    pub fn open(workspace_root: &Path) -> Result<Self> {
        let state_dir = workspace_root.join(".symgraft");
        let blobs_dir = state_dir.join("blobs");
        let ledger_path = state_dir.join("journal.jsonl");
        fs::create_dir_all(&blobs_dir)?;
        Ok(Self {
            state_dir,
            blobs_dir,
            ledger_path,
        })
    }

    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    pub fn store_blob(&self, bytes: &[u8]) -> Result<String> {
        let hash = full_sha256(bytes);
        let path = self.blobs_dir.join(&hash);
        if !path.exists() {
            let tmp = self.blobs_dir.join(format!(".tmp-{hash}-{}", now_ms()));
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

    pub fn append(&self, mut record: TxRecord) -> Result<TxRecord> {
        if record.tx_id.is_empty() {
            let existing = self.list_all()?;
            record.tx_id = format!("tx-{:06}", existing.len() + 1);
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
                    && matches!(r.action, TxAction::Replace | TxAction::InsertAfter)
            })
            .ok_or_else(|| {
                GateError::TransactionNotFound(format!("no edit found for {norm_file}::{symbol}"))
            })
    }
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
