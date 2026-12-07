use std::collections::{BTreeSet, HashMap, HashSet};
use std::env;
use std::fmt;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::cache::read_list_cache;
use crate::common::{
    confirm_prompt, epoch_to_utc_cal, expand_user_path, now_epoch_secs, parse_since,
    StorePaths, HANDOFF_PROMPT_PREFIX, TOOLS, TOOL_STARTED_TITLES,
};
use crate::model::LightRecord;
use crate::note::{self, py_json_str, py_json_str_list};
use crate::rename;
use crate::search::{self, DEFAULT_JUDGE};
use crate::stores::{
    find_record, link_groups, resolve_title_and_cwd, resolve_tool, session_handoff_details,
    session_turns, without_inherited_mark,
};
use crate::vault_index::{
    file_mtime_secs, is_stale, read_note, session_notes, topic_note_is_stale,
};

pub const API_URL: &str = "http://127.0.0.1:19828";
pub const TOKEN_ENV: &str = "LLM_WIKI_API_TOKEN";
pub const SNAPSHOT_NAME: &str = "session.md";
pub const TOPIC_NAME: &str = "topic.md";
pub const SESSION_KIND: &str = "crossweave-session-snapshot";
pub const TOPIC_KIND: &str = "crossweave-topic-snapshot";
pub const CONTENT_NOTES: &str = "notes";
pub const CONTENT_TRANSCRIPT: &str = "transcript";

#[derive(Debug, Clone)]
pub struct ExportError(pub String);

impl ExportError {
    pub fn new(msg: impl Into<String>) -> Self {
        Self(msg.into())
    }
}

impl fmt::Display for ExportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ExportError {}

pub fn url_quote(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub fn sha256_digest(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (i, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*word);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        let delta = [a, b, c, d, e, f, g, hh];
        for (slot, dval) in h.iter_mut().zip(delta) {
            *slot = slot.wrapping_add(dval);
        }
    }
    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

pub fn sha256_hex(data: &[u8]) -> String {
    let digest = sha256_digest(data);
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

#[derive(Debug, Clone)]
pub struct WikiClient {
    pub scheme: String,
    pub host: String,
    pub port: u16,
    pub netloc: String,
    pub base: String,
    pub token: String,
}

impl WikiClient {
    pub fn new(url: &str, token: &str) -> Result<Self, ExportError> {
        let reject_url =
            || ExportError::new("LLM Wiki API must be a loopback URL without credentials or query");
        let Some((scheme_raw, rest)) = url.split_once("://") else {
            return Err(reject_url());
        };
        let scheme = scheme_raw.to_ascii_lowercase();
        if scheme != "http" && scheme != "https" {
            return Err(reject_url());
        }
        if rest.contains('?') || rest.contains('#') {
            return Err(reject_url());
        }
        let (authority, raw_path) = match rest.find('/') {
            Some(idx) => (&rest[..idx], &rest[idx..]),
            None => (rest, ""),
        };
        if authority.contains('@') || authority.is_empty() {
            return Err(reject_url());
        }
        let path_trimmed = raw_path.trim_end_matches('/');
        if !path_trimmed.is_empty() && path_trimmed != "/api/v1" {
            return Err(reject_url());
        }

        let (host, port_opt): (String, Option<u16>) =
            if let Some(after_open) = authority.strip_prefix('[') {
                let Some((h, after_close)) = after_open.split_once(']') else {
                    return Err(reject_url());
                };
                let port_opt = if after_close.is_empty() {
                    None
                } else if let Some(port_str) = after_close.strip_prefix(':') {
                    let p = port_str
                        .parse::<u16>()
                        .map_err(|_| ExportError::new("invalid LLM Wiki API port"))?;
                    Some(p)
                } else {
                    return Err(reject_url());
                };
                (h.to_ascii_lowercase(), port_opt)
            } else if authority.matches(':').count() > 1 {
                return Err(reject_url());
            } else if let Some((h, port_str)) = authority.split_once(':') {
                let p = port_str
                    .parse::<u16>()
                    .map_err(|_| ExportError::new("invalid LLM Wiki API port"))?;
                (h.to_ascii_lowercase(), Some(p))
            } else {
                (authority.to_ascii_lowercase(), None)
            };

        if !matches!(host.as_str(), "127.0.0.1" | "localhost" | "::1") {
            return Err(reject_url());
        }

        let port = port_opt.unwrap_or(if scheme == "https" { 443 } else { 80 });
        let base = format!("{scheme}://{authority}/api/v1");
        Ok(Self {
            scheme,
            host,
            port,
            netloc: authority.to_string(),
            base,
            token: token.trim().to_string(),
        })
    }

    pub fn request(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
        timeout_secs: u64,
    ) -> Result<Value, ExportError> {
        let body_bytes = match body {
            Some(v) => Some(
                serde_json::to_vec(v)
                    .map_err(|_| ExportError::new("LLM Wiki API returned invalid JSON"))?,
            ),
            None => None,
        };
        let (status, raw_body) = if self.scheme == "https" {
            self.request_https_curl(method, path, body_bytes.as_deref(), timeout_secs)?
        } else {
            self.request_http(method, path, body_bytes.as_deref(), timeout_secs)?
        };

        if !(200..300).contains(&status) {
            let hint = if status == 401 || status == 403 {
                if !self.token.is_empty() {
                    format!(
                        "; the supplied token was rejected. Use the token for the service at {}; a headless service may use a different token from the desktop settings",
                        self.base
                    )
                } else {
                    format!("; set {TOKEN_ENV} for the service at {}", self.base)
                }
            } else if status == 404 {
                format!(
                    "; this service does not expose {method} {path}. Some headless versions lack the project/rescan API; use a compatible desktop API or import the saved Markdown manually"
                )
            } else {
                String::new()
            };
            return Err(ExportError::new(format!(
                "LLM Wiki API returned HTTP {status}{hint}"
            )));
        }

        if raw_body.len() > 2_000_000 {
            return Err(ExportError::new("LLM Wiki API response is too large"));
        }

        let data: Value = serde_json::from_slice(&raw_body)
            .map_err(|_| ExportError::new("LLM Wiki API returned invalid JSON"))?;
        if data.as_object().and_then(|m| m.get("ok")) != Some(&Value::Bool(true)) {
            return Err(ExportError::new("LLM Wiki API did not report success"));
        }
        Ok(data)
    }

    fn request_http(
        &self,
        method: &str,
        path: &str,
        body: Option<&[u8]>,
        timeout_secs: u64,
    ) -> Result<(u16, Vec<u8>), ExportError> {
        let unavail =
            || ExportError::new("LLM Wiki API unavailable; start the app and enable its local API");
        let timeout = Duration::from_secs(timeout_secs.max(1));
        let addrs: Vec<SocketAddr> = if self.host == "::1" {
            vec![SocketAddr::from(([0, 0, 0, 0, 0, 0, 0, 1], self.port))]
        } else if self.host == "127.0.0.1" {
            vec![SocketAddr::from(([127, 0, 0, 1], self.port))]
        } else {
            (self.host.as_str(), self.port)
                .to_socket_addrs()
                .map_err(|_| unavail())?
                .collect()
        };
        let mut stream = None;
        for addr in addrs {
            if let Ok(s) = TcpStream::connect_timeout(&addr, timeout) {
                stream = Some(s);
                break;
            }
        }
        let mut stream = stream.ok_or_else(unavail)?;
        let _ = stream.set_read_timeout(Some(timeout));
        let _ = stream.set_write_timeout(Some(timeout));

        let full_path = format!("/api/v1{path}");
        let mut req = format!(
            "{method} {full_path} HTTP/1.1\r\nHost: {}\r\nAccept: application/json\r\nConnection: close\r\n",
            self.netloc
        );
        if !self.token.is_empty() {
            req.push_str(&format!("Authorization: Bearer {}\r\n", self.token));
        }
        if let Some(bytes) = body {
            req.push_str(&format!(
                "Content-Type: application/json\r\nContent-Length: {}\r\n",
                bytes.len()
            ));
        }
        req.push_str("\r\n");

        stream.write_all(req.as_bytes()).map_err(|_| unavail())?;
        if let Some(bytes) = body {
            stream.write_all(bytes).map_err(|_| unavail())?;
        }
        let _ = stream.flush();

        let mut raw = Vec::new();
        let mut buf = [0u8; 8192];
        loop {
            match stream.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    raw.extend_from_slice(&buf[..n]);
                    if raw.len() > 2_200_000 {
                        return Err(ExportError::new("LLM Wiki API response is too large"));
                    }
                }
                Err(_) => {
                    if raw.is_empty() {
                        return Err(unavail());
                    }
                    break;
                }
            }
        }

        let (head_bytes, body_slice) = if let Some(pos) = find_bytes(&raw, b"\r\n\r\n") {
            (&raw[..pos], &raw[pos + 4..])
        } else if let Some(pos) = find_bytes(&raw, b"\n\n") {
            (&raw[..pos], &raw[pos + 2..])
        } else {
            return Err(unavail());
        };

        let head_str = String::from_utf8_lossy(head_bytes);
        let mut lines = head_str.lines();
        let status_line = lines.next().ok_or_else(unavail)?;
        let status: u16 = status_line
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .ok_or_else(unavail)?;

        let mut headers: HashMap<String, String> = HashMap::new();
        for line in lines {
            if let Some((k, v)) = line.split_once(':') {
                headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
            }
        }

        let decoded = if headers
            .get("transfer-encoding")
            .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"))
        {
            decode_chunked(body_slice)
                .ok_or_else(|| ExportError::new("LLM Wiki API returned invalid JSON"))?
        } else if let Some(cl) = headers
            .get("content-length")
            .and_then(|v| v.parse::<usize>().ok())
        {
            if cl > 2_000_000 {
                return Err(ExportError::new("LLM Wiki API response is too large"));
            }
            body_slice[..body_slice.len().min(cl)].to_vec()
        } else {
            body_slice.to_vec()
        };

        Ok((status, decoded))
    }

    fn request_https_curl(
        &self,
        method: &str,
        path: &str,
        body: Option<&[u8]>,
        timeout_secs: u64,
    ) -> Result<(u16, Vec<u8>), ExportError> {
        let unavail =
            || ExportError::new("LLM Wiki API unavailable; start the app and enable its local API");
        let url = format!("{}{path}", self.base);
        let mut cmd = Command::new("curl");
        cmd.args([
            "--noproxy",
            "*",
            "-sS",
            "--max-time",
            &timeout_secs.max(1).to_string(),
            "-X",
            method,
            "-H",
            "Accept: application/json",
            "-w",
            "\n%{http_code}",
        ]);
        if !self.token.is_empty() {
            cmd.args(["-H", &format!("Authorization: Bearer {}", self.token)]);
        }
        if let Some(bytes) = body {
            cmd.args([
                "-H",
                "Content-Type: application/json",
                "--data-binary",
                "@-",
            ]);
            cmd.stdin(std::process::Stdio::piped());
            cmd.stdout(std::process::Stdio::piped());
            cmd.stderr(std::process::Stdio::null());
            cmd.arg(&url);
            let mut child = cmd.spawn().map_err(|_| unavail())?;
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(bytes);
            }
            let out = child.wait_with_output().map_err(|_| unavail())?;
            if !out.status.success() {
                return Err(unavail());
            }
            return split_curl_status(&out.stdout).ok_or_else(unavail);
        }
        cmd.arg(&url);
        let out = cmd.output().map_err(|_| unavail())?;
        if !out.status.success() {
            return Err(unavail());
        }
        split_curl_status(&out.stdout).ok_or_else(unavail)
    }

    pub fn project_id(
        &self,
        project: &Path,
        project_id: Option<&str>,
        timeout_secs: u64,
    ) -> Result<String, ExportError> {
        let root = std::fs::canonicalize(project).unwrap_or_else(|_| project.to_path_buf());
        let data = self.request("GET", "/projects", None, timeout_secs)?;
        let entries = data
            .get("projects")
            .and_then(|v| v.as_array())
            .ok_or_else(|| ExportError::new("LLM Wiki API returned an invalid project list"))?;

        let mut matching: Vec<String> = Vec::new();
        for p in entries {
            let Some(obj) = p.as_object() else {
                continue;
            };
            let Some(raw_path) = obj.get("path").and_then(|v| v.as_str()) else {
                continue;
            };
            let Some(pid) = obj
                .get("id")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let p_path = PathBuf::from(raw_path);
            let resolved = std::fs::canonicalize(&p_path).unwrap_or(p_path);
            if resolved == root {
                if let Some(wanted) = project_id {
                    if pid != wanted {
                        continue;
                    }
                }
                matching.push(pid.to_string());
            }
        }
        if matching.len() != 1 {
            return Err(ExportError::new(
                "selected folder does not uniquely match an API project; open it in LLM Wiki and check --project-id",
            ));
        }
        Ok(matching.remove(0))
    }

    pub fn rescan(&self, project: &Path, project_id: Option<&str>) -> Result<Value, ExportError> {
        let pid = self.project_id(project, project_id, 15)?;
        self.request(
            "POST",
            &format!("/projects/{}/sources/rescan", url_quote(&pid)),
            None,
            15,
        )
    }

    pub fn search(
        &self,
        project: &Path,
        query: &str,
        top_k: usize,
        timeout_secs: u64,
    ) -> Result<Vec<Value>, ExportError> {
        let pid = self.project_id(project, None, timeout_secs)?;
        let body = json!({
            "query": query,
            "topK": top_k,
            "includeContent": true,
        });
        let data = self.request(
            "POST",
            &format!("/projects/{}/search", url_quote(&pid)),
            Some(&body),
            timeout_secs,
        )?;
        Ok(data
            .get("results")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default())
    }
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn split_curl_status(out: &[u8]) -> Option<(u16, Vec<u8>)> {
    let pos = out.iter().rposition(|&b| b == b'\n')?;
    let code_str = std::str::from_utf8(&out[pos + 1..]).ok()?.trim();
    let code: u16 = code_str.parse().ok()?;
    Some((code, out[..pos].to_vec()))
}

