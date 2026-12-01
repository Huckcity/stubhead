#!/usr/bin/env python3
"""End-to-end judge: real .sav files -> Stubhead syntax/stats engine -> tables.

For every system file in the corpus, run `GET FILE=... . DESCRIPTIVES ALL.` and
compare each variable's N/mean/SD/min/max/sum with values recomputed from
pyreadstat in numpy. The oracle never touches Stubhead code.

Usage: judge_e2e.py [corpus_root] [--limit N] [--json out.json]
"""
import json
import math
import os
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
BIN = os.environ.get("STUBHEAD_BIN", str(ROOT.parent / "target" / "release" / "stubhead"))

import numpy as np  # noqa: E402
import pyreadstat  # noqa: E402


def parse_csv(text):
    """Return {variable: {column: value}} from the Descriptive Statistics table."""
    rows = {}
    header = None
    for line in text.splitlines():
        if line.startswith("Table:"):
            header = None
            continue
        if not line.strip():
            continue
        fields = line.split(",")
        if fields and fields[0] == "" and header is None:
            header = fields
            continue
        if header and fields[0] and fields[0] not in ("Valid N (listwise)", "Missing N (listwise)"):
            rows[fields[0]] = dict(zip(header, fields))
    return rows


def truth(path):
    df, meta = pyreadstat.read_sav(str(path), apply_value_formats=False)
    out = {}
    user_missing = getattr(meta, "missing_user_values", {}) or {}
    ranges = getattr(meta, "missing_ranges", {}) or {}
    for name in meta.column_names:
        if name not in df:
            continue
        series = df[name]
        if series.dtype.kind not in "if":
            continue
        values = np.asarray(series, dtype=float)
        mask = ~np.isnan(values)
        if name in user_missing:
            for v in user_missing[name]:
                mask &= values != v
        if name in ranges:
            lo, hi = ranges[name]
            mask &= ~((values >= lo) & (values <= hi))
        v = values[mask]
        if v.size == 0:
            continue
        out[name] = {
            "N": int(v.size),
            "Mean": float(v.mean()),
            "Std Dev": float(v.std(ddof=1)) if v.size > 1 else float("nan"),
            "Minimum": float(v.min()),
            "Maximum": float(v.max()),
            "Sum": float(v.sum()),
        }
    return out


def close(a, b, rel=1e-6):
    """Compare against a value displayed with a fixed number of decimals.

    Tables print at SPSS's display precision, so round the oracle value to the
    decimals shown before comparing (and require the rounding to agree).
    """
    try:
        a = float(a); b = float(b)
    except (TypeError, ValueError):
        return False
    if math.isnan(a) and math.isnan(b):
        return True
    if math.isnan(a) or math.isnan(b):
        return False
    shown = str(a)
    decimals = len(shown.split(".")[1]) if "." in shown and "e" not in shown.lower() else 0
    # SPSS columns never show more than 3 decimals; allow 5 for safety.
    decimals = min(decimals, 5)
    return abs(round(b, decimals) - a) < 1e-9 or abs(a - b) <= rel * max(1.0, abs(b))


def check(path):
    try:
        ref = truth(path)
    except Exception as e:  # noqa: BLE001
        return {"file": str(path), "skipped": str(e)[:120]}
    with tempfile.TemporaryDirectory() as td:
        sps = Path(td) / "e2e.sps"
        sps.write_text(f"GET FILE='{path}'.\nDESCRIPTIVES ALL.\n")
        proc = subprocess.run([BIN, "run", str(sps)], capture_output=True, text=True, timeout=120)
    if proc.returncode != 0:
        return {"file": str(path), "error": (proc.stderr or "failed").strip()[:200]}
    rows = parse_csv(proc.stdout)
    checked = 0
    bad = []
    for name, expected in ref.items():
        got = rows.get(name)
        if not got:
            bad.append(f"{name}: missing row")
            continue
        for col, want in expected.items():
            checked += 1
            if not close(got.get(col), want):
                bad.append(f"{name}.{col}: {got.get(col)} != {want}")
    return {"file": str(path), "checked": checked, "errors": bad[:10], "n_errors": len(bad)}


def main(argv):
    corpus = Path(argv[1]) if len(argv) > 1 and not argv[1].startswith("-") else ROOT / "corpus/sav"
    limit = None
    json_out = None
    i = 1
    while i < len(argv):
        if argv[i] == "--limit":
            limit = int(argv[i + 1]); i += 2
        elif argv[i] == "--json":
            json_out = argv[i + 1]; i += 2
        else:
            i += 1
    files = sorted(p for p in corpus.rglob("*.sav") if p.is_file())
    if limit:
        files = files[:limit]
    results = [check(f) for f in files]
    checked = sum(r.get("checked", 0) for r in results)
    errors = sum(r.get("n_errors", 0) for r in results) + sum(
        1 for r in results if r.get("error")
    )
    ok_cells = checked - sum(r.get("n_errors", 0) for r in results)
    pct = 100.0 * ok_cells / max(1, checked)
    for r in results:
        if r.get("error"):
            print(f"FAIL {r['file']}: {r['error']}")
        elif r.get("n_errors"):
            print(f"MISMATCH {r['file']}: {r['errors'][:3]}")
    print(f"\n{ok_cells}/{checked} cells match ({pct:.1f}%) across {len(results)} files")
    summary = {
        "judge": "e2e-descriptives",
        "passed": ok_cells,
        "total": checked,
        "metric": pct,
        "files": len(results),
        "errors": [r for r in results if r.get("error") or r.get("n_errors")][:100],
    }
    if json_out:
        Path(json_out).write_text(json.dumps(summary, indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
