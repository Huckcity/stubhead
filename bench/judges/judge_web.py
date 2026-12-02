#!/usr/bin/env python3
"""Independent black-box judge for Stubhead hosted workbench (M2).

Spawns `bun site/server.ts` against a temporary SQLite data directory, drives
every hosted HTTP flow end to end (including a real server restart to prove
SQLite durability), and writes a JSON report when `--json <path>` is passed.

Usage: judge_web.py [--json bench/out/web.json]
"""
import base64
import hashlib
import hmac
import http.client
import http.server
import json
import os
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.parse
import uuid
from pathlib import Path

from cryptography.hazmat.primitives import hashes
from cryptography.hazmat.primitives.asymmetric import padding as asym_padding
from cryptography.hazmat.primitives.asymmetric import rsa

ROOT = Path(__file__).resolve().parents[2]
SITE_DIR = ROOT / "site"
DEMO_SAV = SITE_DIR / "demo" / "demo.sav"
DEFAULT_BIN = ROOT / "target" / "release" / "stubhead"
DEFAULT_SIGNING_KEY = Path.home() / ".config" / "stubhead" / "licence-signing.pem"

PRO_PRICE_ID = "price_1Uhzr4RCupACf0ZEfIdxmOML"
TEAM_PRICE_ID = "price_1UhzrARCupACf0ZEkruccuTN"
SITE_PRICE_ID = "price_1UhzrBRCupACf0ZE8ZKwwEl6"


def _b64url(data: bytes) -> str:
    return base64.urlsafe_b64encode(data).rstrip(b"=").decode("ascii")


def _int_b64url(value: int) -> str:
    length = max(1, (value.bit_length() + 7) // 8)
    return _b64url(value.to_bytes(length, "big"))


class MockOidcIdp:
    """Real local OIDC Provider serving discovery, RSA JWKS, /authorize, and RS256 /token."""

    def __init__(self, expected_client_id: str, expected_client_secret: str) -> None:
        self.expected_client_id = expected_client_id
        self.expected_client_secret = expected_client_secret
        self.kid = "stubhead-judge-rsa-1"
        self.primary_key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
        self.rogue_key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
        pub = self.primary_key.public_key().public_numbers()
        self.jwk = {
            "kty": "RSA",
            "use": "sig",
            "alg": "RS256",
            "kid": self.kid,
            "n": _int_b64url(pub.n),
            "e": _int_b64url(pub.e),
        }
        self.codes: dict[str, dict] = {}
        self.next_email = "analyst@acme-research.example"
        self.next_mode = "valid"  # valid | bad_sig | expired
        self.server: http.server.ThreadingHTTPServer | None = None
        self.thread: threading.Thread | None = None
        self.port = 0

    @property
    def issuer(self) -> str:
        return f"http://127.0.0.1:{self.port}"

    def sign_id_token(self, claims: dict, use_rogue: bool = False) -> str:
        key = self.rogue_key if use_rogue else self.primary_key
        header = {"alg": "RS256", "typ": "JWT", "kid": self.kid}
        h_b64 = _b64url(json.dumps(header, separators=(",", ":")).encode("utf-8"))
        p_b64 = _b64url(json.dumps(claims, separators=(",", ":")).encode("utf-8"))
        signing_input = f"{h_b64}.{p_b64}".encode("ascii")
        sig = key.sign(signing_input, asym_padding.PKCS1v15(), hashes.SHA256())
        return f"{h_b64}.{p_b64}.{_b64url(sig)}"

    def start(self) -> None:
        idp = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, format: str, *args: object) -> None:
                return

            def _send_json(self, status: int, payload: dict) -> None:
                raw = json.dumps(payload).encode("utf-8")
                self.send_response(status)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(raw)))
                self.end_headers()
                self.wfile.write(raw)

            def do_GET(self) -> None:
                parsed = urllib.parse.urlparse(self.path)
                if parsed.path == "/.well-known/openid-configuration":
                    self._send_json(
                        200,
                        {
                            "issuer": idp.issuer,
                            "authorization_endpoint": f"{idp.issuer}/authorize",
                            "token_endpoint": f"{idp.issuer}/token",
                            "jwks_uri": f"{idp.issuer}/jwks.json",
                            "response_types_supported": ["code"],
                            "id_token_signing_alg_values_supported": ["RS256"],
                            "code_challenge_methods_supported": ["S256"],
                        },
                    )
                    return
                if parsed.path == "/jwks.json":
                    self._send_json(200, {"keys": [idp.jwk]})
                    return
                if parsed.path == "/authorize":
                    qs = urllib.parse.parse_qs(parsed.query)
                    client_id = (qs.get("client_id") or [""])[0]
                    redirect_uri = (qs.get("redirect_uri") or [""])[0]
                    state = (qs.get("state") or [""])[0]
                    nonce = (qs.get("nonce") or [""])[0]
                    code_challenge = (qs.get("code_challenge") or [""])[0]
                    code_challenge_method = (qs.get("code_challenge_method") or [""])[0]
                    if client_id != idp.expected_client_id or code_challenge_method != "S256" or not code_challenge:
                        self._send_json(400, {"error": "invalid_request"})
                        return
                    code = f"code_{uuid.uuid4().hex}"
                    idp.codes[code] = {
                        "client_id": client_id,
                        "redirect_uri": redirect_uri,
                        "state": state,
                        "nonce": nonce,
                        "code_challenge": code_challenge,
                        "email": idp.next_email,
                        "mode": idp.next_mode,
                    }
                    sep = "&" if "?" in redirect_uri else "?"
                    location = f"{redirect_uri}{sep}{urllib.parse.urlencode({'code': code, 'state': state})}"
                    self.send_response(302)
                    self.send_header("Location", location)
                    self.end_headers()
                    return
                self._send_json(404, {"error": "not_found"})

            def do_POST(self) -> None:
                parsed = urllib.parse.urlparse(self.path)
                if parsed.path != "/token":
                    self._send_json(404, {"error": "not_found"})
                    return
                length = int(self.headers.get("Content-Length") or "0")
                raw = self.rfile.read(length).decode("utf-8")
                form = urllib.parse.parse_qs(raw)
                grant_type = (form.get("grant_type") or [""])[0]
                code = (form.get("code") or [""])[0]
                client_id = (form.get("client_id") or [""])[0]
                client_secret = (form.get("client_secret") or [""])[0]
                redirect_uri = (form.get("redirect_uri") or [""])[0]
                code_verifier = (form.get("code_verifier") or [""])[0]

                entry = idp.codes.pop(code, None)
                if (
                    grant_type != "authorization_code"
                    or entry is None
                    or client_id != idp.expected_client_id
                    or client_secret != idp.expected_client_secret
                    or redirect_uri != entry["redirect_uri"]
                ):
                    self._send_json(400, {"error": "invalid_grant"})
                    return

                computed_challenge = _b64url(hashlib.sha256(code_verifier.encode("ascii")).digest())
                if computed_challenge != entry["code_challenge"]:
                    self._send_json(400, {"error": "invalid_grant", "error_description": "PKCE mismatch"})
                    return

                now = int(time.time())
                mode = entry["mode"]
                exp = now - 120 if mode == "expired" else now + 300
                claims = {
                    "iss": idp.issuer,
                    "sub": f"user:{entry['email']}",
                    "aud": idp.expected_client_id,
                    "iat": now,
                    "exp": exp,
                    "nonce": entry["nonce"],
                    "email": entry["email"],
                    "email_verified": True,
                }
                id_token = idp.sign_id_token(claims, use_rogue=(mode == "bad_sig"))
                self._send_json(
                    200,
                    {
                        "access_token": f"at_{uuid.uuid4().hex}",
                        "token_type": "Bearer",
                        "expires_in": 300,
                        "id_token": id_token,
                    },
                )

        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.port = int(self.server.server_address[1])
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()

    def stop(self) -> None:
        if self.server is not None:
            self.server.shutdown()
            self.server.server_close()
            self.server = None


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return int(s.getsockname()[1])