fn decode_chunked(mut data: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let line_end = find_bytes(data, b"\r\n")?;
        let line = std::str::from_utf8(&data[..line_end]).ok()?.trim();
        let hex = line.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(hex, 16).ok()?;
        data = &data[line_end + 2..];
        if size == 0 {
            return Some(out);
        }
        if data.len() < size + 2 {
            return None;
        }
        out.extend_from_slice(&data[..size]);
        if out.len() > 2_000_000 {
            return Some(out);
        }
        data = &data[size + 2..];
    }
}

pub fn resolved(paths: &StorePaths, r: &LightRecord) -> (String, Option<String>) {
    let (title, cwd) = resolve_title_and_cwd(paths, r, 0);
    let flat = title.split_whitespace().collect::<Vec<_>>().join(" ");
    let cwd_opt = (cwd != "?").then_some(cwd);
    (flat, cwd_opt)
}

pub fn note_text(body: &str) -> String {
    let mut out = Vec::new();
    let mut skipping = false;
    for line in body.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.starts_with("原文 / Transcript") {
            skipping = true;
            continue;
        }
        if skipping && (line.trim().is_empty() || line.trim_start().starts_with("- `cw show ")) {
            continue;
        }
        skipping = false;
        out.push(line);
    }
    out.join("\n").trim().to_string()
}

pub fn resolve_selection(
    paths: &StorePaths,
    selection: &[String],
) -> Result<(String, String), ExportError> {
    let (tool, sid) = if selection.len() == 1
        && !selection[0].is_empty()
        && selection[0].bytes().all(|b| b.is_ascii_digit())
    {
        let rows = read_list_cache(&paths.list_cache_file);
        let number = selection[0].parse::<usize>().unwrap_or(0);
        if number < 1 || number > rows.len() {
            return Err(ExportError::new(
                "row unavailable -- run `cw sessions` first",
            ));
        }
        let row = &rows[number - 1];
        if row.machine.is_some() {
            return Err(ExportError::new(
                "session lives on another machine; export it there",
            ));
        }
        (row.tool.clone(), row.id.clone())
    } else if selection.len() == 2 && TOOLS.contains(&selection[0].as_str()) {
        let tool = selection[0].clone();
        let matches = resolve_tool(paths, &tool, &selection[1]);
        if matches.len() != 1 {
            return Err(ExportError::new(format!(
                "{} sessions match; use a unique session ID",
                matches.len()
            )));
        }
        (tool, matches[0].clone())
    } else {
        return Err(ExportError::new(
            "select a row number or <tool> <session-id-or-prefix>",
        ));
    };

    if !TOOLS.contains(&tool.as_str()) {
        return Err(ExportError::new(format!("{tool} is no longer supported")));
    }
    Ok((tool, sid))
}

fn real_path(path: &Path) -> PathBuf {
    let res = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    #[cfg(windows)]
    {
        let s = res.to_string_lossy();
        if let Some(stripped) = s.strip_prefix(r"\\?\") {
            if !stripped.starts_with(r"UNC\") {
                return PathBuf::from(stripped);
            }
        }
    }
    res
}

pub fn source_root(home: &Path, project: &Path) -> Result<(PathBuf, PathBuf), ExportError> {
    let raw_s = project.to_string_lossy();
    let expanded = expand_user_path(&raw_s, home);
    let proj_real = real_path(&expanded);
    let root = proj_real.join("raw").join("sources");
    if !root.is_dir() || !proj_real.join("wiki").is_dir() {
        return Err(ExportError::new(
            "not an LLM Wiki project: expected raw/sources/ and wiki/; create a project in LLM Wiki first",
        ));
    }
    let root_real = real_path(&root);
    if !root_real.starts_with(&proj_real) {
        return Err(ExportError::new(
            "raw/sources must remain inside the selected project",
        ));
    }
    Ok((proj_real, root_real))
}

