use std::fs;
use std::thread;

use serde_json::{json, Value};
use tempfile::tempdir;

use symgraft::engine::{BatchEditSpec, GateEngine};
use symgraft::error::GateError;
use symgraft::lease::{spawn_daemon, DaemonRequest, DaemonResponse, LeaseClient};
use symgraft::mcp::McpServer;

#[test]
fn multi_language_indexing_and_symbol_read() {
    let dir = tempdir().unwrap();
    fs::create_dir_all(dir.path().join("src")).unwrap();

    fs::write(
        dir.path().join("src/auth.rs"),
        r#"pub struct AuthService;

impl AuthService {
    pub fn verify_token(token: &str) -> bool {
        !token.is_empty()
    }

    pub fn refresh_token(token: &str) -> String {
        format!("{token}:v2")
    }
}
"#,
    )
    .unwrap();

    fs::write(
        dir.path().join("src/worker.py"),
        r#"class JobRunner:
    def run(self, job_id: str) -> bool:
        return len(job_id) > 0
"#,
    )
    .unwrap();

    fs::write(
        dir.path().join("src/client.ts"),
        r#"export function fetchUser(id: string): string {
    return `/users/${id}`;
}
"#,
    )
    .unwrap();

    fs::write(
        dir.path().join("src/server.go"),
        r#"package main

type Server struct{}

func (s *Server) Health() string {
    return "ok"
}
"#,
    )
    .unwrap();

    let engine = GateEngine::open(dir.path()).unwrap();
    let symbols = engine.index_workspace(None).unwrap();

    assert!(symbols
        .iter()
        .any(|s| s.file == "src/auth.rs" && s.qualified_name == "impl AuthService::verify_token"));
    assert!(symbols
        .iter()
        .any(|s| s.file == "src/worker.py" && s.qualified_name == "JobRunner::run"));
    assert!(symbols
        .iter()
        .any(|s| s.file == "src/client.ts" && s.qualified_name == "fetchUser"));
    assert!(symbols
        .iter()
        .any(|s| s.file == "src/server.go" && s.qualified_name == "Server::Health"));

    let read = engine.read_symbol("src/auth.rs::verify_token").unwrap();
    assert!(read.source.contains("!token.is_empty()"));
}

#[test]
fn syntax_gate_rejects_broken_edit_without_touching_disk() {
    let dir = tempdir().unwrap();
    let file_path = dir.path().join("lib.rs");
    let original = "pub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n";
    fs::write(&file_path, original).unwrap();

    let engine = GateEngine::open(dir.path()).unwrap();
    let sym = engine.read_symbol("lib.rs::add").unwrap().symbol;

    let err = engine
        .edit_symbol(
            &sym.id,
            "pub fn add(a: i32, b: i32) -> i32 { a + ",
            "deepseek-v4",
            false,
        )
        .unwrap_err();

    assert!(matches!(err, GateError::SyntaxError { .. }));
    assert_eq!(fs::read_to_string(&file_path).unwrap(), original);
}

#[test]
fn optimistic_hash_check_and_surgical_symbol_rollback() {
    let dir = tempdir().unwrap();
    let file_path = dir.path().join("math.rs");
    fs::write(
        &file_path,
        r#"pub fn alpha(x: i32) -> i32 {
    x + 1
}

pub fn beta(x: i32) -> i32 {
    x * 2
}
"#,
    )
    .unwrap();

    let engine = GateEngine::open(dir.path()).unwrap();
    let alpha_orig = engine.read_symbol("math.rs::alpha").unwrap().symbol;
    let beta_orig = engine.read_symbol("math.rs::beta").unwrap().symbol;

    engine
        .edit_symbol(
            &alpha_orig.id,
            "pub fn alpha(x: i32) -> i32 {\n    x + 10\n}",
            "claude-code",
            false,
        )
        .unwrap();

    let stale = engine
        .edit_symbol(
            &alpha_orig.id,
            "pub fn alpha(x: i32) -> i32 {\n    x + 99\n}",
            "codex-cli",
            false,
        )
        .unwrap_err();
    assert!(matches!(stale, GateError::HashMismatch { .. }));

    engine
        .edit_symbol(
            &beta_orig.id,
            "pub fn beta(x: i32) -> i32 {\n    x * 20\n}",
            "codex-cli",
            false,
        )
        .unwrap();

    engine.rollback_symbol("math.rs::alpha", "cli").unwrap();
    let final_src = fs::read_to_string(&file_path).unwrap();
    assert!(final_src.contains("x + 1"));
    assert!(final_src.contains("x * 20"));

    let health = engine.journal().verify_integrity().unwrap();
    assert!(health.ok);
    assert_eq!(health.total_transactions, 3);
}

