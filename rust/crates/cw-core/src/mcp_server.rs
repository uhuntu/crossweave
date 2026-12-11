use std::collections::HashMap;
use std::env;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use serde_json::{json, Value};
use tiny_http::{Header, Method, Request, Response, Server, StatusCode};

use crate::mcp_auth::{
    parse_form_urlencoded, percent_decode, token_urlsafe, PasswordOAuthProvider,
};
use crate::mcp_tools;
use crate::common::StorePaths;
use crate::VERSION;

#[derive(Debug, Clone)]
pub struct McpConfig {
    pub root_dir: PathBuf,
    pub host: String,
    pub port: u16,
    pub public_url: String,
    pub password: Option<String>,
    pub static_bearer: Option<String>,
    pub enable_auth: bool,
    pub enable_sessions: bool,
    pub allow_write: bool,
    pub state_path: Option<PathBuf>,
}

pub struct McpState {
    pub root_real: PathBuf,
    pub paths: StorePaths,
    pub base_url: String,
    pub allowed_hosts: Vec<String>,
    pub enable_auth: bool,
    pub enable_sessions: bool,
    pub allow_write: bool,
    pub provider: Mutex<Option<PasswordOAuthProvider>>,
}

pub struct McpServerHandle {
    pub addr: String,
    stop: Arc<AtomicBool>,
    server: Arc<Server>,
    join: Option<JoinHandle<()>>,
}

