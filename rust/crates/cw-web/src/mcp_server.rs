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
use crate::mcp_jobs::{self, JobManager, DEFAULT_TAIL_LINES, DEFAULT_WAIT_SECS};
use crate::mcp_tools;
use cw_core::common::{StorePaths, TOOLS};
use cw_core::VERSION;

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
    pub allow_exec: bool,
    pub exec_allow: Vec<String>,
    pub allow_agent: bool,
    pub agent_allow: Vec<String>,
    pub state_path: Option<PathBuf>,
    /// Expose the read-only mail tools, which read the whole local mail index.
    pub enable_mail: bool,
}

pub struct McpState {
    pub root_real: PathBuf,
    pub paths: StorePaths,
    pub base_url: String,
    pub allowed_hosts: Vec<String>,
    pub enable_auth: bool,
    pub enable_sessions: bool,
    pub allow_write: bool,
    pub allow_exec: bool,
    pub allow_agent: bool,
    pub enable_mail: bool,
    pub jobs: JobManager,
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
        let access_label = if cfg.allow_write || cfg.allow_exec || cfg.allow_agent {
            "workspace (read-write / dev) access"
        } else {
            "read-only access"
        };
        Some(
            PasswordOAuthProvider::new(
                &base_url,
                pw,
                cfg.static_bearer.clone(),
                cfg.state_path.clone(),
            )
            .with_access_label(access_label),
        )
    } else {
        None
    };

    let eff_exec_allow = if cfg.allow_exec {
        let list = if cfg.exec_allow.is_empty() {
            mcp_jobs::default_exec_allow()
        } else {
            cfg.exec_allow.clone()
        };
        for prog in &list {
            mcp_jobs::validate_program_name(prog, &list)?;
        }
        list
    } else {
        Vec::new()
    };

    let eff_agent_allow = if cfg.allow_agent {
        let list: Vec<String> = if cfg.agent_allow.is_empty() {
            mcp_jobs::default_agent_allow()
        } else {
            cfg.agent_allow
                .iter()
                .map(|t| t.trim().to_ascii_lowercase())
                .filter(|t| !t.is_empty())
                .collect()
        };
        for tool in &list {
            if !TOOLS.contains(&tool.as_str()) {
                return Err(format!(
                    "cw mcp: unknown agent tool '{tool}' in --agent-allow (expected one of {})",
                    TOOLS.join(", ")
                ));
            }
        }
        list
    } else {
        Vec::new()
    };

    let jobs = JobManager::new(root_real.clone(), eff_exec_allow, eff_agent_allow);

    Ok(Arc::new(McpState {
        root_real,
        paths,
        allowed_hosts: build_allowed_hosts(&base_url),
        base_url,
        enable_auth: cfg.enable_auth,
        enable_sessions: cfg.enable_sessions,
        allow_write: cfg.allow_write,
        allow_exec: cfg.allow_exec,
        allow_agent: cfg.allow_agent,
        enable_mail: cfg.enable_mail,
        jobs,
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
                    "allow_exec": state.allow_exec,
                    "allow_agent": state.allow_agent,
                    "exec_allow": state.jobs.exec_allow(),
                    "agent_allow": state.jobs.agent_allow(),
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
            let has_mutating = state.allow_write || state.allow_exec || state.allow_agent;
            let server_title = if has_mutating {
                "Crossweave Workspace MCP"
            } else {
                "Crossweave Read-Only MCP"
            };
            let mut caps = vec!["Use list_dir/search_text/read_file and git_status/git_diff to inspect files".to_string()];
            if state.allow_write {
                caps.push("write_file/edit_file and git_commit/git_push for controlled writes and commits inside the root directory".to_string());
            }
            if state.allow_exec {
                caps.push("exec_start with job_poll/job_cancel/job_list to run allowlisted commands inside the root directory".to_string());
            }
            if state.allow_agent {
                caps.push("agent_run with job_poll/job_cancel/job_list to dispatch local coding agents inside the root directory".to_string());
            }
            if state.enable_sessions {
                caps.push("list_sessions/read_session for past agent conversations".to_string());
            }
            let prefix = if has_mutating {
                "Workspace and crossweave session history server."
            } else {
                "Read-only workspace and crossweave session history server."
            };
            let instructions = format!("{prefix} {}.", caps.join("; "));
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
            "name": "write_file",
            "description": "Create or overwrite a UTF-8 text file atomically inside the allowed root (max 512 KiB; blocks .git and sensitive credential files).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "content": { "type": "string" },
                    "create_dirs": { "type": "boolean", "default": false }
                },
                "required": ["path", "content"]
            },
            "annotations": write_annotations()
        }));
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

    if state.allow_exec {
        let allow_desc = state.jobs.exec_allow().join(", ");
        tools.push(json!({
            "name": "exec_start",
            "description": format!("Run an allowlisted command directly (no shell) inside the allowed root, waiting up to wait_secs (default 5, max 12) before returning a running job_id for job_poll. Allowed programs: {allow_desc}."),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "program": { "type": "string" },
                    "args": {
                        "type": "array",
                        "items": { "type": "string" },
                        "default": []
                    },
                    "cwd": { "type": "string", "default": "." },
                    "wait_secs": { "type": "integer", "default": DEFAULT_WAIT_SECS, "minimum": 0, "maximum": 12 }
                },
                "required": ["program"]
            },
            "annotations": write_annotations()
        }));
    }

    if state.allow_agent {
        let allow_desc = state.jobs.agent_allow().join(", ");
        tools.push(json!({
            "name": "agent_run",
            "description": format!("Dispatch a non-interactive local coding agent (-p) inside the allowed root, waiting up to wait_secs (default 5, max 12) before returning a running job_id for job_poll. Allowed tools: {allow_desc}."),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "tool": { "type": "string" },
                    "prompt": { "type": "string" },
                    "cwd": { "type": "string", "default": "." },
                    "model": { "type": ["string", "null"], "default": null },
                    "yolo": { "type": "boolean", "default": false },
                    "wait_secs": { "type": "integer", "default": DEFAULT_WAIT_SECS, "minimum": 0, "maximum": 12 }
                },
                "required": ["tool", "prompt"]
            },
            "annotations": write_annotations()
        }));
    }

    if state.allow_exec || state.allow_agent {
        tools.push(json!({
            "name": "job_poll",
            "description": "Poll a background exec_start or agent_run job, waiting up to wait_secs (default 5, max 12) for completion and returning status plus stdout/stderr tails.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "job_id": { "type": "string" },
                    "tail_lines": { "type": "integer", "default": DEFAULT_TAIL_LINES, "minimum": 1, "maximum": 2000 },
                    "wait_secs": { "type": "integer", "default": DEFAULT_WAIT_SECS, "minimum": 0, "maximum": 12 }
                },
                "required": ["job_id"]
            },
            "annotations": read_only_annotations()
        }));
        tools.push(json!({
            "name": "job_cancel",
            "description": "Terminate a running background exec_start or agent_run job.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "job_id": { "type": "string" }
                },
                "required": ["job_id"]
            },
            "annotations": write_annotations()
        }));
        tools.push(json!({
            "name": "job_list",
            "description": "List active and recently completed exec_start / agent_run jobs.",
            "inputSchema": {
                "type": "object",
                "properties": {}
            },
            "annotations": read_only_annotations()
        }));
    }

    #[cfg(feature = "mail")]
    if state.enable_mail {
        tools.extend(cw_mail::mail_mcp::tools());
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
        "write_file" if state.allow_write => {
            let path = args
                .get("path")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "Missing required parameter: path".to_string())?;
            let content = args
                .get("content")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "Missing required parameter: content".to_string())?;
            let create_dirs = args
                .get("create_dirs")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            mcp_tools::write_file(&state.root_real, path, content, create_dirs)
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
        "exec_start" if state.allow_exec => {
            let program = args
                .get("program")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "Missing required parameter: program".to_string())?;
            let mut cmd_args = Vec::new();
            if let Some(arr) = args.get("args") {
                let items = arr
                    .as_array()
                    .ok_or_else(|| "Parameter 'args' must be an array of strings".to_string())?;
                for item in items {
                    let s = item
                        .as_str()
                        .ok_or_else(|| "Each item in 'args' must be a string".to_string())?;
                    cmd_args.push(s.to_string());
                }
            }
            let cwd = args.get("cwd").and_then(|v| v.as_str()).unwrap_or(".");
            let wait_secs = args
                .get("wait_secs")
                .and_then(|v| v.as_i64())
                .unwrap_or(DEFAULT_WAIT_SECS);
            state.jobs.exec_start(program, &cmd_args, cwd, wait_secs)
        }
        "agent_run" if state.allow_agent => {
            let tool = args
                .get("tool")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "Missing required parameter: tool".to_string())?;
            let prompt = args
                .get("prompt")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "Missing required parameter: prompt".to_string())?;
            let cwd = args.get("cwd").and_then(|v| v.as_str()).unwrap_or(".");
            let model = args.get("model").and_then(|v| v.as_str());
            let yolo = args.get("yolo").and_then(|v| v.as_bool()).unwrap_or(false);
            let wait_secs = args
                .get("wait_secs")
                .and_then(|v| v.as_i64())
                .unwrap_or(DEFAULT_WAIT_SECS);
            state
                .jobs
                .agent_run(tool, prompt, cwd, model, yolo, wait_secs)
        }
        "job_poll" if state.allow_exec || state.allow_agent => {
            let job_id = args
                .get("job_id")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "Missing required parameter: job_id".to_string())?;
            let tail_lines = args
                .get("tail_lines")
                .and_then(|v| v.as_i64())
                .unwrap_or(DEFAULT_TAIL_LINES);
            let wait_secs = args
                .get("wait_secs")
                .and_then(|v| v.as_i64())
                .unwrap_or(DEFAULT_WAIT_SECS);
            state.jobs.job_poll(job_id, tail_lines, wait_secs)
        }
        "job_cancel" if state.allow_exec || state.allow_agent => {
            let job_id = args
                .get("job_id")
                .and_then(|v| v.as_str())
                .ok_or_else(|| "Missing required parameter: job_id".to_string())?;
            state.jobs.job_cancel(job_id)
        }
        "job_list" if state.allow_exec || state.allow_agent => state.jobs.job_list(),
        #[cfg(feature = "mail")]
        _ if state.enable_mail && name.starts_with("mail_") => {
            cw_mail::mail_mcp::call(name, args).unwrap_or_else(|| Err(format!("Unknown tool: {name}")))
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
              [--password PASSWORD] [--bearer BEARER] [--no-auth] [--no-sessions]
              [--mail] [--allow-write] [--allow-exec] [--exec-allow CSV]
              [--allow-agent] [--agent-allow CSV]

Serve read-only workspace files and crossweave session history over MCP.

options:
  -h, --help            show this help message and exit
  --root ROOT           Root directory to expose (default: current directory)
  --host HOST           Bind host (default: 127.0.0.1)
  --port PORT           Bind port (default: 8788)
  --public-url URL      Public HTTPS base URL (e.g. https://xxx.ts.net:8443) for OAuth metadata
  --password PASSWORD   OAuth login password (auto-generated if omitted)
  --bearer BEARER       Optional static Bearer token for local/CLI testing
  --no-auth             Disable OAuth (ONLY for local trusted testing)
  --no-sessions         Disable crossweave session history tools (expose only --root files)
  --mail                Expose the entire local mail index outside --root
  --allow-write         Enable controlled write_file, edit_file, git_commit, git_push tools inside --root (default: disabled)
  --allow-exec          Enable allowlisted exec_start and job_* tools inside --root (default: disabled)
  --exec-allow CSV      Comma-separated allowed programs for exec_start (default: cargo,pytest,ruff,git,uv,npm)
  --allow-agent         Enable local coding agent dispatch (agent_run and job_*) inside --root (default: disabled)
  --agent-allow CSV     Comma-separated allowed agent tools for agent_run (default: all cw tools)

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
    #[cfg_attr(not(feature = "mail"), allow(unused_mut))]
    let mut enable_mail = false;
    let mut allow_write = env_flag("CW_MCP_ALLOW_WRITE");
    let mut allow_exec = env_flag("CW_MCP_ALLOW_EXEC");
    let mut exec_allow_raw = env::var("CW_MCP_EXEC_ALLOW").unwrap_or_default();
    let mut allow_agent = env_flag("CW_MCP_ALLOW_AGENT");
    let mut agent_allow_raw = env::var("CW_MCP_AGENT_ALLOW").unwrap_or_default();

    let mut i = 0;
    while i < argv.len() {
        let arg = &argv[i];
        let (flag, inline_val) = match arg.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f, Some(v)),
            _ => (arg.as_str(), None),
        };
        match flag {
            "-h" | "--help" => {
                print_help();
                return 0;
            }
            "--no-auth" => no_auth = true,
            "--no-sessions" => no_sessions = true,
            "--mail" => {
                #[cfg(feature = "mail")]
                {
                    enable_mail = true;
                }
                #[cfg(not(feature = "mail"))]
                {
                    eprintln!("cw mcp: --mail requires the mail feature");
                    return 2;
                }
            }
            "--allow-write" => allow_write = true,
            "--allow-exec" => allow_exec = true,
            "--allow-agent" => allow_agent = true,
            "--root"
            | "--host"
            | "--port"
            | "--public-url"
            | "--password"
            | "--bearer"
            | "--exec-allow"
            | "--agent-allow" => {
                let val = if let Some(v) = inline_val {
                    v.to_string()
                } else {
                    i += 1;
                    if i >= argv.len() {
                        eprintln!("cw mcp: option {flag} requires a value");
                        return 2;
                    }
                    argv[i].clone()
                };
                match flag {
                    "--root" => root = val,
                    "--host" => host = val,
                    "--port" => match val.parse::<u16>() {
                        Ok(p) => port = p,
                        Err(_) => {
                            eprintln!("cw mcp: invalid port '{val}'");
                            return 2;
                        }
                    },
                    "--public-url" => public_url = val,
                    "--password" => password = val,
                    "--bearer" => bearer = val,
                    "--exec-allow" => exec_allow_raw = val,
                    "--agent-allow" => agent_allow_raw = val,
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
        allow_exec,
        exec_allow: mcp_jobs::parse_csv_list(&exec_allow_raw),
        allow_agent,
        agent_allow: mcp_jobs::parse_csv_list(&agent_allow_raw),
        state_path: Some(default_oauth_state_path()),
        enable_mail,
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
        "Write tools (write_file, edit_file, git_commit, git_push): {}",
        if allow_write { "ENABLED" } else { "disabled" }
    );
    println!(
        "Exec tools (exec_start, job_*): {}",
        if allow_exec {
            format!("ENABLED (allow: {})", state.jobs.exec_allow().join(", "))
        } else {
            "disabled".to_string()
        }
    );
    println!(
        "Agent tools (agent_run, job_*): {}",
        if allow_agent {
            format!("ENABLED (allow: {})", state.jobs.agent_allow().join(", "))
        } else {
            "disabled".to_string()
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn state(allow_write: bool) -> Arc<McpState> {
        let root = std::env::temp_dir().join(format!("cw_mcp_title_{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let cfg = McpConfig {
            root_dir: root.clone(),
            host: "127.0.0.1".to_string(),
            port: 0,
            public_url: String::new(),
            password: None,
            static_bearer: None,
            enable_auth: false,
            enable_sessions: false,
            allow_write,
            allow_exec: false,
            exec_allow: Vec::new(),
            allow_agent: false,
            agent_allow: Vec::new(),
            state_path: None,
            enable_mail: false,
        };
        build_state(StorePaths::for_home(&root), &cfg).unwrap()
    }

    fn call(state: &McpState, method: &str) -> Value {
        let msg = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": {}});
        handle_jsonrpc(&msg, state).unwrap()["result"].clone()
    }

    #[test]
    fn read_only_server_title_tools_and_annotations() {
        // Python: test_mcp_tool_annotations_and_server_title.
        for allow_write in [false, true] {
            let st = state(allow_write);
            let title = &call(&st, "initialize")["serverInfo"]["title"];
            let want = if allow_write {
                "Crossweave Workspace MCP"
            } else {
                "Crossweave Read-Only MCP"
            };
            assert_eq!(title, want);
            let tools = call(&st, "tools/list")["tools"].as_array().unwrap().clone();
            let edit = tools.iter().find(|t| t["name"] == "edit_file");
            assert_eq!(edit.is_some(), allow_write);
            for tool in &tools {
                let name = tool["name"].as_str().unwrap();
                let writes = matches!(name, "edit_file" | "write_file" | "git_commit" | "git_push");
                let want = if writes {
                    write_annotations()
                } else {
                    read_only_annotations()
                };
                assert_eq!(tool["annotations"], want, "{name}");
            }
        }
    }
}