#[test]
fn concurrent_agents_edit_same_file_via_symbol_lease_daemon() {
    let dir = tempdir().unwrap();
    let file_path = dir.path().join("service.rs");
    fs::write(
        &file_path,
        r#"pub fn login(user: &str) -> bool {
    !user.is_empty()
}

pub fn logout(user: &str) -> bool {
    !user.is_empty()
}
"#,
    )
    .unwrap();

    let handle = spawn_daemon(dir.path()).unwrap();
    let engine = GateEngine::open(dir.path()).unwrap();
    let login_id = engine.read_symbol("service.rs::login").unwrap().symbol.id;
    let logout_id = engine.read_symbol("service.rs::logout").unwrap().symbol.id;

    let root_a = dir.path().to_path_buf();
    let root_b = dir.path().to_path_buf();

    let client = LeaseClient::for_workspace(dir.path());
    let lease_a = match client
        .send(&DaemonRequest::Acquire {
            file: "service.rs".into(),
            symbol: "login".into(),
            agent_id: "claude-code".into(),
            ttl_secs: 60,
        })
        .unwrap()
    {
        DaemonResponse::Lease { lease } => lease,
        other => panic!("expected lease, got {other:?}"),
    };

    let conflict = client
        .send(&DaemonRequest::Acquire {
            file: "service.rs".into(),
            symbol: "login".into(),
            agent_id: "deepseek-v4".into(),
            ttl_secs: 60,
        })
        .unwrap();
    assert!(matches!(conflict, DaemonResponse::Error { .. }));

    let lease_b = match client
        .send(&DaemonRequest::Acquire {
            file: "service.rs".into(),
            symbol: "logout".into(),
            agent_id: "deepseek-v4".into(),
            ttl_secs: 60,
        })
        .unwrap()
    {
        DaemonResponse::Lease { lease } => lease,
        other => panic!("expected sibling lease, got {other:?}"),
    };

    let t1 = thread::spawn(move || {
        let c = LeaseClient::for_workspace(&root_a);
        c.send(&DaemonRequest::ApplyEdit {
            target: login_id,
            replacement: "pub fn login(user: &str) -> bool {\n    user.len() >= 3\n}".into(),
            agent_id: "claude-code".into(),
            allow_syntax_error: false,
            verify_cmd: None,
        })
        .unwrap()
    });

    let t2 = thread::spawn(move || {
        let c = LeaseClient::for_workspace(&root_b);
        c.send(&DaemonRequest::ApplyEdit {
            target: logout_id,
            replacement: "pub fn logout(user: &str) -> bool {\n    !user.trim().is_empty()\n}"
                .into(),
            agent_id: "deepseek-v4".into(),
            allow_syntax_error: false,
            verify_cmd: None,
        })
        .unwrap()
    });

    assert!(matches!(t1.join().unwrap(), DaemonResponse::Receipt { .. }));
    assert!(matches!(t2.join().unwrap(), DaemonResponse::Receipt { .. }));

    assert!(matches!(
        client
            .send(&DaemonRequest::Release {
                lease_id: lease_a.lease_id,
                agent_id: "claude-code".into(),
            })
            .unwrap(),
        DaemonResponse::Lease { .. }
    ));
    assert!(matches!(
        client
            .send(&DaemonRequest::Release {
                lease_id: lease_b.lease_id,
                agent_id: "deepseek-v4".into(),
            })
            .unwrap(),
        DaemonResponse::Lease { .. }
    ));

    let merged = fs::read_to_string(&file_path).unwrap();
    assert!(merged.contains("user.len() >= 3"));
    assert!(merged.contains("!user.trim().is_empty()"));

    handle.stop();
}