impl McpServerHandle {
    pub fn shutdown(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.server.unblock();
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

impl Drop for McpServerHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

pub fn build_allowed_hosts(public_url: &str) -> Vec<String> {
    let mut allowed = vec![
        "127.0.0.1:*".to_string(),
        "localhost:*".to_string(),
        "[::1]:*".to_string(),
    ];
    let Some((_, rest)) = public_url.split_once("://") else {
        return allowed;
    };
    let authority = rest.split('/').next().unwrap_or("");
    if !authority.is_empty() && !allowed.contains(&authority.to_string()) {
        allowed.push(authority.to_string());
    }
    let hostname = if authority.starts_with('[') {
        authority
            .find(']')
            .map(|end| &authority[..=end])
            .unwrap_or(authority)
    } else {
        authority.split(':').next().unwrap_or(authority)
    };
    if !hostname.is_empty() && !allowed.contains(&hostname.to_string()) {
        allowed.push(hostname.to_string());
    }
    allowed
}

pub fn is_host_allowed(host: &str, allowed_hosts: &[String]) -> bool {
    let h = host.trim().to_ascii_lowercase();
    for pattern in allowed_hosts {
        let p = pattern.to_ascii_lowercase();
        if let Some(prefix) = p.strip_suffix(":*") {
            if h == prefix || h.starts_with(&format!("{prefix}:")) {
                return true;
            }
        } else if h == p {
            return true;
        }
    }
    false
}

pub fn default_oauth_state_path() -> PathBuf {
    if let Ok(custom) = env::var("CW_MCP_STATE_FILE") {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    let home = env::var_os("HOME")
        .or_else(|| env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join(".local")
        .join("share")
        .join("crossweave")
        .join("mcp_oauth_state.json")
}

pub fn build_state(paths: StorePaths, cfg: &McpConfig) -> Result<Arc<McpState>, String> {
    let root_real = std::fs::canonicalize(&cfg.root_dir)
        .map_err(|e| format!("Failed to resolve root {}: {e}", cfg.root_dir.display()))?;
    if !root_real.is_dir() {
        return Err(format!(
            "cw mcp: root directory does not exist: {}",
            root_real.display()
        ));
    }
    let base_url = cfg.public_url.trim_end_matches('/').to_string();
    let provider = if cfg.enable_auth {
        let pw = cfg
            .password
            .as_deref()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "Password is required when auth is enabled".to_string())?;
        Some(PasswordOAuthProvider::new(
            &base_url,
            pw,
            cfg.static_bearer.clone(),
            cfg.state_path.clone(),
        ))
    } else {
        None
    };

    Ok(Arc::new(McpState {
        root_real,
        paths,
        allowed_hosts: build_allowed_hosts(&base_url),
        base_url,
        enable_auth: cfg.enable_auth,
        enable_sessions: cfg.enable_sessions,
        allow_write: cfg.allow_write,
        provider: Mutex::new(provider),
    }))
}

pub fn spawn_server(paths: StorePaths, cfg: &McpConfig) -> Result<McpServerHandle, String> {
    let bind_addr = format!("{}:{}", cfg.host, cfg.port);
    let server = Arc::new(
        Server::http(&bind_addr)
            .map_err(|e| format!("Failed to bind {bind_addr}: {e}"))?,
    );
    let actual_addr = server.server_addr().to_string();
    let mut effective_cfg = cfg.clone();
    if effective_cfg.public_url.trim().is_empty() {
        effective_cfg.public_url = format!("http://{actual_addr}");
    }
    let state = build_state(paths, &effective_cfg)?;
    let stop = Arc::new(AtomicBool::new(false));
    let stop_flag = Arc::clone(&stop);
    let srv_ref = Arc::clone(&server);

    let join = thread::spawn(move || {
        while !stop_flag.load(Ordering::SeqCst) {
            match srv_ref.recv() {
                Ok(req) => {
                    let st = Arc::clone(&state);
                    thread::spawn(move || handle_request(req, &st));
                }
                Err(_) => break,
            }
        }
    });

    Ok(McpServerHandle {
        addr: actual_addr,
        stop,
        server,
        join: Some(join),
    })
}

fn header_value(req: &Request, name: &str) -> Option<String> {
    req.headers()
        .iter()
        .find(|h| h.field.as_str().as_str().eq_ignore_ascii_case(name))
        .map(|h| h.value.as_str().to_string())
}

fn read_body_string(req: &mut Request) -> String {
    let mut buf = String::new();
    let _ = req.as_reader().take(2 * 1024 * 1024).read_to_string(&mut buf);
    buf
}

fn json_response(status: u16, value: &Value) -> Response<std::io::Cursor<Vec<u8>>> {
    let body = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
    let mut resp = Response::from_data(body).with_status_code(StatusCode(status));
    if let Ok(h) = Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..]) {
        resp.add_header(h);
    }
    resp
}

fn html_response(status: u16, html: String) -> Response<std::io::Cursor<Vec<u8>>> {
    let mut resp = Response::from_string(html).with_status_code(StatusCode(status));
    if let Ok(h) = Header::from_bytes(&b"Content-Type"[..], &b"text/html; charset=utf-8"[..]) {
        resp.add_header(h);
    }
    resp
}

fn redirect_response(location: &str) -> Response<std::io::Cursor<Vec<u8>>> {
    let mut resp = Response::from_data(Vec::new()).with_status_code(StatusCode(302));
    if let Ok(h) = Header::from_bytes(&b"Location"[..], location.as_bytes()) {
        resp.add_header(h);
    }
    resp
}

fn split_path_and_query(url: &str) -> (&str, HashMap<String, String>) {
    let (path, qs) = url.split_once('?').unwrap_or((url, ""));
    let mut map = HashMap::new();
    for pair in qs.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        map.insert(percent_decode(k), percent_decode(v));
    }
    (path, map)
}

