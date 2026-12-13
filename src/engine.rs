use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use walkdir::WalkDir;

use crate::ast::{
    extract_symbols, find_references_in_source, short_sha256, validate_syntax, SymbolInfo,
    SymbolRef, SymbolTarget,
};
use crate::config::ProjectConfig;
use crate::error::{GateError, Result};
use crate::journal::{now_ms, Journal, TxAction, TxRecord};
use crate::lang::SupportedLanguage;

static WRITE_TMP_SEQ: AtomicU64 = AtomicU64::new(0);
const MAX_VERIFY_OUTPUT_BYTES: usize = 2 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReadResult {
    pub symbol: SymbolInfo,
    pub source: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EditReceipt {
    pub tx_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch_id: Option<String>,
    pub file: String,
    pub symbol: String,
    pub before_hash: String,
    pub after_hash: String,
    pub new_id: String,
    pub agent_id: String,
    pub syntax_verified: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchEditSpec {
    pub target: String,
    pub replacement: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchReceipt {
    pub batch_id: String,
    pub agent_id: String,
    pub files_modified: usize,
    pub receipts: Vec<EditReceipt>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DryRunPreview {
    pub file: String,
    pub symbol: String,
    pub before_hash: String,
    pub after_hash: String,
    pub syntax_verified: bool,
    pub diff: String,
}

#[derive(Debug, Clone)]
pub struct GateEngine {
    root: PathBuf,
    journal: Journal,
    config: ProjectConfig,
}

impl GateEngine {
    pub fn open(workspace_root: impl AsRef<Path>) -> Result<Self> {
        let root = workspace_root.as_ref().canonicalize()?;
        let journal = Journal::open(&root)?;
        let config = ProjectConfig::load(&root)?;
        Ok(Self {
            root,
            journal,
            config,
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn journal(&self) -> &Journal {
        &self.journal
    }

    pub fn config(&self) -> &ProjectConfig {
        &self.config
    }

    /// Resolves a relative path safely inside the workspace root, blocking both
    /// lexical traversal (`..`) and symlink escapes pointing outside `self.root`.
    pub fn resolve_rel_path(&self, rel: &str) -> Result<(PathBuf, String)> {
        let cleaned = rel.trim().trim_start_matches("./").replace('\\', "/");
        let rel_path = Path::new(&cleaned);
        if rel_path.is_absolute() {
            return Err(GateError::PathEscape(rel_path.to_path_buf()));
        }
        for comp in rel_path.components() {
            if matches!(
                comp,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            ) {
                return Err(GateError::PathEscape(rel_path.to_path_buf()));
            }
        }
        let abs = self.root.join(rel_path);

        if abs.exists() || fs::symlink_metadata(&abs).is_ok() {
            let canonical = abs
                .canonicalize()
                .map_err(|_| GateError::PathEscape(rel_path.to_path_buf()))?;
            if !canonical.starts_with(&self.root) {
                return Err(GateError::PathEscape(rel_path.to_path_buf()));
            }
            return Ok((canonical, cleaned));
        }

        if let Some(parent) = abs.parent() {
            if parent.exists() {
                let canon_parent = parent.canonicalize()?;
                if !canon_parent.starts_with(&self.root) {
                    return Err(GateError::PathEscape(rel_path.to_path_buf()));
                }
            }
        }
        Ok((abs, cleaned))
    }

    fn collect_supported_files(&self, path_filter: Option<&str>) -> Result<Vec<String>> {
        let scan_root = match path_filter {
            Some(p) if !p.trim().is_empty() => {
                let (abs, norm) = self.resolve_rel_path(p)?;
                if abs.is_file() {
                    return Ok(vec![norm]);
                }
                abs
            }
            _ => self.root.clone(),
        };

        let custom_ignores = &self.config.ignore_dirs;
        let mut candidate_files = Vec::new();
        for entry in WalkDir::new(&scan_root)
            .into_iter()
            .filter_entry(|e| !is_ignored_dir(e.path(), custom_ignores))
        {
            let entry = match entry {
                Ok(e) => e,
                Err(_) => continue,
            };
            if !entry.file_type().is_file() {
                continue;
            }
            if SupportedLanguage::from_path(entry.path()).is_err() {
                continue;
            }
            if let Ok(rel) = entry.path().strip_prefix(&self.root) {
                candidate_files.push(rel.to_string_lossy().replace('\\', "/"));
            }
        }
        candidate_files.sort();
        Ok(candidate_files)
    }

    pub fn index_file(&self, rel_path: &str) -> Result<Vec<SymbolInfo>> {
        let (abs, norm) = self.resolve_rel_path(rel_path)?;
        let lang = SupportedLanguage::from_path(&abs)?;
        let source = fs::read_to_string(&abs)?;
        extract_symbols(lang, &source, &norm)
    }

    /// Parallel multi-core workspace symbol indexing with deterministic output ordering.
    pub fn index_workspace(&self, path_filter: Option<&str>) -> Result<Vec<SymbolInfo>> {
        let candidate_files = self.collect_supported_files(path_filter)?;
        if candidate_files.len() <= 4 {
            let mut all = Vec::new();
            for rel in &candidate_files {
                if let Ok(mut syms) = self.index_file(rel) {
                    all.append(&mut syms);
                }
            }
            return Ok(all);
        }

        let workers = thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(2)
            .min(candidate_files.len());
        let chunk_size = candidate_files.len().div_ceil(workers);

        let mut all = thread::scope(|scope| {
            let mut handles = Vec::with_capacity(workers);
            for chunk in candidate_files.chunks(chunk_size) {
                handles.push(scope.spawn(move || {
                    let mut local = Vec::new();
                    for rel in chunk {
                        if let Ok(mut syms) = self.index_file(rel) {
                            local.append(&mut syms);
                        }
                    }
                    local
                }));
            }
            let mut merged = Vec::new();
            for h in handles {
                if let Ok(mut part) = h.join() {
                    merged.append(&mut part);
                }
            }
            merged
        });

        all.sort_by(|a, b| {
            a.file
                .cmp(&b.file)
                .then_with(|| a.start_byte.cmp(&b.start_byte))
        });
        Ok(all)
    }

    /// Zero-LSP AST-aware reference finder across the workspace (skips comments and strings).
    pub fn find_references(
        &self,
        symbol_name: &str,
        path_filter: Option<&str>,
    ) -> Result<Vec<SymbolRef>> {
        // Allow callers to pass either `verify_token` or `AuthService::verify_token`
        let leaf = symbol_name
            .rsplit("::")
            .next()
            .unwrap_or(symbol_name)
            .split('@')
            .next()
            .unwrap_or(symbol_name);

        let candidate_files = self.collect_supported_files(path_filter)?;
        let workers = thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(2)
            .min(candidate_files.len().max(1));

        let mut all = if candidate_files.len() <= 4 {
            let mut refs = Vec::new();
            for rel in &candidate_files {
                if let Ok((abs, norm)) = self.resolve_rel_path(rel) {
                    if let (Ok(lang), Ok(src)) =
                        (SupportedLanguage::from_path(&abs), fs::read_to_string(&abs))
                    {
                        if let Ok(mut found) = find_references_in_source(lang, &src, &norm, leaf) {
                            refs.append(&mut found);
                        }
                    }
                }
            }
            refs
        } else {
            let chunk_size = candidate_files.len().div_ceil(workers);
            thread::scope(|scope| {
                let mut handles = Vec::with_capacity(workers);
                for chunk in candidate_files.chunks(chunk_size) {
                    handles.push(scope.spawn(move || {
                        let mut local = Vec::new();
                        for rel in chunk {
                            if let Ok((abs, norm)) = self.resolve_rel_path(rel) {
                                if let (Ok(lang), Ok(src)) =
                                    (SupportedLanguage::from_path(&abs), fs::read_to_string(&abs))
                                {
                                    if let Ok(mut found) =
                                        find_references_in_source(lang, &src, &norm, leaf)
                                    {
                                        local.append(&mut found);
                                    }
                                }
                            }
                        }
                        local
                    }));
                }
                let mut merged = Vec::new();
                for h in handles {
                    if let Ok(mut part) = h.join() {
                        merged.append(&mut part);
                    }
                }
                merged
            })
        };

        all.sort_by(|a, b| {
            a.file
                .cmp(&b.file)
                .then_with(|| a.line.cmp(&b.line))
                .then_with(|| a.column.cmp(&b.column))
        });
        Ok(all)
    }

    pub fn read_symbol(&self, raw_target: &str) -> Result<ReadResult> {
        let target = SymbolTarget::parse(raw_target)?;
        let (abs, norm) = self.resolve_rel_path(&target.file)?;
        let lang = SupportedLanguage::from_path(&abs)?;
        let source = fs::read_to_string(&abs)?;
        let symbols = extract_symbols(lang, &source, &norm)?;
        let sym = find_symbol(&symbols, &norm, &target.symbol)?;

        if let Some(expected) = &target.expected_hash {
            if &sym.hash != expected {
                return Err(GateError::HashMismatch {
                    file: norm,
                    symbol: target.symbol,
                    expected: expected.clone(),
                    actual: sym.hash.clone(),
                });
            }
        }

        let body = source[sym.start_byte..sym.end_byte].to_string();
        Ok(ReadResult {
            symbol: sym.clone(),
            source: body,
        })
    }

    pub fn preview_edit(
        &self,
        raw_target: &str,
        replacement: &str,
        allow_syntax_error: bool,
    ) -> Result<DryRunPreview> {
        let target = SymbolTarget::parse(raw_target)?;
        let (abs, norm) = self.resolve_rel_path(&target.file)?;
        let lang = SupportedLanguage::from_path(&abs)?;
        let old_source = fs::read_to_string(&abs)?;
        let symbols = extract_symbols(lang, &old_source, &norm)?;
        let sym = find_symbol(&symbols, &norm, &target.symbol)?;

        if let Some(expected) = &target.expected_hash {
            if &sym.hash != expected {
                return Err(GateError::HashMismatch {
                    file: norm,
                    symbol: target.symbol,
                    expected: expected.clone(),
                    actual: sym.hash.clone(),
                });
            }
        }

        let old_sym_text = &old_source[sym.start_byte..sym.end_byte];
        let mut new_source =
            String::with_capacity(old_source.len() - old_sym_text.len() + replacement.len());
        new_source.push_str(&old_source[..sym.start_byte]);
        new_source.push_str(replacement);
        new_source.push_str(&old_source[sym.end_byte..]);

        if !allow_syntax_error {
            validate_syntax(lang, &new_source, &norm)?;
        }

        let after_hash = short_sha256(replacement.as_bytes());
        Ok(DryRunPreview {
            file: norm,
            symbol: sym.qualified_name.clone(),
            before_hash: sym.hash.clone(),
            after_hash,
            syntax_verified: !allow_syntax_error,
            diff: render_symbol_diff(&sym.qualified_name, old_sym_text, replacement),
        })
    }

    pub fn preview_rollback(&self, raw_target: &str) -> Result<DryRunPreview> {
        let target = SymbolTarget::parse(raw_target)?;
        let prev = self
            .journal
            .latest_edit_for_symbol(&target.file, &target.symbol)?;
        let (abs, norm) = self.resolve_rel_path(&prev.file)?;
        let lang = SupportedLanguage::from_path(&abs)?;
        let current_source = fs::read_to_string(&abs)?;
        let symbols = extract_symbols(lang, &current_source, &norm)?;
        let sym = find_symbol(&symbols, &norm, &prev.symbol)?;
        let restored_symbol = self.journal.read_blob(&prev.before_symbol_blob)?;
        let current_sym_text = &current_source[sym.start_byte..sym.end_byte];

        let mut new_source = String::with_capacity(
            current_source.len() - current_sym_text.len() + restored_symbol.len(),
        );
        new_source.push_str(&current_source[..sym.start_byte]);
        new_source.push_str(&restored_symbol);
        new_source.push_str(&current_source[sym.end_byte..]);
        validate_syntax(lang, &new_source, &norm)?;

        let after_hash = short_sha256(restored_symbol.as_bytes());
        Ok(DryRunPreview {
            file: norm,
            symbol: sym.qualified_name.clone(),
            before_hash: sym.hash.clone(),
            after_hash,
            syntax_verified: true,
            diff: render_symbol_diff(&sym.qualified_name, current_sym_text, &restored_symbol),
        })
    }

    pub fn edit_symbol(
        &self,
        raw_target: &str,
        replacement: &str,
        agent_id: &str,
        allow_syntax_error: bool,
    ) -> Result<EditReceipt> {
        let target = SymbolTarget::parse(raw_target)?;
        let (abs, norm) = self.resolve_rel_path(&target.file)?;
        let lang = SupportedLanguage::from_path(&abs)?;
        let old_source = fs::read_to_string(&abs)?;
        let symbols = extract_symbols(lang, &old_source, &norm)?;
        let sym = find_symbol(&symbols, &norm, &target.symbol)?;

        if let Some(expected) = &target.expected_hash {
            if &sym.hash != expected {
                return Err(GateError::HashMismatch {
                    file: norm,
                    symbol: target.symbol,
                    expected: expected.clone(),
                    actual: sym.hash.clone(),
                });
            }
        }

        let old_sym_text = &old_source[sym.start_byte..sym.end_byte];
        let mut new_source =
            String::with_capacity(old_source.len() - old_sym_text.len() + replacement.len());
        new_source.push_str(&old_source[..sym.start_byte]);
        new_source.push_str(replacement);
        new_source.push_str(&old_source[sym.end_byte..]);

        if !allow_syntax_error {
            validate_syntax(lang, &new_source, &norm)?;
        }

        let before_symbol_blob = self.journal.store_blob(old_sym_text.as_bytes())?;
        let after_symbol_blob = self.journal.store_blob(replacement.as_bytes())?;
        let before_file_blob = self.journal.store_blob(old_source.as_bytes())?;
        let after_file_blob = self.journal.store_blob(new_source.as_bytes())?;

        atomic_write(&abs, new_source.as_bytes())?;

        let after_hash = short_sha256(replacement.as_bytes());
        let new_id = format!("{norm}::{}@{after_hash}", sym.qualified_name);

        let tx = self.journal.append(TxRecord {
            tx_id: String::new(),
            batch_id: None,
            timestamp_ms: now_ms(),
            agent_id: agent_id.to_string(),
            file: norm.clone(),
            symbol: sym.qualified_name.clone(),
            action: TxAction::Replace,
            before_symbol_hash: sym.hash.clone(),
            after_symbol_hash: after_hash.clone(),
            before_symbol_blob,
            after_symbol_blob,
            before_file_blob,
            after_file_blob,
        })?;

        Ok(EditReceipt {
            tx_id: tx.tx_id,
            batch_id: None,
            file: norm,
            symbol: sym.qualified_name.clone(),
            before_hash: sym.hash.clone(),
            after_hash,
            new_id,
            agent_id: agent_id.to_string(),
            syntax_verified: !allow_syntax_error,
        })
    }

    /// Applies an edit and runs a verification shell command (`cargo check`, `pytest`, `tsc`, etc.).
    /// If the command exits non-zero, the edit is automatically rolled back on disk.
    pub fn edit_symbol_verified(
        &self,
        raw_target: &str,
        replacement: &str,
        agent_id: &str,
        allow_syntax_error: bool,
        verify_cmd: &str,
    ) -> Result<EditReceipt> {
        let receipt = self.edit_symbol(raw_target, replacement, agent_id, allow_syntax_error)?;
        if let Err(verify_err) = self.run_verify_command(verify_cmd) {
            let _ = self.rollback_tx(&receipt.tx_id, agent_id, false);
            return Err(verify_err);
        }
        Ok(receipt)
    }

    /// Deletes a single AST symbol with hash verification, syntax validation, and journaling.
    pub fn delete_symbol(
        &self,
        raw_target: &str,
        agent_id: &str,
        allow_syntax_error: bool,
    ) -> Result<EditReceipt> {
        let target = SymbolTarget::parse(raw_target)?;
        let (abs, norm) = self.resolve_rel_path(&target.file)?;
        let lang = SupportedLanguage::from_path(&abs)?;
        let old_source = fs::read_to_string(&abs)?;
        let symbols = extract_symbols(lang, &old_source, &norm)?;
        let sym = find_symbol(&symbols, &norm, &target.symbol)?;

        if let Some(expected) = &target.expected_hash {
            if &sym.hash != expected {
                return Err(GateError::HashMismatch {
                    file: norm,
                    symbol: target.symbol,
                    expected: expected.clone(),
                    actual: sym.hash.clone(),
                });
            }
        }

        let old_sym_text = &old_source[sym.start_byte..sym.end_byte];
        let mut new_source = String::with_capacity(old_source.len() - old_sym_text.len());
        new_source.push_str(&old_source[..sym.start_byte]);
        let tail = &old_source[sym.end_byte..];
        let trimmed_tail = tail
            .strip_prefix("\r\n\r\n")
            .or_else(|| tail.strip_prefix("\n\n"))
            .or_else(|| tail.strip_prefix("\r\n"))
            .or_else(|| tail.strip_prefix('\n'))
            .unwrap_or(tail);
        new_source.push_str(trimmed_tail);

        if !allow_syntax_error {
            validate_syntax(lang, &new_source, &norm)?;
        }

        let before_symbol_blob = self.journal.store_blob(old_sym_text.as_bytes())?;
        let after_symbol_blob = self.journal.store_blob(b"")?;
        let before_file_blob = self.journal.store_blob(old_source.as_bytes())?;
        let after_file_blob = self.journal.store_blob(new_source.as_bytes())?;

        atomic_write(&abs, new_source.as_bytes())?;

        let after_hash = short_sha256(b"");
        let new_id = format!("{norm}::{}@deleted", sym.qualified_name);

        let tx = self.journal.append(TxRecord {
            tx_id: String::new(),
            batch_id: None,
            timestamp_ms: now_ms(),
            agent_id: agent_id.to_string(),
            file: norm.clone(),
            symbol: sym.qualified_name.clone(),
            action: TxAction::Delete,
            before_symbol_hash: sym.hash.clone(),
            after_symbol_hash: after_hash.clone(),
            before_symbol_blob,
            after_symbol_blob,
            before_file_blob,
            after_file_blob,
        })?;

        Ok(EditReceipt {
            tx_id: tx.tx_id,
            batch_id: None,
            file: norm,
            symbol: sym.qualified_name.clone(),
            before_hash: sym.hash.clone(),
            after_hash,
            new_id,
            agent_id: agent_id.to_string(),
            syntax_verified: !allow_syntax_error,
        })
    }

    /// Atomically validates ALL edits across one or more files in memory (hash checks + AST
    /// syntax gates) before touching disk. If any single edit fails, zero files are modified.
    pub fn edit_batch(
        &self,
        edits: &[BatchEditSpec],
        agent_id: &str,
        allow_syntax_error: bool,
    ) -> Result<BatchReceipt> {
        if edits.is_empty() {
            return Err(GateError::BatchAborted(
                "batch contains zero edits".to_string(),
            ));
        }

        // Phase 1: Stage and validate every edit in memory per file.
        struct StagedFile {
            abs: PathBuf,
            lang: SupportedLanguage,
            original_source: String,
            current_source: String,
            staged_ops: Vec<(String, String, String, String, String)>, // (symbol, before_hash, after_hash, before_text, after_text)
        }

        let mut staged: BTreeMap<String, StagedFile> = BTreeMap::new();

        for spec in edits {
            let target = SymbolTarget::parse(&spec.target)?;
            let (abs, norm) = self.resolve_rel_path(&target.file)?;
            let lang = SupportedLanguage::from_path(&abs)?;

            if !staged.contains_key(&norm) {
                let original_source = fs::read_to_string(&abs)?;
                staged.insert(
                    norm.clone(),
                    StagedFile {
                        abs,
                        lang,
                        current_source: original_source.clone(),
                        original_source,
                        staged_ops: Vec::new(),
                    },
                );
            }

            let file_state = staged.get_mut(&norm).expect("inserted above");
            let symbols = extract_symbols(file_state.lang, &file_state.current_source, &norm)?;
            let sym = find_symbol(&symbols, &norm, &target.symbol)?;

            if let Some(expected) = &target.expected_hash {
                if &sym.hash != expected {
                    return Err(GateError::HashMismatch {
                        file: norm,
                        symbol: target.symbol,
                        expected: expected.clone(),
                        actual: sym.hash.clone(),
                    });
                }
            }

            let old_sym_text = file_state.current_source[sym.start_byte..sym.end_byte].to_string();
            let mut next_source = String::with_capacity(
                file_state.current_source.len() - old_sym_text.len() + spec.replacement.len(),
            );
            next_source.push_str(&file_state.current_source[..sym.start_byte]);
            next_source.push_str(&spec.replacement);
            next_source.push_str(&file_state.current_source[sym.end_byte..]);

            if !allow_syntax_error {
                validate_syntax(file_state.lang, &next_source, &norm)?;
            }

            let after_hash = short_sha256(spec.replacement.as_bytes());
            file_state.staged_ops.push((
                sym.qualified_name.clone(),
                sym.hash.clone(),
                after_hash,
                old_sym_text,
                spec.replacement.clone(),
            ));
            file_state.current_source = next_source;
        }

        // Phase 2: All files validated cleanly. Commit atomically to disk and journal.
        let batch_id = self.journal.next_batch_id()?;
        let files_modified = staged.len();
        let mut receipts = Vec::new();

        for (norm, file_state) in staged {
            let before_file_blob = self
                .journal
                .store_blob(file_state.original_source.as_bytes())?;
            let after_file_blob = self
                .journal
                .store_blob(file_state.current_source.as_bytes())?;

            atomic_write(&file_state.abs, file_state.current_source.as_bytes())?;

            for (symbol, before_hash, after_hash, before_text, after_text) in file_state.staged_ops
            {
                let before_symbol_blob = self.journal.store_blob(before_text.as_bytes())?;
                let after_symbol_blob = self.journal.store_blob(after_text.as_bytes())?;

                let tx = self.journal.append(TxRecord {
                    tx_id: String::new(),
                    batch_id: Some(batch_id.clone()),
                    timestamp_ms: now_ms(),
                    agent_id: agent_id.to_string(),
                    file: norm.clone(),
                    symbol: symbol.clone(),
                    action: TxAction::Replace,
                    before_symbol_hash: before_hash.clone(),
                    after_symbol_hash: after_hash.clone(),
                    before_symbol_blob,
                    after_symbol_blob,
                    before_file_blob: before_file_blob.clone(),
                    after_file_blob: after_file_blob.clone(),
                })?;

                receipts.push(EditReceipt {
                    tx_id: tx.tx_id,
                    batch_id: Some(batch_id.clone()),
                    file: norm.clone(),
                    symbol: symbol.clone(),
                    before_hash,
                    after_hash: after_hash.clone(),
                    new_id: format!("{norm}::{symbol}@{after_hash}"),
                    agent_id: agent_id.to_string(),
                    syntax_verified: !allow_syntax_error,
                });
            }
        }

        Ok(BatchReceipt {
            batch_id,
            agent_id: agent_id.to_string(),
            files_modified,
            receipts,
        })
    }

    pub fn edit_batch_verified(
        &self,
        edits: &[BatchEditSpec],
        agent_id: &str,
        allow_syntax_error: bool,
        verify_cmd: &str,
    ) -> Result<BatchReceipt> {
        let receipt = self.edit_batch(edits, agent_id, allow_syntax_error)?;
        if let Err(verify_err) = self.run_verify_command(verify_cmd) {
            let _ = self.rollback_batch(&receipt.batch_id, agent_id);
            return Err(verify_err);
        }
        Ok(receipt)
    }

    pub fn rollback_batch(&self, batch_id: &str, agent_id: &str) -> Result<Vec<EditReceipt>> {
        let records = self.journal.find_batch(batch_id)?;
        let mut receipts = Vec::new();
        for rec in records.into_iter().rev() {
            let receipt = self.apply_surgical_rollback(&rec, agent_id, false)?;
            receipts.push(receipt);
        }
        Ok(receipts)
    }

    pub fn run_verify_command(&self, cmd: &str) -> Result<String> {
        #[cfg(unix)]
        let mut child = Command::new("sh")
            .arg("-c")
            .arg(cmd)
            .current_dir(&self.root)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;

        #[cfg(windows)]
        let mut child = Command::new("cmd")
            .args(["/C", cmd])
            .current_dir(&self.root)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;

        let stdout_handle = spawn_pipe_drain(child.stdout.take());
        let stderr_handle = spawn_pipe_drain(child.stderr.take());

        let timeout_secs = self.config.verify_timeout_secs;
        let deadline = Instant::now() + Duration::from_secs(timeout_secs);
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                return Err(GateError::VerifyTimeout {
                    command: cmd.to_string(),
                    timeout_secs,
                });
            }
            thread::sleep(Duration::from_millis(15));
        };

        let stdout_bytes = stdout_handle
            .and_then(|h| h.join().ok())
            .unwrap_or_default();
        let stderr_bytes = stderr_handle
            .and_then(|h| h.join().ok())
            .unwrap_or_default();
        let stdout = String::from_utf8_lossy(&stdout_bytes);
        let stderr = String::from_utf8_lossy(&stderr_bytes);
        let combined = format!("{stdout}{stderr}").trim().to_string();

        if status.success() {
            Ok(combined)
        } else {
            Err(GateError::VerifyFailed {
                command: cmd.to_string(),
                code: status.code(),
                output: combined,
            })
        }
    }

    pub fn insert_after(
        &self,
        raw_target: &str,
        snippet: &str,
        agent_id: &str,
        allow_syntax_error: bool,
    ) -> Result<EditReceipt> {
        let target = SymbolTarget::parse(raw_target)?;
        let (abs, norm) = self.resolve_rel_path(&target.file)?;
        let lang = SupportedLanguage::from_path(&abs)?;
        let old_source = fs::read_to_string(&abs)?;
        let symbols = extract_symbols(lang, &old_source, &norm)?;
        let sym = find_symbol(&symbols, &norm, &target.symbol)?;

        if let Some(expected) = &target.expected_hash {
            if &sym.hash != expected {
                return Err(GateError::HashMismatch {
                    file: norm,
                    symbol: target.symbol,
                    expected: expected.clone(),
                    actual: sym.hash.clone(),
                });
            }
        }

        let insertion = if snippet.starts_with('\n') {
            format!("\n{snippet}")
        } else {
            format!("\n\n{snippet}")
        };

        let mut new_source = String::with_capacity(old_source.len() + insertion.len());
        new_source.push_str(&old_source[..sym.end_byte]);
        new_source.push_str(&insertion);
        new_source.push_str(&old_source[sym.end_byte..]);

        if !allow_syntax_error {
            validate_syntax(lang, &new_source, &norm)?;
        }

        let before_symbol_blob = self.journal.store_blob(b"")?;
        let after_symbol_blob = self.journal.store_blob(insertion.as_bytes())?;
        let before_file_blob = self.journal.store_blob(old_source.as_bytes())?;
        let after_file_blob = self.journal.store_blob(new_source.as_bytes())?;

        atomic_write(&abs, new_source.as_bytes())?;

        let after_hash = short_sha256(insertion.as_bytes());
        let new_id = format!("{norm}::{}@{after_hash}", sym.qualified_name);

        let tx = self.journal.append(TxRecord {
            tx_id: String::new(),
            batch_id: None,
            timestamp_ms: now_ms(),
            agent_id: agent_id.to_string(),
            file: norm.clone(),
            symbol: sym.qualified_name.clone(),
            action: TxAction::InsertAfter,
            before_symbol_hash: sym.hash.clone(),
            after_symbol_hash: after_hash.clone(),
            before_symbol_blob,
            after_symbol_blob,
            before_file_blob,
            after_file_blob,
        })?;

        Ok(EditReceipt {
            tx_id: tx.tx_id,
            batch_id: None,
            file: norm,
            symbol: sym.qualified_name.clone(),
            before_hash: sym.hash.clone(),
            after_hash,
            new_id,
            agent_id: agent_id.to_string(),
            syntax_verified: !allow_syntax_error,
        })
    }

    pub fn rollback_symbol(&self, raw_target: &str, agent_id: &str) -> Result<EditReceipt> {
        let target = SymbolTarget::parse(raw_target)?;
        let prev = self
            .journal
            .latest_edit_for_symbol(&target.file, &target.symbol)?;
        self.apply_surgical_rollback(&prev, agent_id, false)
    }

    pub fn rollback_tx(
        &self,
        tx_id: &str,
        agent_id: &str,
        force_file: bool,
    ) -> Result<EditReceipt> {
        let prev = self.journal.find_tx(tx_id)?;
        self.apply_surgical_rollback(&prev, agent_id, force_file)
    }

    fn apply_surgical_rollback(
        &self,
        prev: &TxRecord,
        agent_id: &str,
        force_file: bool,
    ) -> Result<EditReceipt> {
        let (abs, norm) = self.resolve_rel_path(&prev.file)?;
        let lang = SupportedLanguage::from_path(&abs)?;
        let current_source = fs::read_to_string(&abs)?;

        if force_file || matches!(prev.action, TxAction::InsertAfter | TxAction::Delete) {
            let restored_file = self.journal.read_blob(&prev.before_file_blob)?;
            validate_syntax(lang, &restored_file, &norm)?;
            let before_file_blob = self.journal.store_blob(current_source.as_bytes())?;
            let after_file_blob = self.journal.store_blob(restored_file.as_bytes())?;
            atomic_write(&abs, restored_file.as_bytes())?;

            let tx = self.journal.append(TxRecord {
                tx_id: String::new(),
                batch_id: prev.batch_id.clone(),
                timestamp_ms: now_ms(),
                agent_id: agent_id.to_string(),
                file: norm.clone(),
                symbol: prev.symbol.clone(),
                action: TxAction::RollbackFile,
                before_symbol_hash: prev.after_symbol_hash.clone(),
                after_symbol_hash: prev.before_symbol_hash.clone(),
                before_symbol_blob: prev.after_symbol_blob.clone(),
                after_symbol_blob: prev.before_symbol_blob.clone(),
                before_file_blob,
                after_file_blob,
            })?;

            return Ok(EditReceipt {
                tx_id: tx.tx_id,
                batch_id: prev.batch_id.clone(),
                file: norm.clone(),
                symbol: prev.symbol.clone(),
                before_hash: prev.after_symbol_hash.clone(),
                after_hash: prev.before_symbol_hash.clone(),
                new_id: format!("{norm}::{}@{}", prev.symbol, prev.before_symbol_hash),
                agent_id: agent_id.to_string(),
                syntax_verified: true,
            });
        }

        let symbols = extract_symbols(lang, &current_source, &norm)?;
        let sym = find_symbol(&symbols, &norm, &prev.symbol)?;
        let restored_symbol = self.journal.read_blob(&prev.before_symbol_blob)?;

        let current_sym_text = &current_source[sym.start_byte..sym.end_byte];
        let mut new_source = String::with_capacity(
            current_source.len() - current_sym_text.len() + restored_symbol.len(),
        );
        new_source.push_str(&current_source[..sym.start_byte]);
        new_source.push_str(&restored_symbol);
        new_source.push_str(&current_source[sym.end_byte..]);

        validate_syntax(lang, &new_source, &norm)?;

        let before_symbol_blob = self.journal.store_blob(current_sym_text.as_bytes())?;
        let after_symbol_blob = self.journal.store_blob(restored_symbol.as_bytes())?;
        let before_file_blob = self.journal.store_blob(current_source.as_bytes())?;
        let after_file_blob = self.journal.store_blob(new_source.as_bytes())?;

        atomic_write(&abs, new_source.as_bytes())?;

        let after_hash = short_sha256(restored_symbol.as_bytes());
        let new_id = format!("{norm}::{}@{after_hash}", sym.qualified_name);

        let tx = self.journal.append(TxRecord {
            tx_id: String::new(),
            batch_id: prev.batch_id.clone(),
            timestamp_ms: now_ms(),
            agent_id: agent_id.to_string(),
            file: norm.clone(),
            symbol: sym.qualified_name.clone(),
            action: TxAction::RollbackSymbol,
            before_symbol_hash: sym.hash.clone(),
            after_symbol_hash: after_hash.clone(),
            before_symbol_blob,
            after_symbol_blob,
            before_file_blob,
            after_file_blob,
        })?;

        Ok(EditReceipt {
            tx_id: tx.tx_id,
            batch_id: prev.batch_id.clone(),
            file: norm,
            symbol: sym.qualified_name.clone(),
            before_hash: sym.hash.clone(),
            after_hash,
            new_id,
            agent_id: agent_id.to_string(),
            syntax_verified: true,
        })
    }
}

fn spawn_pipe_drain<R: Read + Send + 'static>(
    pipe: Option<R>,
) -> Option<thread::JoinHandle<Vec<u8>>> {
    pipe.map(|reader| thread::spawn(move || drain_pipe_bounded(reader, MAX_VERIFY_OUTPUT_BYTES)))
}

fn drain_pipe_bounded<R: Read>(mut reader: R, max_bytes: usize) -> Vec<u8> {
    let mut collected = Vec::new();
    let mut buf = [0u8; 8192];
    let mut truncated = false;

    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if collected.len() < max_bytes {
                    let remaining = max_bytes - collected.len();
                    let to_copy = n.min(remaining);
                    collected.extend_from_slice(&buf[..to_copy]);
                    if n > remaining {
                        truncated = true;
                    }
                } else {
                    truncated = true;
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }

    if truncated {
        collected.extend_from_slice(b"\n...[verify output truncated]...\n");
    }
    collected
}

fn render_symbol_diff(symbol: &str, before: &str, after: &str) -> String {
    let mut out = String::new();
    out.push_str(&format!("--- {symbol} (before)\n"));
    out.push_str(&format!("+++ {symbol} (after)\n"));
    for line in before.lines() {
        out.push_str(&format!("- {line}\n"));
    }
    for line in after.lines() {
        out.push_str(&format!("+ {line}\n"));
    }
    out
}

fn find_symbol<'a>(symbols: &'a [SymbolInfo], file: &str, name: &str) -> Result<&'a SymbolInfo> {
    if let Some(exact) = symbols.iter().find(|s| s.qualified_name == name) {
        return Ok(exact);
    }
    let suffix = format!("::{name}");
    let matches: Vec<&SymbolInfo> = symbols
        .iter()
        .filter(|s| s.qualified_name.ends_with(&suffix))
        .collect();
    if matches.len() == 1 {
        return Ok(matches[0]);
    }
    Err(GateError::SymbolNotFound {
        file: file.to_string(),
        symbol: name.to_string(),
    })
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let seq = WRITE_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(
        ".symgraft-tmp-{file_name}-{}-{}-{seq}",
        std::process::id(),
        now_ms()
    ));
    fs::write(&tmp, bytes)?;
    fs::rename(&tmp, path)?;
    Ok(())
}

fn is_ignored_dir(path: &Path, custom_ignores: &[String]) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    if custom_ignores.iter().any(|c| c == name) {
        return true;
    }
    matches!(
        name,
        ".git"
            | ".symgraft"
            | "target"
            | "node_modules"
            | ".venv"
            | "venv"
            | "__pycache__"
            | "dist"
            | "build"
    )
}