#[test]
fn high_concurrency_20_agents_same_file_zero_data_loss() {
    let dir = tempdir().unwrap();
    let file_path = dir.path().join("stress.rs");

    let mut initial = String::new();
    for i in 0..20 {
        initial.push_str(&format!("pub fn worker_{i}() -> usize {{\n    {i}\n}}\n\n"));
    }
    fs::write(&file_path, &initial).unwrap();

    let handle = spawn_daemon(dir.path()).unwrap();
    let engine = GateEngine::open(dir.path()).unwrap();
    let ids: Vec<String> = (0..20)
        .map(|i| {
            engine
                .read_symbol(&format!("stress.rs::worker_{i}"))
                .unwrap()
                .symbol
                .id
        })
        .collect();

    let mut threads = Vec::new();
    for (i, id) in ids.into_iter().enumerate() {
        let root = dir.path().to_path_buf();
        threads.push(thread::spawn(move || {
            let client = LeaseClient::for_workspace(&root);
            let agent = format!("agent-{i}");
            let lease = match client
                .send(&DaemonRequest::Acquire {
                    file: "stress.rs".into(),
                    symbol: format!("worker_{i}"),
                    agent_id: agent.clone(),
                    ttl_secs: 60,
                })
                .unwrap()
            {
                DaemonResponse::Lease { lease } => lease,
                other => panic!("agent {i} lease failed: {other:?}"),
            };

            let resp = client
                .send(&DaemonRequest::ApplyEdit {
                    target: id,
                    replacement: format!("pub fn worker_{i}() -> usize {{\n    {}\n}}", i + 1000),
                    agent_id: agent.clone(),
                    allow_syntax_error: false,
                    verify_cmd: None,
                })
                .unwrap();
            assert!(
                matches!(resp, DaemonResponse::Receipt { .. }),
                "agent {i} edit failed: {resp:?}"
            );

            let _ = client.send(&DaemonRequest::Release {
                lease_id: lease.lease_id,
                agent_id: agent,
            });
        }));
    }

    for t in threads {
        t.join().unwrap();
    }

    let final_src = fs::read_to_string(&file_path).unwrap();
    for i in 0..20 {
        let expected = format!("pub fn worker_{i}() -> usize {{\n    {}\n}}", i + 1000);
        assert!(
            final_src.contains(&expected),
            "missing update for worker_{i}"
        );
    }

    let health = engine.journal().verify_integrity().unwrap();
    assert!(health.ok);
    assert_eq!(health.total_transactions, 20);

    handle.stop();
}

#[test]
fn dry_run_previews_diff_without_touching_disk() {
    let dir = tempdir().unwrap();
    let file_path = dir.path().join("demo.rs");
    let original = "pub fn answer() -> i32 {\n    41\n}\n";
    fs::write(&file_path, original).unwrap();

    let engine = GateEngine::open(dir.path()).unwrap();
    let preview = engine
        .preview_edit(
            "demo.rs::answer",
            "pub fn answer() -> i32 {\n    42\n}",
            false,
        )
        .unwrap();

    assert!(preview.syntax_verified);
    assert!(preview.diff.contains("-     41"));
    assert!(preview.diff.contains("+     42"));
    assert_eq!(fs::read_to_string(&file_path).unwrap(), original);
}

#[test]
fn daemon_status_and_graceful_shutdown() {
    let dir = tempdir().unwrap();
    let _handle = spawn_daemon(dir.path()).unwrap();
    let client = LeaseClient::for_workspace(dir.path());

    assert!(client.is_running());
    match client.send(&DaemonRequest::Shutdown).unwrap() {
        DaemonResponse::ShuttingDown => {}
        other => panic!("expected ShuttingDown, got {other:?}"),
    }
}

