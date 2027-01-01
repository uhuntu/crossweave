use std::collections::{HashMap, HashSet, VecDeque};
#[cfg(feature = "vault")]
use std::env;
use std::io::{self, Read};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};

use serde_json::{json, Value};
use tiny_http::{Header, Method, Request, Response, Server, StatusCode};

use crate::chat;
use cw_core::common::StorePaths;
use crate::mcp_auth::{constant_time_eq, html_escape, token_urlsafe};

use super::{
    available_tools, conversation, delete_session, export_to_wiki, launch_agent_terminal,
    list_sessions, list_wiki_pages, propose_session_title, read_wiki_page, recent_directories,
    rename_session, rescan_wiki, stop_child, strip_cli_diagnostics, wiki_graph, wiki_status,
    APP_JS, CSP_HEADER, ICON_SVG, INDEX_HTML, STYLE_CSS,
};

struct ChildSlot {
    id: u64,
    child: Arc<Mutex<Option<Child>>>,
}

pub struct WebState {
    pub paths: StorePaths,
    pub token: String,
    pub initial_home: String,
    pub port: u16,
    lock: Mutex<WebRuntime>,
}

struct WebRuntime {
    active: HashSet<(String, String)>,
    processes: Vec<ChildSlot>,
    next_proc_id: u64,
    closing: bool,
}

impl WebState {
    pub fn new(paths: StorePaths, initial_home: String, port: u16) -> Self {
        Self {
            paths,
            token: token_urlsafe(32),
            initial_home,
            port,
            lock: Mutex::new(WebRuntime {
                active: HashSet::new(),
                processes: Vec::new(),
                next_proc_id: 1,
                closing: false,
            }),
        }
    }

    pub fn close_all_children(&self) {
        let slots: Vec<Arc<Mutex<Option<Child>>>> = {
            let mut rt = self.lock.lock().unwrap_or_else(|e| e.into_inner());
            rt.closing = true;
            rt.processes.drain(..).map(|s| s.child).collect()
        };
        for slot in slots {
            if let Ok(mut guard) = slot.lock() {
                if let Some(ref mut child) = *guard {
                    stop_child(child);
                }
            }
        }
    }
}

pub struct WebServerHandle {
    pub port: u16,
    pub state: Arc<WebState>,
    stop: Arc<AtomicBool>,
    server: Arc<Server>,
    pub(super) join: Option<JoinHandle<()>>,
}