def find_bun() -> str:
    found = shutil.which("bun")
    if found:
        return found
    candidate = Path.home() / ".local" / "bin" / "bun"
    if candidate.exists():
        return str(candidate)
    raise RuntimeError("bun binary not found on PATH or ~/.local/bin/bun")


def encode_multipart(fields: dict, files: dict) -> tuple[bytes, str]:
    boundary = f"----StubheadJudge{uuid.uuid4().hex}"
    chunks: list[bytes] = []
    for name, val in fields.items():
        chunks.append(f"--{boundary}\r\n".encode())
        chunks.append(f'Content-Disposition: form-data; name="{name}"\r\n\r\n'.encode())
        chunks.append(str(val).encode("utf-8"))
        chunks.append(b"\r\n")
    for name, (filename, data, content_type) in files.items():
        chunks.append(f"--{boundary}\r\n".encode())
        chunks.append(
            f'Content-Disposition: form-data; name="{name}"; filename="{filename}"\r\n'.encode()
        )
        chunks.append(f"Content-Type: {content_type}\r\n\r\n".encode())
        chunks.append(data)
        chunks.append(b"\r\n")
    chunks.append(f"--{boundary}--\r\n".encode())
    return b"".join(chunks), f"multipart/form-data; boundary={boundary}"


def http_req(
    port: int,
    method: str,
    path: str,
    body: bytes | None = None,
    headers: dict[str, str] | None = None,
    timeout: float = 30.0,
) -> tuple[int, dict[str, str], bytes]:
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=timeout)
    try:
        hdrs = dict(headers or {})
        if body is not None and "Content-Length" not in hdrs:
            hdrs["Content-Length"] = str(len(body))
        conn.request(method, path, body=body, headers=hdrs)
        resp = conn.getresponse()
        raw = resp.read()
        resp_headers = {k.lower(): v for k, v in resp.getheaders()}
        return resp.status, resp_headers, raw
    finally:
        conn.close()


def http_json(
    port: int,
    method: str,
    path: str,
    payload: dict | None = None,
    headers: dict[str, str] | None = None,
) -> tuple[int, dict[str, str], dict]:
    hdrs = dict(headers or {})
    body = None
    if payload is not None:
        body = json.dumps(payload).encode("utf-8")
        hdrs.setdefault("Content-Type", "application/json")
    status, resp_hdrs, raw = http_req(port, method, path, body=body, headers=hdrs)
    try:
        data = json.loads(raw.decode("utf-8"))
    except Exception:
        data = {"_raw": raw.decode("utf-8", errors="replace")}
    return status, resp_hdrs, data


def stripe_sign(raw_body: bytes, secret: str, ts: int | None = None) -> str:
    timestamp = int(time.time()) if ts is None else ts
    sig = hmac.new(
        secret.encode("utf-8"),
        f"{timestamp}.".encode("utf-8") + raw_body,
        hashlib.sha256,
    ).hexdigest()
    return f"t={timestamp},v1={sig}"


def extract_key_from_html(html: str) -> str | None:
    m = re.search(r"SBH1\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+", html)
    return m.group(0) if m else None


class ServerHandle:
    def __init__(self, bun: str, env: dict[str, str], port: int):
        self.bun = bun
        self.env = env
        self.port = port
        self.proc: subprocess.Popen | None = None

    def start(self) -> None:
        self.proc = subprocess.Popen(
            [self.bun, str(SITE_DIR / "server.ts")],
            cwd=str(SITE_DIR),
            env=self.env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        deadline = time.time() + 15.0
        while time.time() < deadline:
            if self.proc.poll() is not None:
                out, err = self.proc.communicate()
                raise RuntimeError(f"server exited early ({self.proc.returncode}): {out}\n{err}")
            try:
                status, _, _ = http_req(self.port, "GET", "/api/me", timeout=1.0)
                if status == 200:
                    return
            except Exception:
                time.sleep(0.1)
        raise RuntimeError("server did not start listening within 15s")

    def stop(self) -> None:
        if self.proc is None:
            return
        if self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=5.0)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait(timeout=5.0)
        self.proc = None


class Judge:
    def __init__(self) -> None:
        self.checks: list[dict] = []

    def check(self, name: str, ok: bool, detail: str = "") -> bool:
        self.checks.append({"name": name, "passed": bool(ok), "detail": detail})
        mark = "PASS" if ok else "FAIL"
        suffix = f" — {detail}" if detail else ""
        print(f"  [{mark}] {name}{suffix}")
        return bool(ok)