#[test]
fn mcp_jsonrpc_roundtrip() {
    let dir = tempdir().unwrap();
    fs::write(
        dir.path().join("app.py"),
        "def greet(name: str) -> str:\n    return f'hello {name}'\n",
    )
    .unwrap();

    let server = McpServer::new(dir.path(), "antigravity");

    let init_resp: Value = serde_json::from_str(
        &server
            .handle_line(
                &json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "initialize",
                    "params": { "protocolVersion": "2025-11-25" }
                })
                .to_string(),
            )
            .unwrap(),
    )
    .unwrap();
    assert_eq!(init_resp["result"]["serverInfo"]["name"], "symgraft");

    let list_resp: Value = serde_json::from_str(
        &server
            .handle_line(&json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }).to_string())
            .unwrap(),
    )
    .unwrap();
    assert_eq!(list_resp["result"]["tools"].as_array().unwrap().len(), 12);

    let edit_resp: Value = serde_json::from_str(
        &server
            .handle_line(
                &json!({
                    "jsonrpc": "2.0",
                    "id": 3,
                    "method": "tools/call",
                    "params": {
                        "name": "ast_edit",
                        "arguments": {
                            "target": "app.py::greet",
                            "replacement": "def greet(name: str) -> str:\n    return f'hi {name}'"
                        }
                    }
                })
                .to_string(),
            )
            .unwrap(),
    )
    .unwrap();
    assert_eq!(edit_resp["result"]["isError"], false);
    assert!(fs::read_to_string(dir.path().join("app.py"))
        .unwrap()
        .contains("hi {name}"));
}

#[test]
fn path_escape_is_blocked() {
    let dir = tempdir().unwrap();
    let engine = GateEngine::open(dir.path()).unwrap();
    let err = engine.read_symbol("../etc/passwd::root").unwrap_err();
    assert!(matches!(err, GateError::PathEscape(_)));
}

#[cfg(unix)]
#[test]
fn symlink_escape_is_blocked() {
    use std::os::unix::fs::symlink;

    let outside = tempdir().unwrap();
    let secret = outside.path().join("secret.rs");
    fs::write(&secret, "pub fn leak() -> &'static str { \"secret\" }\n").unwrap();

    let workspace = tempdir().unwrap();
    symlink(&secret, workspace.path().join("evil.rs")).unwrap();

    let engine = GateEngine::open(workspace.path()).unwrap();
    let err = engine.read_symbol("evil.rs::leak").unwrap_err();
    assert!(matches!(err, GateError::PathEscape(_)));
}

#[test]
fn ast_refs_finds_call_sites_and_skips_comments_and_strings() {
    let dir = tempdir().unwrap();
    fs::create_dir_all(dir.path().join("src")).unwrap();
    fs::write(
        dir.path().join("src/auth.rs"),
        r#"// verify_token in a comment should be ignored
pub fn verify_token(token: &str) -> bool {
    let label = "verify_token in string literal";
    !token.is_empty() && !label.is_empty()
}
"#,
    )
    .unwrap();
    fs::write(
        dir.path().join("src/routes.rs"),
        r#"pub fn handle_login(tok: &str) -> bool {
    verify_token(tok)
}
"#,
    )
    .unwrap();

    let engine = GateEngine::open(dir.path()).unwrap();
    let refs = engine.find_references("verify_token", None).unwrap();

    // Only 2 real identifier occurrences: the definition in auth.rs and the call in routes.rs
    assert_eq!(refs.len(), 2);
    assert!(refs.iter().any(
        |r| r.file == "src/routes.rs" && r.enclosing_symbol.as_deref() == Some("handle_login")
    ));
    assert!(!refs.iter().any(|r| r.line_text.contains("comment")));
    assert!(!refs.iter().any(|r| r.line_text.contains("string literal")));
}