impl WebServerHandle {
    pub fn shutdown(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.state.close_all_children();
        self.server.unblock();
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

impl Drop for WebServerHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

pub fn start_web_server(
    paths: StorePaths,
    port: u16,
    initial_home: String,
) -> Result<WebServerHandle, String> {
    let addr = format!("127.0.0.1:{port}");
    let server = Server::http(&addr).map_err(|e| format!("{e}"))?;
    let actual_port = server
        .server_addr()
        .to_ip()
        .map(|sa| sa.port())
        .unwrap_or(port);
    let server = Arc::new(server);
    let state = Arc::new(WebState::new(paths, initial_home, actual_port));
    let stop = Arc::new(AtomicBool::new(false));

    let srv_clone = Arc::clone(&server);
    let st_clone = Arc::clone(&state);
    let stop_clone = Arc::clone(&stop);

    let join = thread::spawn(move || {
        while !stop_clone.load(Ordering::SeqCst) {
            match srv_clone.recv() {
                Ok(req) => {
                    let st = Arc::clone(&st_clone);
                    thread::spawn(move || handle_request(req, &st));
                }
                Err(_) => break,
            }
        }
    });

    Ok(WebServerHandle {
        port: actual_port,
        state,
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

fn base_headers(content_type: &str) -> Vec<Header> {
    vec![
        Header::from_bytes("Content-Type", content_type).unwrap(),
        Header::from_bytes("Cache-Control", "no-store").unwrap(),
        Header::from_bytes("X-Content-Type-Options", "nosniff").unwrap(),
        Header::from_bytes("Content-Security-Policy", CSP_HEADER).unwrap(),
    ]
}

fn send_bytes(req: Request, status: u16, content_type: &str, body: Vec<u8>) {
    let mut resp = Response::from_data(body).with_status_code(StatusCode(status));
    for h in base_headers(content_type) {
        resp.add_header(h);
    }
    let _ = req.respond(resp);
}

fn send_json(req: Request, status: u16, value: &Value) {
    let body = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
    send_bytes(req, status, "application/json; charset=utf-8", body);
}

fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                    out.push((hi << 4) | lo);
                    i += 3;
                } else {
                    out.push(bytes[i]);
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn parse_query(query: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        map.insert(percent_decode(k), percent_decode(v));
    }
    map
}

fn valid_host(req: &Request, port: u16) -> bool {
    let Some(host) = header_value(req, "Host") else {
        return false;
    };
    host == format!("127.0.0.1:{port}") || host == format!("localhost:{port}")
}

fn read_json_body(req: &mut Request, max_size: usize) -> Result<Value, String> {
    let len = req.body_length().unwrap_or(0);
    if len == 0 || len > max_size {
        return Err("请求体长度不合法".to_string());
    }
    let mut buf = Vec::with_capacity(len.min(max_size));
    let mut limited = req.as_reader().take((max_size + 1) as u64);
    limited
        .read_to_end(&mut buf)
        .map_err(|_| "读取请求体失败".to_string())?;
    if buf.is_empty() || buf.len() > max_size {
        return Err("请求体长度不合法".to_string());
    }
    let val: Value = serde_json::from_slice(&buf).map_err(|_| "请求格式不合法".to_string())?;
    if !val.is_object() {
        return Err("请求格式不合法".to_string());
    }
    Ok(val)
}

fn handle_request(req: Request, state: &Arc<WebState>) {
    if !valid_host(&req, state.port) {
        send_json(req, 403, &json!({ "error": "Invalid host" }));
        return;
    }

    let url = req.url().to_string();
    let (path, query_str) = url.split_once('?').unwrap_or((&url, ""));

    match req.method() {
        Method::Get => handle_get(req, state, path, query_str),
        Method::Post => {
            let origin = header_value(&req, "Origin").unwrap_or_default();
            let allowed_a = format!("http://127.0.0.1:{}", state.port);
            let allowed_b = format!("http://localhost:{}", state.port);
            let tok = header_value(&req, "X-CW-Token").unwrap_or_default();
            if (origin != allowed_a && origin != allowed_b)
                || !constant_time_eq(tok.as_bytes(), state.token.as_bytes())
            {
                send_json(
                    req,
                    403,
                    &json!({ "error": "Invalid request origin or token" }),
                );
                return;
            }
            dispatch_post(req, state, path);
        }
        _ => send_json(req, 405, &json!({ "error": "Method not allowed" })),
    }
}

fn handle_get(req: Request, state: &Arc<WebState>, path: &str, query_str: &str) {
    match path {
        "/favicon.svg" => send_bytes(
            req,
            200,
            "image/svg+xml; charset=utf-8",
            ICON_SVG.as_bytes().to_vec(),
        ),
        "/" => {
            let body = INDEX_HTML
                .replace("__CW_TOKEN__", &state.token)
                .replace("__CW_HOME__", &html_escape(&state.initial_home));
            send_bytes(req, 200, "text/html; charset=utf-8", body.into_bytes());
        }
        "/app.js" => send_bytes(
            req,
            200,
            "text/javascript; charset=utf-8",
            APP_JS.as_bytes().to_vec(),
        ),
        "/style.css" => send_bytes(
            req,
            200,
            "text/css; charset=utf-8",
            STYLE_CSS.as_bytes().to_vec(),
        ),
        "/api/sessions" => {
            let data = Value::Array(list_sessions(&state.paths));
            send_json(req, 200, &data);
        }
        "/api/conversation" => {
            let q = parse_query(query_str);
            let tool = q.get("tool").map(String::as_str).unwrap_or("");
            let sid = q.get("id").map(String::as_str).unwrap_or("");
            match conversation(&state.paths, tool, sid) {
                Ok(data) => send_json(req, 200, &data),
                Err(msg) => send_json(req, 404, &json!({ "error": msg })),
            }
        }
        "/api/wiki/status" => {
            let data = wiki_status(&state.paths);
            send_json(req, 200, &data);
        }
        "/api/wiki/pages" => {
            let data = Value::Array(list_wiki_pages(&state.paths));
            send_json(req, 200, &data);
        }
        "/api/wiki/page" => {
            let q = parse_query(query_str);
            let rel = q.get("rel").map(String::as_str).unwrap_or("");
            match read_wiki_page(&state.paths, rel) {
                Ok(data) => send_json(req, 200, &data),
                Err(msg) => send_json(req, 404, &json!({ "error": msg })),
            }
        }
        "/api/memory/graph" => {
            #[cfg(feature = "vault")]
            {
                let vault = state.paths.vault_dir.clone().unwrap_or_else(|| {
                    match env::var("CW_VAULT") {
                        Ok(dir) if !dir.trim().is_empty() => {
                            cw_core::common::expand_user_path(dir.trim(), &state.paths.home)
                        }
                        _ => state.paths.default_vault_path(),
                    }
                });
                match cw_vault::wiki::graph::web_snapshot(&vault) {
                    Ok(data) => send_json(req, 200, &data),
                    Err(_) => send_json(
                        req,
                        500,
                        &json!({"error":"无法读取记忆图谱，请检查知识库后刷新。"}),
                    ),
                }
            }
            #[cfg(not(feature = "vault"))]
            {
                send_json(
                    req,
                    501,
                    &json!({"error":"This build of cw does not include the vault feature."}),
                );
            }
        }
        "/api/wiki/graph" => {
            let data = wiki_graph(&state.paths);
            send_json(req, 200, &data);
        }
        "/api/launch-options" => {
            let data = json!({
                "tools": available_tools(),
                "dirs": recent_directories(&state.paths, 8),
            });
            send_json(req, 200, &data);
        }
        _ => send_json(req, 404, &json!({ "error": "Not found" })),
    }
}

fn dispatch_post(mut req: Request, state: &Arc<WebState>, path: &str) {
    match path {
        "/api/rename" => {
            let data = match read_json_body(&mut req, 16_000) {
                Ok(v) => v,
                Err(msg) => return send_json(req, 400, &json!({ "error": msg })),
            };
            let (Some(tool), Some(sid), Some(title)) = (
                data.get("tool").and_then(Value::as_str),
                data.get("id").and_then(Value::as_str),
                data.get("title").and_then(Value::as_str),
            ) else {
                return send_json(req, 400, &json!({ "error": "参数不完整" }));
            };
            {
                let rt = state.lock.lock().unwrap_or_else(|e| e.into_inner());
                if rt.active.contains(&(tool.to_string(), sid.to_string())) {
                    return send_json(
                        req,
                        409,
                        &json!({ "error": "该会话正在运行，请等待完成后再重命名" }),
                    );
                }
            }
            match rename_session(&state.paths, tool, sid, title) {
                Ok(v) => send_json(req, 200, &v),
                Err(msg) => send_json(req, 400, &json!({ "error": msg })),
            }
        }
        "/api/rename/propose" => {
            let data = match read_json_body(&mut req, 16_000) {
                Ok(v) => v,
                Err(msg) => return send_json(req, 400, &json!({ "error": msg })),
            };
            let (Some(tool), Some(sid)) = (
                data.get("tool").and_then(Value::as_str),
                data.get("id").and_then(Value::as_str),
            ) else {
                return send_json(req, 400, &json!({ "error": "参数不完整" }));
            };
            match propose_session_title(&state.paths, tool, sid) {
                Ok(v) => send_json(req, 200, &v),
                Err(msg) => send_json(req, 400, &json!({ "error": msg })),
            }
        }
        "/api/delete" => {
            let data = match read_json_body(&mut req, 16_000) {
                Ok(v) => v,
                Err(msg) => return send_json(req, 400, &json!({ "error": msg })),
            };
            let (Some(tool), Some(sid)) = (
                data.get("tool").and_then(Value::as_str),
                data.get("id").and_then(Value::as_str),
            ) else {
                return send_json(req, 400, &json!({ "error": "参数不完整" }));
            };
            {
                let rt = state.lock.lock().unwrap_or_else(|e| e.into_inner());
                if rt.active.contains(&(tool.to_string(), sid.to_string())) {
                    return send_json(
                        req,
                        409,
                        &json!({ "error": "该会话正在运行，请等待完成后再删除" }),
                    );
                }
            }
            match delete_session(&state.paths, tool, sid) {
                Ok(v) => send_json(req, 200, &v),
                Err(msg) => send_json(req, 400, &json!({ "error": msg })),
            }
        }
        "/api/export-wiki" => {
            let data = match read_json_body(&mut req, 16_000) {
                Ok(v) => v,
                Err(msg) => return send_json(req, 400, &json!({ "error": msg })),
            };
            let (Some(tool), Some(sid)) = (
                data.get("tool").and_then(Value::as_str),
                data.get("id").and_then(Value::as_str),
            ) else {
                return send_json(req, 400, &json!({ "error": "参数不完整" }));
            };
            match export_to_wiki(&state.paths, tool, sid) {
                Ok(v) => send_json(req, 200, &v),
                Err(msg) => send_json(req, 400, &json!({ "error": msg })),
            }
        }
        "/api/wiki/rescan" => match rescan_wiki(&state.paths) {
            Ok(v) => send_json(req, 200, &v),
            Err(msg) => send_json(req, 400, &json!({ "error": msg })),
        },
        "/api/launch" => {
            let data = match read_json_body(&mut req, 16_000) {
                Ok(v) => v,
                Err(msg) => return send_json(req, 400, &json!({ "error": msg })),
            };
            let Some(tool) = data.get("tool").and_then(Value::as_str) else {
                return send_json(req, 400, &json!({ "error": "参数不完整" }));
            };
            let cwd = data.get("cwd").and_then(Value::as_str).unwrap_or("");
            let yolo = data.get("yolo").and_then(Value::as_bool).unwrap_or(false);
            match launch_agent_terminal(&state.paths, tool, Some(cwd), yolo) {
                Ok(v) => send_json(req, 200, &v),
                Err(msg) => send_json(req, 400, &json!({ "error": msg })),
            }
        }
        "/api/chat" => handle_chat(req, state),
        _ => send_json(req, 404, &json!({ "error": "Not found" })),
    }
}

fn handle_chat(mut req: Request, state: &Arc<WebState>) {
    let data = match read_json_body(&mut req, 128_000) {
        Ok(v) => v,
        Err(_) => return send_json(req, 400, &json!({ "error": "消息长度不合法" })),
    };
    let tool = data
        .get("tool")
        .and_then(Value::as_str)
        .unwrap_or("zcode")
        .to_string();
    let (Some(sid), Some(text)) = (
        data.get("id").and_then(Value::as_str),
        data.get("text").and_then(Value::as_str),
    ) else {
        return send_json(req, 400, &json!({ "error": "请输入消息" }));
    };
    if !chat::CHAT_TOOLS.contains(&tool.as_str()) || text.trim().is_empty() {
        return send_json(req, 400, &json!({ "error": "请输入消息" }));
    }
    let info = match conversation(&state.paths, &tool, sid) {
        Ok(v) => v,
        Err(msg) => return send_json(req, 400, &json!({ "error": msg })),
    };
    if !info.get("can_chat").and_then(Value::as_bool).unwrap_or(false) {
        return send_json(req, 400, &json!({ "error": format!("本机未安装 {tool} CLI") }));
    }
    let cwd = info
        .get("cwd")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if cwd.is_empty() || !Path::new(&cwd).is_dir() {
        return send_json(req, 400, &json!({ "error": "会话目录不可用" }));
    }

    let key = (tool.clone(), sid.to_string());
    {
        let mut rt = state.lock.lock().unwrap_or_else(|e| e.into_inner());
        if rt.closing || rt.active.contains(&key) {
            return send_json(req, 409, &json!({ "error": "该会话正在运行，请等待完成" }));
        }
        rt.active.insert(key.clone());
    }

    let argv = match chat::turn_command(&tool, sid, text) {
        Ok(a) => a,
        Err(e) => {
            let mut rt = state.lock.lock().unwrap_or_else(|e| e.into_inner());
            rt.active.remove(&key);
            return send_json(req, 400, &json!({ "error": e }));
        }
    };

    // On Windows an npm-installed CLI is a .cmd shim that Command cannot start by name.
    let argv = cw_core::common::spawnable(&argv);
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..])
        .current_dir(&cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(err) => {
            let mut rt = state.lock.lock().unwrap_or_else(|e| e.into_inner());
            rt.active.remove(&key);
            return send_json(req, 500, &json!({ "error": format!("无法启动 {tool}: {err}") }));
        }
    };

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let child_arc = Arc::new(Mutex::new(Some(child)));
    let proc_id = {
        let mut rt = state.lock.lock().unwrap_or_else(|e| e.into_inner());
        if rt.closing {
            rt.active.remove(&key);
            drop(rt);
            if let Ok(mut g) = child_arc.lock() {
                if let Some(ref mut c) = *g {
                    stop_child(c);
                }
            }
            return send_json(req, 503, &json!({ "error": "服务正在关闭" }));
        }
        let id = rt.next_proc_id;
        rt.next_proc_id += 1;
        rt.processes.push(ChildSlot {
            id,
            child: Arc::clone(&child_arc),
        });
        id
    };

    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    if let Some(mut out) = stdout {
        let tx1 = tx.clone();
        thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while let Ok(n) = out.read(&mut buf) {
                if n == 0 {
                    break;
                }
                if tx1.send(buf[..n].to_vec()).is_err() {
                    break;
                }
            }
        });
    }
    if let Some(mut err_pipe) = stderr {
        let tx2 = tx;
        thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while let Ok(n) = err_pipe.read(&mut buf) {
                if n == 0 {
                    break;
                }
                if tx2.send(buf[..n].to_vec()).is_err() {
                    break;
                }
            }
        });
    } else {
        drop(tx);
    }

    let reader = ChatStreamReader {
        rx,
        pending_utf8: Vec::new(),
        out_buf: VecDeque::new(),
        done_sent: false,
        child: child_arc,
        proc_id,
        key,
        state: Arc::clone(state),
    };

    let resp = Response::new(
        StatusCode(200),
        base_headers("application/x-ndjson; charset=utf-8"),
        reader,
        None,
        None,
    );
    let _ = req.respond(resp);
}