pub fn slug_for(sid: &str) -> String {
    let mapped: String = sid
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = mapped.trim_matches('-');
    let truncated: String = trimmed.chars().take(80).collect();
    let mut slug = if truncated.is_empty() {
        "session".to_string()
    } else {
        truncated
    };
    if slug != sid {
        let digest = sha256_hex(sid.as_bytes());
        slug.push('-');
        slug.push_str(&digest[..12]);
    }
    slug
}

pub fn history_root(paths: &StorePaths) -> PathBuf {
    paths
        .handoff_dir
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("export-history")
}

fn without_time(text: &str) -> String {
    if let Some((header, body)) = text.split_once("\n---\n") {
        let kept: Vec<&str> = header
            .split('\n')
            .filter(|line| {
                !line
                    .strip_suffix('\r')
                    .unwrap_or(line)
                    .starts_with("exported_at: ")
            })
            .collect();
        format!("{}\n---\n{body}", kept.join("\n"))
    } else {
        let kept: Vec<&str> = text
            .split('\n')
            .filter(|line| {
                !line
                    .strip_suffix('\r')
                    .unwrap_or(line)
                    .starts_with("exported_at: ")
            })
            .collect();
        kept.join("\n")
    }
}

fn is_snapshot(text: &str) -> bool {
    let head = text.split("\n---\n").next().unwrap_or("");
    if !head.starts_with("---\n") {
        return false;
    }
    let session_line = format!("kind: \"{SESSION_KIND}\"");
    let topic_line = format!("kind: \"{TOPIC_KIND}\"");
    head.lines()
        .any(|line| line == session_line || line == topic_line)
}

fn revision_of(text: &str) -> String {
    let head = text.split("\n---\n").next().unwrap_or("");
    for line in head.lines() {
        if let Some(rest) = line.strip_prefix("source_revision: ") {
            if let Ok(Value::String(s)) = serde_json::from_str::<Value>(rest) {
                return s;
            }
            return String::new();
        }
    }
    String::new()
}

fn is_hex64(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn is_old_revision_name(name: &str) -> bool {
    name.strip_suffix(".md").is_some_and(is_hex64)
}

fn keep_revision(paths: &StorePaths, path: &Path, tool: &str, slug: &str) {
    let Ok(bytes) = fs::read(path) else {
        return;
    };
    let text = String::from_utf8_lossy(&bytes);
    let rev = revision_of(&text);
    let name = if is_hex64(&rev) {
        rev
    } else {
        sha256_hex(&bytes)
    };
    let folder = history_root(paths).join(tool).join(slug);
    if fs::create_dir_all(&folder).is_err() {
        return;
    }
    let mut dest = folder.join(format!("{name}.md"));
    if dest.exists() {
        if fs::read(&dest).ok().as_deref() == Some(bytes.as_slice()) {
            return;
        }
        let sub = &sha256_hex(&bytes)[..12];
        dest = folder.join(format!("{name}-{sub}.md"));
        if dest.exists() {
            return;
        }
    }
    let _ = fs::copy(path, &dest);
}

fn clear_old_revisions(paths: &StorePaths, folder: &Path, tool: &str, slug: &str) {
    let Ok(entries) = fs::read_dir(folder) else {
        return;
    };
    for ent in entries.flatten() {
        let p = ent.path();
        let name = ent.file_name().to_string_lossy().into_owned();
        if name == SNAPSHOT_NAME || !is_old_revision_name(&name) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&p) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            continue;
        }
        keep_revision(paths, &p, tool, slug);
        let _ = fs::remove_file(&p);
    }
}

fn session_data(
    paths: &StorePaths,
    tool: &str,
    sid: &str,
    record: Option<&LightRecord>,
) -> Result<(LightRecord, Option<String>, String, String), ExportError> {
    let Some((cwd, transcript)) = session_handoff_details(paths, tool, sid) else {
        return Err(ExportError::new("session transcript unavailable"));
    };
    let rec = match record {
        Some(r) => r.clone(),
        None => find_record(paths, tool, sid)
            .ok_or_else(|| ExportError::new("session no longer exists"))?,
    };
    let (raw_title, _) = resolve_title_and_cwd(paths, &rec, 0);
    let flat_title = raw_title.split_whitespace().collect::<Vec<_>>().join(" ");
    let title = if flat_title.is_empty() {
        sid.to_string()
    } else {
        flat_title
    };
    Ok((rec, cwd, title, transcript))
}

fn revision_hash(payload: &Value) -> String {
    let s = serde_json::to_string(payload).unwrap_or_default();
    sha256_hex(s.as_bytes())
}

fn folder_under(root: &Path, parts: &[&str]) -> Result<PathBuf, ExportError> {
    let mut folder = root.join("crossweave");
    for p in parts {
        folder.push(p);
    }
    let resolved = real_path(&folder);
    if !resolved.starts_with(root) {
        return Err(ExportError::new(
            "export folder resolves outside raw/sources",
        ));
    }
    Ok(folder)
}

fn utc_iso_seconds_now() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let c = epoch_to_utc_cal(secs);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}+00:00",
        c.year, c.month, c.day, c.hour, c.min, c.sec
    )
}