#[test]
fn atomic_multi_file_batch_aborts_cleanly_on_any_failure() {
    let dir = tempdir().unwrap();
    let a = dir.path().join("a.rs");
    let b = dir.path().join("b.rs");
    let orig_a = "pub fn one() -> i32 {\n    1\n}\n";
    let orig_b = "pub fn two() -> i32 {\n    2\n}\n";
    fs::write(&a, orig_a).unwrap();
    fs::write(&b, orig_b).unwrap();

    let engine = GateEngine::open(dir.path()).unwrap();
    let id_a = engine.read_symbol("a.rs::one").unwrap().symbol.id;
    let id_b = engine.read_symbol("b.rs::two").unwrap().symbol.id;

    // Second edit has a syntax error -> NEITHER a.rs NOR b.rs may be modified
    let err = engine
        .edit_batch(
            &[
                BatchEditSpec {
                    target: id_a.clone(),
                    replacement: "pub fn one() -> i32 {\n    10\n}".into(),
                },
                BatchEditSpec {
                    target: id_b.clone(),
                    replacement: "pub fn two() -> i32 { broken".into(),
                },
            ],
            "claude-code",
            false,
        )
        .unwrap_err();
    assert!(matches!(err, GateError::SyntaxError { .. }));
    assert_eq!(fs::read_to_string(&a).unwrap(), orig_a);
    assert_eq!(fs::read_to_string(&b).unwrap(), orig_b);

    // Valid batch succeeds atomically across both files and rolls back cleanly
    let batch = engine
        .edit_batch(
            &[
                BatchEditSpec {
                    target: id_a,
                    replacement: "pub fn one() -> i32 {\n    10\n}".into(),
                },
                BatchEditSpec {
                    target: id_b,
                    replacement: "pub fn two() -> i32 {\n    20\n}".into(),
                },
            ],
            "claude-code",
            false,
        )
        .unwrap();
    assert_eq!(batch.files_modified, 2);
    assert!(fs::read_to_string(&a).unwrap().contains("10"));
    assert!(fs::read_to_string(&b).unwrap().contains("20"));

    engine.rollback_batch(&batch.batch_id, "cli").unwrap();
    assert_eq!(fs::read_to_string(&a).unwrap(), orig_a);
    assert_eq!(fs::read_to_string(&b).unwrap(), orig_b);
}

#[test]
fn delete_symbol_and_rollback_restore() {
    let dir = tempdir().unwrap();
    let file_path = dir.path().join("util.rs");
    let orig = "pub fn keep() -> i32 {\n    1\n}\n\npub fn obsolete() -> i32 {\n    2\n}\n";
    fs::write(&file_path, orig).unwrap();

    let engine = GateEngine::open(dir.path()).unwrap();
    let id = engine.read_symbol("util.rs::obsolete").unwrap().symbol.id;

    let receipt = engine.delete_symbol(&id, "codex-cli", false).unwrap();
    let after_del = fs::read_to_string(&file_path).unwrap();
    assert!(after_del.contains("pub fn keep()"));
    assert!(!after_del.contains("obsolete"));

    engine.rollback_tx(&receipt.tx_id, "cli", false).unwrap();
    assert_eq!(fs::read_to_string(&file_path).unwrap(), orig);
}

#[test]
fn verify_gate_auto_rolls_back_on_failed_command() {
    let dir = tempdir().unwrap();
    let file_path = dir.path().join("check.rs");
    let orig = "pub fn value() -> i32 {\n    1\n}\n";
    fs::write(&file_path, orig).unwrap();

    let engine = GateEngine::open(dir.path()).unwrap();
    let id = engine.read_symbol("check.rs::value").unwrap().symbol.id;

    #[cfg(unix)]
    let fail_cmd = "echo 'type mismatch' >&2; exit 1";
    #[cfg(windows)]
    let fail_cmd = "echo type mismatch 1>&2 & exit /b 1";

    let err = engine
        .edit_symbol_verified(
            &id,
            "pub fn value() -> i32 {\n    99\n}",
            "deepseek-v4",
            false,
            fail_cmd,
        )
        .unwrap_err();

    assert!(matches!(err, GateError::VerifyFailed { .. }));
    // File on disk must be automatically restored to original
    assert_eq!(fs::read_to_string(&file_path).unwrap(), orig);
}

#[test]
fn python_decorated_function_edit_and_delete_preserves_syntax() {
    let dir = tempdir().unwrap();
    let file_path = dir.path().join("routes.py");
    fs::write(
        &file_path,
        r#"@login_required
def secret_page():
    return "ok"

def public_page():
    return "hi"
"#,
    )
    .unwrap();

    let engine = GateEngine::open(dir.path()).unwrap();
    let read = engine.read_symbol("routes.py::secret_page").unwrap();
    assert!(read.source.starts_with("@login_required"));

    engine
        .delete_symbol(&read.symbol.id, "claude-code", false)
        .unwrap();
    let after = fs::read_to_string(&file_path).unwrap();
    assert!(!after.contains("@login_required"));
    assert!(after.contains("def public_page"));
}