fn handle_request(mut req: Request, state: &McpState) {
    if let Some(host) = header_value(&req, "Host") {
        if !is_host_allowed(&host, &state.allowed_hosts) {
            let _ = req.respond(
                Response::from_string(format!("Invalid Host header: {host}"))
                    .with_status_code(StatusCode(421)),
            );
            return;
        }
    }

    let method = req.method().clone();
    let url = req.url().to_string();
    let (path, query) = split_path_and_query(&url);

    match (method, path) {
        (Method::Get, "/health") => {
            let resp = json_response(
                200,
                &json!({
                    "status": "ok",
                    "auth": state.enable_auth,
                    "sessions": state.enable_sessions,
                    "allow_write": state.allow_write,
                }),
            );
            let _ = req.respond(resp);
        }
        (Method::Get, "/.well-known/oauth-authorization-server") => {
            let guard = state.provider.lock().unwrap();
            if let Some(ref p) = *guard {
                let _ = req.respond(json_response(200, &p.authorization_server_metadata()));
            } else {
                let _ = req.respond(Response::from_string("Not Found").with_status_code(404));
            }
        }
        (Method::Get, "/.well-known/oauth-protected-resource")
        | (Method::Get, "/.well-known/oauth-protected-resource/mcp") => {
            let guard = state.provider.lock().unwrap();
            if let Some(ref p) = *guard {
                let _ = req.respond(json_response(200, &p.protected_resource_metadata()));
            } else {
                let _ = req.respond(Response::from_string("Not Found").with_status_code(404));
            }
        }
        (Method::Post, "/register") => {
            let body_str = read_body_string(&mut req);
            let Ok(body_val) = serde_json::from_str::<Value>(&body_str) else {
                let _ = req.respond(json_response(400, &json!({"error": "invalid_client_metadata"})));
                return;
            };
            let mut guard = state.provider.lock().unwrap();
            let Some(ref mut p) = *guard else {
                let _ = req.respond(Response::from_string("Not Found").with_status_code(404));
                return;
            };
            match p.register_client(&body_val) {
                Ok(out) => {
                    let _ = req.respond(json_response(201, &out));
                }
                Err((code, msg)) => {
                    let _ = req.respond(json_response(
                        code,
                        &json!({"error": "invalid_client_metadata", "error_description": msg}),
                    ));
                }
            }
        }
        (Method::Get, "/authorize") => {
            let mut guard = state.provider.lock().unwrap();
            let Some(ref mut p) = *guard else {
                let _ = req.respond(Response::from_string("Not Found").with_status_code(404));
                return;
            };
            match p.handle_authorize(&query) {
                Ok(loc) => {
                    let _ = req.respond(redirect_response(&loc));
                }
                Err((code, msg)) => {
                    let _ = req.respond(json_response(
                        code,
                        &json!({"error": "invalid_request", "error_description": msg}),
                    ));
                }
            }
        }
        (Method::Get, "/login") => {
            let req_id = query.get("req").map(String::as_str).unwrap_or("");
            let mut guard = state.provider.lock().unwrap();
            let Some(ref mut p) = *guard else {
                let _ = req.respond(Response::from_string("Not Found").with_status_code(404));
                return;
            };
            let (status, html) = p.handle_login_get(req_id);
            let _ = req.respond(html_response(status, html));
        }
        (Method::Post, "/login") => {
            let body_str = read_body_string(&mut req);
            let form = parse_form_urlencoded(&body_str);
            let mut guard = state.provider.lock().unwrap();
            let Some(ref mut p) = *guard else {
                let _ = req.respond(Response::from_string("Not Found").with_status_code(404));
                return;
            };
            match p.handle_login_post(&form) {
                Ok(loc) => {
                    let _ = req.respond(redirect_response(&loc));
                }
                Err((status, html)) => {
                    let _ = req.respond(html_response(status, html));
                }
            }
        }
        (Method::Post, "/token") => {
            let body_str = read_body_string(&mut req);
            let form = parse_form_urlencoded(&body_str);
            let mut guard = state.provider.lock().unwrap();
            let Some(ref mut p) = *guard else {
                let _ = req.respond(Response::from_string("Not Found").with_status_code(404));
                return;
            };
            match p.handle_token(&form) {
                Ok(tok) => {
                    let _ = req.respond(json_response(200, &tok));
                }
                Err((status, err)) => {
                    let _ = req.respond(json_response(status, &err));
                }
            }
        }
        (Method::Post, "/revoke") => {
            let body_str = read_body_string(&mut req);
            let form = parse_form_urlencoded(&body_str);
            let token = form.get("token").map(String::as_str).unwrap_or("");
            let mut guard = state.provider.lock().unwrap();
            if let Some(ref mut p) = *guard {
                p.handle_revoke(token);
            }
            let _ = req.respond(json_response(200, &json!({})));
        }
        (ref m, "/mcp") if matches!(m, Method::Head | Method::Post | Method::Delete | Method::Get) => {
            if state.enable_auth {
                let authorized = header_value(&req, "Authorization")
                    .and_then(|v| v.strip_prefix("Bearer ").map(str::to_string))
                    .is_some_and(|tok| {
                        let mut guard = state.provider.lock().unwrap();
                        guard.as_mut().is_some_and(|p| p.validate_bearer(&tok))
                    });
                if !authorized {
                    let mut resp = json_response(
                        401,
                        &json!({"error": "unauthorized", "error_description": "Authentication required"}),
                    );
                    let www = format!(
                        "Bearer resource_metadata=\"{}/.well-known/oauth-protected-resource/mcp\"",
                        state.base_url
                    );
                    if let Ok(h) = Header::from_bytes(&b"WWW-Authenticate"[..], www.as_bytes()) {
                        resp.add_header(h);
                    }
                    let _ = req.respond(resp);
                    return;
                }
            }

            match m {
                Method::Head | Method::Delete => {
                    let _ = req.respond(Response::from_data(Vec::new()).with_status_code(200));
                }
                Method::Get => {
                    let _ = req.respond(
                        Response::from_string("Method Not Allowed").with_status_code(405),
                    );
                }
                Method::Post => {
                    let body_str = read_body_string(&mut req);
                    let Ok(msg) = serde_json::from_str::<Value>(&body_str) else {
                        let _ = req.respond(json_response(
                            400,
                            &json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": "Parse error"}}),
                        ));
                        return;
                    };
                    if let Some(arr) = msg.as_array() {
                        let mut replies = Vec::new();
                        for item in arr {
                            if let Some(r) = handle_jsonrpc(item, state) {
                                replies.push(r);
                            }
                        }
                        if replies.is_empty() {
                            let _ = req.respond(
                                Response::from_data(Vec::new()).with_status_code(202),
                            );
                        } else {
                            let _ = req.respond(json_response(200, &Value::Array(replies)));
                        }
                    } else if let Some(reply) = handle_jsonrpc(&msg, state) {
                        let _ = req.respond(json_response(200, &reply));
                    } else {
                        let _ =
                            req.respond(Response::from_data(Vec::new()).with_status_code(202));
                    }
                }
                _ => {}
            }
        }
        _ => {
            let _ = req.respond(Response::from_string("Not Found").with_status_code(404));
        }
    }
}