struct ChatStreamReader {
    rx: mpsc::Receiver<Vec<u8>>,
    pending_utf8: Vec<u8>,
    out_buf: VecDeque<u8>,
    done_sent: bool,
    child: Arc<Mutex<Option<Child>>>,
    proc_id: u64,
    key: (String, String),
    state: Arc<WebState>,
}

impl ChatStreamReader {
    fn push_event(&mut self, val: &Value) {
        if let Ok(mut s) = serde_json::to_string(val) {
            s.push('\n');
            self.out_buf.extend(s.into_bytes());
        }
    }

    fn decode_incremental(&mut self, chunk: &[u8], final_flush: bool) -> String {
        self.pending_utf8.extend_from_slice(chunk);
        if final_flush {
            let raw = std::mem::take(&mut self.pending_utf8);
            return String::from_utf8_lossy(&raw).into_owned();
        }
        let mut out = String::new();
        loop {
            match std::str::from_utf8(&self.pending_utf8) {
                Ok(valid) => {
                    out.push_str(valid);
                    self.pending_utf8.clear();
                    break;
                }
                Err(err) => {
                    let valid_up_to = err.valid_up_to();
                    if valid_up_to > 0 {
                        out.push_str(
                            std::str::from_utf8(&self.pending_utf8[..valid_up_to]).unwrap_or(""),
                        );
                    }
                    if let Some(error_len) = err.error_len() {
                        out.push('\u{FFFD}');
                        self.pending_utf8.drain(..valid_up_to + error_len);
                    } else {
                        self.pending_utf8.drain(..valid_up_to);
                        break;
                    }
                }
            }
        }
        out
    }
}

