use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::Command;

use cw_core::exporter::sha256_digest;
use cw_core::mcp_auth::{base64url_nopad, url_encode_component, PasswordOAuthProvider};
use cw_core::mcp_server::{build_allowed_hosts, spawn_server, McpConfig};
use cw_core::mcp_tools;
use cw_core::common::StorePaths;
use serde_json::{json, Value};

fn temp_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "cw_stage5b_{name}_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn empty_paths(home: &Path) -> StorePaths {
    StorePaths::for_home(home)
}

struct HttpResp {
    status: u16,
    headers: HashMap<String, String>,
    body: String,
}

fn send_http(
    addr: &str,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> HttpResp {
    let mut stream = TcpStream::connect(addr).unwrap();
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n");
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    if !body.is_empty() {
        req.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    req.push_str("\r\n");
    req.push_str(body);
    stream.write_all(req.as_bytes()).unwrap();

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).unwrap();
    let raw_str = String::from_utf8_lossy(&raw);
    let (head, resp_body) = raw_str.split_once("\r\n\r\n").unwrap_or((&raw_str, ""));
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or("");
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    let mut resp_headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            resp_headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    HttpResp {
        status,
        headers: resp_headers,
        body: resp_body.to_string(),
    }
}

#[test]
fn mcp_filesystem_tools_and_guards() {
    let tmp = temp_dir("fs");
    let root = tmp.join("ws");
    let outside = tmp.join("out");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(&outside).unwrap();

    fs::write(root.join("app.py"), "line1\nhello crossweave\nline3\n").unwrap();
    fs::write(root.join(".env"), "TOKEN=secret\n").unwrap();
    fs::write(root.join("cert.pem"), "CERT\n").unwrap();
    fs::write(outside.join("secret.txt"), "OUTSIDE\n").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(outside.join("secret.txt"), root.join("link.txt")).unwrap();

    let listing = mcp_tools::list_dir(&root, ".", 2).unwrap();
    assert!(listing.contains("app.py"));
    assert!(!listing.contains(".env"));
    assert!(!listing.contains("cert.pem"));
    #[cfg(unix)]
    assert!(!listing.contains("link.txt"));

    let text = mcp_tools::read_file(&root, "app.py", 2, 3).unwrap();
    assert!(text.contains("2: hello crossweave"));
    assert!(!text.contains("1: line1"));

    let found = mcp_tools::search_text(&root, r"hello\s+crossweave", ".", 50).unwrap();
    assert!(found.contains("app.py:2: hello crossweave"));

    for bad in ["../out/secret.txt", ".env", "cert.pem"] {
        assert!(mcp_tools::read_file(&root, bad, 1, 10).is_err(), "{bad}");
    }
    #[cfg(unix)]
    assert!(mcp_tools::read_file(&root, "link.txt", 1, 10).is_err());

    fs::write(root.join("code.py"), "alpha = 1\nbeta = 2\n").unwrap();
    fs::write(root.join("dup.txt"), "same\nsame\n").unwrap();
    fs::write(root.join("bin.dat"), [0u8, 1, 2]).unwrap();
    fs::create_dir_all(root.join(".git")).unwrap();
    fs::write(root.join(".git/config"), "[core]\n").unwrap();

    let res = mcp_tools::edit_file(&root, "code.py", "beta = 2", "beta = 42").unwrap();
    assert!(res.contains("replaced 1 occurrence"));
    assert_eq!(
        fs::read_to_string(root.join("code.py")).unwrap(),
        "alpha = 1\nbeta = 42\n"
    );

    assert!(mcp_tools::edit_file(&root, "code.py", "", "x").is_err());
    assert!(mcp_tools::edit_file(&root, "code.py", "missing", "x").is_err());
    assert!(mcp_tools::edit_file(&root, "dup.txt", "same", "x").is_err());
    assert!(mcp_tools::edit_file(&root, ".git/config", "[core]", "[x]").is_err());
    assert!(mcp_tools::edit_file(&root, ".env", "TOKEN=secret", "TOKEN=x").is_err());
    assert!(mcp_tools::edit_file(&root, "bin.dat", "a", "b").is_err());
    assert!(mcp_tools::edit_file(&root, "../out/secret.txt", "a", "b").is_err());

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn mcp_allowed_hosts_and_oauth_state_persistence() {
    let hosts = build_allowed_hosts("https://hunt-optiplex-7071-1.tail187bfc.ts.net:8443");
    assert!(hosts.contains(&"127.0.0.1:*".to_string()));
    assert!(hosts.contains(&"hunt-optiplex-7071-1.tail187bfc.ts.net:8443".to_string()));
    assert!(hosts.contains(&"hunt-optiplex-7071-1.tail187bfc.ts.net".to_string()));

    let tmp = temp_dir("oauth_state");
    let state_file = tmp.join("oauth_state.json");
    let mut p1 = PasswordOAuthProvider::new("https://example.ts.net", "pw", None, Some(state_file.clone()));
    let reg = p1
        .register_client(&json!({
            "client_id": "cid-1",
            "redirect_uris": ["https://example.com/cb"]
        }))
        .unwrap();
    assert_eq!(reg["client_id"], "cid-1");
    let tok = p1.issue_tokens("cid-1", vec!["mcp:read".into()], None);
    let access = tok["access_token"].as_str().unwrap().to_string();

    let mut p2 = PasswordOAuthProvider::new("https://example.ts.net", "pw", None, Some(state_file));
    assert!(p2.clients.contains_key("cid-1"));
    assert!(p2.validate_bearer(&access));

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn mcp_end_to_end_oauth_pkce_and_jsonrpc() {
    let tmp = temp_dir("e2e");
    let ws = tmp.join("ws");
    fs::create_dir_all(&ws).unwrap();
    fs::write(ws.join("readme.txt"), "crossweave mcp ok\n").unwrap();

    let cfg = McpConfig {
        root_dir: ws.clone(),
        host: "127.0.0.1".to_string(),
        port: 0,
        public_url: String::new(),
        password: Some("cw-test-pw".to_string()),
        static_bearer: None,
        enable_auth: true,
        enable_sessions: true,
        allow_write: true,
        state_path: Some(tmp.join("state.json")),
    };
    let mut srv = spawn_server(empty_paths(&tmp), &cfg).unwrap();
    let addr = srv.addr.clone();

    let health = send_http(&addr, "GET", "/health", &[], "");
    assert_eq!(health.status, 200);
    let hjson: Value = serde_json::from_str(&health.body).unwrap();
    assert_eq!(hjson["allow_write"], true);

    let unauth = send_http(&addr, "POST", "/mcp", &[("Content-Type", "application/json")], "{}");
    assert_eq!(unauth.status, 401);

    let reg = send_http(
        &addr,
        "POST",
        "/register",
        &[("Content-Type", "application/json")],
        &json!({
            "client_name": "CW Test",
            "redirect_uris": ["https://example.com/cb"]
        })
        .to_string(),
    );
    assert_eq!(reg.status, 201);
    let client_id = serde_json::from_str::<Value>(&reg.body).unwrap()["client_id"]
        .as_str()
        .unwrap()
        .to_string();

    let verifier = "test-pkce-verifier-0123456789abcdefghijklmnopqrstuvwxyz";
    let challenge = base64url_nopad(&sha256_digest(verifier.as_bytes()));
    let auth_path = format!(
        "/authorize?response_type=code&client_id={}&redirect_uri={}&code_challenge={}&code_challenge_method=S256&state=st1&scope=mcp:read",
        url_encode_component(&client_id),
        url_encode_component("https://example.com/cb"),
        url_encode_component(&challenge)
    );
    let auth_resp = send_http(&addr, "GET", &auth_path, &[], "");
    assert_eq!(auth_resp.status, 302);
    let loc = auth_resp.headers.get("location").unwrap();
    let req_id = loc.split("req=").nth(1).unwrap();

    let bad_login = send_http(
        &addr,
        "POST",
        "/login",
        &[("Content-Type", "application/x-www-form-urlencoded")],
        &format!("req={}&password=wrong", url_encode_component(req_id)),
    );
    assert_eq!(bad_login.status, 403);

    let ok_login = send_http(
        &addr,
        "POST",
        "/login",
        &[("Content-Type", "application/x-www-form-urlencoded")],
        &format!("req={}&password=cw-test-pw", url_encode_component(req_id)),
    );
    assert_eq!(ok_login.status, 302);
    let cb_loc = ok_login.headers.get("location").unwrap();
    let code = cb_loc
        .split("code=")
        .nth(1)
        .unwrap()
        .split('&')
        .next()
        .unwrap();

    let tok_resp = send_http(
        &addr,
        "POST",
        "/token",
        &[("Content-Type", "application/x-www-form-urlencoded")],
        &format!(
            "grant_type=authorization_code&code={}&redirect_uri={}&client_id={}&code_verifier={}",
            url_encode_component(code),
            url_encode_component("https://example.com/cb"),
            url_encode_component(&client_id),
            url_encode_component(verifier)
        ),
    );
    assert_eq!(tok_resp.status, 200);
    let access_token = serde_json::from_str::<Value>(&tok_resp.body).unwrap()["access_token"]
        .as_str()
        .unwrap()
        .to_string();
    let auth_hdr = format!("Bearer {access_token}");

    let init_resp = send_http(
        &addr,
        "POST",
        "/mcp",
        &[
            ("Content-Type", "application/json"),
            ("Authorization", &auth_hdr),
        ],
        &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-03-26"}}).to_string(),
    );
    assert_eq!(init_resp.status, 200);
    let init_json: Value = serde_json::from_str(&init_resp.body).unwrap();
    assert_eq!(init_json["result"]["serverInfo"]["title"], "Crossweave Workspace MCP");

    let list_resp = send_http(
        &addr,
        "POST",
        "/mcp",
        &[
            ("Content-Type", "application/json"),
            ("Authorization", &auth_hdr),
        ],
        &json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}).to_string(),
    );
    assert_eq!(list_resp.status, 200);
    let list_json: Value = serde_json::from_str(&list_resp.body).unwrap();
    let tool_names: Vec<&str> = list_json["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert!(tool_names.contains(&"read_file"));
    assert!(tool_names.contains(&"edit_file"));
    assert!(tool_names.contains(&"git_status"));
    assert!(tool_names.contains(&"git_diff"));
    assert!(tool_names.contains(&"git_commit"));
    assert!(tool_names.contains(&"git_push"));
    assert!(tool_names.contains(&"list_sessions"));

    let call_resp = send_http(
        &addr,
        "POST",
        "/mcp",
        &[
            ("Content-Type", "application/json"),
            ("Authorization", &auth_hdr),
        ],
        &json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {"name": "read_file", "arguments": {"path": "readme.txt"}}
        })
        .to_string(),
    );
    assert_eq!(call_resp.status, 200);
    let call_json: Value = serde_json::from_str(&call_resp.body).unwrap();
    assert!(call_json["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("crossweave mcp ok"));

    srv.shutdown();
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn mcp_cli_help_runs_natively_without_python() {
    let bin = env!("CARGO_BIN_EXE_cw");
    let out = Command::new(bin)
        .args(["mcp", "--help"])
        .env("CW_PY_BIN", "/nonexistent/python")
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("usage: cw mcp"));
    assert!(stdout.contains("--allow-write"));
}

#[test]
fn mcp_service_and_shorthand_subcommands_run_natively_without_python() {
    let bin = env!("CARGO_BIN_EXE_cw");
    for args in [
        vec!["mcp", "service", "--help"],
        vec!["mcp", "status", "--help"],
        vec!["mcp", "install", "--help"],
        vec!["mcp", "logs", "--help"],
    ] {
        let out = Command::new(bin)
            .args(&args)
            .env("CW_PY_BIN", "/nonexistent/python")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "args={args:?} failed: stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            stdout.contains("cw mcp service"),
            "args={args:?} stdout={stdout:?}"
        );
    }
}

#[test]
fn mcp_git_tools_end_to_end_and_guards() {
    let tmp = temp_dir("git");
    let root = tmp.join("ws");
    let remote = tmp.join("origin.git");
    let outside = tmp.join("outside_repo");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(&remote).unwrap();
    fs::create_dir_all(&outside).unwrap();

    // Bare remote repository
    assert!(Command::new("git")
        .args(["init", "--bare"])
        .current_dir(&remote)
        .output()
        .unwrap()
        .status
        .success());

    // Local repository inside workspace root
    let repo = root.join("proj");
    fs::create_dir_all(&repo).unwrap();
    for args in [
        vec!["init", "-b", "main"],
        vec!["config", "user.name", "Tester"],
        vec!["config", "user.email", "tester@example.com"],
        vec!["remote", "add", "origin", remote.to_str().unwrap()],
    ] {
        assert!(Command::new("git")
            .args(&args)
            .current_dir(&repo)
            .output()
            .unwrap()
            .status
            .success());
    }

    fs::write(repo.join("README.md"), "hello\n").unwrap();
    fs::write(repo.join(".env"), "SECRET=1\n").unwrap();

    let status_before = mcp_tools::git_status(&root, "proj").unwrap();
    assert!(status_before.contains("README.md"));

    // Security guards: refuse sensitive files, empty paths, '.', escape paths, and flag-like refs
    assert!(mcp_tools::git_commit(&root, "proj", &[], "empty").is_err());
    assert!(mcp_tools::git_commit(&root, "proj", &[".".to_string()], "dot").is_err());
    assert!(mcp_tools::git_commit(&root, "proj", &[".env".to_string()], "env").is_err());
    assert!(mcp_tools::git_commit(&root, "proj", &["../outside".to_string()], "esc").is_err());
    assert!(mcp_tools::git_push(&root, "proj", Some("--delete"), Some("main")).is_err());
    assert!(mcp_tools::git_push(&root, "proj", Some("origin"), Some("--force")).is_err());

    // Outside git repo must be rejected even if reached via symlink
    assert!(Command::new("git")
        .args(["init", "-b", "main"])
        .current_dir(&outside)
        .output()
        .unwrap()
        .status
        .success());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside, root.join("escape_repo")).unwrap();
        assert!(mcp_tools::git_status(&root, "escape_repo").is_err());
    }

    // Valid commit and push flow
    let commit_out =
        mcp_tools::git_commit(&root, "proj", &["README.md".to_string()], "feat: init").unwrap();
    assert!(commit_out.contains("feat: init"));

    mcp_tools::edit_file(&root, "proj/README.md", "hello", "hello world").unwrap();
    let diff_out = mcp_tools::git_diff(&root, "proj", Some("README.md"), false).unwrap();
    assert!(diff_out.contains("-hello"));
    assert!(diff_out.contains("+hello world"));

    mcp_tools::git_commit(
        &root,
        "proj",
        &["README.md".to_string()],
        "chore: update readme",
    )
    .unwrap();
    mcp_tools::git_push(&root, "proj", Some("origin"), Some("main")).unwrap();

    // Verify commit reached bare remote
    let log_out = Command::new("git")
        .args(["log", "--oneline", "main"])
        .current_dir(&remote)
        .output()
        .unwrap();
    let log_str = String::from_utf8_lossy(&log_out.stdout);
    assert!(log_str.contains("chore: update readme"));

    let _ = fs::remove_dir_all(&tmp);
}
