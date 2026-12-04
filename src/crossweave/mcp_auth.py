"""In-memory OAuth 2.1 provider (PKCE + DCR + password login) for cw mcp."""

from __future__ import annotations

import hmac
import html
import json
import os
import secrets
import tempfile
import time
from dataclasses import dataclass
from pathlib import Path

from mcp.server.auth.provider import (
    AccessToken,
    AuthorizationCode,
    AuthorizationParams,
    AuthorizeError,
    OAuthAuthorizationServerProvider,
    RefreshToken,
    construct_redirect_uri,
)
from mcp.shared.auth import OAuthClientInformationFull, OAuthToken
from starlette.requests import Request
from starlette.responses import HTMLResponse, RedirectResponse, Response

AUTH_CODE_TTL_SECONDS = 120
ACCESS_TOKEN_TTL_SECONDS = 3600 * 12
REFRESH_TOKEN_TTL_SECONDS = 3600 * 24 * 7
PENDING_REQ_TTL_SECONDS = 300


@dataclass
class PendingAuthRequest:
    client: OAuthClientInformationFull
    params: AuthorizationParams
    expires_at: float


class PasswordOAuthProvider(
    OAuthAuthorizationServerProvider[AuthorizationCode, RefreshToken, AccessToken]
):
    """OAuth 2.1 Authorization Server backed by a single admin password."""

    def __init__(
        self,
        issuer_url: str,
        password: str,
        static_bearer_token: str | None = None,
        state_path: Path | None = None,
    ) -> None:
        self.issuer_url = issuer_url.rstrip("/")
        self._password = password
        self._static_bearer_token = static_bearer_token
        self._state_path = state_path
        self.clients: dict[str, OAuthClientInformationFull] = {}
        self.pending_requests: dict[str, PendingAuthRequest] = {}
        self.auth_codes: dict[str, AuthorizationCode] = {}
        self.access_tokens: dict[str, AccessToken] = {}
        self.refresh_tokens: dict[str, RefreshToken] = {}
        self._load_state()

    def _load_state(self) -> None:
        if not self._state_path or not self._state_path.is_file():
            return
        try:
            data = json.loads(self._state_path.read_text(encoding="utf-8"))
        except (OSError, ValueError):
            return
        for cid, raw in (data.get("clients") or {}).items():
            try:
                self.clients[cid] = OAuthClientInformationFull.model_validate(raw)
            except Exception:
                continue
        for tok, raw in (data.get("access_tokens") or {}).items():
            try:
                self.access_tokens[tok] = AccessToken.model_validate(raw)
            except Exception:
                continue
        for tok, raw in (data.get("refresh_tokens") or {}).items():
            try:
                self.refresh_tokens[tok] = RefreshToken.model_validate(raw)
            except Exception:
                continue
        self._cleanup_expired()

    def _save_state(self) -> None:
        if not self._state_path:
            return
        self._state_path.parent.mkdir(parents=True, exist_ok=True)
        payload = {
            "clients": {
                k: v.model_dump(mode="json") for k, v in self.clients.items()
            },
            "access_tokens": {
                k: v.model_dump(mode="json") for k, v in self.access_tokens.items()
            },
            "refresh_tokens": {
                k: v.model_dump(mode="json") for k, v in self.refresh_tokens.items()
            },
        }
        fd, tmp = tempfile.mkstemp(
            dir=str(self._state_path.parent), prefix=".mcp_oauth_", suffix=".tmp"
        )
        try:
            with os.fdopen(fd, "w", encoding="utf-8") as fh:
                json.dump(payload, fh)
            os.chmod(tmp, 0o600)
            os.replace(tmp, self._state_path)
        except BaseException:
            try:
                os.unlink(tmp)
            except OSError:
                pass
            raise

    def _cleanup_expired(self) -> None:
        now = time.time()
        self.pending_requests = {
            k: v for k, v in self.pending_requests.items() if v.expires_at > now
        }
        self.auth_codes = {
            k: v for k, v in self.auth_codes.items() if v.expires_at > now
        }
        self.access_tokens = {
            k: v
            for k, v in self.access_tokens.items()
            if v.expires_at is None or v.expires_at > now
        }
        self.refresh_tokens = {
            k: v
            for k, v in self.refresh_tokens.items()
            if v.expires_at is None or v.expires_at > now
        }

    async def get_client(self, client_id: str) -> OAuthClientInformationFull | None:
        return self.clients.get(client_id)

    async def register_client(self, client_info: OAuthClientInformationFull) -> None:
        if not client_info.client_id:
            raise ValueError("client_id is required")
        self.clients[client_info.client_id] = client_info
        self._save_state()

    async def authorize(
        self, client: OAuthClientInformationFull, params: AuthorizationParams
    ) -> str:
        self._cleanup_expired()
        allowed_uris = {str(u) for u in (client.redirect_uris or [])}
        if allowed_uris and str(params.redirect_uri) not in allowed_uris:
            raise AuthorizeError(
                error="invalid_request",
                error_description="redirect_uri is not registered for this client",
            )
        req_id = secrets.token_urlsafe(24)
        self.pending_requests[req_id] = PendingAuthRequest(
            client=client,
            params=params,
            expires_at=time.time() + PENDING_REQ_TTL_SECONDS,
        )
        return f"{self.issuer_url}/login?req={req_id}"

    async def load_authorization_code(
        self, client: OAuthClientInformationFull, authorization_code: str
    ) -> AuthorizationCode | None:
        self._cleanup_expired()
        code_obj = self.auth_codes.get(authorization_code)
        if code_obj is None or code_obj.client_id != client.client_id:
            return None
        return code_obj

    async def exchange_authorization_code(
        self, client: OAuthClientInformationFull, authorization_code: AuthorizationCode
    ) -> OAuthToken:
        self.auth_codes.pop(authorization_code.code, None)
        return self._issue_tokens(
            client_id=client.client_id or "",
            scopes=authorization_code.scopes,
            resource=authorization_code.resource,
        )

    async def load_refresh_token(
        self, client: OAuthClientInformationFull, refresh_token: str
    ) -> RefreshToken | None:
        self._cleanup_expired()
        token_obj = self.refresh_tokens.get(refresh_token)
        if token_obj is None or token_obj.client_id != client.client_id:
            return None
        return token_obj

    async def exchange_refresh_token(
        self,
        client: OAuthClientInformationFull,
        refresh_token: RefreshToken,
        scopes: list[str],
    ) -> OAuthToken:
        self.refresh_tokens.pop(refresh_token.token, None)
        return self._issue_tokens(
            client_id=client.client_id or "",
            scopes=scopes or list(refresh_token.scopes),
            resource=refresh_token.resource,
        )

    async def load_access_token(self, token: str) -> AccessToken | None:
        if self._static_bearer_token and hmac.compare_digest(
            token, self._static_bearer_token
        ):
            return AccessToken(
                token=token,
                client_id="static-bearer",
                scopes=["mcp:read"],
                expires_at=None,
                subject="admin",
            )
        self._cleanup_expired()
        return self.access_tokens.get(token)

    async def revoke_token(self, token: AccessToken | RefreshToken) -> None:
        if isinstance(token, AccessToken):
            self.access_tokens.pop(token.token, None)
        else:
            self.refresh_tokens.pop(token.token, None)
        self._save_state()

    def _issue_tokens(
        self, client_id: str, scopes: list[str], resource: str | None
    ) -> OAuthToken:
        now = int(time.time())
        access_str = secrets.token_urlsafe(32)
        refresh_str = secrets.token_urlsafe(32)
        self.access_tokens[access_str] = AccessToken(
            token=access_str,
            client_id=client_id,
            scopes=scopes,
            expires_at=now + ACCESS_TOKEN_TTL_SECONDS,
            resource=resource,
            subject="admin",
        )
        self.refresh_tokens[refresh_str] = RefreshToken(
            token=refresh_str,
            client_id=client_id,
            scopes=scopes,
            expires_at=now + REFRESH_TOKEN_TTL_SECONDS,
            resource=resource,
            subject="admin",
        )
        self._save_state()
        return OAuthToken(
            access_token=access_str,
            token_type="Bearer",
            expires_in=ACCESS_TOKEN_TTL_SECONDS,
            scope=" ".join(scopes) if scopes else None,
            refresh_token=refresh_str,
        )

    async def handle_login(self, request: Request) -> Response:
        """Render and process the /login password authorization page."""
        self._cleanup_expired()
        if request.method == "GET":
            req_id = request.query_params.get("req", "")
            pending = self.pending_requests.get(req_id)
            if pending is None:
                return HTMLResponse(
                    "<h3>Authorization request is invalid or expired.</h3>",
                    status_code=400,
                )
            return HTMLResponse(_render_login_html(req_id, pending.client.client_name))

        form = await request.form()
        req_id = str(form.get("req", ""))
        password = str(form.get("password", ""))
        pending = self.pending_requests.get(req_id)
        if pending is None:
            return HTMLResponse(
                "<h3>Authorization request is invalid or expired.</h3>",
                status_code=400,
            )

        if not hmac.compare_digest(password, self._password):
            return HTMLResponse(
                _render_login_html(
                    req_id,
                    pending.client.client_name,
                    error="Invalid password. Please try again.",
                ),
                status_code=403,
            )

        self.pending_requests.pop(req_id, None)
        code = secrets.token_urlsafe(24)
        self.auth_codes[code] = AuthorizationCode(
            code=code,
            scopes=list(pending.params.scopes),
            expires_at=time.time() + AUTH_CODE_TTL_SECONDS,
            client_id=pending.client.client_id or "",
            code_challenge=pending.params.code_challenge,
            redirect_uri=pending.params.redirect_uri,
            redirect_uri_provided_explicitly=pending.params.redirect_uri_provided_explicitly,
            resource=pending.params.resource,
            subject="admin",
        )
        redirect_url = construct_redirect_uri(
            str(pending.params.redirect_uri),
            code=code,
            state=pending.params.state,
        )
        return RedirectResponse(url=redirect_url, status_code=302)


def _render_login_html(
    req_id: str, client_name: str | None, error: str | None = None
) -> str:
    safe_req = html.escape(req_id, quote=True)
    safe_client = html.escape(client_name or "MCP Client")
    error_block = (
        f'<p style="color:#b91c1c;margin:0 0 12px 0;">{html.escape(error)}</p>'
        if error
        else ""
    )
    return f"""<!DOCTYPE html>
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
    <p class="sub">Client <strong>{safe_client}</strong> requests read-only access.</p>
    {error_block}
    <form method="post" action="/login">
      <input type="hidden" name="req" value="{safe_req}">
      <input type="password" name="password" placeholder="Authorization password" autofocus required>
      <button type="submit">Approve</button>
    </form>
  </div>
</body>
</html>"""
