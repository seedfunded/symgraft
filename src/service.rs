use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::engine::{BatchEditSpec, BatchReceipt, EditReceipt, GateEngine};
use crate::error::{GateError, Result};
use crate::journal::CompactReceipt;
use crate::lease::{DaemonRequest, DaemonResponse, LeaseClient};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub total_count: usize,
    pub returned_count: usize,
    pub offset: usize,
    pub has_more: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<usize>,
}

pub fn paginate<T>(items: Vec<T>, limit: Option<usize>, offset: usize) -> Page<T> {
    let total_count = items.len();
    let sliced: Vec<T> = match limit {
        Some(lim) => items.into_iter().skip(offset).take(lim).collect(),
        None => items.into_iter().skip(offset).collect(),
    };
    let returned_count = sliced.len();
    let has_more = offset.saturating_add(returned_count) < total_count;
    let next_offset = if has_more {
        Some(offset.saturating_add(returned_count))
    } else {
        None
    };
    Page {
        items: sliced,
        total_count,
        returned_count,
        offset,
        has_more,
        next_offset,
    }
}

/// Unified application service facade shared by both the CLI and MCP server.
/// Encapsulates transparent daemon-vs-local routing and `.symgraft.toml` policy checks
/// so presentation layers never duplicate transport or security logic.
#[derive(Debug, Clone)]
pub struct GateService {
    workspace: PathBuf,
    enforce_verify_allowlist: bool,
}

impl GateService {
    pub fn new(workspace: impl AsRef<Path>, enforce_verify_allowlist: bool) -> Self {
        Self {
            workspace: workspace.as_ref().to_path_buf(),
            enforce_verify_allowlist,
        }
    }

    pub fn engine(&self) -> Result<GateEngine> {
        GateEngine::open(&self.workspace)
    }

    pub fn client(&self) -> LeaseClient {
        LeaseClient::for_workspace(&self.workspace)
    }

    fn validate_verify_policy(&self, verify_cmd: Option<&str>) -> Result<()> {
        if !self.enforce_verify_allowlist {
            return Ok(());
        }
        let Some(cmd) = verify_cmd else {
            return Ok(());
        };
        let engine = self.engine()?;
        if !engine.config().is_verify_allowed(cmd) {
            return Err(GateError::VerifyNotAllowed {
                command: cmd.to_string(),
            });
        }
        Ok(())
    }

    pub fn edit(
        &self,
        target: &str,
        replacement: &str,
        agent_id: &str,
        allow_syntax_error: bool,
        verify_cmd: Option<String>,
    ) -> Result<EditReceipt> {
        self.validate_verify_policy(verify_cmd.as_deref())?;
        let client = self.client();
        if client.is_running() {
            match client.send(&DaemonRequest::ApplyEdit {
                target: target.to_string(),
                replacement: replacement.to_string(),
                agent_id: agent_id.to_string(),
                allow_syntax_error,
                verify_cmd,
            })? {
                DaemonResponse::Receipt { receipt } => Ok(receipt),
                DaemonResponse::Error { message } => Err(GateError::Daemon(message)),
                other => Err(GateError::Daemon(format!(
                    "unexpected daemon response: {other:?}"
                ))),
            }
        } else {
            let engine = self.engine()?;
            if let Some(cmd) = verify_cmd {
                engine.edit_symbol_verified(target, replacement, agent_id, allow_syntax_error, &cmd)
            } else {
                engine.edit_symbol(target, replacement, agent_id, allow_syntax_error)
            }
        }
    }

    pub fn batch(
        &self,
        edits: Vec<BatchEditSpec>,
        agent_id: &str,
        allow_syntax_error: bool,
        verify_cmd: Option<String>,
    ) -> Result<BatchReceipt> {
        self.validate_verify_policy(verify_cmd.as_deref())?;
        let client = self.client();
        if client.is_running() {
            match client.send(&DaemonRequest::ApplyBatch {
                edits,
                agent_id: agent_id.to_string(),
                allow_syntax_error,
                verify_cmd,
            })? {
                DaemonResponse::BatchReceipt { receipt } => Ok(receipt),
                DaemonResponse::Error { message } => Err(GateError::Daemon(message)),
                other => Err(GateError::Daemon(format!(
                    "unexpected daemon response: {other:?}"
                ))),
            }
        } else {
            let engine = self.engine()?;
            if let Some(cmd) = verify_cmd {
                engine.edit_batch_verified(&edits, agent_id, allow_syntax_error, &cmd)
            } else {
                engine.edit_batch(&edits, agent_id, allow_syntax_error)
            }
        }
    }

