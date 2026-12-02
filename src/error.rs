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

    #[error("invalid symbol target '{0}': expected '<path>::<symbol>' or '<path>::<symbol>@<hash>'")]
    InvalidTarget(String),

    #[error("symbol '{symbol}' not found in '{file}'")]
    SymbolNotFound { file: String, symbol: String },

    #[error("stale symbol hash for '{file}::{symbol}': expected '{expected}', found '{actual}' (re-read the symbol before editing)")]
    HashMismatch {
        file: String,
        symbol: String,
        expected: String,
        actual: String,
    },

    #[error("syntax error rejected before writing '{file}': {details}")]
    SyntaxError { file: String, details: String },

    #[error("symbol '{symbol}' in '{file}' is currently leased by agent '{holder}' until {expires_at_ms} (lease {lease_id})")]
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

    #[error("path escapes workspace root: {0}")]
    PathEscape(PathBuf),

    #[error("daemon communication error: {0}")]
    Daemon(String),
}

pub type Result<T> = std::result::Result<T, GateError>;
