use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::exporter::sha256_digest;

pub const AUTH_CODE_TTL_SECS: u64 = 120;
pub const ACCESS_TOKEN_TTL_SECS: u64 = 3600 * 12;
pub const REFRESH_TOKEN_TTL_SECS: u64 = 3600 * 24 * 7;
pub const PENDING_REQ_TTL_SECS: u64 = 300;

static RAND_COUNTER: AtomicU64 = AtomicU64::new(1);

pub fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub fn random_bytes(len: usize) -> Vec<u8> {
    let mut buf = vec![0u8; len];
    if let Ok(mut f) = File::open("/dev/urandom") {
        if f.read_exact(&mut buf).is_ok() {
            return buf;
        }
    }
    let mut out = Vec::with_capacity(len);
    while out.len() < len {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let seq = RAND_COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let seed = format!("{nanos}:{seq}:{pid}");
        out.extend_from_slice(&sha256_digest(seed.as_bytes()));
    }
    out.truncate(len);
    buf.copy_from_slice(&out);
    buf
}

pub fn base64url_nopad(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 0x3f) as usize] as char);
        }
    }
    out
}

pub fn token_urlsafe(nbytes: usize) -> String {
    base64url_nopad(&random_bytes(nbytes))
}

pub fn new_uuid_v4() -> String {
    let mut b = random_bytes(16);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11], b[12], b[13],
        b[14], b[15]
    )
}

pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub fn html_escape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            _ => out.push(ch),
        }
    }
    out
}

pub fn url_encode_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub fn parse_form_urlencoded(raw: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for pair in raw.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        map.insert(percent_decode(k), percent_decode(v));
    }
    map
}