fn handle_jsonrpc(msg: &Value, state: &McpState) -> Option<Value> {
    let id = msg.get("id").cloned();
    let method = msg.get("method").and_then(|v| v.as_str()).unwrap_or("");
    let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));

    if id.is_none() || method.starts_with("notifications/") {
        return None;
    }
    let id_val = id.unwrap();

    match method {
        "initialize" => {
            let req_ver = params
                .get("protocolVersion")
                .and_then(|v| v.as_str())
                .unwrap_or("2025-03-26");
            let server_title = if state.allow_write {
                "Crossweave Workspace MCP"
            } else {
                "Crossweave Read-Only MCP"
            };
            let instructions = if state.allow_write {
                "Workspace and crossweave session history server. Use list_dir/search_text/read_file and git_status/git_diff to inspect files, edit_file and git_commit/git_push for controlled in-place edits and commits inside the root directory, and list_sessions/read_session for past agent conversations."
            } else {
                "Read-only workspace and crossweave session history server. Use list_dir/search_text/read_file and git_status/git_diff for files, and list_sessions/read_session for past agent conversations."
            };
            Some(json!({
                "jsonrpc": "2.0",
                "id": id_val,
                "result": {
                    "protocolVersion": req_ver,
                    "capabilities": {
                        "tools": { "listChanged": false }
                    },
                    "serverInfo": {
                        "name": "crossweave-mcp",
                        "title": server_title,
                        "version": VERSION
                    },
                    "instructions": instructions
                }
            }))
        }
        "ping" => Some(json!({"jsonrpc": "2.0", "id": id_val, "result": {}})),
        "tools/list" => Some(json!({
            "jsonrpc": "2.0",
            "id": id_val,
            "result": {
                "tools": build_tool_list(state)
            }
        })),
        "tools/call" => {
            let name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
            let res = call_tool(name, &args, state);
            let (text, is_error) = match res {
                Ok(out) => (out, false),
                Err(err) => (err, true),
            };
            Some(json!({
                "jsonrpc": "2.0",
                "id": id_val,
                "result": {
                    "content": [{"type": "text", "text": text}],
                    "isError": is_error
                }
            }))
        }
        _ => Some(json!({
            "jsonrpc": "2.0",
            "id": id_val,
            "error": {
                "code": -32601,
                "message": format!("Method not found: {method}")
            }
        })),
    }
}

