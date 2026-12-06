use std::collections::HashMap;
use std::fmt;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use serde_json::{json, Value};

use crate::common::StorePaths;
use crate::model::LightRecord;
use crate::stores::resolve_title_and_cwd;

pub const API_URL: &str = "http://127.0.0.1:19828";
pub const TOKEN_ENV: &str = "LLM_WIKI_API_TOKEN";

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

    #[allow(dead_code)]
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

#[cfg(test)]
mod tests {
    use super::*;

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