#[test]
fn typescript_exported_function_delete_leaves_no_orphan_export() {
    let dir = tempdir().unwrap();
    let file_path = dir.path().join("api.ts");
    fs::write(
        &file_path,
        r#"export function fetchUser(id: string): string {
    return `/users/${id}`;
}

export function health(): string {
    return "ok";
}
"#,
    )
    .unwrap();

    let engine = GateEngine::open(dir.path()).unwrap();
    let read = engine.read_symbol("api.ts::fetchUser").unwrap();
    assert!(read.source.starts_with("export function fetchUser"));

    engine
        .delete_symbol(&read.symbol.id, "codex-cli", false)
        .unwrap();
    let after = fs::read_to_string(&file_path).unwrap();
    assert!(!after.contains("fetchUser"));
    assert!(after.contains("export function health"));
}

#[test]
fn mcp_blocks_unallowlisted_verify_cmd_and_permits_allowlisted_cmd() {
    let dir = tempdir().unwrap();
    let file_path = dir.path().join("app.rs");
    fs::write(&file_path, "pub fn num() -> i32 {\n    1\n}\n").unwrap();
    fs::write(
        dir.path().join(".symgraft.toml"),
        "allow_verify = [\"true\"]\nverify_timeout_secs = 5\n",
    )
    .unwrap();

    let server = McpServer::new(dir.path(), "claude-code");

    let blocked: Value = serde_json::from_str(
        &server
            .handle_line(
                &json!({
                    "jsonrpc": "2.0",
                    "id": 10,
                    "method": "tools/call",
                    "params": {
                        "name": "ast_edit",
                        "arguments": {
                            "target": "app.rs::num",
                            "replacement": "pub fn num() -> i32 {\n    2\n}",
                            "verify_cmd": "echo pwned"
                        }
                    }
                })
                .to_string(),
            )
            .unwrap(),
    )
    .unwrap();
    assert_eq!(blocked["result"]["isError"], true);
    assert!(blocked["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("allow_verify"));
    assert!(fs::read_to_string(&file_path).unwrap().contains("1"));

    #[cfg(unix)]
    {
        let allowed: Value = serde_json::from_str(
            &server
                .handle_line(
                    &json!({
                        "jsonrpc": "2.0",
                        "id": 11,
                        "method": "tools/call",
                        "params": {
                            "name": "ast_edit",
                            "arguments": {
                                "target": "app.rs::num",
                                "replacement": "pub fn num() -> i32 {\n    2\n}",
                                "verify_cmd": "true"
                            }
                        }
                    })
                    .to_string(),
                )
                .unwrap(),
        )
        .unwrap();
        assert_eq!(allowed["result"]["isError"], false);
        assert!(fs::read_to_string(&file_path).unwrap().contains("2"));
    }
}

#[cfg(unix)]
#[test]
fn verify_command_timeout_kills_hung_process_and_rolls_back() {
    let dir = tempdir().unwrap();
    let file_path = dir.path().join("slow.rs");
    let orig = "pub fn x() -> i32 {\n    1\n}\n";
    fs::write(&file_path, orig).unwrap();
    fs::write(
        dir.path().join(".symgraft.toml"),
        "verify_timeout_secs = 1\n",
    )
    .unwrap();

    let engine = GateEngine::open(dir.path()).unwrap();
    let err = engine
        .edit_symbol_verified(
            "slow.rs::x",
            "pub fn x() -> i32 {\n    2\n}",
            "cli",
            false,
            "sleep 5",
        )
        .unwrap_err();
    assert!(matches!(
        err,
        GateError::VerifyTimeout {
            timeout_secs: 1,
            ..
        }
    ));
    assert_eq!(fs::read_to_string(&file_path).unwrap(), orig);
}

#[test]
fn mcp_index_pagination_and_tool_annotations() {
    let dir = tempdir().unwrap();
    let mut src = String::new();
    for i in 0..8 {
        src.push_str(&format!("pub fn fn_{i}() -> i32 {{ {i} }}\n"));
    }
    fs::write(dir.path().join("many.rs"), &src).unwrap();

    let server = McpServer::new(dir.path(), "codex-cli");

    let list_resp: Value = serde_json::from_str(
        &server
            .handle_line(&json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }).to_string())
            .unwrap(),
    )
    .unwrap();
    let tools = list_resp["result"]["tools"].as_array().unwrap();
    let index_tool = tools.iter().find(|t| t["name"] == "ast_index").unwrap();
    assert_eq!(index_tool["annotations"]["readOnlyHint"], true);
    let delete_tool = tools.iter().find(|t| t["name"] == "ast_delete").unwrap();
    assert_eq!(delete_tool["annotations"]["destructiveHint"], true);

    let page_resp: Value = serde_json::from_str(
        &server
            .handle_line(
                &json!({
                    "jsonrpc": "2.0",
                    "id": 2,
                    "method": "tools/call",
                    "params": {
                        "name": "ast_index",
                        "arguments": { "limit": 3, "offset": 2 }
                    }
                })
                .to_string(),
            )
            .unwrap(),
    )
    .unwrap();
    let payload: Value =
        serde_json::from_str(page_resp["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(payload["total_count"], 8);
    assert_eq!(payload["returned_count"], 3);
    assert_eq!(payload["has_more"], true);
    assert_eq!(payload["next_offset"], 5);
}

#[test]
fn journal_compaction_prunes_old_transactions_and_unreferenced_blobs() {
    let dir = tempdir().unwrap();
    let file_path = dir.path().join("counter.rs");
    fs::write(&file_path, "pub fn c() -> i32 {\n    0\n}\n").unwrap();

    let engine = GateEngine::open(dir.path()).unwrap();
    for i in 1..=6 {
        engine
            .edit_symbol(
                "counter.rs::c",
                &format!("pub fn c() -> i32 {{\n    {i}\n}}"),
                "claude-code",
                false,
            )
            .unwrap();
    }

    let compact = engine.journal().compact(2).unwrap();
    assert_eq!(compact.kept_transactions, 2);
    assert_eq!(compact.pruned_transactions, 4);
    assert!(compact.pruned_blobs > 0);
    assert!(engine.journal().verify_integrity().unwrap().ok);
}

#[test]
fn lease_ids_are_opaque_and_non_sequential() {
    let dir = tempdir().unwrap();
    let handle = spawn_daemon(dir.path()).unwrap();
    let client = LeaseClient::for_workspace(dir.path());

    let lease = match client
        .send(&DaemonRequest::Acquire {
            file: "a.rs".into(),
            symbol: "foo".into(),
            agent_id: "claude-code".into(),
            ttl_secs: 60,
        })
        .unwrap()
    {
        DaemonResponse::Lease { lease } => lease,
        other => panic!("expected lease, got {other:?}"),
    };

    assert!(lease.lease_id.starts_with("lease-"));
    assert_eq!(lease.lease_id.len(), "lease-".len() + 12);
    assert_ne!(lease.lease_id, "lease-000001");
    handle.stop();
}

#[test]
fn rust_attributed_and_documented_function_edit_and_delete_preserves_syntax() {
    let dir = tempdir().unwrap();
    let file_path = dir.path().join("checks.rs");
    fs::write(
        &file_path,
        r#"/// Verifies basic arithmetic.
#[test]
fn sample_test() {
    assert_eq!(2 + 2, 4);
}

pub fn keep_me() -> i32 {
    1
}
"#,
    )
    .unwrap();

    let engine = GateEngine::open(dir.path()).unwrap();
    let read = engine.read_symbol("checks.rs::sample_test").unwrap();
    assert!(read.source.starts_with("/// Verifies basic arithmetic."));
    assert!(read.source.contains("#[test]"));
    assert!(read.symbol.signature.starts_with("fn sample_test"));

    engine
        .delete_symbol(&read.symbol.id, "claude-code", false)
        .unwrap();
    let after = fs::read_to_string(&file_path).unwrap();
    assert!(!after.contains("#[test]"));
    assert!(!after.contains("Verifies basic arithmetic"));
    assert!(after.contains("pub fn keep_me"));
}

#[test]
fn mcp_lease_renew_extends_ttl() {
    let dir = tempdir().unwrap();
    let handle = spawn_daemon(dir.path()).unwrap();
    let server = McpServer::new(dir.path(), "claude-code");

    let acq: Value = serde_json::from_str(
        &server
            .handle_line(
                &json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "tools/call",
                    "params": {
                        "name": "ast_lease_acquire",
                        "arguments": { "file": "a.rs", "symbol": "foo", "ttl_secs": 10 }
                    }
                })
                .to_string(),
            )
            .unwrap(),
    )
    .unwrap();
    let lease: Value =
        serde_json::from_str(acq["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    let lease_id = lease["lease_id"].as_str().unwrap();
    let orig_exp = lease["expires_at_ms"].as_u64().unwrap();

    let ren: Value = serde_json::from_str(
        &server
            .handle_line(
                &json!({
                    "jsonrpc": "2.0",
                    "id": 2,
                    "method": "tools/call",
                    "params": {
                        "name": "ast_lease_renew",
                        "arguments": { "lease_id": lease_id, "ttl_secs": 120 }
                    }
                })
                .to_string(),
            )
            .unwrap(),
    )
    .unwrap();
    assert_eq!(ren["result"]["isError"], false);
    let renewed: Value =
        serde_json::from_str(ren["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert!(renewed["expires_at_ms"].as_u64().unwrap() > orig_exp);
    handle.stop();
}

#[test]
fn init_write_scaffolds_symgraft_toml_without_overwriting() {
    let dir = tempdir().unwrap();
    let created = symgraft::integrate::write_default_files(dir.path()).unwrap();
    assert!(created.contains(&".mcp.json".to_string()));
    assert!(created.contains(&"AGENTS.md".to_string()));
    assert!(created.contains(&".symgraft.toml".to_string()));

    let cfg = symgraft::config::ProjectConfig::load(dir.path()).unwrap();
    assert_eq!(cfg.verify_timeout_secs, 30);
    assert!(cfg.allow_verify.is_empty());

    let second = symgraft::integrate::write_default_files(dir.path()).unwrap();
    assert!(second.is_empty());
}

#[cfg(unix)]
#[test]
fn verify_command_with_large_output_succeeds_without_deadlock() {
    let dir = tempdir().unwrap();
    let file_path = dir.path().join("big.rs");
    fs::write(&file_path, "pub fn val() -> i32 {\n    1\n}\n").unwrap();
    fs::write(
        dir.path().join(".symgraft.toml"),
        "verify_timeout_secs = 3\n",
    )
    .unwrap();

    let engine = GateEngine::open(dir.path()).unwrap();
    let noisy_ok = "awk 'BEGIN { s = \"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\"; for (i = 0; i < 4000; i++) { print s; print s > \"/dev/stderr\" } }'";

    let receipt = engine
        .edit_symbol_verified(
            "big.rs::val",
            "pub fn val() -> i32 {\n    2\n}",
            "cli",
            false,
            noisy_ok,
        )
        .unwrap();
    assert_eq!(receipt.symbol, "val");
    assert!(fs::read_to_string(&file_path).unwrap().contains("2"));
}

#[cfg(unix)]
#[test]
fn verify_command_with_large_output_failure_returns_verify_failed_and_rolls_back() {
    let dir = tempdir().unwrap();
    let file_path = dir.path().join("big_fail.rs");
    let orig = "pub fn val() -> i32 {\n    1\n}\n";
    fs::write(&file_path, orig).unwrap();
    fs::write(
        dir.path().join(".symgraft.toml"),
        "verify_timeout_secs = 3\n",
    )
    .unwrap();

    let engine = GateEngine::open(dir.path()).unwrap();
    let noisy_fail = "awk 'BEGIN { s = \"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\"; for (i = 0; i < 4000; i++) { print s; print s > \"/dev/stderr\" } exit 1 }'";

    let err = engine
        .edit_symbol_verified(
            "big_fail.rs::val",
            "pub fn val() -> i32 {\n    99\n}",
            "cli",
            false,
            noisy_fail,
        )
        .unwrap_err();
    assert!(matches!(err, GateError::VerifyFailed { code: Some(1), .. }));
    assert_eq!(fs::read_to_string(&file_path).unwrap(), orig);
}