fn read_only_annotations() -> Value {
    json!({
        "readOnlyHint": true,
        "destructiveHint": false,
        "idempotentHint": true,
        "openWorldHint": false
    })
}

fn write_annotations() -> Value {
    json!({
        "readOnlyHint": false,
        "destructiveHint": true,
        "idempotentHint": false,
        "openWorldHint": false
    })
}

fn build_tool_list(state: &McpState) -> Vec<Value> {
    let mut tools = vec![
        json!({
            "name": "list_dir",
            "description": "List files and subdirectories inside the allowed root.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "default": "." },
                    "max_depth": { "type": "integer", "default": 2 }
                }
            },
            "annotations": read_only_annotations()
        }),
        json!({
            "name": "read_file",
            "description": "Read a UTF-8 text file by 1-based line range.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "start_line": { "type": "integer", "default": 1 },
                    "end_line": { "type": "integer", "default": 200 }
                },
                "required": ["path"]
            },
            "annotations": read_only_annotations()
        }),
        json!({
            "name": "search_text",
            "description": "Search for a regex pattern across text files.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "pattern": { "type": "string" },
                    "path": { "type": "string", "default": "." },
                    "max_results": { "type": "integer", "default": 50 }
                },
                "required": ["pattern"]
            },
            "annotations": read_only_annotations()
        }),
        json!({
            "name": "git_status",
            "description": "Show branch and working tree status (git status --short --branch) for a Git repository inside the allowed root.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "repo_path": { "type": "string", "default": "." }
                }
            },
            "annotations": read_only_annotations()
        }),
        json!({
            "name": "git_diff",
            "description": "Show working tree or staged Git diff for a repository or file inside the allowed root.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "repo_path": { "type": "string", "default": "." },
                    "path": { "type": ["string", "null"], "default": null },
                    "staged": { "type": "boolean", "default": false }
                }
            },
            "annotations": read_only_annotations()
        }),
    ];

    if state.enable_sessions {
        tools.push(json!({
            "name": "list_sessions",
            "description": "List or filter local AI coding-agent sessions (claude, codex, kimi, kiro, agy, etc.).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "tool": { "type": ["string", "null"], "default": null },
                    "query": { "type": ["string", "null"], "default": null },
                    "limit": { "type": "integer", "default": 30 },
                    "show_all": { "type": "boolean", "default": false }
                }
            },
            "annotations": read_only_annotations()
        }));
        tools.push(json!({
            "name": "read_session",
            "description": "Read a local session transcript by tool name and session ID (or unique prefix).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "tool": { "type": "string" },
                    "session_id": { "type": "string" },
                    "start_line": { "type": "integer", "default": 1 },
                    "end_line": { "type": "integer", "default": 200 }
                },
                "required": ["tool", "session_id"]
            },
            "annotations": read_only_annotations()
        }));
    }

    if state.allow_write {
        tools.push(json!({
            "name": "edit_file",
            "description": "Replace an exact unique text block in a UTF-8 file inside the allowed root.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "old_text": { "type": "string" },
                    "new_text": { "type": "string" }
                },
                "required": ["path", "old_text", "new_text"]
            },
            "annotations": write_annotations()
        }));
        tools.push(json!({
            "name": "git_commit",
            "description": "Stage explicit file paths and create a Git commit inside a repository within the allowed root.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "repo_path": { "type": "string", "default": "." },
                    "paths": {
                        "type": "array",
                        "items": { "type": "string" },
                        "minItems": 1
                    },
                    "message": { "type": "string" }
                },
                "required": ["paths", "message"]
            },
            "annotations": write_annotations()
        }));
        tools.push(json!({
            "name": "git_push",
            "description": "Push local commits (non-force) to a remote branch for a Git repository inside the allowed root.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "repo_path": { "type": "string", "default": "." },
                    "remote": { "type": ["string", "null"], "default": null },
                    "branch": { "type": ["string", "null"], "default": null }
                }
            },
            "annotations": write_annotations()
        }));
    }

    tools
}