pub fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let (Some(h), Some(l)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                    out.push((h << 4) | l);
                    i += 3;
                } else {
                    out.push(b'%');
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OAuthClient {
    pub client_id: String,
    #[serde(default)]
    pub client_name: Option<String>,
    #[serde(default)]
    pub redirect_uris: Vec<String>,
    #[serde(default)]
    pub grant_types: Vec<String>,
    #[serde(default)]
    pub response_types: Vec<String>,
    #[serde(default)]
    pub token_endpoint_auth_method: Option<String>,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub client_id_issued_at: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccessTokenRecord {
    pub token: String,
    pub client_id: String,
    pub scopes: Vec<String>,
    pub expires_at: Option<u64>,
    #[serde(default)]
    pub resource: Option<String>,
    #[serde(default)]
    pub subject: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RefreshTokenRecord {
    pub token: String,
    pub client_id: String,
    pub scopes: Vec<String>,
    pub expires_at: Option<u64>,
    #[serde(default)]
    pub resource: Option<String>,
    #[serde(default)]
    pub subject: Option<String>,
}

#[derive(Debug, Clone)]
pub struct PendingAuthRequest {
    pub client: OAuthClient,
    pub redirect_uri: String,
    pub state: Option<String>,
    pub code_challenge: String,
    pub code_challenge_method: String,
    pub scopes: Vec<String>,
    pub resource: Option<String>,
    pub expires_at: u64,
}

#[derive(Debug, Clone)]
pub struct AuthCodeRecord {
    pub code: String,
    pub client_id: String,
    pub redirect_uri: String,
    pub code_challenge: String,
    pub code_challenge_method: String,
    pub scopes: Vec<String>,
    pub resource: Option<String>,
    pub expires_at: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct PersistedState {
    #[serde(default)]
    clients: HashMap<String, OAuthClient>,
    #[serde(default)]
    access_tokens: HashMap<String, AccessTokenRecord>,
    #[serde(default)]
    refresh_tokens: HashMap<String, RefreshTokenRecord>,
}

pub struct PasswordOAuthProvider {
    pub issuer_url: String,
    access_label: String,
    password: String,
    static_bearer_token: Option<String>,
    state_path: Option<PathBuf>,
    pub clients: HashMap<String, OAuthClient>,
    pub pending_requests: HashMap<String, PendingAuthRequest>,
    pub auth_codes: HashMap<String, AuthCodeRecord>,
    pub access_tokens: HashMap<String, AccessTokenRecord>,
    pub refresh_tokens: HashMap<String, RefreshTokenRecord>,
}

impl PasswordOAuthProvider {
    pub fn new(
        issuer_url: &str,
        password: &str,
        static_bearer_token: Option<String>,
        state_path: Option<PathBuf>,
    ) -> Self {
        let mut provider = Self {
            issuer_url: issuer_url.trim_end_matches('/').to_string(),
            access_label: "read-only access".to_string(),
            password: password.to_string(),
            static_bearer_token,
            state_path,
            clients: HashMap::new(),
            pending_requests: HashMap::new(),
            auth_codes: HashMap::new(),
            access_tokens: HashMap::new(),
            refresh_tokens: HashMap::new(),
        };
        provider.load_state();
        provider
    }

    pub fn with_access_label(mut self, label: impl Into<String>) -> Self {
        self.access_label = label.into();
        self
    }

    fn load_state(&mut self) {
        let Some(ref path) = self.state_path else {
            return;
        };
        if !path.is_file() {
            return;
        }
        let Ok(raw) = fs::read_to_string(path) else {
            return;
        };
        let Ok(state) = serde_json::from_str::<PersistedState>(&raw) else {
            return;
        };
        self.clients = state.clients;
        self.access_tokens = state.access_tokens;
        self.refresh_tokens = state.refresh_tokens;
        self.cleanup_expired();
    }

    fn save_state(&self) {
        let Some(ref path) = self.state_path else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let payload = PersistedState {
            clients: self.clients.clone(),
            access_tokens: self.access_tokens.clone(),
            refresh_tokens: self.refresh_tokens.clone(),
        };
        let Ok(json_bytes) = serde_json::to_vec(&payload) else {
            return;
        };
        let parent = path.parent().unwrap_or_else(|| Path::new("."));
        let tmp_path = parent.join(format!(".mcp_oauth_{}.tmp", token_urlsafe(8)));
        if fs::write(&tmp_path, &json_bytes).is_ok() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600));
            }
            if fs::rename(&tmp_path, path).is_err() {
                let _ = fs::remove_file(&tmp_path);
            }
        }
    }

    pub fn cleanup_expired(&mut self) {
        let now = now_unix_secs();
        self.pending_requests.retain(|_, v| v.expires_at > now);
        self.auth_codes.retain(|_, v| v.expires_at > now);
        self.access_tokens
            .retain(|_, v| v.expires_at.is_none_or(|exp| exp > now));
        self.refresh_tokens
            .retain(|_, v| v.expires_at.is_none_or(|exp| exp > now));
    }

    pub fn authorization_server_metadata(&self) -> Value {
        json!({
            "issuer": self.issuer_url,
            "authorization_endpoint": format!("{}/authorize", self.issuer_url),
            "token_endpoint": format!("{}/token", self.issuer_url),
            "registration_endpoint": format!("{}/register", self.issuer_url),
            "revocation_endpoint": format!("{}/revoke", self.issuer_url),
            "scopes_supported": ["mcp:read"],
            "response_types_supported": ["code"],
            "grant_types_supported": ["authorization_code", "refresh_token"],
            "token_endpoint_auth_methods_supported": ["none", "client_secret_post"],
            "code_challenge_methods_supported": ["S256"],
        })
    }

    pub fn protected_resource_metadata(&self) -> Value {
        json!({
            "resource": format!("{}/mcp", self.issuer_url),
            "authorization_servers": [self.issuer_url],
            "scopes_supported": ["mcp:read"],
            "bearer_methods_supported": ["header"],
        })
    }

    pub fn register_client(&mut self, body: &Value) -> Result<Value, (u16, String)> {
        let obj = body
            .as_object()
            .ok_or_else(|| (400, "Invalid JSON object".to_string()))?;
        let redirect_uris: Vec<String> = obj
            .get("redirect_uris")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        if redirect_uris.is_empty() {
            return Err((400, "redirect_uris is required".to_string()));
        }
        let client_id = obj
            .get("client_id")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(String::from)
            .unwrap_or_else(new_uuid_v4);
        let client_name = obj
            .get("client_name")
            .and_then(|v| v.as_str())
            .map(String::from);
        let grant_types = obj
            .get("grant_types")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_else(|| vec!["authorization_code".into(), "refresh_token".into()]);
        let response_types = obj
            .get("response_types")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_else(|| vec!["code".into()]);
        let auth_method = obj
            .get("token_endpoint_auth_method")
            .and_then(|v| v.as_str())
            .map(String::from)
            .or_else(|| Some("none".to_string()));
        let scope = obj.get("scope").and_then(|v| v.as_str()).map(String::from);
        let issued_at = now_unix_secs();

        let client = OAuthClient {
            client_id: client_id.clone(),
            client_name,
            redirect_uris,
            grant_types,
            response_types,
            token_endpoint_auth_method: auth_method,
            scope,
            client_id_issued_at: Some(issued_at),
        };
        let out = serde_json::to_value(&client).unwrap_or_else(|_| json!({ "client_id": client_id }));
        self.clients.insert(client_id, client);
        self.save_state();
        Ok(out)
    }

    pub fn handle_authorize(&mut self, query: &HashMap<String, String>) -> Result<String, (u16, String)> {
        self.cleanup_expired();
        let response_type = query.get("response_type").map(String::as_str).unwrap_or("");
        if response_type != "code" {
            return Err((400, "Unsupported response_type".to_string()));
        }
        let client_id = query
            .get("client_id")
            .map(String::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| (400, "client_id is required".to_string()))?;
        let client = self
            .clients
            .get(client_id)
            .cloned()
            .ok_or_else(|| (400, "Unknown client_id".to_string()))?;

        let redirect_uri = query
            .get("redirect_uri")
            .map(String::as_str)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .or_else(|| client.redirect_uris.first().cloned())
            .ok_or_else(|| (400, "redirect_uri is required".to_string()))?;

        if !client.redirect_uris.is_empty() && !client.redirect_uris.contains(&redirect_uri) {
            return Err((
                400,
                "redirect_uri is not registered for this client".to_string(),
            ));
        }

        let code_challenge = query
            .get("code_challenge")
            .map(String::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| (400, "code_challenge is required".to_string()))?
            .to_string();
        let code_challenge_method = query
            .get("code_challenge_method")
            .map(String::as_str)
            .unwrap_or("S256")
            .to_string();
        if code_challenge_method != "S256" && code_challenge_method != "plain" {
            return Err((400, "Unsupported code_challenge_method".to_string()));
        }

        let scopes: Vec<String> = query
            .get("scope")
            .map(|s| {
                s.split_whitespace()
                    .filter(|w| !w.is_empty())
                    .map(String::from)
                    .collect()
            })
            .filter(|v: &Vec<String>| !v.is_empty())
            .unwrap_or_else(|| vec!["mcp:read".to_string()]);

        let req_id = token_urlsafe(24);
        self.pending_requests.insert(
            req_id.clone(),
            PendingAuthRequest {
                client,
                redirect_uri,
                state: query.get("state").cloned(),
                code_challenge,
                code_challenge_method,
                scopes,
                resource: query.get("resource").cloned(),
                expires_at: now_unix_secs() + PENDING_REQ_TTL_SECS,
            },
        );
        Ok(format!("{}/login?req={req_id}", self.issuer_url))
    }

    pub fn handle_login_get(&mut self, req_id: &str) -> (u16, String) {
        self.cleanup_expired();
        let Some(pending) = self.pending_requests.get(req_id) else {
            return (
                400,
                "<h3>Authorization request is invalid or expired.</h3>".to_string(),
            );
        };
        let action = format!("{}/login", self.issuer_url);
        (
            200,
            render_login_html_with(
                req_id,
                pending.client.client_name.as_deref(),
                None,
                &action,
                &self.access_label,
            ),
        )
    }

    pub fn handle_login_post(&mut self, form: &HashMap<String, String>) -> Result<String, (u16, String)> {
        self.cleanup_expired();
        let req_id = form.get("req").map(String::as_str).unwrap_or("");
        let password = form.get("password").map(String::as_str).unwrap_or("");

        let Some(pending) = self.pending_requests.get(req_id).cloned() else {
            return Err((
                400,
                "<h3>Authorization request is invalid or expired.</h3>".to_string(),
            ));
        };

        if !constant_time_eq(password.as_bytes(), self.password.as_bytes()) {
            let action = format!("{}/login", self.issuer_url);
            return Err((
                403,
                render_login_html_with(
                    req_id,
                    pending.client.client_name.as_deref(),
                    Some("Invalid password. Please try again."),
                    &action,
                    &self.access_label,
                ),
            ));
        }

        self.pending_requests.remove(req_id);
        let code = token_urlsafe(24);
        self.auth_codes.insert(
            code.clone(),
            AuthCodeRecord {
                code: code.clone(),
                client_id: pending.client.client_id,
                redirect_uri: pending.redirect_uri.clone(),
                code_challenge: pending.code_challenge,
                code_challenge_method: pending.code_challenge_method,
                scopes: pending.scopes,
                resource: pending.resource,
                expires_at: now_unix_secs() + AUTH_CODE_TTL_SECS,
            },
        );

        let sep = if pending.redirect_uri.contains('?') {
            '&'
        } else {
            '?'
        };
        let mut redirect_url = format!(
            "{}{}code={}",
            pending.redirect_uri,
            sep,
            url_encode_component(&code)
        );
        if let Some(ref st) = pending.state {
            redirect_url.push_str("&state=");
            redirect_url.push_str(&url_encode_component(st));
        }
        Ok(redirect_url)
    }

    pub fn handle_token(&mut self, form: &HashMap<String, String>) -> Result<Value, (u16, Value)> {
        self.cleanup_expired();
        let grant_type = form.get("grant_type").map(String::as_str).unwrap_or("");
        let client_id = form.get("client_id").map(String::as_str).unwrap_or("");

        match grant_type {
            "authorization_code" => {
                let code = form.get("code").map(String::as_str).unwrap_or("");
                let verifier = form.get("code_verifier").map(String::as_str).unwrap_or("");
                let redirect_uri = form.get("redirect_uri").map(String::as_str).unwrap_or("");

                let Some(record) = self.auth_codes.remove(code) else {
                    return Err((
                        400,
                        json!({"error": "invalid_grant", "error_description": "Invalid or expired authorization code"}),
                    ));
                };
                if !client_id.is_empty() && record.client_id != client_id {
                    return Err((
                        400,
                        json!({"error": "invalid_grant", "error_description": "client_id mismatch"}),
                    ));
                }
                if !redirect_uri.is_empty() && record.redirect_uri != redirect_uri {
                    return Err((
                        400,
                        json!({"error": "invalid_grant", "error_description": "redirect_uri mismatch"}),
                    ));
                }
                let expected = if record.code_challenge_method == "plain" {
                    verifier.to_string()
                } else {
                    base64url_nopad(&sha256_digest(verifier.as_bytes()))
                };
                if !constant_time_eq(expected.as_bytes(), record.code_challenge.as_bytes()) {
                    return Err((
                        400,
                        json!({"error": "invalid_grant", "error_description": "PKCE verification failed"}),
                    ));
                }
                Ok(self.issue_tokens(&record.client_id, record.scopes, record.resource))
            }
            "refresh_token" => {
                let refresh_tok = form.get("refresh_token").map(String::as_str).unwrap_or("");
                let Some(record) = self.refresh_tokens.remove(refresh_tok) else {
                    return Err((
                        400,
                        json!({"error": "invalid_grant", "error_description": "Invalid or expired refresh token"}),
                    ));
                };
                if !client_id.is_empty() && record.client_id != client_id {
                    return Err((
                        400,
                        json!({"error": "invalid_grant", "error_description": "client_id mismatch"}),
                    ));
                }
                Ok(self.issue_tokens(&record.client_id, record.scopes, record.resource))
            }
            _ => Err((
                400,
                json!({"error": "unsupported_grant_type"}),
            )),
        }
    }

    pub fn handle_revoke(&mut self, token: &str) {
        self.access_tokens.remove(token);
        self.refresh_tokens.remove(token);
        self.save_state();
    }

    pub fn issue_tokens(
        &mut self,
        client_id: &str,
        scopes: Vec<String>,
        resource: Option<String>,
    ) -> Value {
        let now = now_unix_secs();
        let access_str = token_urlsafe(32);
        let refresh_str = token_urlsafe(32);

        self.access_tokens.insert(
            access_str.clone(),
            AccessTokenRecord {
                token: access_str.clone(),
                client_id: client_id.to_string(),
                scopes: scopes.clone(),
                expires_at: Some(now + ACCESS_TOKEN_TTL_SECS),
                resource: resource.clone(),
                subject: Some("admin".to_string()),
            },
        );
        self.refresh_tokens.insert(
            refresh_str.clone(),
            RefreshTokenRecord {
                token: refresh_str.clone(),
                client_id: client_id.to_string(),
                scopes: scopes.clone(),
                expires_at: Some(now + REFRESH_TOKEN_TTL_SECS),
                resource,
                subject: Some("admin".to_string()),
            },
        );
        self.save_state();

        let mut resp = json!({
            "access_token": access_str,
            "token_type": "Bearer",
            "expires_in": ACCESS_TOKEN_TTL_SECS,
            "refresh_token": refresh_str,
        });
        if !scopes.is_empty() {
            resp["scope"] = json!(scopes.join(" "));
        }
        resp
    }

    pub fn validate_bearer(&mut self, token: &str) -> bool {
        if let Some(ref static_tok) = self.static_bearer_token {
            if constant_time_eq(token.as_bytes(), static_tok.as_bytes()) {
                return true;
            }
        }
        self.cleanup_expired();
        self.access_tokens.contains_key(token)
    }
}