enum FrontField {
    Str(&'static str, String),
    StrList(&'static str, Vec<String>),
}

fn format_document(fields: &[FrontField], body: &str) -> String {
    let mut head_lines = Vec::with_capacity(fields.len() + 1);
    for f in fields {
        match f {
            FrontField::Str(k, v) => head_lines.push(format!("{k}: {}", py_json_str(v))),
            FrontField::StrList(k, v) => head_lines.push(format!("{k}: {}", py_json_str_list(v))),
        }
    }
    let exported_at = utc_iso_seconds_now();
    head_lines.push(format!("exported_at: \"{}\"", exported_at));
    let normalized_body = body.replace("\r\n", "\n").replace('\r', "\n");
    format!("---\n{}\n---\n{normalized_body}", head_lines.join("\n"))
}

fn write_snapshot(
    paths: &StorePaths,
    folder: &Path,
    name: &str,
    document: &str,
    tool: &str,
    slug: &str,
) -> Result<(PathBuf, bool), ExportError> {
    fs::create_dir_all(folder)
        .map_err(|e| ExportError::new(format!("could not create export folder: {e}")))?;
    let target = folder.join(name);
    if let Ok(meta) = fs::symlink_metadata(&target) {
        if meta.file_type().is_symlink() {
            return Err(ExportError::new(
                "snapshot path is a symlink; refusing to replace it",
            ));
        }
        if !meta.is_file() {
            return Err(ExportError::new(
                "snapshot path exists and is not a regular file",
            ));
        }
        let existing = fs::read_to_string(&target)
            .map_err(|e| ExportError::new(format!("could not read snapshot: {e}")))?;
        if !is_snapshot(&existing.replace("\r\n", "\n")) {
            return Err(ExportError::new(format!(
                "{name} exists and is not a crossweave export; refusing to overwrite it"
            )));
        }
        if without_time(&existing) == without_time(document) {
            return Ok((target, false));
        }
        keep_revision(paths, &target, tool, slug);
    }

    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = folder.join(format!(".cw-{}-{seq}.tmp", std::process::id()));
    let write_res = (|| -> std::io::Result<()> {
        let mut fh = File::create(&tmp)?;
        fh.write_all(document.as_bytes())?;
        fh.flush()?;
        fh.sync_all()?;
        fs::rename(&tmp, &target)?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(ExportError::new(format!("failed writing snapshot: {e}")));
    }
    Ok((target, true))
}

pub fn snapshot(
    paths: &StorePaths,
    project: &Path,
    tool: &str,
    sid: &str,
    record: Option<&LightRecord>,
) -> Result<(PathBuf, bool), ExportError> {
    let (_proj, root) = source_root(&paths.home, project)?;
    let (_rec, cwd, title, transcript) = session_data(paths, tool, sid, record)?;
    let revision = revision_hash(&json!({
        "tool": tool,
        "session": sid,
        "cwd": cwd,
        "title": title,
        "transcript": transcript,
    }));
    let slug = slug_for(sid);
    let folder = folder_under(&root, &[tool, &slug])?;
    fs::create_dir_all(&folder)
        .map_err(|e| ExportError::new(format!("could not create export folder: {e}")))?;
    clear_old_revisions(paths, &folder, tool, &slug);
    let fields = [
        FrontField::Str("kind", SESSION_KIND.to_string()),
        FrontField::Str("title", title.clone()),
        FrontField::Str("source_tool", tool.to_string()),
        FrontField::Str("source_session", sid.to_string()),
        FrontField::Str("source_directory", cwd.unwrap_or_default()),
        FrontField::Str("source_revision", revision),
        FrontField::Str("content_scope", "user_assistant_text".to_string()),
        FrontField::Str("view_command", format!("cw show {tool} {sid}")),
        FrontField::Str("resume_command", format!("cw resume {tool} {sid}")),
    ];
    let after_first = transcript
        .split_once('\n')
        .map(|(_, r)| r)
        .unwrap_or(transcript.as_str())
        .trim_start();
    let body = format!(
        "# {title}\n\n\
         > Conversation snapshot: user and assistant text only; reasoning and tool calls/results are excluded. \
         cw replaces this file when the conversation changes, so it is the current state of one session, not independent evidence. \
         Earlier revisions stay in cw's local history.\n\n\
         View current session: `cw show {tool} {sid}`\n\n{after_first}"
    );
    write_snapshot(
        paths,
        &folder,
        SNAPSHOT_NAME,
        &format_document(&fields, &body),
        tool,
        &slug,
    )
}

fn topic_part(transcript: &str) -> String {
    let mut text = transcript
        .split_once('\n')
        .map(|(_, r)| r)
        .unwrap_or(transcript)
        .trim_start()
        .to_string();

    // Rewrite handoff seed section into a compact note
    let needle = format!("## User\n\n{HANDOFF_PROMPT_PREFIX}");
    let mut rewritten = String::with_capacity(text.len());
    let mut rest = text.as_str();
    while let Some(pos) = rest.find(&needle) {
        rewritten.push_str(&rest[..pos]);
        let after = &rest[pos + needle.len()..];
        let end_of_sec = after.find("\n## ").map(|i| i + 1).unwrap_or(after.len());
        let sec = &after[..end_of_sec];
        let first_line = sec.lines().next().unwrap_or("");
        if let Some((tool_word, sid_rest)) = first_line.split_once(" session (") {
            let sid_ok = !tool_word.is_empty()
                && tool_word
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_');
            if sid_ok {
                if let Some((sid_val, _)) = sid_rest.split_once(')') {
                    if !sid_val.is_empty() && !sid_val.chars().any(char::is_whitespace) {
                        rewritten.push_str(&format!(
                            "## User\n\n_(cw handoff: continues the {tool_word} session `{sid_val}` above)_\n"
                        ));
                        rest = &after[end_of_sec..];
                        continue;
                    }
                }
            }
        }
        rewritten.push_str(&needle);
        rest = after;
    }
    rewritten.push_str(rest);
    text = rewritten;

    let mut out = Vec::new();
    for line in text.split('\n') {
        if line == "## User" {
            out.push("### User");
        } else if line == "## Assistant" {
            out.push("### Assistant");
        } else {
            out.push(line);
        }
    }
    out.join("\n")
}

pub fn topic_key(members: &[LightRecord]) -> String {
    let first = &members[0];
    format!("{}-{}", first.tool, slug_for(&first.id))
}

fn members_of(text: &str) -> HashSet<String> {
    let head = text.split("\n---\n").next().unwrap_or("");
    for line in head.lines() {
        if let Some(rest) = line.strip_prefix("source_sessions: ") {
            if let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(rest) {
                return arr
                    .into_iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect();
            }
            return HashSet::new();
        }
    }
    HashSet::new()
}

fn retire_topic_superseded(
    paths: &StorePaths,
    root: &Path,
    members: &[LightRecord],
    keep: &Path,
) -> Result<Vec<PathBuf>, ExportError> {
    let ids: HashSet<String> = members
        .iter()
        .map(|r| format!("{}:{}", r.tool, r.id))
        .collect();
    let mut found: Vec<(PathBuf, String, String)> = members
        .iter()
        .map(|r| {
            let s = slug_for(&r.id);
            let p = folder_under(root, &[&r.tool, &s])
                .map(|f| f.join(SNAPSHOT_NAME))
                .unwrap_or_default();
            (p, r.tool.clone(), s)
        })
        .collect();

    let topics_dir = root.join("crossweave").join("topic");
    if topics_dir.is_dir() {
        if let Ok(entries) = fs::read_dir(&topics_dir) {
            for ent in entries.flatten() {
                let p = ent.path().join(TOPIC_NAME);
                if p != keep {
                    let parent_name = ent.file_name().to_string_lossy().into_owned();
                    found.push((p, "topic".to_string(), parent_name));
                }
            }
        }
    }

    let mut retired = Vec::new();
    for (path, tool, slug) in found {
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            continue;
        }
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        if !is_snapshot(&text.replace("\r\n", "\n")) {
            continue;
        }
        if tool == "topic" && members_of(&text).is_disjoint(&ids) {
            continue;
        }
        keep_revision(paths, &path, &tool, &slug);
        if fs::remove_file(&path).is_ok() {
            retired.push(path.clone());
            if let Some(parent) = path.parent() {
                let _ = fs::remove_dir(parent);
            }
        }
    }
    Ok(retired)
}

pub fn topic_snapshot(
    paths: &StorePaths,
    project: &Path,
    members: &[LightRecord],
    title: &str,
) -> Result<(PathBuf, bool, Vec<PathBuf>), ExportError> {
    let (_proj, root) = source_root(&paths.home, project)?;
    let mut parts = Vec::with_capacity(members.len());
    for r in members {
        parts.push(session_data(paths, &r.tool, &r.id, Some(r))?);
    }
    let ids: Vec<String> = parts
        .iter()
        .map(|(r, _, _, _)| format!("{}:{}", r.tool, r.id))
        .collect();
    let rev_sessions: Vec<Value> = parts
        .iter()
        .map(|(r, cwd, t, tx)| {
            json!({
                "tool": r.tool,
                "session": r.id,
                "cwd": cwd,
                "title": t,
                "transcript": tx,
            })
        })
        .collect();
    let revision = revision_hash(&json!({
        "title": title,
        "sessions": rev_sessions,
    }));
    let key = topic_key(members);
    let folder = folder_under(&root, &["topic", &key])?;
    let newest = members.last().unwrap();
    let dirs_set: BTreeSet<String> = parts
        .iter()
        .filter_map(|(_, cwd, _, _)| cwd.as_ref().filter(|s| !s.is_empty()).cloned())
        .collect();
    let dirs: Vec<String> = dirs_set.into_iter().collect();

    let fields = [
        FrontField::Str("kind", TOPIC_KIND.to_string()),
        FrontField::Str("title", title.to_string()),
        FrontField::StrList("source_sessions", ids),
        FrontField::StrList("source_directories", dirs),
        FrontField::Str("source_revision", revision),
        FrontField::Str("content_scope", "user_assistant_text".to_string()),
        FrontField::Str(
            "resume_command",
            format!("cw resume {} {}", newest.tool, newest.id),
        ),
    ];

    let mut lines = vec![
        format!("# {title}\n"),
        format!(
            "> Topic snapshot: {} sessions that continue one another \
             (cw handoffs, Claude /clear, codex forks), oldest first. They are one \
             line of work merged into one source, not independent evidence: a later \
             session restates and revises the earlier ones. User and assistant text \
             only; reasoning and tool calls/results are excluded. cw replaces this \
             file when any of them changes.\n",
            parts.len()
        ),
        format!(
            "Continue the newest: `cw resume {} {}`\n",
            newest.tool, newest.id
        ),
        "## Sessions\n".to_string(),
    ];
    for (idx, (r, cwd, t, _)) in parts.iter().enumerate() {
        let mut item = format!("{}. {} `{}` — {t}", idx + 1, r.tool, r.id);
        if let Some(c) = cwd.as_ref().filter(|s| !s.is_empty()) {
            item.push_str(&format!(" — `{c}`"));
        }
        lines.push(item);
    }
    for (idx, (r, _, t, tx)) in parts.iter().enumerate() {
        lines.push(format!(
            "\n## Session {}/{} · {} · {t}\n\nView: `cw show {} {}`\n\n{}",
            idx + 1,
            parts.len(),
            r.tool,
            r.tool,
            r.id,
            topic_part(tx).trim_end()
        ));
    }

    let doc = format_document(&fields, &format!("{}\n", lines.join("\n")));
    let (target, written) = write_snapshot(paths, &folder, TOPIC_NAME, &doc, "topic", &key)?;
    let retired = retire_topic_superseded(paths, &root, members, &target)?;
    Ok((target, written, retired))
}

#[derive(Debug, Clone)]
pub struct ExportUnit {
    pub members: Vec<LightRecord>,
    pub title: String,
    pub cwds: Vec<Option<String>>,
    pub turns: Vec<Option<usize>>,
}

#[derive(Debug, Default, Clone)]
pub struct ExportSkipped {
    pub live: usize,
    pub recent: usize,
    pub short: usize,
    pub tool: usize,
    pub empty: usize,
}

fn under_dir(cwd: Option<&str>, root: &Path) -> bool {
    let Some(c) = cwd.filter(|s| !s.is_empty() && *s != "?") else {
        return false;
    };
    let p = real_path(Path::new(c));
    p.starts_with(root)
}

fn topic_title(members: &[LightRecord], titles: &[String]) -> String {
    let cleaned: Vec<String> = titles
        .iter()
        .map(|t| without_inherited_mark(t).to_string())
        .collect();
    let known: Vec<String> = cleaned
        .iter()
        .filter(|t| !t.is_empty() && t.as_str() != "(no title)")
        .cloned()
        .collect();
    let pool = if known.is_empty() { cleaned } else { known };
    if pool.is_empty() {
        return members
            .first()
            .map(|r| r.id.clone())
            .unwrap_or_else(|| "topic".to_string());
    }
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for s in &pool {
        *counts.entry(s.as_str()).or_insert(0) += 1;
    }
    let mut best = pool[pool.len() - 1].as_str();
    let mut best_count = *counts.get(best).unwrap_or(&0);
    for s in pool.iter().rev() {
        let c = *counts.get(s.as_str()).unwrap_or(&0);
        if c > best_count {
            best = s.as_str();
            best_count = c;
        }
    }
    best.to_string()
}

pub fn ts_of(r: &LightRecord) -> f64 {
    note::ts_secs(r)
}

fn build_unit(paths: &StorePaths, group: Vec<LightRecord>) -> (Option<ExportUnit>, usize) {
    let mut sorted = group;
    sorted.sort_by(|a, b| {
        ts_of(a)
            .partial_cmp(&ts_of(b))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let total_len = sorted.len();
    let mut members = Vec::new();
    let mut titles = Vec::new();
    let mut cwds = Vec::new();
    let mut turns = Vec::new();
    let mut tool_skipped = 0usize;

    for r in sorted {
        let (title, cwd) = resolved(paths, &r);
        let is_tool = crate::stores::is_tool_started(paths, &r, &title)
            || TOOL_STARTED_TITLES.contains(&title.as_str());
        if is_tool {
            tool_skipped += 1;
            continue;
        }
        let n = session_turns(paths, &r);
        if n == Some(0) && total_len > 1 {
            continue;
        }
        titles.push(if title.is_empty() {
            r.id.clone()
        } else {
            title
        });
        members.push(r);
        cwds.push(cwd);
        turns.push(n);
    }
    if members.is_empty() {
        return (None, tool_skipped);
    }
    let t = topic_title(&members, &titles);
    (
        Some(ExportUnit {
            members,
            title: t,
            cwds,
            turns,
        }),
        tool_skipped,
    )
}

fn grouped_records(paths: &StorePaths, records: Vec<LightRecord>) -> Vec<Vec<LightRecord>> {
    let refs: Vec<&LightRecord> = records.iter().collect();
    let gmap = link_groups(paths, &refs);
    let mut buckets: HashMap<usize, Vec<LightRecord>> = HashMap::new();
    let mut order: Vec<usize> = Vec::new();
    for r in records {
        let gid = *gmap.get(&(r.tool.clone(), r.id.clone())).unwrap_or(&0);
        if !buckets.contains_key(&gid) {
            order.push(gid);
        }
        buckets.entry(gid).or_default().push(r);
    }
    order
        .into_iter()
        .filter_map(|gid| buckets.remove(&gid))
        .collect()
}

fn last_active(r: &LightRecord) -> f64 {
    let t = ts_of(r);
    if t > 0.0 {
        return t;
    }
    r.path.as_deref().map(file_mtime_secs).unwrap_or(0.0)
}

fn has_role_text(paths: &StorePaths, r: &LightRecord) -> bool {
    let Some((_, transcript)) = session_handoff_details(paths, &r.tool, &r.id) else {
        return true;
    };
    transcript
        .lines()
        .any(|line| line == "## User" || line == "## Assistant")
}

pub fn pick_sessions(
    paths: &StorePaths,
    since_seconds: Option<f64>,
    under: Option<&Path>,
    quiet_seconds: Option<f64>,
) -> (Vec<ExportUnit>, ExportSkipped, Vec<LightRecord>) {
    let now = now_epoch_secs();
    let cutoff = since_seconds.map(|s| now - s).unwrap_or(0.0);
    let root = under.map(|u| real_path(&expand_user_path(&u.to_string_lossy(), &paths.home)));
    let quiet_cutoff = quiet_seconds.map(|q| now - q).unwrap_or(0.0);

    let candidates = search::gather_candidates(paths, None, false);
    let mut picked = Vec::new();
    let mut empty = Vec::new();
    let mut skipped = ExportSkipped::default();

    for group in grouped_records(paths, candidates) {
        if cutoff > 0.0 && !group.iter().any(|r| ts_of(r) == 0.0 || ts_of(r) >= cutoff) {
            continue;
        }
        let (unit_opt, started_tool) = build_unit(paths, group);
        let Some(mut unit) = unit_opt else {
            if root.is_none() {
                skipped.tool += started_tool;
            }
            continue;
        };
        if let Some(ref root_dir) = root {
            if !unit.cwds.iter().any(|c| under_dir(c.as_deref(), root_dir)) {
                continue;
            }
        }
        skipped.tool += started_tool;

        if unit.members.iter().any(|r| rename::is_live(paths, r)) {
            skipped.live += unit.members.len();
            continue;
        }
        if quiet_cutoff > 0.0 && unit.members.iter().any(|r| last_active(r) > quiet_cutoff) {
            skipped.recent += unit.members.len();
            continue;
        }
        let known: Vec<usize> = unit.turns.iter().flatten().copied().collect();
        if known.len() == unit.turns.len() && known.iter().sum::<usize>() < note::MIN_TURNS {
            skipped.short += unit.members.len();
            continue;
        }

        let mut non_hollow = Vec::new();
        let mut hollow = Vec::new();
        for r in std::mem::take(&mut unit.members) {
            if has_role_text(paths, &r) {
                non_hollow.push(r);
            } else {
                hollow.push(r);
            }
        }
        if !hollow.is_empty() {
            skipped.empty += hollow.len();
            empty.extend(hollow);
            if non_hollow.is_empty() {
                continue;
            }
            let titles: Vec<String> = non_hollow.iter().map(|r| resolved(paths, r).0).collect();
            unit.title = topic_title(&non_hollow, &titles);
        }
        unit.members = non_hollow;
        picked.push(unit);
    }

    picked.sort_by(|a, b| {
        let ma = a.members.iter().map(ts_of).fold(0.0f64, f64::max);
        let mb = b.members.iter().map(ts_of).fold(0.0f64, f64::max);
        mb.partial_cmp(&ma).unwrap_or(std::cmp::Ordering::Equal)
    });
    (picked, skipped, empty)
}

pub fn retire_sessions(
    paths: &StorePaths,
    project: &Path,
    records: &[LightRecord],
) -> Result<Vec<PathBuf>, ExportError> {
    let (_proj, root) = source_root(&paths.home, project)?;
    let mut retired = Vec::new();
    for r in records {
        let slug = slug_for(&r.id);
        let path = folder_under(&root, &[&r.tool, &slug])?.join(SNAPSHOT_NAME);
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            continue;
        }
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        if !is_snapshot(&text.replace("\r\n", "\n")) {
            continue;
        }
        keep_revision(paths, &path, &r.tool, &slug);
        if fs::remove_file(&path).is_ok() {
            retired.push(path.clone());
            if let Some(parent) = path.parent() {
                let _ = fs::remove_dir(parent);
            }
        }
    }
    Ok(retired)
}

pub fn topic_of(paths: &StorePaths, tool: &str, sid: &str) -> Option<ExportUnit> {
    let records = search::gather_candidates(paths, None, false);
    for group in grouped_records(paths, records) {
        if group.iter().any(|r| r.tool == tool && r.id == sid) {
            let (unit_opt, _) = build_unit(paths, group);
            if let Some(unit) = unit_opt {
                if unit.members.iter().any(|r| r.tool == tool && r.id == sid) {
                    return Some(unit);
                }
            }
        }
    }
    None
}

pub fn export_unit(
    paths: &StorePaths,
    project: &Path,
    unit: &ExportUnit,
    got: Option<&(HashMap<String, Value>, String)>,
) -> Result<(PathBuf, bool, Vec<PathBuf>), ExportError> {
    if let Some((meta, body)) = got {
        return note_snapshot(paths, project, unit, meta, body);
    }
    if unit.members.len() > 1 {
        return topic_snapshot(paths, project, &unit.members, &unit.title);
    }
    let r = &unit.members[0];
    let (target, written) = snapshot(paths, project, &r.tool, &r.id, Some(r))?;
    Ok((target, written, Vec::new()))
}

pub type NotesState = (
    HashMap<String, crate::vault_index::SessionNote>,
    Vec<(f64, HashSet<String>, HashMap<String, Value>, String)>,
);

pub fn notes_state(vault: &Path) -> NotesState {
    let mut topics = Vec::new();
    for dir in note::sorted_subdirs(vault) {
        for path in note::sorted_md_files(&dir) {
            if path.file_name().and_then(|n| n.to_str()) == Some(note::INDEX_NAME) {
                continue;
            }
            let Some((meta, body)) = read_note(&path, "topic_key") else {
                continue;
            };
            let noted_raw = meta
                .get("noted")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            let noted = crate::vault_index::parse_local_hm(noted_raw)
                .unwrap_or_else(|| file_mtime_secs(&path));
            let sids: HashSet<String> = meta
                .get("sessions")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|x| x.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            topics.push((noted, sids, meta, body));
        }
    }
    (session_notes(Some(vault)), topics)
}

pub fn fresh_note(
    unit: &ExportUnit,
    state: &NotesState,
) -> Option<(HashMap<String, Value>, String)> {
    let (singles, topics) = state;
    if unit.members.len() == 1 {
        let r = &unit.members[0];
        let got = singles.get(&r.id)?;
        if is_stale(Some(r), got.noted) {
            return None;
        }
        return read_note(&got.path, "session");
    }
    let ids: HashSet<String> = unit.members.iter().map(|r| r.id.clone()).collect();
    let best = topics
        .iter()
        .max_by_key(|t| t.1.intersection(&ids).count())?;
    if !ids.is_subset(&best.1) {
        return None;
    }
    let member_refs: Vec<&LightRecord> = unit.members.iter().collect();
    let entry = crate::vault_index::TopicNoteEntry {
        noted: best.0,
        sessions: best.1.clone(),
    };
    if topic_note_is_stale(&member_refs, &entry) {
        return None;
    }
    Some((best.2.clone(), best.3.clone()))
}

type NoteDoc = (HashMap<String, Value>, String);
type NoteWriteResult = Result<(NoteDoc, PathBuf), ExportError>;

pub fn write_note(
    paths: &StorePaths,
    unit: &ExportUnit,
    vault: &Path,
    judge: &str,
    judge_explicit: bool,
) -> NoteWriteResult {
    if unit.members.len() == 1 {
        let path_opt = note::note_one(paths, &unit.members[0], vault, judge, judge_explicit);
        let Some(path) = path_opt else {
            return Err(ExportError::new("no note could be written (see above)"));
        };
        let got = read_note(&path, "session")
            .ok_or_else(|| ExportError::new("no note could be written (see above)"))?;
        Ok((got, path))
    } else {
        let mut newest_first = unit.members.clone();
        newest_first.sort_by(|a, b| {
            ts_of(b)
                .partial_cmp(&ts_of(a))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let path_opt = note::note_topic(paths, &newest_first, vault, judge, judge_explicit);
        let Some(path) = path_opt else {
            return Err(ExportError::new("no note could be written (see above)"));
        };
        let got = read_note(&path, "topic_key")
            .ok_or_else(|| ExportError::new("no note could be written (see above)"))?;
        Ok((got, path))
    }
}

pub fn write_notes(
    paths: &StorePaths,
    units: &[ExportUnit],
    vault: &Path,
    judge: &str,
    judge_explicit: bool,
    prog: &str,
) -> (HashMap<usize, NoteDoc>, Vec<(usize, ExportError)>) {
    let results: Vec<NoteWriteResult> =
        if units.len() <= 1 {
            units
                .iter()
                .map(|u| write_note(paths, u, vault, judge, judge_explicit))
                .collect()
        } else {
            let mut out: Vec<Option<NoteWriteResult>> = vec![None; units.len()];
            let next_idx = std::sync::atomic::AtomicUsize::new(0);
            let workers = note::WORKERS.min(units.len()).max(1);
            let slots: Vec<std::sync::Mutex<Option<NoteWriteResult>>> = (0..units.len())
                .map(|_| std::sync::Mutex::new(None))
                .collect();
            std::thread::scope(|s| {
                for _ in 0..workers {
                    s.spawn(|| loop {
                        let i = next_idx.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        if i >= units.len() {
                            break;
                        }
                        let res = write_note(paths, &units[i], vault, judge, judge_explicit);
                        *slots[i].lock().unwrap() = Some(res);
                    });
                }
            });
            for (slot, dest) in slots.into_iter().zip(out.iter_mut()) {
                *dest = slot.into_inner().unwrap();
            }
            out.into_iter().map(|o| o.unwrap()).collect()
        };

    let mut notes = HashMap::new();
    let mut failed = Vec::new();
    let mut written = Vec::new();
    for (idx, (unit, res)) in units.iter().zip(results).enumerate() {
        match res {
            Ok((got, path)) => {
                println!("noted: {}", path.display());
                let _ = std::io::stdout().flush();
                notes.insert(idx, got);
                written.push(path);
            }
            Err(err) => {
                let r = unit.members.last().unwrap();
                eprintln!("{prog}: {} {}: {err}", r.tool, r.id);
                failed.push((idx, err));
            }
        }
    }
    note::index_folders_of(&written);
    (notes, failed)
}

pub fn note_snapshot(
    paths: &StorePaths,
    project: &Path,
    unit: &ExportUnit,
    meta: &HashMap<String, Value>,
    body: &str,
) -> Result<(PathBuf, bool, Vec<PathBuf>), ExportError> {
    let (_proj, root) = source_root(&paths.home, project)?;
    let text = note_text(body);
    let title = &unit.title;
    let tools_set: BTreeSet<String> = unit.members.iter().map(|r| r.tool.clone()).collect();
    let tools: Vec<String> = tools_set.into_iter().collect();
    let updated_or_noted = meta
        .get("updated")
        .or_else(|| meta.get("noted"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let date: String = updated_or_noted.chars().take(10).collect();
    let newest = unit
        .members
        .iter()
        .max_by(|a, b| {
            ts_of(a)
                .partial_cmp(&ts_of(b))
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .unwrap();
    let session_ids: Vec<String> = unit
        .members
        .iter()
        .map(|r| format!("{}:{}", r.tool, r.id))
        .collect();
    let revision = revision_hash(&json!({
        "title": title,
        "note": text,
        "sessions": session_ids,
    }));

    let cwd_meta = meta
        .get("cwd")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    let (folder, name, hist_tool, hist_slug, fields): (
        PathBuf,
        &str,
        String,
        String,
        Vec<FrontField>,
    ) = if unit.members.len() > 1 {
        let key = topic_key(&unit.members);
        let f = folder_under(&root, &["topic", &key])?;
        let dirs = if cwd_meta.is_empty() {
            Vec::new()
        } else {
            vec![cwd_meta]
        };
        let flds = vec![
            FrontField::Str("kind", TOPIC_KIND.to_string()),
            FrontField::Str("title", title.clone()),
            FrontField::StrList("source_sessions", session_ids),
            FrontField::StrList("source_directories", dirs),
            FrontField::StrList("tools", tools),
            FrontField::Str("date", date),
            FrontField::Str("source_revision", revision),
            FrontField::Str("content_scope", "cw_note".to_string()),
            FrontField::Str(
                "resume_command",
                format!("cw resume {} {}", newest.tool, newest.id),
            ),
        ];
        (f, TOPIC_NAME, "topic".to_string(), key, flds)
    } else {
        let r = &unit.members[0];
        let slug = slug_for(&r.id);
        let f = folder_under(&root, &[&r.tool, &slug])?;
        fs::create_dir_all(&f)
            .map_err(|e| ExportError::new(format!("could not create export folder: {e}")))?;
        clear_old_revisions(paths, &f, &r.tool, &slug);
        let flds = vec![
            FrontField::Str("kind", SESSION_KIND.to_string()),
            FrontField::Str("title", title.clone()),
            FrontField::Str("source_tool", r.tool.clone()),
            FrontField::Str("source_session", r.id.clone()),
            FrontField::Str("source_directory", cwd_meta),
            FrontField::StrList("tools", tools),
            FrontField::Str("date", date),
            FrontField::Str("source_revision", revision),
            FrontField::Str("content_scope", "cw_note".to_string()),
            FrontField::Str("view_command", format!("cw show {} {}", r.tool, r.id)),
            FrontField::Str("resume_command", format!("cw resume {} {}", r.tool, r.id)),
        ];
        (f, SNAPSHOT_NAME, r.tool.clone(), slug, flds)
    };

    let doc = format_document(&fields, &format!("# {title}\n\n{text}\n"));
    let (target, written) = write_snapshot(paths, &folder, name, &doc, &hist_tool, &hist_slug)?;
    let retired = if unit.members.len() > 1 {
        retire_topic_superseded(paths, &root, &unit.members, &target)?
    } else {
        Vec::new()
    };
    Ok((target, written, retired))
}

fn describe_unit(unit: &ExportUnit) -> String {
    if unit.members.len() == 1 {
        let r = &unit.members[0];
        format!("{:<8} {}  {}", r.tool, r.id, unit.title)
    } else {
        let tools = unit
            .members
            .iter()
            .map(|r| {
                let short =
                    r.id.strip_prefix("session_")
                        .or_else(|| r.id.strip_prefix("sess_"))
                        .or_else(|| r.id.strip_prefix("ses_"))
                        .unwrap_or(&r.id);
                let s8: String = short.chars().take(8).collect();
                format!("{} {s8}", r.tool)
            })
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "{:<8} {} sessions  {}  ({tools})",
            "topic",
            unit.members.len(),
            unit.title
        )
    }
}

pub struct ExportAllOpts {
    pub since: Option<String>,
    pub older_than: Option<String>,
    pub cwd: Option<String>,
    pub content: String,
    pub judge: Option<String>,
    pub dry_run: bool,
    pub yes: bool,
    pub llm_wiki: PathBuf,
    pub project_id: Option<String>,
}

pub fn export_all(
    paths: &StorePaths,
    opts: &ExportAllOpts,
    client: Option<&WikiClient>,
) -> Result<i32, ExportError> {
    let since = match opts.since.as_deref() {
        Some(raw) => Some(
            parse_since(raw)
                .ok_or_else(|| ExportError::new("--since takes a span like 30m, 12h, 7d or 2w"))?,
        ),
        None => None,
    };
    let quiet = match opts.older_than.as_deref() {
        Some(raw) => {
            let q = parse_since(raw).ok_or_else(|| {
                ExportError::new("--older-than takes a span like 30m, 12h, 7d or 2w")
            })?;
            if let Some(s) = since {
                if q >= s {
                    return Err(ExportError::new(format!(
                        "--older-than {raw} leaves nothing of --since {}",
                        opts.since.as_deref().unwrap_or("")
                    )));
                }
            }
            Some(q)
        }
        None => None,
    };

    source_root(&paths.home, &opts.llm_wiki)?;
    let cwd_path = opts.cwd.as_deref().map(Path::new);
    let (picked, skipped, empty) = pick_sessions(paths, since, cwd_path, quiet);

    let mut window = opts
        .since
        .as_deref()
        .filter(|_| since.is_some())
        .map(|s| format!(" from the last {s}"))
        .unwrap_or_default();
    if let (Some(_), Some(ot)) = (quiet, opts.older_than.as_deref()) {
        window.push_str(&format!(" quiet for {ot}"));
    }
    let scope = opts
        .cwd
        .as_deref()
        .map(|c| format!(" under {c}"))
        .unwrap_or_default();
    let sessions_in: usize = picked.iter().map(|u| u.members.len()).sum();
    let topics = picked.iter().filter(|u| u.members.len() > 1).count();
    let merged = if topics > 0 {
        format!(", {topics} of them topics merging several sessions")
    } else {
        String::new()
    };
    let recent_msg = match (quiet, opts.older_than.as_deref()) {
        (Some(_), Some(ot)) => format!("{} active within {ot}, ", skipped.recent),
        _ => String::new(),
    };
    eprintln!(
        "cw export: {} sources from {sessions_in} sessions{window}{scope}{merged} \
         (skipping {} live, {recent_msg}{} under {} turns, {} tool-started, {} with no text)",
        picked.len(),
        skipped.live,
        skipped.short,
        note::MIN_TURNS,
        skipped.tool,
        skipped.empty
    );

    let mut notes: HashMap<usize, (HashMap<String, Value>, String)> = HashMap::new();
    let mut need_indices: Vec<usize> = Vec::new();
    let mut vault: Option<PathBuf> = None;

    if opts.content == CONTENT_NOTES && !picked.is_empty() {
        let v = paths.resolve_vault_dir(None, "cw export").map_err(|_| {
            ExportError::new("no vault for the notes; set CW_VAULT, or pass --content transcript")
        })?;
        let state = notes_state(&v);
        for (idx, unit) in picked.iter().enumerate() {
            if let Some(got) = fresh_note(unit, &state) {
                notes.insert(idx, got);
            } else {
                need_indices.push(idx);
            }
        }
        if !need_indices.is_empty() {
            eprintln!(
                "cw export: {} of them need a note written first (one judge call each, {})",
                need_indices.len(),
                opts.judge.as_deref().unwrap_or("default judge")
            );
        }
        vault = Some(v);
    }

    if opts.dry_run {
        let need_set: HashSet<usize> = need_indices.iter().copied().collect();
        for (idx, unit) in picked.iter().enumerate() {
            let suffix = if need_set.contains(&idx) {
                "  (+note)"
            } else {
                ""
            };
            println!("{}{suffix}", describe_unit(unit));
        }
        return Ok(0);
    }

    if picked.is_empty() && empty.is_empty() {
        return Ok(0);
    }

    let calls = if need_indices.is_empty() {
        String::new()
    } else {
        format!(" after {} judge calls for notes", need_indices.len())
    };
    if !opts.yes {
        let q = format!(
            "Export up to {} sources into {}{calls}? Each new or changed one is an LLM Wiki ingest. [y/N] ",
            picked.len(),
            opts.llm_wiki.display()
        );
        if !confirm_prompt(&q) {
            eprintln!("cw export: nothing exported (pass -y to skip this question)");
            return Ok(1);
        }
    }

    let mut exported_count = 0usize;
    let mut unchanged_count = 0usize;
    let mut failed_count = 0usize;
    let mut retired_count = 0usize;

    if !need_indices.is_empty() {
        let v = vault.as_ref().unwrap();
        let need_units: Vec<ExportUnit> = need_indices.iter().map(|&i| picked[i].clone()).collect();
        let judge_name = opts.judge.as_deref().unwrap_or(DEFAULT_JUDGE);
        let (written_notes, failed_notes) = write_notes(
            paths,
            &need_units,
            v,
            judge_name,
            opts.judge.is_some(),
            "cw export",
        );
        for (local_i, got) in written_notes {
            notes.insert(need_indices[local_i], got);
        }
        failed_count += failed_notes.len();
    }

    for (idx, unit) in picked.iter().enumerate() {
        if opts.content == CONTENT_NOTES && !notes.contains_key(&idx) {
            continue;
        }
        match export_unit(paths, &opts.llm_wiki, unit, notes.get(&idx)) {
            Ok((target, written, retired)) => {
                for path in &retired {
                    println!("retired: {}", path.display());
                    let _ = std::io::stdout().flush();
                }
                retired_count += retired.len();
                if written {
                    exported_count += 1;
                    println!("exported: {}", target.display());
                    let _ = std::io::stdout().flush();
                } else {
                    unchanged_count += 1;
                }
            }
            Err(exc) => {
                failed_count += 1;
                let r = unit.members.last().unwrap();
                eprintln!("cw export: {} {}: {exc}", r.tool, r.id);
            }
        }
    }

    match retire_sessions(paths, &opts.llm_wiki, &empty) {
        Ok(hollow) => {
            for path in &hollow {
                println!("retired: {}", path.display());
                let _ = std::io::stdout().flush();
            }
            retired_count += hollow.len();
        }
        Err(exc) => {
            eprintln!("cw export: sources of sessions with no text left in place: {exc}");
        }
    }

    let retired_msg = if retired_count > 0 {
        format!(", {retired_count} superseded sources retired")
    } else {
        String::new()
    };
    eprintln!(
        "cw export: {exported_count} exported, {unchanged_count} unchanged, {failed_count} failed{retired_msg}"
    );

    if let Some(c) = client {
        if let Err(exc) = c.rescan(&opts.llm_wiki, opts.project_id.as_deref()) {
            eprintln!("cw export: {exc}");
            eprintln!(
                "The snapshots are saved. Run the same command again once the API answers: unchanged sources are left alone and the rescan is sent."
            );
            return Ok(1);
        }
        println!(
            "LLM Wiki source rescan accepted; check the app for ingest progress. Generated wiki pages are not verified by this command."
        );
    }

    Ok(if failed_count > 0 { 1 } else { 0 })
}

const EXPORT_USAGE: &str = "\
usage: cw export [-h] [--all] [--since SPAN] [--older-than SPAN] [--cwd [DIR]]
                 [--content {notes,transcript}] [--judge JUDGE] [--dry-run]
                 [-y] --llm-wiki DIR [--rescan] [--api-url API_URL]
                 [--project-id PROJECT_ID]
                 [selection ...]";

const EXPORT_HELP: &str = "\
Export a versioned conversation to LLM Wiki

positional arguments:
  selection             row number or <tool> <session-id-or-prefix>

options:
  -h, --help            show this help message and exit
  --all                 every local session (skipping live and short ones);
                        unchanged ones are left alone
  --since SPAN          with --all: only sessions active in the last
                        30m/12h/7d/2w
  --older-than SPAN     with --all: only topics quiet for at least SPAN, so a
                        session about to be continued does not go in alone
                        first
  --cwd [DIR]           with --all: only sessions started in DIR or below
                        (default: current directory)
  --content {notes,transcript}
                        what a source holds: the session's or topic's cw note
                        (default; one is written first when missing or
                        behind), or the raw transcript
  --judge JUDGE         with --content notes: the tool that writes missing
                        notes
  --dry-run             with --all: list what would be exported
  -y, --yes             with --all: do not ask before exporting
  --llm-wiki DIR        existing LLM Wiki project folder
  --rescan              request local LLM Wiki source rescan after export
  --api-url API_URL
  --project-id PROJECT_ID
                        optional API project ID, verified against the folder";

fn export_arg_error(msg: &str) -> i32 {
    eprintln!("{EXPORT_USAGE}");
    eprintln!("cw export: error: {msg}");
    2
}

pub fn cmd_export(paths: &StorePaths, args: &[String]) -> i32 {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("{EXPORT_USAGE}\n\n{EXPORT_HELP}");
        return 0;
    }

    let mut selection: Vec<String> = Vec::new();
    let mut all_flag = false;
    let mut since: Option<String> = None;
    let mut older_than: Option<String> = None;
    let mut cwd_opt: Option<String> = None;
    let mut content = CONTENT_NOTES.to_string();
    let mut judge: Option<String> = None;
    let mut dry_run = false;
    let mut yes = false;
    let mut llm_wiki: Option<String> = None;
    let mut rescan = false;
    let mut api_url = API_URL.to_string();
    let mut project_id: Option<String> = None;

    let mut i = 0usize;
    while i < args.len() {
        let a = &args[i];
        match a.as_str() {
            "--all" => {
                all_flag = true;
                i += 1;
            }
            "--dry-run" => {
                dry_run = true;
                i += 1;
            }
            "-y" | "--yes" => {
                yes = true;
                i += 1;
            }
            "--rescan" => {
                rescan = true;
                i += 1;
            }
            "--since" => {
                let Some(val) = args.get(i + 1) else {
                    return export_arg_error("argument --since: expected one argument");
                };
                since = Some(val.clone());
                i += 2;
            }
            "--older-than" => {
                let Some(val) = args.get(i + 1) else {
                    return export_arg_error("argument --older-than: expected one argument");
                };
                older_than = Some(val.clone());
                i += 2;
            }
            "--cwd" => {
                if let Some(next) = args.get(i + 1) {
                    if !next.starts_with('-') {
                        cwd_opt = Some(next.clone());
                        i += 2;
                        continue;
                    }
                }
                cwd_opt = Some(
                    env::current_dir()
                        .unwrap_or_else(|_| PathBuf::from("."))
                        .to_string_lossy()
                        .into_owned(),
                );
                i += 1;
            }
            "--content" => {
                let Some(val) = args.get(i + 1) else {
                    return export_arg_error("argument --content: expected one argument");
                };
                if val != CONTENT_NOTES && val != CONTENT_TRANSCRIPT {
                    return export_arg_error(&format!(
                        "argument --content: invalid choice: '{val}' (choose from 'notes', 'transcript')"
                    ));
                }
                content = val.clone();
                i += 2;
            }
            "--judge" => {
                let Some(val) = args.get(i + 1) else {
                    return export_arg_error("argument --judge: expected one argument");
                };
                judge = Some(val.clone());
                i += 2;
            }
            "--llm-wiki" => {
                let Some(val) = args.get(i + 1) else {
                    return export_arg_error("argument --llm-wiki: expected one argument");
                };
                llm_wiki = Some(val.clone());
                i += 2;
            }
            "--api-url" => {
                let Some(val) = args.get(i + 1) else {
                    return export_arg_error("argument --api-url: expected one argument");
                };
                api_url = val.clone();
                i += 2;
            }
            "--project-id" => {
                let Some(val) = args.get(i + 1) else {
                    return export_arg_error("argument --project-id: expected one argument");
                };
                project_id = Some(val.clone());
                i += 2;
            }
            _ if a.starts_with('-') => {
                return export_arg_error(&format!("unrecognized arguments: {a}"));
            }
            _ => {
                selection.push(a.clone());
                i += 1;
            }
        }
    }

    let Some(wiki_raw) = llm_wiki else {
        return export_arg_error("the following arguments are required: --llm-wiki");
    };
    if project_id.is_some() && !rescan {
        return export_arg_error("--project-id requires --rescan");
    }
    if all_flag && !selection.is_empty() {
        return export_arg_error(
            "--all picks the sessions itself; drop the row/session, or drop --all",
        );
    }
    if !all_flag {
        if selection.is_empty() {
            return export_arg_error(
                "select a row number or <tool> <session-id-or-prefix>, or pass --all",
            );
        }
        let mut bad = Vec::new();
        if since.is_some() {
            bad.push("--since");
        }
        if older_than.is_some() {
            bad.push("--older-than");
        }
        if cwd_opt.is_some() {
            bad.push("--cwd");
        }
        if dry_run {
            bad.push("--dry-run");
        }
        if yes {
            bad.push("-y");
        }
        if !bad.is_empty() {
            return export_arg_error(&format!("{} only applies with --all", bad.join(", ")));
        }
    }

    let token = env::var(TOKEN_ENV).unwrap_or_default();

    if all_flag {
        let client = if rescan && !dry_run {
            match WikiClient::new(&api_url, &token) {
                Ok(c) => Some(c),
                Err(exc) => {
                    eprintln!("cw export: {exc}");
                    return 1;
                }
            }
        } else {
            None
        };
        let opts = ExportAllOpts {
            since,
            older_than,
            cwd: cwd_opt,
            content,
            judge,
            dry_run,
            yes,
            llm_wiki: PathBuf::from(wiki_raw),
            project_id,
        };
        return match export_all(paths, &opts, client.as_ref()) {
            Ok(rc) => rc,
            Err(exc) => {
                eprintln!("cw export: {exc}");
                1
            }
        };
    }

    let wiki_path = PathBuf::from(&wiki_raw);
    let mut target: Option<PathBuf> = None;
    let res = (|| -> Result<(), ExportError> {
        let (tool, sid) = resolve_selection(paths, &selection)?;
        let client = if rescan {
            Some(WikiClient::new(&api_url, &token)?)
        } else {
            None
        };
        let mut unit = topic_of(paths, &tool, &sid);
        if let Some(ref u) = unit {
            if u.members.len() > 1 {
                eprintln!(
                    "cw export: {tool} {sid} continues or is continued by {} other sessions; exporting the topic \"{}\" as one source",
                    u.members.len() - 1,
                    u.title
                );
            }
        }
        let mut got: Option<(HashMap<String, Value>, String)> = None;
        if content == CONTENT_NOTES {
            source_root(&paths.home, &wiki_path)?;
            if unit.is_none() {
                let rec = find_record(paths, &tool, &sid)
                    .ok_or_else(|| ExportError::new("session no longer exists"))?;
                let (title, _) = resolved(paths, &rec);
                unit = Some(ExportUnit {
                    members: vec![rec],
                    title: if title.is_empty() { sid.clone() } else { title },
                    cwds: vec![],
                    turns: vec![],
                });
            }
            let v = paths.resolve_vault_dir(None, "cw export").map_err(|_| {
                ExportError::new(
                    "no vault for the notes; set CW_VAULT, or pass --content transcript",
                )
            })?;
            let u = unit.as_ref().unwrap();
            let state = notes_state(&v);
            got = fresh_note(u, &state);
            if got.is_none() {
                eprintln!("cw export: writing the note first (one judge call)");
                let (written_got, path) = write_note(
                    paths,
                    u,
                    &v,
                    judge.as_deref().unwrap_or(DEFAULT_JUDGE),
                    judge.is_some(),
                )?;
                note::index_folders_of(std::slice::from_ref(&path));
                eprintln!("noted: {}", path.display());
                got = Some(written_got);
            }
        }

        let (t, created, retired) =
            if got.is_some() || unit.as_ref().is_some_and(|u| u.members.len() > 1) {
                export_unit(paths, &wiki_path, unit.as_ref().unwrap(), got.as_ref())?
            } else {
                let (t, c) = snapshot(paths, &wiki_path, &tool, &sid, None)?;
                (t, c, Vec::new())
            };
        target = Some(t.clone());
        for p in retired {
            println!("retired: {}", p.display());
        }
        println!(
            "{}: {}",
            if created { "exported" } else { "unchanged" },
            t.display()
        );
        if let Some(c) = client {
            c.rescan(&wiki_path, project_id.as_deref())?;
            println!(
                "LLM Wiki source rescan accepted; check the app for ingest progress. Generated wiki pages are not verified by this command."
            );
        }
        Ok(())
    })();

    if let Err(exc) = res {
        eprintln!("cw export: {exc}");
        if target.is_some() {
            eprintln!(
                "The local snapshot is saved. Import it in LLM Wiki, or retry --rescan with a compatible API and its matching token."
            );
        }
        return 1;
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_standard_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn slug_sanitizes_and_hashes_paths() {
        assert_eq!(slug_for("saved-123"), "saved-123");
        let s = slug_for("../../escape");
        assert!(!s.contains(".."));
        assert!(!s.contains('/'));
        assert!(s.starts_with("escape-"));
    }

    #[test]
    fn wiki_client_rejects_non_loopback() {
        assert!(WikiClient::new("http://example.com:19828", "").is_err());
        assert!(WikiClient::new("http://127.0.0.1:19828?foo=1", "").is_err());
        assert!(WikiClient::new("http://user:pw@127.0.0.1:19828", "").is_err());
        assert!(WikiClient::new("http://127.0.0.1:19828/api/v1", "tok").is_ok());
        assert!(WikiClient::new("http://[::1]:19828", "").is_ok());
    }

    #[test]
    fn note_text_strips_transcript_pointers() {
        let body = "原文 / Transcript: `cw show claude 123`\n\n## 做了什么\n- x\n";
        assert_eq!(note_text(body), "## 做了什么\n- x");

        let topic =
            "原文 / Transcripts:\n\n- `cw show claude 1`\n- `cw show step 2`\n\n## 现状\n- ok\n";
        assert_eq!(note_text(topic), "## 现状\n- ok");
    }
}