    pub fn delete(
        &self,
        target: &str,
        agent_id: &str,
        allow_syntax_error: bool,
    ) -> Result<EditReceipt> {
        let client = self.client();
        if client.is_running() {
            match client.send(&DaemonRequest::DeleteSymbol {
                target: target.to_string(),
                agent_id: agent_id.to_string(),
                allow_syntax_error,
            })? {
                DaemonResponse::Receipt { receipt } => Ok(receipt),
                DaemonResponse::Error { message } => Err(GateError::Daemon(message)),
                other => Err(GateError::Daemon(format!(
                    "unexpected daemon response: {other:?}"
                ))),
            }
        } else {
            self.engine()?
                .delete_symbol(target, agent_id, allow_syntax_error)
        }
    }

    pub fn insert_after(
        &self,
        target: &str,
        snippet: &str,
        agent_id: &str,
        allow_syntax_error: bool,
    ) -> Result<EditReceipt> {
        let client = self.client();
        if client.is_running() {
            match client.send(&DaemonRequest::InsertAfter {
                target: target.to_string(),
                snippet: snippet.to_string(),
                agent_id: agent_id.to_string(),
                allow_syntax_error,
            })? {
                DaemonResponse::Receipt { receipt } => Ok(receipt),
                DaemonResponse::Error { message } => Err(GateError::Daemon(message)),
                other => Err(GateError::Daemon(format!(
                    "unexpected daemon response: {other:?}"
                ))),
            }
        } else {
            self.engine()?
                .insert_after(target, snippet, agent_id, allow_syntax_error)
        }
    }

    pub fn rollback_symbol(&self, target: &str, agent_id: &str) -> Result<EditReceipt> {
        let client = self.client();
        if client.is_running() {
            match client.send(&DaemonRequest::RollbackSymbol {
                target: target.to_string(),
                agent_id: agent_id.to_string(),
            })? {
                DaemonResponse::Receipt { receipt } => Ok(receipt),
                DaemonResponse::Error { message } => Err(GateError::Daemon(message)),
                other => Err(GateError::Daemon(format!(
                    "unexpected daemon response: {other:?}"
                ))),
            }
        } else {
            self.engine()?.rollback_symbol(target, agent_id)
        }
    }

    pub fn rollback_tx(
        &self,
        tx_id: &str,
        agent_id: &str,
        force_file: bool,
    ) -> Result<EditReceipt> {
        let client = self.client();
        if client.is_running() {
            match client.send(&DaemonRequest::RollbackTx {
                tx_id: tx_id.to_string(),
                agent_id: agent_id.to_string(),
                force_file,
            })? {
                DaemonResponse::Receipt { receipt } => Ok(receipt),
                DaemonResponse::Error { message } => Err(GateError::Daemon(message)),
                other => Err(GateError::Daemon(format!(
                    "unexpected daemon response: {other:?}"
                ))),
            }
        } else {
            self.engine()?.rollback_tx(tx_id, agent_id, force_file)
        }
    }

    pub fn rollback_batch(&self, batch_id: &str, agent_id: &str) -> Result<Vec<EditReceipt>> {
        let client = self.client();
        if client.is_running() {
            match client.send(&DaemonRequest::RollbackBatch {
                batch_id: batch_id.to_string(),
                agent_id: agent_id.to_string(),
            })? {
                DaemonResponse::Receipts { receipts } => Ok(receipts),
                DaemonResponse::Error { message } => Err(GateError::Daemon(message)),
                other => Err(GateError::Daemon(format!(
                    "unexpected daemon response: {other:?}"
                ))),
            }
        } else {
            self.engine()?.rollback_batch(batch_id, agent_id)
        }
    }

    pub fn compact(&self, keep_last: usize) -> Result<CompactReceipt> {
        self.engine()?.journal().compact(keep_last)
    }
}