impl Read for ChatStreamReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while self.out_buf.is_empty() {
            if self.done_sent {
                return Ok(0);
            }
            match self.rx.recv() {
                Ok(chunk) => {
                    let decoded = self.decode_incremental(&chunk, false);
                    let cleaned = strip_cli_diagnostics(&decoded);
                    if !cleaned.is_empty() {
                        self.push_event(&json!({ "output": cleaned }));
                    }
                }
                Err(_) => {
                    let tail = self.decode_incremental(&[], true);
                    let cleaned = strip_cli_diagnostics(&tail);
                    if !cleaned.is_empty() {
                        self.push_event(&json!({ "output": cleaned }));
                    }
                    let code = self
                        .child
                        .lock()
                        .ok()
                        .and_then(|mut g| g.as_mut().and_then(|c| c.wait().ok()))
                        .and_then(|st| st.code())
                        .unwrap_or(1);
                    self.push_event(&json!({ "done": true, "code": code }));
                    self.done_sent = true;
                }
            }
        }
        let n = buf.len().min(self.out_buf.len());
        for slot in buf.iter_mut().take(n) {
            *slot = self.out_buf.pop_front().unwrap();
        }
        Ok(n)
    }
}

impl Drop for ChatStreamReader {
    fn drop(&mut self) {
        if let Ok(mut g) = self.child.lock() {
            if let Some(ref mut c) = *g {
                stop_child(c);
            }
        }
        let mut rt = self.state.lock.lock().unwrap_or_else(|e| e.into_inner());
        rt.active.remove(&self.key);
        rt.processes.retain(|s| s.id != self.proc_id);
    }
}

