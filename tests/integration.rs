use std::fs;
use std::thread;

use serde_json::{json, Value};
use tempfile::tempdir;

use symgraft::engine::GateEngine;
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

    assert!(symbols.iter().any(|s| s.file == "src/auth.rs" && s.qualified_name == "impl AuthService::verify_token"));
    assert!(symbols.iter().any(|s| s.file == "src/worker.py" && s.qualified_name == "JobRunner::run"));
    assert!(symbols.iter().any(|s| s.file == "src/client.ts" && s.qualified_name == "fetchUser"));
    assert!(symbols.iter().any(|s| s.file == "src/server.go" && s.qualified_name == "Server::Health"));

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

    // Truncated / syntactically broken model output
    let err = engine
        .edit_symbol(&sym.id, "pub fn add(a: i32, b: i32) -> i32 { a + ", "deepseek-v4", false)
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

    // Agent 1 edits alpha
    engine
        .edit_symbol(
            &alpha_orig.id,
            "pub fn alpha(x: i32) -> i32 {\n    x + 10\n}",
            "claude-code",
            false,
        )
        .unwrap();

    // Stale hash on alpha is rejected
    let stale = engine
        .edit_symbol(
            &alpha_orig.id,
            "pub fn alpha(x: i32) -> i32 {\n    x + 99\n}",
            "codex-cli",
            false,
        )
        .unwrap_err();
    assert!(matches!(stale, GateError::HashMismatch { .. }));

    // Agent 2 edits beta using its original hash (still valid despite alpha changing!)
    engine
        .edit_symbol(
            &beta_orig.id,
            "pub fn beta(x: i32) -> i32 {\n    x * 20\n}",
            "codex-cli",
            false,
        )
        .unwrap();

    // Surgically roll back ONLY alpha; beta's edit MUST remain intact
    engine.rollback_symbol("math.rs::alpha", "cli").unwrap();
    let final_src = fs::read_to_string(&file_path).unwrap();
    assert!(final_src.contains("x + 1"));
    assert!(final_src.contains("x * 20"));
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

    // Acquire leases on sibling symbols concurrently and verify conflict enforcement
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

    // Conflicting acquire by another agent on the SAME symbol must fail
    let conflict = client
        .send(&DaemonRequest::Acquire {
            file: "service.rs".into(),
            symbol: "login".into(),
            agent_id: "deepseek-v4".into(),
            ttl_secs: 60,
        })
        .unwrap();
    assert!(matches!(conflict, DaemonResponse::Error { .. }));

    // Sibling symbol acquire by deepseek-v4 in the SAME file succeeds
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

    // Execute both edits concurrently from separate threads through the daemon
    let t1 = thread::spawn(move || {
        let c = LeaseClient::for_workspace(&root_a);
        c.send(&DaemonRequest::ApplyEdit {
            target: login_id,
            replacement: "pub fn login(user: &str) -> bool {\n    user.len() >= 3\n}".into(),
            agent_id: "claude-code".into(),
            allow_syntax_error: false,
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
        })
        .unwrap()
    });

    assert!(matches!(t1.join().unwrap(), DaemonResponse::Receipt { .. }));
    assert!(matches!(t2.join().unwrap(), DaemonResponse::Receipt { .. }));

    // Release leases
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
    assert_eq!(list_resp["result"]["tools"].as_array().unwrap().len(), 8);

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
