#!/usr/bin/env python3
"""Independent black-box judge for Stubhead hosted workbench (M2).

Spawns `bun site/server.ts` against a temporary SQLite data directory, drives
every hosted HTTP flow end to end (including a real server restart to prove
SQLite durability), and writes a JSON report when `--json <path>` is passed.

Usage: judge_web.py [--json bench/out/web.json]
"""
import hashlib
import hmac
import http.client
import json
import os
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import uuid
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SITE_DIR = ROOT / "site"
DEMO_SAV = SITE_DIR / "demo" / "demo.sav"
DEFAULT_BIN = ROOT / "target" / "release" / "stubhead"
DEFAULT_SIGNING_KEY = Path.home() / ".config" / "stubhead" / "licence-signing.pem"

PRO_PRICE_ID = "price_1Uhzr4RCupACf0ZEfIdxmOML"
TEAM_PRICE_ID = "price_1UhzrARCupACf0ZEkruccuTN"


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
        env = dict(os.environ)
        env.update(
            {
                "PORT": str(port),
                "STUBHEAD_BIN": stubhead_bin,
                "STUBHEAD_DATA_DIR": data_dir,
                "STUBHEAD_STRIPE_WEBHOOK_SECRET": webhook_secret,
                "STUBHEAD_SIGNING_KEY_PATH": signing_key,
            }
        )
        env.pop("FLY_APP_NAME", None)
        env.pop("NODE_ENV", None)
        env.pop("STUBHEAD_STRIPE_CLI_FALLBACK", None)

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

            # 5. Duplicate webhook event ID -> idempotent duplicate: true
            st_dup, dup_body = post_webhook(pro_a_evt)
            judge.check(
                "webhook_idempotent_duplicate",
                st_dup == 200 and dup_body.get("duplicate") is True,
                f"status={st_dup} body={dup_body}",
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
                "186",
                "216",
                "373",
                "57.9%",
                "1,657",
                "35",
                "62",
                "117",
                "37",
                "65,172",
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
        finally:
            srv.stop()

    # 22. Live-mode guard: live buy.stripe.com URLs without ALLOW_LIVE=1 must refuse to start (exit non-zero)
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

    # 23. Python SDK smoke check (plugins/python/tests)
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