pub fn render_login_html(req_id: &str, client_name: Option<&str>, error: Option<&str>) -> String {
    render_login_html_with(req_id, client_name, error, "/login", "read-only access")
}

pub fn render_login_html_with(
    req_id: &str,
    client_name: Option<&str>,
    error: Option<&str>,
    form_action: &str,
    access_label: &str,
) -> String {
    let safe_req = html_escape(req_id);
    let safe_client = html_escape(client_name.unwrap_or("MCP Client"));
    let safe_action = html_escape(form_action);
    let safe_access = html_escape(access_label);
    let error_block = match error {
        Some(err) => format!(
            r#"<p style="color:#b91c1c;margin:0 0 12px 0;">{}</p>"#,
            html_escape(err)
        ),
        None => String::new(),
    };
    format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>Crossweave MCP Login</title>
  <style>
    body {{ font-family: system-ui, sans-serif; background: #f3f4f6; margin: 0; display: grid; place-items: center; min-height: 100vh; }}
    .card {{ background: #fff; padding: 24px; border-radius: 12px; box-shadow: 0 4px 20px rgba(0,0,0,.08); width: min(360px, 90vw); }}
    h2 {{ margin: 0 0 8px 0; font-size: 18px; }}
    p.sub {{ margin: 0 0 16px 0; color: #4b5563; font-size: 14px; }}
    input[type=password] {{ width: 100%; box-sizing: border-box; padding: 10px 12px; border: 1px solid #d1d5db; border-radius: 8px; margin-bottom: 12px; font-size: 15px; }}
    button {{ width: 100%; padding: 10px; background: #111827; color: #fff; border: 0; border-radius: 8px; font-size: 15px; cursor: pointer; }}
  </style>
</head>
<body>
  <div class="card">
    <h2>Authorize Crossweave MCP</h2>
    <p class="sub">Client <strong>{safe_client}</strong> requests {safe_access}.</p>
    {error_block}
    <form method="post" action="{safe_action}">
      <input type="hidden" name="req" value="{safe_req}">
      <input type="password" name="password" placeholder="Authorization password" autofocus required>
      <button type="submit">Approve</button>
    </form>
  </div>
</body>
</html>"#
    )
}
