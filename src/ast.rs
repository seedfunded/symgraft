use std::collections::HashMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tree_sitter::{Node, Parser, Tree};

use crate::error::{GateError, Result};
use crate::lang::SupportedLanguage;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SymbolInfo {
    /// Canonical content-addressed symbol ID: `<file>::<qualified_name>@<hash>`
    pub id: String,
    pub file: String,
    pub qualified_name: String,
    pub kind: String,
    pub hash: String,
    pub start_byte: usize,
    pub end_byte: usize,
    pub start_line: usize,
    pub end_line: usize,
    pub signature: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolTarget {
    pub file: String,
    pub symbol: String,
    pub expected_hash: Option<String>,
}

impl SymbolTarget {
    /// Parses `<file>::<symbol>` or `<file>::<symbol>@<hash>`.
    pub fn parse(raw: &str) -> Result<Self> {
        let (file, rest) = raw
            .split_once("::")
            .ok_or_else(|| GateError::InvalidTarget(raw.to_string()))?;

        if file.is_empty() || rest.is_empty() {
            return Err(GateError::InvalidTarget(raw.to_string()));
        }

        let (symbol, expected_hash) = match rest.rsplit_once('@') {
            Some((sym, hash)) if !sym.is_empty() && !hash.is_empty() => {
                (sym.to_string(), Some(hash.to_string()))
            }
            Some(_) => return Err(GateError::InvalidTarget(raw.to_string())),
            None => (rest.to_string(), None),
        };

        Ok(Self {
            file: file.replace('\\', "/"),
            symbol,
            expected_hash,
        })
    }
}

pub fn short_sha256(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(8);
    for b in &digest[..4] {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

pub fn full_sha256(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in &digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

pub fn parse_source(lang: SupportedLanguage, source: &str, path: &Path) -> Result<Tree> {
    let mut parser = Parser::new();
    parser
        .set_language(&lang.ts_language())
        .map_err(|e| GateError::ParserInit(e.to_string()))?;
    parser
        .parse(source, None)
        .ok_or_else(|| GateError::ParseFailed(path.to_path_buf()))
}

pub fn validate_syntax(lang: SupportedLanguage, source: &str, rel_file: &str) -> Result<()> {
    let tree = parse_source(lang, source, Path::new(rel_file))?;
    let root = tree.root_node();
    if !root.has_error() {
        return Ok(());
    }

    let mut errors = Vec::new();
    collect_syntax_errors(root, &mut errors, 5);
    let details = if errors.is_empty() {
        "tree-sitter reported a syntax error".to_string()
    } else {
        errors.join("; ")
    };

    Err(GateError::SyntaxError {
        file: rel_file.to_string(),
        details,
    })
}

fn collect_syntax_errors(node: Node<'_>, out: &mut Vec<String>, limit: usize) {
    if out.len() >= limit {
        return;
    }
    if node.is_error() || node.is_missing() {
        let start = node.start_position();
        let kind = if node.is_missing() {
            format!("missing '{}'", node.kind())
        } else {
            "unexpected syntax".to_string()
        };
        out.push(format!(
            "line {} col {}: {}",
            start.row + 1,
            start.column + 1,
            kind
        ));
        return;
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.has_error() {
            collect_syntax_errors(child, out, limit);
        }
    }
}

pub fn extract_symbols(
    lang: SupportedLanguage,
    source: &str,
    rel_file: &str,
) -> Result<Vec<SymbolInfo>> {
    let tree = parse_source(lang, source, Path::new(rel_file))?;
    let mut raw_symbols = Vec::new();
    let mut scope_stack = Vec::new();
    visit_node(
        lang,
        tree.root_node(),
        source.as_bytes(),
        rel_file,
        &mut scope_stack,
        &mut raw_symbols,
    );

    // Ensure every qualified name in the file is deterministically unique
    let mut counts: HashMap<String, usize> = HashMap::new();
    for sym in &mut raw_symbols {
        let entry = counts.entry(sym.qualified_name.clone()).or_insert(0);
        *entry += 1;
        if *entry > 1 {
            sym.qualified_name = format!("{}#{}", sym.qualified_name, *entry);
            sym.id = format!("{}::{}@{}", sym.file, sym.qualified_name, sym.hash);
        }
    }

    Ok(raw_symbols)
}

fn visit_node(
    lang: SupportedLanguage,
    node: Node<'_>,
    src: &[u8],
    rel_file: &str,
    scope: &mut Vec<String>,
    out: &mut Vec<SymbolInfo>,
) {
    let mut pushed_scope = false;
    let mut skip_child_id: Option<usize> = None;

    if let Some((kind, name, pushes_scope, wrapped_child)) = classify_node(lang, node, src) {
        let qualified_name = if scope.is_empty() {
            name.clone()
        } else {
            format!("{}::{}", scope.join("::"), name)
        };

        let (start_byte, start_line) = leading_attached_span(lang, node, src);
        let slice = &src[start_byte..node.end_byte()];
        let hash = short_sha256(slice);
        let id = format!("{rel_file}::{qualified_name}@{hash}");
        let signature = extract_signature(&src[node.start_byte()..node.end_byte()]);

        out.push(SymbolInfo {
            id,
            file: rel_file.to_string(),
            qualified_name,
            kind: kind.to_string(),
            hash,
            start_byte,
            end_byte: node.end_byte(),
            start_line,
            end_line: node.end_position().row + 1,
            signature,
        });

        if pushes_scope {
            scope.push(name);
            pushed_scope = true;
        }
        skip_child_id = wrapped_child.map(|c| c.id());
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if skip_child_id == Some(child.id()) {
            let mut inner_cursor = child.walk();
            for grandchild in child.children(&mut inner_cursor) {
                visit_node(lang, grandchild, src, rel_file, scope, out);
            }
            continue;
        }
        visit_node(lang, child, src, rel_file, scope, out);
    }

    if pushed_scope {
        scope.pop();
    }
}

fn classify_node<'a>(
    lang: SupportedLanguage,
    node: Node<'a>,
    src: &[u8],
) -> Option<(&'static str, String, bool, Option<Node<'a>>)> {
    let kind = node.kind();
    match lang {
        SupportedLanguage::Rust => match kind {
            "function_item" => Some(("function", field_text(node, "name", src)?, false, None)),
            "struct_item" => Some(("struct", field_text(node, "name", src)?, true, None)),
            "enum_item" => Some(("enum", field_text(node, "name", src)?, true, None)),
            "trait_item" => Some(("trait", field_text(node, "name", src)?, true, None)),
            "mod_item" => Some(("mod", field_text(node, "name", src)?, true, None)),
            "type_item" => Some(("type", field_text(node, "name", src)?, false, None)),
            "const_item" => Some(("const", field_text(node, "name", src)?, false, None)),
            "static_item" => Some(("static", field_text(node, "name", src)?, false, None)),
            "impl_item" => {
                let ty = field_text(node, "type", src)?;
                let label = if let Some(tr) = field_text(node, "trait", src) {
                    format!("impl<{tr}> {ty}")
                } else {
                    format!("impl {ty}")
                };
                Some(("impl", label, true, None))
            }
            _ => None,
        },
        SupportedLanguage::Python => match kind {
            "decorated_definition" => {
                let inner = node.child_by_field_name("definition")?;
                let (inner_kind, inner_name, pushes, _) = classify_node(lang, inner, src)?;
                Some((inner_kind, inner_name, pushes, Some(inner)))
            }
            "function_definition" => {
                Some(("function", field_text(node, "name", src)?, false, None))
            }
            "class_definition" => Some(("class", field_text(node, "name", src)?, true, None)),
            _ => None,
        },
        SupportedLanguage::JavaScript | SupportedLanguage::TypeScript | SupportedLanguage::Tsx => {
            match kind {
                "export_statement" => {
                    let decl = node.child_by_field_name("declaration")?;
                    let (inner_kind, inner_name, pushes, _) = classify_node(lang, decl, src)?;
                    Some((inner_kind, inner_name, pushes, Some(decl)))
                }
                "function_declaration" => {
                    Some(("function", field_text(node, "name", src)?, false, None))
                }
                "method_definition" => {
                    Some(("method", field_text(node, "name", src)?, false, None))
                }
                "class_declaration" => Some(("class", field_text(node, "name", src)?, true, None)),
                "interface_declaration" => {
                    Some(("interface", field_text(node, "name", src)?, true, None))
                }
                "type_alias_declaration" => {
                    Some(("type", field_text(node, "name", src)?, false, None))
                }
                "enum_declaration" => Some(("enum", field_text(node, "name", src)?, true, None)),
                "lexical_declaration" | "variable_declaration" => {
                    let (k, n, p) = extract_js_arrow_or_const(node, src)?;
                    Some((k, n, p, None))
                }
                _ => None,
            }
        }
        SupportedLanguage::Go => match kind {
            "function_declaration" => {
                Some(("function", field_text(node, "name", src)?, false, None))
            }
            "method_declaration" => {
                let name = field_text(node, "name", src)?;
                if let Some(recv) = extract_go_receiver(node, src) {
                    Some(("method", format!("{recv}::{name}"), false, None))
                } else {
                    Some(("method", name, false, None))
                }
            }
            "type_spec" => Some(("type", field_text(node, "name", src)?, false, None)),
            _ => None,
        },
    }
}

fn extract_js_arrow_or_const(node: Node<'_>, src: &[u8]) -> Option<(&'static str, String, bool)> {
    // Only capture top-level / exported const arrow functions or function expressions
    let parent_kind = node.parent().map(|p| p.kind()).unwrap_or("");
    if parent_kind != "program" && parent_kind != "export_statement" {
        return None;
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "variable_declarator" {
            let value = child.child_by_field_name("value")?;
            if matches!(value.kind(), "arrow_function" | "function_expression") {
                let name = field_text(child, "name", src)?;
                return Some(("function", name, false));
            }
        }
    }
    None
}

fn extract_go_receiver(node: Node<'_>, src: &[u8]) -> Option<String> {
    let recv = node.child_by_field_name("receiver")?;
    let text = recv.utf8_text(src).ok()?;
    let cleaned: String = text
        .trim_matches(|c| c == '(' || c == ')')
        .split_whitespace()
        .last()?
        .trim_start_matches('*')
        .to_string();
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

fn field_text(node: Node<'_>, field: &str, src: &[u8]) -> Option<String> {
    let child = node.child_by_field_name(field)?;
    let text = child.utf8_text(src).ok()?.trim().to_string();
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

fn leading_attached_span(lang: SupportedLanguage, node: Node<'_>, src: &[u8]) -> (usize, usize) {
    let mut start_byte = node.start_byte();
    let mut start_line = node.start_position().row + 1;
    if lang != SupportedLanguage::Rust {
        return (start_byte, start_line);
    }

    let mut cur = node;
    while let Some(prev) = cur.prev_sibling() {
        let is_attached = match prev.kind() {
            "attribute_item" => true,
            "line_comment" => prev
                .utf8_text(src)
                .map(|t| t.starts_with("///") && !t.starts_with("////"))
                .unwrap_or(false),
            "block_comment" => prev
                .utf8_text(src)
                .map(|t| t.starts_with("/**") && !t.starts_with("/***") && t != "/**/")
                .unwrap_or(false),
            _ => false,
        };
        if !is_attached {
            break;
        }
        let gap = &src[prev.end_byte()..start_byte];
        let newlines = gap.iter().filter(|&&b| b == b'\n').count();
        if newlines > 1 {
            break;
        }
        start_byte = prev.start_byte();
        start_line = prev.start_position().row + 1;
        cur = prev;
    }

    (start_byte, start_line)
}

fn extract_signature(slice: &[u8]) -> String {
    let text = String::from_utf8_lossy(slice);
    let first_line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    if first_line.chars().count() > 120 {
        let prefix: String = first_line.chars().take(117).collect();
        format!("{prefix}...")
    } else {
        first_line.to_string()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SymbolRef {
    pub file: String,
    pub line: usize,
    pub column: usize,
    pub enclosing_symbol: Option<String>,
    pub enclosing_id: Option<String>,
    pub line_text: String,
}

/// Walks the tree-sitter AST and returns identifier occurrences matching `target_name`,
/// skipping comments and string literals, annotated with the enclosing symbol ID.
pub fn find_references_in_source(
    lang: SupportedLanguage,
    source: &str,
    rel_file: &str,
    target_name: &str,
) -> Result<Vec<SymbolRef>> {
    let tree = parse_source(lang, source, Path::new(rel_file))?;
    let symbols = extract_symbols(lang, source, rel_file)?;
    let lines: Vec<&str> = source.lines().collect();
    let mut out = Vec::new();
    collect_refs(
        tree.root_node(),
        source.as_bytes(),
        rel_file,
        target_name,
        &symbols,
        &lines,
        &mut out,
    );
    Ok(out)
}

fn is_non_code_node(kind: &str) -> bool {
    matches!(
        kind,
        "comment"
            | "line_comment"
            | "block_comment"
            | "string"
            | "string_literal"
            | "raw_string_literal"
            | "interpreted_string_literal"
            | "template_string"
            | "char_literal"
    )
}

fn is_identifier_node(kind: &str) -> bool {
    matches!(
        kind,
        "identifier"
            | "field_identifier"
            | "type_identifier"
            | "property_identifier"
            | "shorthand_property_identifier"
            | "shorthand_property_identifier_pattern"
    )
}

fn collect_refs(
    node: Node<'_>,
    src: &[u8],
    rel_file: &str,
    target_name: &str,
    symbols: &[SymbolInfo],
    lines: &[&str],
    out: &mut Vec<SymbolRef>,
) {
    let kind = node.kind();
    if is_non_code_node(kind) {
        return;
    }

    if is_identifier_node(kind) {
        if let Ok(text) = node.utf8_text(src) {
            if text == target_name {
                let pos = node.start_position();
                let byte = node.start_byte();
                // Narrowest enclosing symbol containing this reference byte offset
                let enclosing = symbols
                    .iter()
                    .filter(|s| s.start_byte <= byte && byte < s.end_byte)
                    .min_by_key(|s| s.end_byte - s.start_byte);

                let line_text = lines
                    .get(pos.row)
                    .map(|l| l.trim().to_string())
                    .unwrap_or_default();

                out.push(SymbolRef {
                    file: rel_file.to_string(),
                    line: pos.row + 1,
                    column: pos.column + 1,
                    enclosing_symbol: enclosing.map(|s| s.qualified_name.clone()),
                    enclosing_id: enclosing.map(|s| s.id.clone()),
                    line_text,
                });
            }
        }
        return;
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_refs(child, src, rel_file, target_name, symbols, lines, out);
    }
}
