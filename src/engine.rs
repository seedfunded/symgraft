use std::fs;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use walkdir::WalkDir;

use crate::ast::{extract_symbols, short_sha256, validate_syntax, SymbolInfo, SymbolTarget};
use crate::error::{GateError, Result};
use crate::journal::{now_ms, Journal, TxAction, TxRecord};
use crate::lang::SupportedLanguage;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReadResult {
    pub symbol: SymbolInfo,
    pub source: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EditReceipt {
    pub tx_id: String,
    pub file: String,
    pub symbol: String,
    pub before_hash: String,
    pub after_hash: String,
    pub new_id: String,
    pub agent_id: String,
    pub syntax_verified: bool,
}

#[derive(Debug, Clone)]
pub struct GateEngine {
    root: PathBuf,
    journal: Journal,
}

impl GateEngine {
    pub fn open(workspace_root: impl AsRef<Path>) -> Result<Self> {
        let root = workspace_root.as_ref().canonicalize()?;
        let journal = Journal::open(&root)?;
        Ok(Self { root, journal })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn journal(&self) -> &Journal {
        &self.journal
    }

    /// Resolves a relative path safely inside the workspace root.
    pub fn resolve_rel_path(&self, rel: &str) -> Result<(PathBuf, String)> {
        let cleaned = rel.trim().trim_start_matches("./").replace('\\', "/");
        let rel_path = Path::new(&cleaned);
        if rel_path.is_absolute() {
            return Err(GateError::PathEscape(rel_path.to_path_buf()));
        }
        for comp in rel_path.components() {
            if matches!(comp, Component::ParentDir | Component::RootDir | Component::Prefix(_)) {
                return Err(GateError::PathEscape(rel_path.to_path_buf()));
            }
        }
        let abs = self.root.join(rel_path);
        Ok((abs, cleaned))
    }

    pub fn index_file(&self, rel_path: &str) -> Result<Vec<SymbolInfo>> {
        let (abs, norm) = self.resolve_rel_path(rel_path)?;
        let lang = SupportedLanguage::from_path(&abs)?;
        let source = fs::read_to_string(&abs)?;
        extract_symbols(lang, &source, &norm)
    }

    pub fn index_workspace(&self, path_filter: Option<&str>) -> Result<Vec<SymbolInfo>> {
        let scan_root = match path_filter {
            Some(p) if !p.trim().is_empty() => {
                let (abs, _) = self.resolve_rel_path(p)?;
                if abs.is_file() {
                    return self.index_file(p);
                }
                abs
            }
            _ => self.root.clone(),
        };

        let mut all = Vec::new();
        for entry in WalkDir::new(&scan_root)
            .into_iter()
            .filter_entry(|e| !is_ignored_dir(e.path()))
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
            let rel = match entry.path().strip_prefix(&self.root) {
                Ok(r) => r.to_string_lossy().replace('\\', "/"),
                Err(_) => continue,
            };
            if let Ok(mut syms) = self.index_file(&rel) {
                all.append(&mut syms);
            }
        }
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
            file: norm,
            symbol: sym.qualified_name.clone(),
            before_hash: sym.hash.clone(),
            after_hash,
            new_id,
            agent_id: agent_id.to_string(),
            syntax_verified: !allow_syntax_error,
        })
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
            file: norm,
            symbol: sym.qualified_name.clone(),
            before_hash: sym.hash.clone(),
            after_hash,
            new_id,
            agent_id: agent_id.to_string(),
            syntax_verified: !allow_syntax_error,
        })
    }

    /// Surgically rolls back ONLY the targeted symbol to its state before its latest edit,
    /// preserving edits made to all other symbols in the same file.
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

        if force_file || prev.action == TxAction::InsertAfter {
            let restored_file = self.journal.read_blob(&prev.before_file_blob)?;
            validate_syntax(lang, &restored_file, &norm)?;
            let before_file_blob = self.journal.store_blob(current_source.as_bytes())?;
            let after_file_blob = self.journal.store_blob(restored_file.as_bytes())?;
            atomic_write(&abs, restored_file.as_bytes())?;

            let tx = self.journal.append(TxRecord {
                tx_id: String::new(),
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
                file: norm.clone(),
                symbol: prev.symbol.clone(),
                before_hash: prev.after_symbol_hash.clone(),
                after_hash: prev.before_symbol_hash.clone(),
                new_id: format!("{norm}::{}@{}", prev.symbol, prev.before_symbol_hash),
                agent_id: agent_id.to_string(),
                syntax_verified: true,
            });
        }

        // Surgical symbol-level rollback: re-parse current file, splice ONLY this symbol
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

fn find_symbol<'a>(symbols: &'a [SymbolInfo], file: &str, name: &str) -> Result<&'a SymbolInfo> {
    if let Some(exact) = symbols.iter().find(|s| s.qualified_name == name) {
        return Ok(exact);
    }
    // Convenience fallback: allow unambiguous leaf symbol name match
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
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file");
    let tmp = parent.join(format!(
        ".symgraft-tmp-{file_name}-{}-{}",
        std::process::id(),
        now_ms()
    ));
    fs::write(&tmp, bytes)?;
    fs::rename(&tmp, path)?;
    Ok(())
}

fn is_ignored_dir(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    matches!(
        name,
        ".git" | ".symgraft" | "target" | "node_modules" | ".venv" | "venv" | "__pycache__" | "dist" | "build"
    )
}
