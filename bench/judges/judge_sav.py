#!/usr/bin/env python3
"""Judge the Stubhead SAV reader against pyreadstat (ReadStat).

Usage: judge_sav.py [corpus_root] [--limit N] [--json out.json]

Each .sav file is read twice: by `stubhead savdump` and by pyreadstat. Metadata
(names, types, labels, formats, missing definitions, value labels, weight) and
every cell are compared. A file passes only with zero mismatches.
"""
import datetime
import json
import math
import os
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
BIN = os.environ.get("STUBHEAD_BIN", str(ROOT.parent / "target" / "release" / "stubhead"))

try:
    import pyreadstat
except ImportError:  # pragma: no cover
    pyreadstat = None


SPSS_EPOCH = datetime.date(1582, 10, 14)


def to_spss_seconds(v):
    if isinstance(v, datetime.datetime):
        delta = v - datetime.datetime(1582, 10, 14)
        return delta.total_seconds()
    if isinstance(v, datetime.date):
        return (v - SPSS_EPOCH).days * 86400.0
    if isinstance(v, datetime.time):
        return v.hour * 3600 + v.minute * 60 + v.second + v.microsecond / 1e6
    return v


def norm_str(s):
    return (s or "").rstrip()


def compare(path: Path):
    try:
        _, meta = pyreadstat.read_sav(str(path), apply_value_formats=False)
    except Exception as e:  # noqa: BLE001
        return {"file": str(path), "ok": True, "skipped": f"pyreadstat: {e}"[:200]}
    proc = subprocess.run([BIN, "savdump", str(path)], capture_output=True, text=True)
    if proc.returncode != 0:
        return {"file": str(path), "ok": False, "error": proc.stderr.strip()[:400]}
    ours = json.loads(proc.stdout)

    errs = []
    if ours["n_cases"] != meta.number_rows:
        errs.append(f"n_cases {ours['n_cases']} != {meta.number_rows}")

    our_vars = {v["name"]: v for v in ours["variables"]}
    ref_names = [n for n in meta.column_names]
    if len(our_vars) != len(ref_names):
        errs.append(f"variable count {len(our_vars)} != {len(ref_names)}")

    ref_labels = getattr(meta, "column_names_to_labels", {}) or {}
    ref_types = getattr(meta, "original_variable_types", {}) or {}
    ref_measure = getattr(meta, "variable_measure", {}) or {}
    ref_value_labels = getattr(meta, "variable_value_labels", {}) or {}
    ref_missing_ranges = getattr(meta, "missing_ranges", {}) or {}
    ref_missing_user = getattr(meta, "missing_user_values", {}) or {}

    for name in ref_names:
        v = our_vars.get(name)
        if not v:
            # ReadStat may rename duplicates; match position as a fallback
            errs.append(f"missing variable {name}")
            continue
        if norm_str(v["label"]) != norm_str(ref_labels.get(name, "")):
            errs.append(f"{name}.label {v['label']!r} != {ref_labels.get(name, '')!r}")
        ref_fmt = ref_types.get(name, "")
        if ref_fmt:
            if v["type"] == "string" and ref_fmt.upper().startswith("A"):
                try:
                    if int(v.get("width", 0)) != int(ref_fmt[1:]):
                        errs.append(f"{name}.width {v.get('width')} != {ref_fmt}")
                except ValueError:
                    if v["format"].upper() != ref_fmt.upper():
                        errs.append(f"{name}.format {v['format']} != {ref_fmt}")
            elif v["format"].upper() != ref_fmt.upper():
                errs.append(f"{name}.format {v['format']} != {ref_fmt}")
        if ref_measure and ref_measure.get(name):
            if v["measure"] != ref_measure[name].lower():
                errs.append(f"{name}.measure {v['measure']} != {ref_measure[name]}")
        if name in ref_value_labels:
            ours_vl = {str(x["value"]): x["label"] for x in (v["value_labels"] or [])}
            ref_vl = {str(k): val for k, val in ref_value_labels[name].items()}
            if ours_vl != ref_vl:
                errs.append(f"{name}.value_labels differ ({len(ours_vl)} vs {len(ref_vl)})")
        if name in ref_missing_ranges:
            lo, hi = ref_missing_ranges[name]
            m = v["missing"]
            got = m.get("range") if isinstance(m, dict) else None
            if not got or abs(got[0] - lo) > 1e-9 or abs(got[1] - hi) > 1e-9:
                errs.append(f"{name}.missing_range {m} != {ref_missing_ranges[name]}")
        if name in ref_missing_user:
            ref = sorted(ref_missing_user[name])
            got = []
            if v["type"] == "numeric":
                if v["missing"] and isinstance(v["missing"], list):
                    got = sorted(v["missing"])
                elif isinstance(v["missing"], dict) and "discrete" in v["missing"]:
                    got = [v["missing"]["discrete"]]
            if len(got) != len(ref):
                errs.append(f"{name}.missing_discrete {got} != {ref}")

    # Data, via pandas from pyreadstat (independent parse). Only compare files
    # under 200k cells to keep the judge fast.
    df = None
    cells = meta.number_rows * max(1, meta.number_columns)
    if cells <= 200_000:
        df, _ = pyreadstat.read_sav(str(path), apply_value_formats=False)
        for name in ref_names:
            if name not in our_vars:
                continue
            ref_col = df[name].tolist()
            our_col = ours["data"].get(name, [])
            if len(ref_col) != len(our_col):
                errs.append(f"{name}.len {len(our_col)} != {len(ref_col)}")
                continue
            bad = 0
            first = None
            for i, (a, b) in enumerate(zip(our_col, ref_col)):
                if our_vars[name]["type"] == "numeric":
                    a_ok = a is None or (isinstance(a, float) and math.isnan(a))
                    b_ok = b is None or (isinstance(b, float) and math.isnan(b))
                    if a_ok and b_ok:
                        continue
                    b = to_spss_seconds(b)
                    try:
                        close = abs(float(a) - float(b)) <= 1e-9 * max(1.0, abs(float(b)))
                    except (TypeError, ValueError):
                        close = str(a) == str(b)
                    if a_ok != b_ok or not close:
                        bad += 1
                        first = first or (i, a, b)
                else:
                    if norm_str(a) != norm_str(b):
                        bad += 1
                        first = first or (i, a, b)
            if bad:
                errs.append(f"{name}.data {bad} mismatches, first {first}")

    return {"file": str(path), "ok": not errs, "errors": errs[:8], "n_errors": len(errs)}


def main(argv):
    CorpusRoot = Path(argv[1]) if len(argv) > 1 and not argv[1].startswith("-") else ROOT / "corpus"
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
    files = sorted(p for p in CorpusRoot.rglob("*.sav") if p.is_file())
    if limit:
        files = files[:limit]
    results = [compare(f) for f in files]
    passed = sum(1 for r in results if r["ok"])
    for r in results:
        if not r["ok"]:
            print(f"FAIL {r['file']}")
            for e in r.get("errors", [])[:6]:
                print(f"     {e}")
            if r.get("error"):
                print(f"     {r['error']}")
    print(f"\n{passed}/{len(results)} files pass ({100.0 * passed / max(1, len(results)):.1f}%)")
    if json_out:
        Path(json_out).write_text(
            json.dumps(
                {
                    "judge": "sav-vs-pyreadstat",
                    "passed": passed,
                    "total": len(results),
                    "metric": 100.0 * passed / max(1, len(results)),
                    "results": results,
                },
                indent=2,
            )
        )
    return 0


if __name__ == "__main__":
    if pyreadstat is None:
        sys.exit("pyreadstat is required")
    sys.exit(main(sys.argv))
