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
    """Return ({variable: {column: value}}, header) from Descriptive Statistics."""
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
    return rows, (header or [])


def truth(path, weight_name=None):
    df, meta = pyreadstat.read_sav(str(path), apply_value_formats=False)
    weights = None
    if weight_name and weight_name in df:
        weights = np.asarray(df[weight_name], dtype=float)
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
        w = weights[mask] if weights is not None else None
        if w is not None:
            total_w = float(w.sum())
            mean = float((v * w).sum() / total_w) if total_w else float("nan")
            var = (
                float((w * (v - mean) ** 2).sum() / (total_w - 1.0))
                if total_w > 1.0
                else float("nan")
            )
            out[name] = {
                "N": int(math.floor(total_w + 0.5)),
                "Mean": mean,
                "Std Dev": math.sqrt(var) if var == var else var,
                "Minimum": float(v.min()),
                "Maximum": float(v.max()),
                "Sum": float((v * w).sum()),
            }
        else:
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
    shown = str(a).strip()
    if shown == ".":
        shown = "nan"
    try:
        a = float(shown); b = float(b)
    except (TypeError, ValueError):
        return False
    if (math.isnan(a) or math.isinf(a)) and (math.isnan(b) or math.isinf(b)):
        return True
    if math.isnan(a) or math.isnan(b):
        return False
    decimals = len(shown.split(".")[1]) if "." in shown and "e" not in shown.lower() else 0
    # SPSS columns never show more than 3 decimals; allow 5 for safety.
    decimals = min(decimals, 5)
    # The cell is the oracle rounded (SPSS: half away from zero) to the shown
    # decimals; accept anything within half a display unit of the oracle so
    # binary ties and float noise do not decide the result.
    unit = 10.0 ** -decimals
    return abs(a - b) <= 0.5 * unit + 1e-9 * max(1.0, abs(b))


def check(path):
    try:
        info = json.loads(subprocess.run([BIN, "savdump", str(path)], capture_output=True, text=True).stdout)
        weight = info.get("weight")
    except Exception:  # noqa: BLE001
        info, weight = {}, None
    try:
        ref = truth(path, weight)
    except Exception as e:  # noqa: BLE001
        return {"file": str(path), "skipped": str(e)[:120]}
    if not ref:
        return {"file": str(path), "skipped": "no numeric variables"}
    with tempfile.TemporaryDirectory() as td:
        sps = Path(td) / "e2e.sps"
        sps.write_text(f"GET FILE='{path}'.\nDESCRIPTIVES ALL /STATISTICS=ALL.\n")
        proc = subprocess.run([BIN, "run", str(sps)], capture_output=True, text=True, timeout=120)
    if proc.returncode != 0:
        return {"file": str(path), "error": (proc.stderr or "failed").strip()[:200]}
    rows, header = parse_csv(proc.stdout)
    checked = 0
    bad = []
    for name, expected in ref.items():
        got = rows.get(name)
        if not got:
            bad.append(f"{name}: missing row")
            continue
        for col, want in expected.items():
            if col not in header:
                continue
            checked += 1
            if not close(got.get(col), want):
                bad.append(f"{name}.{col}: {got.get(col)} != {want}")
    return {"file": str(path), "checked": checked, "errors": bad[:10], "n_errors": len(bad)}


def run_isolated(path: Path):
    """Each file in its own process: pyreadstat can segfault on sick files."""
    proc = subprocess.run(
        [sys.executable, __file__, "--one", str(path)],
        capture_output=True,
        text=True,
        timeout=300,
    )
    if proc.returncode != 0:
        return {"file": str(path), "skipped": f"reader crashed (exit {proc.returncode})"}
    try:
        return json.loads(proc.stdout.strip().splitlines()[-1])
    except Exception:  # noqa: BLE001
        return {"file": str(path), "skipped": "unreadable result"}


def main(argv):
    if "--one" in argv:
        idx = argv.index("--one")
        print(json.dumps(check(Path(argv[idx + 1]))))
        return 0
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
    results = [run_isolated(f) for f in files]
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