fn call_tool(name: &str, args: &Value, state: &McpState) -> Result<String, String> {
    match name {
        "list_dir" => {
            let path = args.get("path").and_then(|v| v.as_str()).unwrap_or(".");
            let max_depth = args.get("max_depth").and_then(|v| v.as_i64()).unwrap_or(2);
            mcp_tools::list_dir(&state.root_real, path, max_depth)
        }
        "read_file" => {
            let path = args
                .get("path")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "Missing required parameter: path".to_string())?;
            let start_line = args.get("start_line").and_then(|v| v.as_i64()).unwrap_or(1);
            let end_line = args.get("end_line").and_then(|v| v.as_i64()).unwrap_or(200);
            mcp_tools::read_file(&state.root_real, path, start_line, end_line)
        }
        "search_text" => {
            let pattern = args
                .get("pattern")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "Missing required parameter: pattern".to_string())?;
            let path = args.get("path").and_then(|v| v.as_str()).unwrap_or(".");
            let max_results = args
                .get("max_results")
                .and_then(|v| v.as_i64())
                .unwrap_or(50);
            mcp_tools::search_text(&state.root_real, pattern, path, max_results)
        }
        "git_status" => {
            let repo_path = args
                .get("repo_path")
                .and_then(|v| v.as_str())
                .unwrap_or(".");
            mcp_tools::git_status(&state.root_real, repo_path)
        }
        "git_diff" => {
            let repo_path = args
                .get("repo_path")
                .and_then(|v| v.as_str())
                .unwrap_or(".");
            let path = args.get("path").and_then(|v| v.as_str());
            let staged = args
                .get("staged")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            mcp_tools::git_diff(&state.root_real, repo_path, path, staged)
        }
        "list_sessions" if state.enable_sessions => {
            let tool = args.get("tool").and_then(|v| v.as_str());
            let query = args.get("query").and_then(|v| v.as_str());
            let limit = args.get("limit").and_then(|v| v.as_i64()).unwrap_or(30);
            let show_all = args
                .get("show_all")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            mcp_tools::list_sessions(&state.paths, tool, query, limit, show_all)
        }
        "read_session" if state.enable_sessions => {
            let tool = args
                .get("tool")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "Missing required parameter: tool".to_string())?;
            let session_id = args
                .get("session_id")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "Missing required parameter: session_id".to_string())?;
            let start_line = args.get("start_line").and_then(|v| v.as_i64()).unwrap_or(1);
            let end_line = args.get("end_line").and_then(|v| v.as_i64()).unwrap_or(200);
            mcp_tools::read_session(&state.paths, tool, session_id, start_line, end_line)
        }
        "edit_file" if state.allow_write => {
            let path = args
                .get("path")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "Missing required parameter: path".to_string())?;
            let old_text = args
                .get("old_text")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "Missing required parameter: old_text".to_string())?;
            let new_text = args
                .get("new_text")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "Missing required parameter: new_text".to_string())?;
            mcp_tools::edit_file(&state.root_real, path, old_text, new_text)
        }
        "git_commit" if state.allow_write => {
            let repo_path = args
                .get("repo_path")
                .and_then(|v| v.as_str())
                .unwrap_or(".");
            let message = args
                .get("message")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "Missing required parameter: message".to_string())?;
            let paths_val = args
                .get("paths")
                .and_then(|v| v.as_array())
                .ok_or_else(|| "Missing required parameter: paths".to_string())?;
            let mut paths = Vec::with_capacity(paths_val.len());
            for item in paths_val {
                let s = item
                    .as_str()
                    .ok_or_else(|| "Each item in paths must be a string".to_string())?;
                paths.push(s.to_string());
            }
            mcp_tools::git_commit(&state.root_real, repo_path, &paths, message)
        }
        "git_push" if state.allow_write => {
            let repo_path = args
                .get("repo_path")
                .and_then(|v| v.as_str())
                .unwrap_or(".");
            let remote = args.get("remote").and_then(|v| v.as_str());
            let branch = args.get("branch").and_then(|v| v.as_str());
            mcp_tools::git_push(&state.root_real, repo_path, remote, branch)
        }
        _ => Err(format!("Unknown tool: {name}")),
    }
}