def run_suite(json_out: str | None) -> int:
    judge = Judge()
    bun = find_bun()
    stubhead_bin = os.environ.get("STUBHEAD_BIN", str(DEFAULT_BIN))
    if not Path(stubhead_bin).exists():
        raise RuntimeError(f"stubhead binary not found at {stubhead_bin}")
    signing_key = os.environ.get("STUBHEAD_SIGNING_KEY_PATH", str(DEFAULT_SIGNING_KEY))
    if not Path(signing_key).exists():
        raise RuntimeError(f"signing key not found at {signing_key}")

    webhook_secret = f"whsec_judge_{uuid.uuid4().hex}"
    port = free_port()
    sav_bytes = DEMO_SAV.read_bytes()

    with tempfile.TemporaryDirectory(prefix="stubhead-web-judge-") as data_dir:
        email_sink_dir = Path(data_dir) / "email-sink"
        env = dict(os.environ)
        env.update(
            {
                "PORT": str(port),
                "STUBHEAD_BIN": stubhead_bin,
                "STUBHEAD_DATA_DIR": data_dir,
                "STUBHEAD_EMAIL_SINK_DIR": str(email_sink_dir),
                "STUBHEAD_STRIPE_WEBHOOK_SECRET": webhook_secret,
                "STUBHEAD_SIGNING_KEY_PATH": signing_key,
            }
        )
        env.pop("FLY_APP_NAME", None)
        env.pop("NODE_ENV", None)
        env.pop("STUBHEAD_STRIPE_CLI_FALLBACK", None)
        env.pop("STUBHEAD_FASTMAIL_TOKEN", None)
        env.pop("STUBHEAD_EMAIL_WEBHOOK_URL", None)

        def read_sink_emails() -> list[dict]:
            if not email_sink_dir.exists():
                return []
            files = sorted(email_sink_dir.glob("*.json"))
            out: list[dict] = []
            for fp in files:
                out.append(json.loads(fp.read_text(encoding="utf-8")))
            return out

        srv = ServerHandle(bun, env, port)
        try:
            srv.start()

            def post_webhook(event: dict, sig_override: str | None = None) -> tuple[int, dict]:
                raw = json.dumps(event).encode("utf-8")
                hdrs = {"Content-Type": "application/json"}
                if sig_override is not None:
                    if sig_override:
                        hdrs["Stripe-Signature"] = sig_override
                else:
                    hdrs["Stripe-Signature"] = stripe_sign(raw, webhook_secret)
                status, _, resp_raw = http_req(port, "POST", "/api/stripe-webhook", body=raw, headers=hdrs)
                try:
                    data = json.loads(resp_raw.decode("utf-8"))
                except Exception:
                    data = {"_raw": resp_raw.decode("utf-8", errors="replace")}
                return status, data

            # 1. Demo load + run without licence (including HTML+CSV and XLSX/SPV export)
            st, _, demo = http_json(port, "GET", "/api/demo")
            demo_id = demo.get("datasetId", "")
            judge.check(
                "demo_load",
                st == 200 and bool(demo_id) and demo.get("n_cases") == 500,
                f"status={st} n_cases={demo.get('n_cases')}",
            )

            st, _, demo_run = http_json(
                port,
                "POST",
                "/api/run",
                {"datasetId": demo_id, "syntax": "DESCRIPTIVES VARIABLES=age income satisfaction.", "format": "both"},
            )
            judge.check(
                "demo_run_unlicensed",
                st == 200
                and demo_run.get("exitCode") == 0
                and "Descriptive Statistics" in (demo_run.get("csv") or "")
                and "<table" in (demo_run.get("html") or ""),
                f"status={st} exit={demo_run.get('exitCode')}",
            )

            st_xlsx, hdrs_xlsx, raw_xlsx = http_req(
                port,
                "POST",
                "/api/export",
                body=json.dumps(
                    {
                        "datasetId": demo_id,
                        "syntax": "DESCRIPTIVES VARIABLES=age.",
                        "format": "xlsx",
                    }
                ).encode("utf-8"),
                headers={"Content-Type": "application/json"},
            )
            st_spv, _, raw_spv = http_req(
                port,
                "POST",
                "/api/export",
                body=json.dumps(
                    {
                        "datasetId": demo_id,
                        "syntax": "DESCRIPTIVES VARIABLES=age.",
                        "format": "spv",
                    }
                ).encode("utf-8"),
                headers={"Content-Type": "application/json"},
            )
            judge.check(
                "export_xlsx_and_spv",
                st_xlsx == 200
                and raw_xlsx[:2] == b"PK"
                and "attachment" in hdrs_xlsx.get("content-disposition", "")
                and st_spv == 200
                and raw_spv[:2] == b"PK",
                f"xlsx={st_xlsx}({len(raw_xlsx)}B) spv={st_spv}({len(raw_spv)}B)",
            )

            st_pdf, hdrs_pdf, raw_pdf = http_req(
                port,
                "POST",
                "/api/export",
                body=json.dumps(
                    {
                        "datasetId": demo_id,
                        "syntax": "DESCRIPTIVES VARIABLES=age.",
                        "format": "pdf",
                    }
                ).encode("utf-8"),
                headers={"Content-Type": "application/json"},
            )
            judge.check(
                "export_pdf",
                st_pdf == 200
                and raw_pdf.startswith(b"%PDF-1.4")
                and "application/pdf" in hdrs_pdf.get("content-type", "")
                and "attachment" in hdrs_pdf.get("content-disposition", ""),
                f"pdf={st_pdf}({len(raw_pdf)}B)",
            )

            # 2. Upload real .sav + /api/run without licence -> 402 LICENCE_REQUIRED
            mp_body, mp_ct = encode_multipart({}, {"file": ("uploaded-survey.sav", sav_bytes, "application/octet-stream")})
            st, _, uploaded = http_req(port, "POST", "/api/inspect", body=mp_body, headers={"Content-Type": mp_ct})
            uploaded_json = json.loads(uploaded.decode("utf-8"))
            uploaded_id = uploaded_json.get("datasetId", "")
            judge.check(
                "upload_sav_inspect",
                st == 200 and bool(uploaded_id) and uploaded_json.get("n_cases") == 500,
                f"status={st} id={uploaded_id[:8]}",
            )

            st, _, unauth_run = http_json(
                port,
                "POST",
                "/api/run",
                {"datasetId": uploaded_id, "syntax": "DESCRIPTIVES VARIABLES=age."},
            )
            judge.check(
                "upload_run_requires_licence_402",
                st == 402 and unauth_run.get("code") == "LICENCE_REQUIRED",
                f"status={st} code={unauth_run.get('code')}",
            )

            # 3. Reject unsigned and bad-signature webhooks -> 400
            dummy_evt = {"id": "evt_bad_1", "type": "checkout.session.completed", "data": {"object": {}}}
            st_nosig, _ = post_webhook(dummy_evt, sig_override="")
            st_badsig, _ = post_webhook(dummy_evt, sig_override=f"t={int(time.time())},v1={'0' * 64}")
            judge.check(
                "webhook_rejects_bad_signature",
                st_nosig == 400 and st_badsig == 400,
                f"nosig={st_nosig} badsig={st_badsig}",
            )

            # 4. Signed checkout.session.completed webhook (Pro, User A) -> /thanks returns SBH1 key + cookie
            pro_a_session = f"cs_test_proA{uuid.uuid4().hex[:12]}"
            pro_a_customer = f"cus_proA_{uuid.uuid4().hex[:8]}"
            pro_a_sub = f"sub_proA_{uuid.uuid4().hex[:8]}"
            pro_a_email = "alice@research.example"
            pro_a_evt_id = f"evt_proA_{uuid.uuid4().hex[:8]}"
            pro_a_evt = {
                "id": pro_a_evt_id,
                "type": "checkout.session.completed",
                "data": {
                    "object": {
                        "id": pro_a_session,
                        "payment_status": "paid",
                        "customer": pro_a_customer,
                        "subscription": pro_a_sub,
                        "customer_details": {"email": pro_a_email},
                        "line_items": {"data": [{"quantity": 1, "price": {"id": PRO_PRICE_ID}}]},
                    }
                },
            }
            st_wh, wh_body = post_webhook(pro_a_evt)
            st_thanks, thanks_hdrs, thanks_raw = http_req(port, "GET", f"/thanks?session_id={pro_a_session}")
            thanks_html = thanks_raw.decode("utf-8", errors="replace")
            pro_a_key = extract_key_from_html(thanks_html)
            set_cookie = thanks_hdrs.get("set-cookie", "")
            judge.check(
                "webhook_pro_issue_and_thanks",
                st_wh == 200
                and wh_body.get("outcome") == "issued"
                and st_thanks == 200
                and pro_a_key is not None
                and "sh_licence=" in set_cookie
                and "HttpOnly" in set_cookie,
                f"wh={st_wh}/{wh_body.get('outcome')} thanks={st_thanks} key={'yes' if pro_a_key else 'no'}",
            )

            # 5. Duplicate webhook event ID -> idempotent duplicate: true + transactional email checks
            emails_after_first = read_sink_emails()
            pro_a_receipt = next((e for e in emails_after_first if e.get("to") == pro_a_email), None)
            judge.check(
                "email_receipt_sent_on_checkout_webhook",
                pro_a_receipt is not None
                and pro_a_key is not None
                and pro_a_receipt.get("from") == "support@stubhead.com"
                and pro_a_receipt.get("replyTo") == "support@stubhead.com"
                and pro_a_key in (pro_a_receipt.get("text") or "")
                and pro_a_key in (pro_a_receipt.get("html") or "")
                and re.search(r"\bVAT\b", pro_a_receipt.get("text") or "", flags=re.IGNORECASE) is None
                and re.search(r"\bVAT\b", pro_a_receipt.get("html") or "", flags=re.IGNORECASE) is None,
                f"count={len(emails_after_first)} to={pro_a_receipt.get('to') if pro_a_receipt else None}",
            )

            st_dup, dup_body = post_webhook(pro_a_evt)
            judge.check(
                "webhook_idempotent_duplicate",
                st_dup == 200 and dup_body.get("duplicate") is True,
                f"status={st_dup} body={dup_body}",
            )

            emails_after_dup = read_sink_emails()
            judge.check(
                "email_no_duplicate_on_replayed_webhook",
                len(emails_after_dup) == len(emails_after_first),
                f"before={len(emails_after_first)} after={len(emails_after_dup)}",
            )

            # Resend API (sessionId + auth + unknown session 404)
            st_rs_api, _, rs_api_body = http_json(
                port, "POST", "/api/licence/resend", {"sessionId": pro_a_session, "email": pro_a_email}
            )
            st_rs_miss, _, _ = http_json(
                port, "POST", "/api/licence/resend", {"sessionId": "cs_test_doesNotExist123"}
            )
            emails_after_resend = read_sink_emails()
            latest_email = emails_after_resend[-1] if emails_after_resend else {}
            judge.check(
                "email_resend_api_dispatches_and_validates",
                st_rs_api == 200
                and rs_api_body.get("sent") is True
                and rs_api_body.get("transport") == "sink"
                and st_rs_miss == 404
                and len(emails_after_resend) == len(emails_after_dup) + 1
                and pro_a_key is not None
                and pro_a_key in (latest_email.get("text") or ""),
                f"resend={st_rs_api} miss={st_rs_miss} emails={len(emails_after_resend)}",
            )

            # 6. Restart server on same temp STUBHEAD_DATA_DIR -> /resend returns exact same key
            srv.stop()
            srv.start()

            st_resend, _, resend_raw = http_req(port, "GET", f"/resend?session_id={pro_a_session}")
            resend_key = extract_key_from_html(resend_raw.decode("utf-8", errors="replace"))
            judge.check(
                "sqlite_durability_across_restart",
                st_resend == 200 and pro_a_key is not None and resend_key == pro_a_key,
                f"resend={st_resend} same_key={resend_key == pro_a_key}",
            )

            # 7. /api/activate, /api/me, /api/logout
            st_act, act_hdrs, act_body = http_json(port, "POST", "/api/activate", {"key": pro_a_key})
            cookie_val = act_hdrs.get("set-cookie", "").split(";")[0]
            st_me, _, me_body = http_json(port, "GET", "/api/me", headers={"Cookie": cookie_val})
            st_lo, lo_hdrs, lo_body = http_json(port, "POST", "/api/logout")
            judge.check(
                "activate_me_logout_flow",
                st_act == 200
                and act_body.get("authenticated") is True
                and st_me == 200
                and me_body.get("email") == pro_a_email
                and me_body.get("tier") == "pro"
                and st_lo == 200
                and lo_body.get("authenticated") is False
                and "Max-Age=0" in lo_hdrs.get("set-cookie", ""),
                f"act={st_act} me={me_body.get('tier')} logout={st_lo}",
            )

            # 8. /api/run on uploaded .sav with Pro key (also verifies persisted uploaded dataset survived restart!)
            st_run_cookie, _, run_cookie = http_json(
                port,
                "POST",
                "/api/run",
                {"datasetId": uploaded_id, "syntax": "DESCRIPTIVES VARIABLES=age income."},
                headers={"Cookie": f"sh_licence={pro_a_key}"},
            )
            st_run_bearer, _, run_bearer = http_json(
                port,
                "POST",
                "/api/run",
                {"datasetId": uploaded_id, "syntax": "DESCRIPTIVES VARIABLES=age income."},
                headers={"Authorization": f"Bearer {pro_a_key}"},
            )
            judge.check(
                "upload_run_with_pro_key_cookie_and_bearer",
                st_run_cookie == 200
                and run_cookie.get("exitCode") == 0
                and "Descriptive Statistics" in (run_cookie.get("csv") or "")
                and st_run_bearer == 200
                and run_bearer.get("exitCode") == 0
                and "Descriptive Statistics" in (run_bearer.get("csv") or ""),
                f"cookie={st_run_cookie}/{run_cookie.get('exitCode')} bearer={st_run_bearer}/{run_bearer.get('exitCode')}",
            )

            # 9. Forbidden verbs (HOST, INCLUDE, SAVE) rejected
            forbidden_results = []
            for verb, snippet in [
                ("HOST", 'HOST COMMAND=["id"].'),
                ("INCLUDE", 'INCLUDE FILE="/etc/passwd".'),
                ("SAVE", 'SAVE OUTFILE="/tmp/escape.sav".'),
            ]:
                st_f, _, res_f = http_json(
                    port,
                    "POST",
                    "/api/run",
                    {"datasetId": uploaded_id, "syntax": snippet},
                    headers={"Authorization": f"Bearer {pro_a_key}"},
                )
                rejected = (st_f != 200) or (res_f.get("exitCode") != 0 and not (res_f.get("csv") or "").strip())
                forbidden_results.append((verb, rejected, res_f.get("exitCode")))
            judge.check(
                "forbidden_verbs_rejected",
                all(r[1] for r in forbidden_results),
                ", ".join(f"{v}:exit={ec}" for v, _, ec in forbidden_results),
            )

            # Issue User B Pro licence for tenant isolation & subscription.updated checks
            pro_b_session = f"cs_test_proB{uuid.uuid4().hex[:12]}"
            pro_b_sub = f"sub_proB_{uuid.uuid4().hex[:8]}"
            pro_b_email = "bob@otherlab.example"
            post_webhook(
                {
                    "id": f"evt_proB_{uuid.uuid4().hex[:8]}",
                    "type": "checkout.session.completed",
                    "data": {
                        "object": {
                            "id": pro_b_session,
                            "payment_status": "paid",
                            "customer": f"cus_proB_{uuid.uuid4().hex[:8]}",
                            "subscription": pro_b_sub,
                            "customer_details": {"email": pro_b_email},
                            "line_items": {"data": [{"quantity": 1, "price": {"id": PRO_PRICE_ID}}]},
                        }
                    },
                }
            )
            _, _, thanks_b_raw = http_req(port, "GET", f"/thanks?session_id={pro_b_session}")
            pro_b_key = extract_key_from_html(thanks_b_raw.decode("utf-8", errors="replace"))
            assert pro_b_key, "failed to obtain User B key"

            # 10. Saved Projects CRUD + Tenant Isolation
            hdr_a = {"Authorization": f"Bearer {pro_a_key}"}
            hdr_b = {"Authorization": f"Bearer {pro_b_key}"}

            st_pc, _, proj = http_json(
                port,
                "POST",
                "/api/projects",
                {"name": "Wave 1 Descriptives", "syntax": "DESCRIPTIVES VARIABLES=age.", "datasetFilename": "wave1.sav"},
                headers=hdr_a,
            )
            proj_id = proj.get("id", "")
            st_pl_a, _, list_a = http_json(port, "GET", "/api/projects", headers=hdr_a)
            st_pu_a, _, upd_a = http_json(
                port,
                "PUT",
                f"/api/projects/{proj_id}",
                {"name": "Wave 1 Updated", "syntax": "DESCRIPTIVES VARIABLES=age income."},
                headers=hdr_a,
            )
            st_pl_b, _, list_b = http_json(port, "GET", "/api/projects", headers=hdr_b)
            st_pg_b, _, _ = http_json(port, "GET", f"/api/projects/{proj_id}", headers=hdr_b)
            st_pu_b, _, _ = http_json(port, "PUT", f"/api/projects/{proj_id}", {"name": "Hijack"}, headers=hdr_b)
            st_pd_b, _, _ = http_json(port, "DELETE", f"/api/projects/{proj_id}", headers=hdr_b)
            st_pd_a, _, del_a = http_json(port, "DELETE", f"/api/projects/{proj_id}", headers=hdr_a)
            judge.check(
                "projects_crud_and_tenant_isolation",
                st_pc == 201
                and st_pl_a == 200
                and any(p.get("id") == proj_id for p in list_a.get("projects", []))
                and st_pu_a == 200
                and upd_a.get("name") == "Wave 1 Updated"
                and st_pl_b == 200
                and len(list_b.get("projects", [])) == 0
                and st_pg_b == 404
                and st_pu_b == 404
                and st_pd_b == 404
                and st_pd_a == 200
                and del_a.get("deleted") is True,
                f"create={st_pc} updA={st_pu_a} isoB=({st_pg_b},{st_pu_b},{st_pd_b}) delA={st_pd_a}",
            )

            # 11. Batch API (multipart .sav + Bearer auth) + Tenant Isolation
            b_body, b_ct = encode_multipart(
                {"syntax": "DESCRIPTIVES VARIABLES=age satisfaction.", "format": "csv"},
                {"file": ("batch-input.sav", sav_bytes, "application/octet-stream")},
            )
            st_bc, _, bc_raw = http_req(
                port,
                "POST",
                "/api/batch",
                body=b_body,
                headers={"Content-Type": b_ct, **hdr_a},
            )
            bc_json = json.loads(bc_raw.decode("utf-8"))
            batch_id = bc_json.get("id", "")
            st_bg_a, _, bg_a = http_json(port, "GET", f"/api/batch/{batch_id}", headers=hdr_a)
            st_bl_a, _, bl_a = http_json(port, "GET", "/api/batch", headers=hdr_a)
            st_bg_b, _, _ = http_json(port, "GET", f"/api/batch/{batch_id}", headers=hdr_b)
            judge.check(
                "batch_api_and_tenant_isolation",
                st_bc == 201
                and bc_json.get("status") == "completed"
                and bc_json.get("exitCode") == 0
                and "Descriptive Statistics" in (bc_json.get("csv") or "")
                and st_bg_a == 200
                and "Descriptive Statistics" in (bg_a.get("csv") or "")
                and st_bl_a == 200
                and any(j.get("id") == batch_id for j in bl_a.get("jobs", []))
                and st_bg_b == 404,
                f"post={st_bc} getA={st_bg_a} getB={st_bg_b}",
            )

            # 12. Team Seats: 5 seats succeed & run, 6th -> 409, revoke seat 1 -> rejected, replacement succeeds
            team_session = f"cs_test_team{uuid.uuid4().hex[:12]}"
            team_customer = f"cus_team_{uuid.uuid4().hex[:8]}"
            team_sub = f"sub_team_{uuid.uuid4().hex[:8]}"
            team_email = "lead@teamlab.example"
            st_tw, tw_body = post_webhook(
                {
                    "id": f"evt_team_{uuid.uuid4().hex[:8]}",
                    "type": "checkout.session.completed",
                    "data": {
                        "object": {
                            "id": team_session,
                            "payment_status": "paid",
                            "customer": team_customer,
                            "subscription": team_sub,
                            "customer_details": {"email": team_email},
                            "line_items": {"data": [{"quantity": 1, "price": {"id": TEAM_PRICE_ID}}]},
                        }
                    },
                }
            )
            _, _, team_thanks_raw = http_req(port, "GET", f"/thanks?session_id={team_session}")
            team_key = extract_key_from_html(team_thanks_raw.decode("utf-8", errors="replace"))
            hdr_team = {"Authorization": f"Bearer {team_key}"}

            seats: list[dict] = []
            seats_ok = st_tw == 200 and tw_body.get("outcome") == "issued" and team_key is not None
            for idx in range(1, 6):
                st_s, _, seat = http_json(
                    port, "POST", "/api/team/seats", {"email": f"seat{idx}@teamlab.example"}, headers=hdr_team
                )
                if st_s != 201 or not seat.get("key"):
                    seats_ok = False
                    break
                st_sr, _, sr = http_json(
                    port,
                    "POST",
                    "/api/run",
                    {"datasetId": uploaded_id, "syntax": "DESCRIPTIVES VARIABLES=age."},
                    headers={"Authorization": f"Bearer {seat['key']}"},
                )
                if st_sr != 200 or sr.get("exitCode") != 0:
                    seats_ok = False
                    break
                seats.append(seat)

            st_s6, _, s6 = http_json(
                port, "POST", "/api/team/seats", {"email": "seat6@teamlab.example"}, headers=hdr_team
            )
            judge.check(
                "team_seats_create_five_and_enforce_limit_409",
                seats_ok and len(seats) == 5 and st_s6 == 409,
                f"created={len(seats)} 6th_status={st_s6} code={s6.get('code')}",
            )

            seat1 = seats[0]
            st_del_s1, _, _ = http_json(port, "DELETE", f"/api/team/seats/{seat1['id']}", headers=hdr_team)
            st_s1_after, _, s1_after = http_json(
                port,
                "POST",
                "/api/run",
                {"datasetId": uploaded_id, "syntax": "DESCRIPTIVES VARIABLES=age."},
                headers={"Authorization": f"Bearer {seat1['key']}"},
            )
            st_repl, _, repl_seat = http_json(
                port, "POST", "/api/team/seats", {"email": "replacement@teamlab.example"}, headers=hdr_team
            )
            st_repl_run, _, repl_run = http_json(
                port,
                "POST",
                "/api/run",
                {"datasetId": uploaded_id, "syntax": "DESCRIPTIVES VARIABLES=age."},
                headers={"Authorization": f"Bearer {repl_seat.get('key', '')}"},
            )
            judge.check(
                "team_seat_revoke_and_replacement",
                st_del_s1 == 200
                and st_s1_after in (402, 403)
                and st_repl == 201
                and st_repl_run == 200
                and repl_run.get("exitCode") == 0,
                f"del={st_del_s1} revoked_run={st_s1_after}/{s1_after.get('code')} repl={st_repl}/{st_repl_run}",
            )

            # 13. Refund Revocation (charge.refunded) -> User A Pro key immediately rejected
            st_ref, ref_body = post_webhook(
                {
                    "id": f"evt_refund_{uuid.uuid4().hex[:8]}",
                    "type": "charge.refunded",
                    "data": {
                        "object": {
                            "id": f"ch_{uuid.uuid4().hex[:10]}",
                            "customer": pro_a_customer,
                            "amount_refunded": 39000,
                            "refunded": True,
                        }
                    },
                }
            )
            st_ref_run, _, ref_run = http_json(
                port,
                "POST",
                "/api/run",
                {"datasetId": uploaded_id, "syntax": "DESCRIPTIVES VARIABLES=age."},
                headers=hdr_a,
            )
            st_ref_me, _, ref_me = http_json(port, "GET", "/api/me", headers=hdr_a)
            judge.check(
                "refund_revokes_pro_licence",
                st_ref == 200
                and ref_body.get("outcome") == "revoked"
                and st_ref_run in (402, 403)
                and st_ref_me == 200
                and ref_me.get("authenticated") is False
                and ref_me.get("revoked") is True,
                f"wh={st_ref}/{ref_body.get('outcome')} run={st_ref_run} me={ref_me}",
            )

            # 14. Subscription Cancellation (customer.subscription.deleted) -> Team parent AND active seats revoked
            st_can, can_body = post_webhook(
                {
                    "id": f"evt_cancel_{uuid.uuid4().hex[:8]}",
                    "type": "customer.subscription.deleted",
                    "data": {"object": {"id": team_sub, "customer": team_customer, "status": "canceled"}},
                }
            )
            st_team_after, _, _ = http_json(
                port,
                "POST",
                "/api/run",
                {"datasetId": uploaded_id, "syntax": "DESCRIPTIVES VARIABLES=age."},
                headers=hdr_team,
            )
            st_seat2_after, _, _ = http_json(
                port,
                "POST",
                "/api/run",
                {"datasetId": uploaded_id, "syntax": "DESCRIPTIVES VARIABLES=age."},
                headers={"Authorization": f"Bearer {seats[1]['key']}"},
            )
            st_repl_after, _, _ = http_json(
                port,
                "POST",
                "/api/run",
                {"datasetId": uploaded_id, "syntax": "DESCRIPTIVES VARIABLES=age."},
                headers={"Authorization": f"Bearer {repl_seat['key']}"},
            )
            judge.check(
                "subscription_deleted_revokes_parent_and_seats",
                st_can == 200
                and can_body.get("outcome") == "revoked"
                and st_team_after in (402, 403)
                and st_seat2_after in (402, 403)
                and st_repl_after in (402, 403),
                f"wh={st_can}/{can_body.get('outcome')} parent={st_team_after} seat2={st_seat2_after} repl={st_repl_after}",
            )

            # 15. customer.subscription.updated (upgrade Pro -> Team, then unpaid -> revoked)
            st_sub_up, sub_up_body = post_webhook(
                {
                    "id": f"evt_sub_up_{uuid.uuid4().hex[:8]}",
                    "type": "customer.subscription.updated",
                    "data": {
                        "object": {
                            "id": pro_b_sub,
                            "status": "active",
                            "items": {"data": [{"price": {"id": TEAM_PRICE_ID}}]},
                        }
                    },
                }
            )
            _, _, resend_b_raw = http_req(port, "GET", f"/resend?session_id={pro_b_session}")
            pro_b_upgraded_key = extract_key_from_html(resend_b_raw.decode("utf-8", errors="replace"))
            st_b_seats, _, b_seats_body = http_json(
                port, "GET", "/api/team/seats", headers={"Authorization": f"Bearer {pro_b_upgraded_key or ''}"}
            )
            st_sub_unpaid, unpaid_body = post_webhook(
                {
                    "id": f"evt_sub_unpaid_{uuid.uuid4().hex[:8]}",
                    "type": "customer.subscription.updated",
                    "data": {"object": {"id": pro_b_sub, "status": "unpaid"}},
                }
            )
            st_b_after, _, _ = http_json(
                port,
                "POST",
                "/api/run",
                {"datasetId": uploaded_id, "syntax": "DESCRIPTIVES VARIABLES=age."},
                headers={"Authorization": f"Bearer {pro_b_upgraded_key or ''}"},
            )
            judge.check(
                "subscription_updated_upgrade_and_unpaid_revoke",
                st_sub_up == 200
                and sub_up_body.get("outcome") == "updated"
                and st_b_seats == 200
                and b_seats_body.get("tier") == "team"
                and st_sub_unpaid == 200
                and unpaid_body.get("outcome") == "revoked"
                and st_b_after in (402, 403),
                f"up={st_sub_up}/{sub_up_body.get('outcome')} seats={st_b_seats} unpaid={st_sub_unpaid}/{st_b_after}",
            )

            # 16. Static assets & path traversal protection
            st_idx, _, idx_raw = http_req(port, "GET", "/")
            st_css, _, _ = http_req(port, "GET", "/styles.css")
            st_app, _, _ = http_req(port, "GET", "/app.ts")
            st_trav1, _, _ = http_req(port, "GET", "/../server.ts")
            st_trav2, _, _ = http_req(port, "GET", "/..%2fserver.ts")
            judge.check(
                "static_assets_and_path_traversal_blocked",
                st_idx == 200
                and b"Stubhead" in idx_raw
                and st_css == 200
                and st_app == 200
                and st_trav1 == 404
                and st_trav2 == 404,
                f"index={st_idx} css={st_css} app={st_app} trav=({st_trav1},{st_trav2})",
            )

            # 17. Navigation links on index page
            idx_html = idx_raw.decode("utf-8", errors="replace")
            judge.check(
                "index_links_compare_migrate_and_legal",
                all(
                    href in idx_html
                    for href in ('href="/compare"', 'href="/migrate"', 'href="/terms"', 'href="/privacy"', 'href="/refunds"')
                ),
                "index links /compare, /migrate, /terms, /privacy, /refunds",
            )

            # 18. /compare page (verified scoreboard numbers + honesty rules, no IBM head-to-head claim)
            st_cmp, _, cmp_raw = http_req(port, "GET", "/compare")
            cmp_html = cmp_raw.decode("utf-8", errors="replace")
            cmp_lower = cmp_html.lower()
            required_scoreboard_tokens = [
                "340",
                "252",
                "373",
                "67.6%",
                "1,885",
                "44",
                "62",
                "117",
                "37",
                "22",
                "77,040",
                "bench/scoreboard.py",
                "github.com/Huckcity/stubhead",
                "Where IBM SPSS still has more",
                "Where Stubhead beats the incumbent",
            ]
            has_all_cmp_tokens = all(tok in cmp_html for tok in required_scoreboard_tokens)
            forbids_ibm_h2h = (
                "do not hold an ibm spss" in cmp_lower
                and "head-to-head against ibm spss" not in cmp_lower
                and "benchmarked against ibm spss" not in cmp_lower
                and "verified against ibm spss" not in cmp_lower
            )
            judge.check(
                "compare_page_verified_numbers_and_honesty",
                st_cmp == 200 and has_all_cmp_tokens and forbids_ibm_h2h,
                f"status={st_cmp} tokens={has_all_cmp_tokens} honest={forbids_ibm_h2h}",
            )

            # 19. /migrate page (HOST/INCLUDE guidance, CLI commands, /api/batch)
            st_mig, _, mig_raw = http_req(port, "GET", "/migrate")
            mig_html = mig_raw.decode("utf-8", errors="replace")
            required_mig_tokens = [
                "HOST",
                "INCLUDE",
                "INSERT",
                "stubhead vars",
                "stubhead savdump",
                "stubhead run",
                "stubhead spv",
                "stubhead licence activate",
                "CTABLES",
                "MRSETS",
                "/api/batch",
                "Authorization: Bearer",
            ]
            mig_ok = all(tok in mig_html for tok in required_mig_tokens)
            judge.check(
                "migrate_page_guidance_and_commands",
                st_mig == 200 and mig_ok,
                f"status={st_mig} tokens={mig_ok}",
            )

            # 20. Legal pages (/terms, /privacy, /refunds): ALGD LTD, NI744090, support@stubhead.com, no VAT line
            legal_results = []
            for path in ("/terms", "/privacy", "/refunds"):
                st_leg, _, leg_raw = http_req(port, "GET", path)
                leg_html = leg_raw.decode("utf-8", errors="replace")
                ok_leg = (
                    st_leg == 200
                    and "ALGD LTD" in leg_html
                    and "NI744090" in leg_html
                    and "support@stubhead.com" in leg_html
                    and re.search(r"\bVAT\b", leg_html, flags=re.IGNORECASE) is None
                )
                legal_results.append((path, st_leg, ok_leg))
            judge.check(
                "legal_pages_terms_privacy_refunds",
                all(ok for _, _, ok in legal_results),
                ", ".join(f"{p}:{st}/{'ok' if ok else 'bad'}" for p, st, ok in legal_results),
            )

            # 21. Test-mode server rejects validly signed webhook with livemode=true -> 400
            st_lm, lm_body = post_webhook(
                {
                    "id": f"evt_livemode_mismatch_{uuid.uuid4().hex[:8]}",
                    "type": "checkout.session.completed",
                    "livemode": True,
                    "data": {"object": {}},
                }
            )
            judge.check(
                "webhook_rejects_livemode_mismatch",
                st_lm == 400 and "livemode" in str(lm_body.get("error", "")).lower(),
                f"status={st_lm} body={lm_body}",
            )

            # 22. M4 Distribution, Download & Support pages + navigation cross-links
            st_dl, _, dl_raw = http_req(port, "GET", "/download")
            dl_html = dl_raw.decode("utf-8", errors="replace")
            dl_tokens = [
                "https://github.com/Huckcity/stubhead/releases/latest",
                "Linux",
                "musl",
                "AppImage",
                "macOS",
                ".dmg",
                "Windows",
                ".msi",
                "stubhead.stubhead-sps",
                ".vsix",
                "plugins/python",
                "stubhead licence activate",
                "stubhead licence status",
            ]
            judge.check(
                "download_page_releases_plugins_and_activation",
                st_dl == 200 and all(tok in dl_html for tok in dl_tokens),
                f"status={st_dl} missing={[t for t in dl_tokens if t not in dl_html]}",
            )

            st_sup, _, sup_raw = http_req(port, "GET", "/support")
            sup_html = sup_raw.decode("utf-8", errors="replace")
            sup_lower = sup_html.lower()
            sup_ok = (
                st_sup == 200
                and "ALGD LTD" in sup_html
                and "NI744090" in sup_html
                and "support@stubhead.com" in sup_html
                and "billing.stripe.com" in sup_html
                and "github.com/Huckcity/stubhead/issues" in sup_html
                and "sla-free" in sup_lower
                and "security" in sup_lower
                and re.search(r"\bVAT\b", sup_html, flags=re.IGNORECASE) is None
            )
            judge.check(
                "support_page_sla_free_policy_and_legal_entity",
                sup_ok,
                f"status={st_sup}",
            )

            nav_pages = ["/", "/compare", "/migrate", "/download", "/support", "/terms", "/privacy", "/refunds"]
            nav_missing: list[str] = []
            for p in nav_pages:
                st_p, _, raw_p = http_req(port, "GET", p)
                html_p = raw_p.decode("utf-8", errors="replace")
                if st_p != 200 or 'href="/download"' not in html_p or 'href="/support"' not in html_p:
                    nav_missing.append(f"{p}:{st_p}")
            judge.check(
                "navigation_links_download_and_support",
                len(nav_missing) == 0,
                "all pages link /download and /support" if not nav_missing else f"missing={nav_missing}",
            )

            # 23. Site-tier OIDC SSO (PKCE S256 + RS256 JWKS + domain/state/sig/exp enforcement)
            sso_client_id = "stubhead-site-client"
            sso_client_secret = f"secret_oidc_{uuid.uuid4().hex}"
            idp = MockOidcIdp(sso_client_id, sso_client_secret)
            idp.start()
            try:
                # Fresh active Pro & Team licences to confirm 403 on /api/sso/config
                pro_sso_session = f"cs_test_proSso{uuid.uuid4().hex[:10]}"
                team_sso_session = f"cs_test_teamSso{uuid.uuid4().hex[:10]}"
                site_session = f"cs_test_site{uuid.uuid4().hex[:12]}"
                site_customer = f"cus_site_{uuid.uuid4().hex[:8]}"
                site_sub = f"sub_site_{uuid.uuid4().hex[:8]}"
                for sid, price_id, mail in [
                    (pro_sso_session, PRO_PRICE_ID, "pro-sso@example.org"),
                    (team_sso_session, TEAM_PRICE_ID, "team-sso@example.org"),
                    (site_session, SITE_PRICE_ID, "admin@acme-research.example"),
                ]:
                    post_webhook(
                        {
                            "id": f"evt_{sid}",
                            "type": "checkout.session.completed",
                            "data": {
                                "object": {
                                    "id": sid,
                                    "payment_status": "paid",
                                    "customer": site_customer if sid == site_session else f"cus_{sid[-8:]}",
                                    "subscription": site_sub if sid == site_session else f"sub_{sid[-8:]}",
                                    "customer_details": {"email": mail},
                                    "line_items": {"data": [{"quantity": 1, "price": {"id": price_id}}]},
                                }
                            },
                        }
                    )
                _, _, pro_sso_html = http_req(port, "GET", f"/thanks?session_id={pro_sso_session}")
                _, _, team_sso_html = http_req(port, "GET", f"/thanks?session_id={team_sso_session}")
                _, _, site_html = http_req(port, "GET", f"/thanks?session_id={site_session}")
                pro_sso_key = extract_key_from_html(pro_sso_html.decode("utf-8", errors="replace")) or ""
                team_sso_key = extract_key_from_html(team_sso_html.decode("utf-8", errors="replace")) or ""
                site_key = extract_key_from_html(site_html.decode("utf-8", errors="replace")) or ""

                sso_payload = {
                    "slug": "acme",
                    "issuer": idp.issuer,
                    "clientId": sso_client_id,
                    "clientSecret": sso_client_secret,
                    "allowedDomain": "acme-research.example",
                    "enabled": True,
                }
                st_unauth_sso, _, _ = http_json(port, "GET", "/api/sso/config")
                st_pro_put, _, _ = http_json(
                    port, "PUT", "/api/sso/config", sso_payload, headers={"Authorization": f"Bearer {pro_sso_key}"}
                )
                st_team_put, _, _ = http_json(
                    port, "PUT", "/api/sso/config", sso_payload, headers={"Authorization": f"Bearer {team_sso_key}"}
                )
                st_pro_get, _, _ = http_json(
                    port, "GET", "/api/sso/config", headers={"Authorization": f"Bearer {pro_sso_key}"}
                )
                judge.check(
                    "sso_config_rejects_pro_and_team_403",
                    st_unauth_sso == 401 and st_pro_put == 403 and st_team_put == 403 and st_pro_get == 403,
                    f"unauth={st_unauth_sso} pro_put={st_pro_put} team_put={st_team_put} pro_get={st_pro_get}",
                )

                hdr_site = {"Authorization": f"Bearer {site_key}"}
                st_site_put, _, site_put_body = http_json(port, "PUT", "/api/sso/config", sso_payload, headers=hdr_site)
                st_site_get, _, site_get_body = http_json(port, "GET", "/api/sso/config", headers=hdr_site)
                judge.check(
                    "sso_config_put_and_get_masks_secret",
                    st_site_put == 200
                    and st_site_get == 200
                    and site_get_body.get("configured") is True
                    and site_get_body.get("slug") == "acme"
                    and site_get_body.get("issuer") == idp.issuer
                    and site_get_body.get("clientId") == sso_client_id
                    and site_get_body.get("allowedDomain") == "acme-research.example"
                    and site_get_body.get("enabled") is True
                    and sso_client_secret not in json.dumps(site_put_body)
                    and sso_client_secret not in json.dumps(site_get_body),
                    f"put={st_site_put} get={st_site_get} secret_leaked={sso_client_secret in json.dumps(site_get_body)}",
                )

                def drive_sso_login(email: str, mode: str = "valid") -> tuple[int, dict[str, str], bytes, str]:
                    idp.next_email = email
                    idp.next_mode = mode
                    st_login, login_hdrs, _ = http_req(port, "GET", "/api/sso/login?org=acme")
                    assert st_login == 302, f"expected 302 from /api/sso/login, got {st_login}"
                    auth_loc = login_hdrs.get("location", "")
                    auth_parsed = urllib.parse.urlparse(auth_loc)
                    assert auth_parsed.port == idp.port and auth_parsed.path == "/authorize"
                    # Hit mock IdP /authorize -> 302 back to Stubhead /api/sso/callback
                    idp_conn = http.client.HTTPConnection("127.0.0.1", idp.port, timeout=10.0)
                    try:
                        idp_conn.request("GET", f"{auth_parsed.path}?{auth_parsed.query}")
                        idp_resp = idp_conn.getresponse()
                        idp_resp.read()
                        cb_loc = idp_resp.getheader("Location") or ""
                    finally:
                        idp_conn.close()
                    cb_parsed = urllib.parse.urlparse(cb_loc)
                    cb_path = f"{cb_parsed.path}?{cb_parsed.query}"
                    st_cb, cb_hdrs, cb_raw = http_req(port, "GET", cb_path)
                    return st_cb, cb_hdrs, cb_raw, cb_path

                # Full happy path + cookie -> /api/me + /api/run on uploaded .sav + seat reuse on second login
                st_cb1, cb1_hdrs, _, cb1_path = drive_sso_login("analyst@acme-research.example", "valid")
                sso_cookie_hdr = cb1_hdrs.get("set-cookie", "")
                sso_cookie = sso_cookie_hdr.split(";")[0]
                st_sso_me, _, sso_me = http_json(port, "GET", "/api/me", headers={"Cookie": sso_cookie})
                st_sso_run, _, sso_run = http_json(
                    port,
                    "POST",
                    "/api/run",
                    {"datasetId": uploaded_id, "syntax": "DESCRIPTIVES VARIABLES=age income."},
                    headers={"Cookie": sso_cookie},
                )
                # Second SSO login for same user should reuse the active seat key
                st_cb2, cb2_hdrs, _, _ = drive_sso_login("analyst@acme-research.example", "valid")
                sso_cookie2 = cb2_hdrs.get("set-cookie", "").split(";")[0]
                judge.check(
                    "sso_pkce_login_and_callback_issues_cookie_and_runs_sav",
                    st_cb1 == 302
                    and cb1_hdrs.get("location") == "/"
                    and "sh_licence=" in sso_cookie_hdr
                    and "HttpOnly" in sso_cookie_hdr
                    and st_sso_me == 200
                    and sso_me.get("authenticated") is True
                    and sso_me.get("email") == "analyst@acme-research.example"
                    and sso_me.get("tier") == "site"
                    and sso_me.get("isSeat") is True
                    and st_sso_run == 200
                    and sso_run.get("exitCode") == 0
                    and "Descriptive Statistics" in (sso_run.get("csv") or "")
                    and st_cb2 == 302
                    and sso_cookie2 == sso_cookie,
                    f"cb1={st_cb1} me={sso_me.get('email')}/{sso_me.get('tier')} run={st_sso_run}/{sso_run.get('exitCode')} reused={sso_cookie2 == sso_cookie}",
                )

                # Replayed state -> 400
                st_replay, _, replay_raw = http_req(port, "GET", cb1_path)
                judge.check(
                    "sso_rejects_replayed_state_400",
                    st_replay == 400 and b"INVALID_SSO_STATE" in replay_raw,
                    f"status={st_replay}",
                )

                # Wrong email domain -> 403 and no cookie
                st_bad_dom, bad_dom_hdrs, bad_dom_raw, _ = drive_sso_login("intruder@other-company.example", "valid")
                judge.check(
                    "sso_rejects_wrong_email_domain_403",
                    st_bad_dom == 403
                    and b"DOMAIN_NOT_ALLOWED" in bad_dom_raw
                    and "sh_licence=" not in bad_dom_hdrs.get("set-cookie", ""),
                    f"status={st_bad_dom}",
                )

                # Bad RS256 signature and expired ID token -> 401 and no cookie
                st_bad_sig, bad_sig_hdrs, bad_sig_raw, _ = drive_sso_login("analyst@acme-research.example", "bad_sig")
                st_exp_tok, exp_tok_hdrs, exp_tok_raw, _ = drive_sso_login("analyst@acme-research.example", "expired")
                judge.check(
                    "sso_rejects_bad_signature_and_expired_token_401",
                    st_bad_sig == 401
                    and b"INVALID_ID_TOKEN_SIGNATURE" in bad_sig_raw
                    and "sh_licence=" not in bad_sig_hdrs.get("set-cookie", "")
                    and st_exp_tok == 401
                    and b"ID_TOKEN_EXPIRED" in exp_tok_raw
                    and "sh_licence=" not in exp_tok_hdrs.get("set-cookie", ""),
                    f"bad_sig={st_bad_sig} expired={st_exp_tok}",
                )
            finally:
                idp.stop()

            # Revoked Pro A licence must also be refused by POST /api/licence/resend (403)
            st_rs_rev, _, _ = http_json(port, "POST", "/api/licence/resend", {"sessionId": pro_a_session})
            judge.check(
                "email_resend_rejects_revoked_licence_403",
                st_rs_rev == 403,
                f"status={st_rs_rev}",
            )
        finally:
            srv.stop()

    # 24. Live-mode guard: live buy.stripe.com URLs without ALLOW_LIVE=1 must refuse to start (exit non-zero)
    with tempfile.TemporaryDirectory(prefix="stubhead-live-guard-") as live_dir:
        live_env = dict(os.environ)
        live_env.update(
            {
                "PORT": str(free_port()),
                "STUBHEAD_BIN": stubhead_bin,
                "STUBHEAD_DATA_DIR": live_dir,
                "STUBHEAD_STRIPE_WEBHOOK_SECRET": webhook_secret,
                "STUBHEAD_SIGNING_KEY_PATH": signing_key,
                "STUBHEAD_PRICE_PRO": "price_liveGuardPro001",
                "STUBHEAD_PAYMENT_LINK_ID_PRO": "plink_liveGuardPro001",
                "STUBHEAD_PAYMENT_LINK_PRO": "https://buy.stripe.com/liveGuardPro001",
                "STUBHEAD_PRICE_TEAM": "price_liveGuardTeam001",
                "STUBHEAD_PAYMENT_LINK_ID_TEAM": "plink_liveGuardTeam001",
                "STUBHEAD_PAYMENT_LINK_TEAM": "https://buy.stripe.com/liveGuardTeam001",
                "STUBHEAD_PRICE_SITE": "price_liveGuardSite001",
                "STUBHEAD_PAYMENT_LINK_ID_SITE": "plink_liveGuardSite001",
                "STUBHEAD_PAYMENT_LINK_SITE": "https://buy.stripe.com/liveGuardSite001",
            }
        )
        live_env.pop("ALLOW_LIVE", None)
        live_env.pop("FLY_APP_NAME", None)
        live_env.pop("NODE_ENV", None)
        live_proc = subprocess.run(
            [bun, str(SITE_DIR / "server.ts")],
            cwd=str(SITE_DIR),
            env=live_env,
            capture_output=True,
            text=True,
            timeout=10.0,
        )
        live_combined = (live_proc.stdout + "\n" + live_proc.stderr).strip()
        judge.check(
            "live_mode_refuses_without_allow_live",
            live_proc.returncode != 0 and "ALLOW_LIVE" in live_combined,
            f"rc={live_proc.returncode}",
        )

    # 25. Python SDK smoke check (plugins/python/tests)
    py_env = dict(os.environ)
    py_env["STUBHEAD_BIN"] = stubhead_bin
    existing_pypath = py_env.get("PYTHONPATH", "")
    py_pkg_dir = str(ROOT / "plugins" / "python")
    py_env["PYTHONPATH"] = f"{py_pkg_dir}{os.pathsep}{existing_pypath}" if existing_pypath else py_pkg_dir
    py_proc = subprocess.run(
        [sys.executable, "-m", "unittest", "discover", "-s", str(ROOT / "plugins" / "python" / "tests"), "-v"],
        cwd=str(ROOT),
        env=py_env,
        capture_output=True,
        text=True,
        timeout=60.0,
    )
    py_combined = (py_proc.stdout + "\n" + py_proc.stderr).strip()
    py_ran = re.search(r"Ran (\d+) tests?", py_combined)
    judge.check(
        "python_sdk_unittest_suite",
        py_proc.returncode == 0 and py_ran is not None and int(py_ran.group(1)) >= 1,
        f"rc={py_proc.returncode} {py_ran.group(0) if py_ran else 'no-summary'}",
    )

    # 26. Frontend app.ts builds cleanly with bun
    build_proc = subprocess.run(
        [bun, "build", "--no-bundle", "--target=browser", str(SITE_DIR / "public" / "app.ts")],
        cwd=str(ROOT),
        capture_output=True,
        text=True,
        timeout=30.0,
    )
    judge.check(
        "frontend_app_ts_bun_build",
        build_proc.returncode == 0 and len(build_proc.stdout) > 0,
        f"rc={build_proc.returncode}",
    )

    passed = sum(1 for c in judge.checks if c["passed"])
    total = len(judge.checks)
    metric = 100.0 * passed / max(1, total)
    print(f"\nweb-hosted-m2: {passed}/{total} checks passed ({metric:.1f}%)")

    summary = {
        "judge": "web-hosted-m2",
        "passed": passed,
        "total": total,
        "metric": metric,
        "checks": judge.checks,
    }
    if json_out:
        out_path = Path(json_out)
        out_path.parent.mkdir(parents=True, exist_ok=True)
        out_path.write_text(json.dumps(summary, indent=2) + "\n")
    return 0 if passed == total else 1


def main(argv: list[str]) -> int:
    json_out = None
    i = 1
    while i < len(argv):
        if argv[i] == "--json" and i + 1 < len(argv):
            json_out = argv[i + 1]
            i += 2
        else:
            i += 1
    return run_suite(json_out)


if __name__ == "__main__":
    sys.exit(main(sys.argv))
