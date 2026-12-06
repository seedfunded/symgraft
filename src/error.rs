use std::path::PathBuf;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum GateError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("unsupported language for path: {0}")]
    UnsupportedLanguage(PathBuf),

    #[error("failed to initialize tree-sitter parser: {0}")]
    ParserInit(String),

    #[error("failed to parse source file: {0}")]
    ParseFailed(PathBuf),

    #[error(
        "invalid symbol target '{0}': expected '<path>::<symbol>' or '<path>::<symbol>@<hash>'"
    )]
    InvalidTarget(String),

    #[error("symbol '{symbol}' not found in '{file}'. Hint: run `symgraft index {file}` to list available symbols.")]
    SymbolNotFound { file: String, symbol: String },

    #[error("stale symbol hash for '{file}::{symbol}': expected '{expected}', found '{actual}'. Hint: run `symgraft read {file}::{symbol}` to fetch the current hash before editing.")]
    HashMismatch {
        file: String,
        symbol: String,
        expected: String,
        actual: String,
    },

    #[error("syntax error rejected before writing '{file}': {details}")]
    SyntaxError { file: String, details: String },

    #[error("symbol '{symbol}' in '{file}' is currently leased by agent '{holder}' until {expires_at_ms} (lease {lease_id}). Hint: run `symgraft lease list` to inspect active leases or wait for release.")]
    LeaseConflict {
        file: String,
        symbol: String,
        holder: String,
        lease_id: String,
        expires_at_ms: u64,
    },

    #[error("lease '{0}' not found or already expired")]
    LeaseNotFound(String),

    #[error("transaction '{0}' not found in journal")]
    TransactionNotFound(String),

    #[error("path escapes workspace root (including via symlink): {0}")]
    PathEscape(PathBuf),

    #[error("IPC payload exceeded maximum allowed size ({0} bytes)")]
    PayloadTooLarge(usize),

    #[error("daemon is at maximum concurrent capacity ({0}); retry shortly")]
    DaemonBusy(usize),

    #[error("daemon communication error: {0}")]
    Daemon(String),

    #[error("batch transaction aborted before writing any file: {0}")]
    BatchAborted(String),

    #[error("verification command `{command}` failed (exit {code:?}); transaction automatically rolled back.\n{output}")]
    VerifyFailed {
        command: String,
        code: Option<i32>,
        output: String,
    },

    #[error(
        "verification command `{command}` is not permitted by .symgraft.toml allow_verify policy"
    )]
    VerifyNotAllowed { command: String },

    #[error("verification command `{command}` timed out after {timeout_secs}s and was terminated; transaction automatically rolled back")]
    VerifyTimeout { command: String, timeout_secs: u64 },
}

pub type Result<T> = std::result::Result<T, GateError>;
