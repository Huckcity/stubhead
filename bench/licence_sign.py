#!/usr/bin/env python3
"""Issue and verify Stubhead licence keys (vendor-side, offline).

The private key lives outside the repo (~/.config/stubhead/licence-signing.pem).
Usage:
  licence_sign.py issue --tier pro --email a@b.c --days 365 [--seats 1] [--order pi_...]
  licence_sign.py verify <key>
"""
import argparse
import base64
import json
import sys
import time
from pathlib import Path

from cryptography.hazmat.primitives import serialization

KEY_PATH = Path.home() / ".config" / "stubhead" / "licence-signing.pem"


def b64(data: bytes) -> str:
    return base64.urlsafe_b64encode(data).rstrip(b"=").decode()


def issue(args):
    key = serialization.load_pem_private_key(KEY_PATH.read_bytes(), password=None)
    now = int(time.time())
    payload = {
        "v": 1,
        "product": "stubhead",
        "tier": args.tier,
        "email": args.email,
        "seats": args.seats,
        "iat": now,
        "exp": 0 if args.days == 0 else now + args.days * 86400,
        "order": args.order or "",
    }
    raw = json.dumps(payload, separators=(",", ":"), sort_keys=True).encode()
    sig = key.sign(raw)
    return f"SBH1.{b64(raw)}.{b64(sig)}"


def main():
    parser = argparse.ArgumentParser()
    sub = parser.add_subparsers(dest="cmd", required=True)
    p = sub.add_parser("issue")
    p.add_argument("--tier", choices=["pro", "team", "site"], default="pro")
    p.add_argument("--email", required=True)
    p.add_argument("--days", type=int, default=365)
    p.add_argument("--seats", type=int, default=1)
    p.add_argument("--order", default="")
    p.add_argument("--out", default="")
    sub.add_parser("verify")
    args = parser.parse_args()
    if args.cmd == "issue":
        key = issue(args)
        if args.out:
            Path(args.out).write_text(key)
        print(key)
    else:
        print("verify the key with `stubhead licence verify <key>`")


if __name__ == "__main__":
    main()