fn env_flag(name: &str) -> bool {
    env::var(name)
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
        .unwrap_or(false)
}

fn print_help() {
    println!(
        "usage: cw mcp [-h] [--root ROOT] [--host HOST] [--port PORT] [--public-url URL]
              [--password PASSWORD] [--bearer BEARER] [--no-auth] [--no-sessions] [--allow-write]

Serve read-only workspace files and crossweave session history over MCP.

options:
  -h, --help            show this help message and exit
  --root ROOT           Root directory to expose read-only (default: current directory)
  --host HOST           Bind host (default: 127.0.0.1)
  --port PORT           Bind port (default: 8788)
  --public-url URL      Public HTTPS base URL (e.g. https://xxx.ts.net:8443) for OAuth metadata
  --password PASSWORD   OAuth login password (auto-generated if omitted)
  --bearer BEARER       Optional static Bearer token for local/CLI testing
  --no-auth             Disable OAuth (ONLY for local trusted testing)
  --no-sessions         Disable crossweave session history tools (expose only --root files)
  --allow-write         Enable controlled edit_file and git_commit/git_push tools inside --root (default: disabled)

service subcommands:
  cw mcp [service] install|status|start|stop|restart|logs|uninstall"
    );
}

pub fn cmd_mcp(paths: &StorePaths, argv: &[String]) -> i32 {
    if let Some((first, rest)) = argv.split_first() {
        if first == "service" {
            return crate::mcp_service::cmd_mcp_service(paths, rest);
        }
        if crate::mcp_service::SERVICE_ACTIONS.contains(&first.as_str()) {
            return crate::mcp_service::cmd_mcp_service(paths, argv);
        }
    }

    let mut root = env::var("CW_MCP_ROOT").unwrap_or_else(|_| ".".to_string());
    let mut host = env::var("CW_MCP_HOST").unwrap_or_else(|_| "127.0.0.1".to_string());
    let mut port: u16 = env::var("CW_MCP_PORT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(8788);
    let mut public_url = env::var("CW_MCP_PUBLIC_URL").unwrap_or_default();
    let mut password = env::var("CW_MCP_PASSWORD").unwrap_or_default();
    let mut bearer = env::var("CW_MCP_BEARER").unwrap_or_default();
    let mut no_auth = env_flag("CW_MCP_NO_AUTH");
    let mut no_sessions = env_flag("CW_MCP_NO_SESSIONS");
    let mut allow_write = env_flag("CW_MCP_ALLOW_WRITE");

    let mut i = 0;
    while i < argv.len() {
        let arg = &argv[i];
        match arg.as_str() {
            "-h" | "--help" => {
                print_help();
                return 0;
            }
            "--no-auth" => no_auth = true,
            "--no-sessions" => no_sessions = true,
            "--allow-write" => allow_write = true,
            "--root" | "--host" | "--port" | "--public-url" | "--password" | "--bearer" => {
                i += 1;
                if i >= argv.len() {
                    eprintln!("cw mcp: option {arg} requires a value");
                    return 2;
                }
                let val = &argv[i];
                match arg.as_str() {
                    "--root" => root = val.clone(),
                    "--host" => host = val.clone(),
                    "--port" => match val.parse::<u16>() {
                        Ok(p) => port = p,
                        Err(_) => {
                            eprintln!("cw mcp: invalid port '{val}'");
                            return 2;
                        }
                    },
                    "--public-url" => public_url = val.clone(),
                    "--password" => password = val.clone(),
                    "--bearer" => bearer = val.clone(),
                    _ => {}
                }
            }
            _ => {
                eprintln!("cw mcp: unrecognized argument '{arg}'");
                return 2;
            }
        }
        i += 1;
    }

    let root_path = match std::fs::canonicalize(&root) {
        Ok(p) if p.is_dir() => p,
        _ => {
            eprintln!("cw mcp: root directory does not exist: {root}");
            return 1;
        }
    };

    let effective_public = if public_url.trim().is_empty() {
        format!("http://{host}:{port}")
    } else {
        public_url.trim().to_string()
    };

    let mut generated_pw = false;
    let effective_pw = if !no_auth && password.trim().is_empty() {
        generated_pw = true;
        token_urlsafe(12)
    } else {
        password.trim().to_string()
    };

    let cfg = McpConfig {
        root_dir: root_path.clone(),
        host: host.clone(),
        port,
        public_url: effective_public.clone(),
        password: if no_auth { None } else { Some(effective_pw.clone()) },
        static_bearer: Some(bearer.trim().to_string()).filter(|s| !s.is_empty()),
        enable_auth: !no_auth,
        enable_sessions: !no_sessions,
        allow_write,
        state_path: Some(default_oauth_state_path()),
    };

    let state = match build_state(paths.clone(), &cfg) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };

    let bind_addr = format!("{host}:{port}");
    let server = match Server::http(&bind_addr) {
        Ok(s) => Arc::new(s),
        Err(e) => {
            eprintln!("cw mcp: failed to bind {bind_addr}: {e}");
            if e.to_string().to_ascii_lowercase().contains("in use") {
                eprintln!(
                    "  hint: a cw mcp service may already be running; check 'cw mcp status' or pass --port <PORT>"
                );
            }
            return 1;
        }
    };

    println!("Crossweave MCP starting on http://{host}:{port}/mcp");
    println!(
        "Root directory ({}): {}",
        if allow_write { "read-write" } else { "read-only" },
        root_path.display()
    );
    println!(
        "Session history tools: {}",
        if no_sessions { "disabled" } else { "enabled" }
    );
    println!(
        "Write tools (edit_file, git_commit, git_push): {}",
        if allow_write { "ENABLED" } else { "disabled" }
    );
    println!("Public issuer URL: {effective_public}");
    if no_auth {
        println!("WARNING: OAuth is DISABLED (--no-auth)");
    } else if generated_pw {
        println!("Generated OAuth login password: {effective_pw}");
    } else {
        println!("OAuth login password: (configured via --password / CW_MCP_PASSWORD)");
    }

    for req in server.incoming_requests() {
        let st = Arc::clone(&state);
        thread::spawn(move || handle_request(req, &st));
    }
    let _ = Path::new(".");
    0
}
