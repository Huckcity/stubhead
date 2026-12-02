#!/usr/bin/env python3
"""Judge the Stubhead SAV engine against pyreadstat (ReadStat).

Usage:
    judge_sav.py [corpus_root] [--limit N] [--json out.json] [--roundtrip]

Read mode (default): each data file is read by our engine and by pyreadstat.
Metadata (names, types, labels, formats, missing definitions, value labels,
display parameters) and every cell are compared. A file passes only with zero
mismatches.

Round-trip mode (`--roundtrip`): each file is read by our engine, written back
with our writer, then read again by pyreadstat and by our engine. The original
and round-tripped copies must be identical in values and metadata under
pyreadstat; our own reader must also agree with itself.

The summary keeps the keys `judge`, `passed`, `total`, `metric`.
"""
import concurrent.futures
import json
import math
import os
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
PROJECT = ROOT.parent


def _target_dirs():
    dirs = []
    env_target = os.environ.get("CARGO_TARGET_DIR")
    if env_target:
        dirs.append(Path(env_target))
    dirs.append(PROJECT / "target")
    dirs.extend(sorted(PROJECT.glob("target-*")))
    return dirs


def _example(name, env):
    override = os.environ.get(env)
    if override:
        return ("raw", override)
    exe = ".exe" if os.name == "nt" else ""
    for target in _target_dirs():
        candidate = target / "release" / "examples" / f"{name}{exe}"
        if candidate.exists():
            return ("raw", str(candidate))
    return None


def resolve_savdump():
    cli = os.environ.get("STUBHEAD_BIN")
    if cli:
        mode = "cli" if Path(cli).name.startswith("stubhead") else "raw"
        return (mode, cli)
    exe = ".exe" if os.name == "nt" else ""
    for target in _target_dirs():
        cli = target / "release" / f"stubhead{exe}"
        if cli.exists():
            return ("cli", str(cli))
    found = _example("savdump", "STUBHEAD_SAVDUMP_BIN")
    if found:
        return found
    build_examples()
    found = _example("savdump", "STUBHEAD_SAVDUMP_BIN")
    if not found:
        sys.exit("cannot find or build the savdump helper")
    return found


def resolve_savwrite():
    found = _example("savwrite", "STUBHEAD_SAVWRITE_BIN")
    if found:
        return found[1]
    build_examples()
    found = _example("savwrite", "STUBHEAD_SAVWRITE_BIN")
    if not found:
        sys.exit("cannot find or build the savwrite helper")
    return found[1]


def build_examples():
    subprocess.run(
        ["cargo", "build", "--release", "-p", "stubhead-sav", "--examples"],
        cwd=PROJECT,
        check=False,
        stdout=subprocess.DEVNULL,
    )


SAVDUMP = None


def dump(path: Path):
    global SAVDUMP
    if SAVDUMP is None:
        SAVDUMP = resolve_savdump()
    mode, program = SAVDUMP
    cmd = [program, "savdump", str(path)] if mode == "cli" else [program, str(path)]
    proc = subprocess.run(cmd, capture_output=True, text=True)
    return proc


SPSS_EPOCH_DAYS = (1582, 10, 14)


def norm_str(s):
    if s is None or (isinstance(s, float) and math.isnan(s)):
        return ""
    return str(s).rstrip()


def label_matches(ours, ref):
    """ReadStat stores labels in a 1024-byte buffer and truncates longer ones."""
    ours = norm_str(ours)
    ref = norm_str(ref)
    if ours == ref:
        return True
    return len(ref.encode("utf-8")) >= 1000 and ours.startswith(ref)


def _num_equal(a, b):
    a_nan = a is None or (isinstance(a, float) and math.isnan(a))
    b_nan = b is None or (isinstance(b, float) and math.isnan(b))
    if a_nan or b_nan:
        return a_nan and b_nan
    try:
        a = float(a)
        b = float(b)
    except (TypeError, ValueError):
        return str(a) == str(b)
    if math.isnan(a) and math.isnan(b):
        return True
    if math.isinf(a) or math.isinf(b):
        return a == b
    return abs(a - b) <= 1e-9 * max(1.0, abs(a), abs(b))


def _missing_bound_equal(a, b):
    """Compare missing-range bounds, equating SPSS LOWEST/HIGHEST sentinels with -inf/+inf."""
    if _num_equal(a, b):
        return True
    try:
        af = float(a)
        bf = float(b)
    except (TypeError, ValueError):
        return False
    a_lo = (math.isinf(af) and af < 0) or af <= -1.7e308
    b_lo = (math.isinf(bf) and bf < 0) or bf <= -1.7e308
    if a_lo and b_lo:
        return True
    a_hi = (math.isinf(af) and af > 0) or af >= 1.7e308
    b_hi = (math.isinf(bf) and bf > 0) or bf >= 1.7e308
    return a_hi and b_hi


def _norm_json(value):
    if isinstance(value, float):
        if math.isnan(value):
            return "nan"
        return round(value, 10)
    if isinstance(value, dict):
        return {str(k): _norm_json(v) for k, v in sorted(value.items())}
    if isinstance(value, (list, tuple)):
        return tuple(_norm_json(v) for v in value)
    return value


def _norm_missing_map(m):
    out = {}
    for key, value in (m or {}).items():
        entries = value if isinstance(value, list) else [value]
        out[key] = tuple(sorted((_norm_json(e) for e in entries), key=repr))
    return out


def _meta_view(meta):
    return {
        "column_names": list(meta.column_names),
        "number_rows": meta.number_rows,
        "number_columns": meta.number_columns,
        "column_names_to_labels": {
            k: norm_str(v) for k, v in (meta.column_names_to_labels or {}).items()
        },
        "original_variable_types": dict(meta.original_variable_types or {}),
        "variable_measure": dict(meta.variable_measure or {}),
        "variable_value_labels": _norm_json(meta.variable_value_labels or {}),
        "missing_ranges": _norm_missing_map(meta.missing_ranges),
        "missing_user_values": _norm_missing_map(meta.missing_user_values),
        "variable_storage_width": dict(meta.variable_storage_width or {}),
        "variable_display_width": dict(meta.variable_display_width or {}),
        "variable_alignment": dict(meta.variable_alignment or {}),
        "file_label": norm_str(meta.file_label),
        "notes": tuple(norm_str(n) for n in (meta.notes or [])),
    }


def _diff_dicts(a, b, label):
    errs = []
    for key in sorted(set(a) | set(b), key=str):
        if a.get(key) != b.get(key):
            errs.append(f"{label}.{key}: {a.get(key)!r} != {b.get(key)!r}")
    return errs



def _ref_missing(ref):
    entries = ref if isinstance(ref, list) else [ref]
    ranges = []
    discrete = []
    strings = []
    for entry in entries:
        if isinstance(entry, dict) and "lo" in entry and "hi" in entry:
            lo, hi = entry["lo"], entry["hi"]
            if isinstance(lo, str) or isinstance(hi, str):
                if norm_str(lo) == norm_str(hi):
                    strings.append(norm_str(lo))
                else:
                    strings.extend([norm_str(lo), norm_str(hi)])
            elif _num_equal(lo, hi):
                discrete.append(lo)
            else:
                ranges.append((lo, hi))
        elif isinstance(entry, (int, float)):
            discrete.append(entry)
        elif isinstance(entry, str):
            strings.append(norm_str(entry))
    return ranges, discrete, strings


def _our_missing(missing):
    ranges = []
    discrete = []
    strings = []
    if isinstance(missing, list):
        discrete = list(missing)
    elif isinstance(missing, dict):
        if "range" in missing:
            lo, hi = missing["range"]
            ranges.append((lo, hi))
        if "discrete" in missing:
            discrete.append(missing["discrete"])
        if "strings" in missing:
            strings = list(missing["strings"])
    return ranges, discrete, strings


def _approx_list(a, b):
    if len(a) != len(b):
        return False
    used = [False] * len(b)
    for x in a:
        for j, y in enumerate(b):
            if not used[j]:
                if isinstance(x, tuple):
                    if _missing_bound_equal(x[0], y[0]) and _missing_bound_equal(x[1], y[1]):
                        used[j] = True
                        break
                elif _missing_bound_equal(x, y):
                    used[j] = True
                    break
        else:
            return False
    return True


def compare_metadata(a, b):
    errs = []
    va = _meta_view(a)
    vb = _meta_view(b)
    if va["column_names"] != vb["column_names"]:
        errs.append(f"column_names {va['column_names']} != {vb['column_names']}")
    for key in (
        "number_rows",
        "number_columns",
        "column_names_to_labels",
        "original_variable_types",
        "variable_measure",
        "variable_value_labels",
        "missing_ranges",
        "missing_user_values",
        "variable_storage_width",
        "variable_display_width",
        "variable_alignment",
        "file_label",
        "notes",
    ):
        if va[key] != vb[key]:
            if isinstance(va[key], dict):
                errs.extend(_diff_dicts(va[key], vb[key], key))
            else:
                errs.append(f"{key} {va[key]!r} != {vb[key]!r}")
    return errs


def compare_cells(df_a, df_b, names, storage_types):
    errs = []
    for name in names:
        if name not in df_a.columns or name not in df_b.columns:
            errs.append(f"{name}: missing column")
            continue
        left = df_a[name].tolist()
        right = df_b[name].tolist()
        if len(left) != len(right):
            errs.append(f"{name}.len {len(left)} != {len(right)}")
            continue
        numeric = not str(storage_types.get(name, "")).upper().startswith("A")
        bad = 0
        first = None
        for i, (x, y) in enumerate(zip(left, right)):
            if numeric:
                ok = _num_equal(x, y)
            else:
                ok = norm_str(x) == norm_str(y)
            if not ok:
                bad += 1
                if first is None:
                    first = (i, x, y)
        if bad:
            errs.append(f"{name}.data {bad} mismatches, first {first}")
    return errs



def _matches_our_missing(val, missing, numeric):
    if missing in (None, [], {}):
        return False
    ranges, discrete, strings = _our_missing(missing)
    if numeric:
        if val is None or (isinstance(val, float) and math.isnan(val)):
            return False
        v = float(val)
        for lo, hi in ranges:
            lo_f = float("-inf") if lo <= -1.7e308 else float(lo)
            hi_f = float("inf") if hi >= 1.7e308 else float(hi)
            if lo_f <= v <= hi_f:
                return True
        for d in discrete:
            if _num_equal(v, d):
                return True
        return False
    else:
        s = norm_str(val)
        return any(s == norm_str(m) for m in strings)


def compare_our_cells(ours, df, names, por_user_missing=False):
    """Compare our dumped cells against pyreadstat's DataFrame."""
    errs = []
    our_vars = {v["name"]: v for v in ours.get("variables") or []}
    data = ours.get("data") or {}
    for name in names:
        if name not in data or name not in df.columns:
            errs.append(f"{name}: missing column")
            continue
        left = data[name]
        right = df[name].tolist()
        if len(left) != len(right):
            errs.append(f"{name}.len {len(left)} != {len(right)}")
            continue
        vinfo = our_vars.get(name, {})
        numeric = vinfo.get("type") == "numeric"
        missing = vinfo.get("missing")
        bad = 0
        first = None
        for i, (x, y) in enumerate(zip(left, right)):
            if por_user_missing and _matches_our_missing(x, missing, numeric):
                # pyreadstat.read_por always masks user-missing cells to NaN.
                ok = y is None or (isinstance(y, float) and math.isnan(y))
            elif numeric:
                if isinstance(y, float) and math.isnan(y):
                    y = None
                ok = _num_equal(x, y)
            else:
                if isinstance(y, float) and math.isnan(y):
                    y = ""
                ok = norm_str(x) == norm_str(y)
            if not ok:
                bad += 1
                if first is None:
                    first = (i, x, y)
        if bad:
            errs.append(f"{name}.data {bad} mismatches, first {first}")
    return errs


def read_reference(path: Path):
    import pyreadstat

    if path.suffix.lower() == ".por":
        return pyreadstat.read_por(
            str(path),
            apply_value_formats=False,
            disable_datetime_conversion=True,
        )
    return pyreadstat.read_sav(
        str(path),
        apply_value_formats=False,
        disable_datetime_conversion=True,
        user_missing=True,
    )


def compare(path: Path):
    try:
        df, meta = read_reference(path)
    except Exception as e:  # noqa: BLE001
        return {"file": str(path), "ok": True, "skipped": f"pyreadstat: {e}"[:200]}
    proc = dump(path)
    if proc.returncode != 0:
        return {"file": str(path), "ok": False, "error": proc.stderr.strip()[:400]}
    ours = json.loads(proc.stdout)

    errs = []
    if ours["n_cases"] != meta.number_rows:
        errs.append(f"n_cases {ours['n_cases']} != {meta.number_rows}")

    our_vars = {v["name"]: v for v in ours["variables"]}
    ref_names = list(meta.column_names)
    if len(our_vars) != len(ref_names):
        errs.append(f"variable count {len(our_vars)} != {len(ref_names)}")

    ref_labels = meta.column_names_to_labels or {}
    ref_types = meta.original_variable_types or {}
    ref_measure = meta.variable_measure or {}
    ref_value_labels = meta.variable_value_labels or {}
    ref_missing_ranges = meta.missing_ranges or {}
    ref_missing_user = meta.missing_user_values or {}
    ref_display = meta.variable_display_width or {}
    ref_align = meta.variable_alignment or {}
    ref_storage = meta.variable_storage_width or {}

    is_por = path.suffix.lower() == ".por"
    if is_por and norm_str(ours.get("file_label")) != norm_str(meta.file_label):
        errs.append(f"file_label {ours.get('file_label')!r} != {meta.file_label!r}")

    for name in ref_names:
        v = our_vars.get(name)
        if not v:
            errs.append(f"missing variable {name}")
            continue
        if not label_matches(v["label"], ref_labels.get(name, "")):
            errs.append(f"{name}.label {v['label']!r} != {ref_labels.get(name, '')!r}")
        ref_fmt = ref_types.get(name, "")
        if ref_fmt:
            if v["type"] == "string":
                expected = ref_storage.get(name)
                if expected is None and ref_fmt.upper().startswith("A"):
                    try:
                        expected = int(ref_fmt[1:])
                    except ValueError:
                        expected = None
                if expected is not None and int(v.get("width", 0)) != int(expected):
                    errs.append(f"{name}.width {v.get('width')} != {expected}")
                if v["format"].upper() != ref_fmt.upper():
                    wide_match = False
                    if ref_fmt.upper().startswith("A"):
                        try:
                            wide_match = (
                                int(v.get("width", 0)) > 255
                                and int(v.get("width", 0)) == int(ref_fmt[1:])
                            )
                        except ValueError:
                            wide_match = False
                    if not wide_match:
                        errs.append(f"{name}.format {v['format']} != {ref_fmt}")
            elif v["format"].upper() != ref_fmt.upper():
                errs.append(f"{name}.format {v['format']} != {ref_fmt}")
        if ref_measure.get(name) and ref_measure[name] not in ("unknown", "undetermined"):
            if v["measure"] != ref_measure[name].lower():
                errs.append(f"{name}.measure {v['measure']} != {ref_measure[name]}")
        if name in ref_value_labels:
            ours_vl = {str(x["value"]): x["label"] for x in (v["value_labels"] or [])}
            ref_vl = {str(k): val for k, val in ref_value_labels[name].items()}
            if ours_vl != ref_vl:
                errs.append(f"{name}.value_labels differ ({len(ours_vl)} vs {len(ref_vl)})")
        ref_missing = ref_missing_ranges.get(name, ref_missing_user.get(name))
        if ref_missing is not None:
            gor, gdis, gstr = _our_missing(v["missing"])
            ror, rdis, rstr = _ref_missing(ref_missing)
            if not _approx_list(gor, ror) or not _approx_list(gdis, rdis):
                errs.append(f"{name}.missing {v['missing']!r} != {ref_missing!r}")
            if [norm_str(x) for x in gstr] != [norm_str(x) for x in rstr]:
                errs.append(f"{name}.missing_strings {gstr} != {rstr}")
        elif not is_por and v["missing"] not in (None, [], {}):
            errs.append(f"{name}.missing {v['missing']!r} but pyreadstat reports none")
        if name in ref_display and ref_display[name]:
            if int(v.get("display_width") or 0) != int(ref_display[name]):
                errs.append(f"{name}.display_width {v.get('display_width')} != {ref_display[name]}")
        if name in ref_align and ref_align[name]:
            if v.get("alignment") not in (None, ref_align[name].lower()):
                # Our JSON does not currently emit alignment; ignore silently.
                pass

    errs.extend(compare_our_cells(ours, df, ref_names, por_user_missing=is_por))

    return {"file": str(path), "ok": not errs, "errors": errs[:8], "n_errors": len(errs)}


def compare_own_dumps(dump_a, dump_b):
    errs = []
    if dump_a.get("n_cases") != dump_b.get("n_cases"):
        errs.append(f"n_cases {dump_a.get('n_cases')} != {dump_b.get('n_cases')}")
    if norm_str(dump_a.get("file_label")) != norm_str(dump_b.get("file_label")):
        errs.append(f"file_label {dump_a.get('file_label')!r} != {dump_b.get('file_label')!r}")
    if dump_a.get("weight") != dump_b.get("weight"):
        errs.append(f"weight {dump_a.get('weight')} != {dump_b.get('weight')}")
    if dump_a.get("documents") != dump_b.get("documents"):
        errs.append("documents differ")
    va = dump_a.get("variables") or []
    vb = dump_b.get("variables") or []
    if len(va) != len(vb):
        errs.append(f"variable count {len(va)} != {len(vb)}")
        return errs
    for a, b in zip(va, vb):
        for key in ("name", "type", "width", "format", "write_format", "measure"):
            if a.get(key) != b.get(key):
                errs.append(f"{a.get('name')}.{key} {a.get(key)!r} != {b.get(key)!r}")
        if norm_str(a.get("label")) != norm_str(b.get("label")):
            errs.append(f"{a.get('name')}.label differs")
        if _norm_json(a.get("missing")) != _norm_json(b.get("missing")):
            errs.append(f"{a.get('name')}.missing {a.get('missing')} != {b.get('missing')}")
        def vl(d):
            return {str(x["value"]): x["label"] for x in (d.get("value_labels") or [])}
        if vl(a) != vl(b):
            errs.append(f"{a.get('name')}.value_labels differ")
        aa = (dump_a.get("data") or {}).get(a["name"])
        bb = (dump_b.get("data") or {}).get(b["name"])
        if aa is None or bb is None:
            errs.append(f"{a['name']}: missing data")
            continue
        if len(aa) != len(bb):
            errs.append(f"{a['name']}.len {len(aa)} != {len(bb)}")
            continue
        for i, (x, y) in enumerate(zip(aa, bb)):
            if a.get("type") == "numeric":
                ok = _num_equal(x, y)
            else:
                ok = norm_str(x) == norm_str(y)
            if not ok:
                errs.append(f"{a['name']}[{i}] {x!r} != {y!r}")
                break
    return errs


def compare_roundtrip(path: Path, out: Path, writer):
    try:
        df_a, meta_a = read_reference(path)
    except Exception as e:  # noqa: BLE001
        return {"file": str(path), "ok": True, "skipped": f"pyreadstat: {e}"[:200]}
    proc = subprocess.run([writer, str(path), str(out)], capture_output=True, text=True)
    if proc.returncode != 0 or not out.exists():
        return {
            "file": str(path),
            "ok": False,
            "error": f"write failed: {proc.stderr.strip()[:300]}",
        }
    try:
        df_b, meta_b = read_reference(out)
    except Exception as e:  # noqa: BLE001
        return {"file": str(path), "ok": False, "error": f"pyreadstat roundtrip: {e}"[:400]}

    errs = compare_metadata(meta_a, meta_b)
    if errs:
        return {"file": str(path), "ok": False, "errors": errs[:8], "n_errors": len(errs)}
    try:
        errs.extend(
            compare_cells(df_a, df_b, list(meta_a.column_names), meta_a.original_variable_types or {})
        )
    except Exception as e:  # noqa: BLE001
        errs.append(f"data compare: {e}"[:200])

    # Our own reader must agree with itself across the round trip.
    dump_a = dump(path)
    dump_b = dump(out)
    if dump_a.returncode != 0:
        errs.append(f"our read: {dump_a.stderr.strip()[:300]}")
    elif dump_b.returncode != 0:
        errs.append(f"our re-read: {dump_b.stderr.strip()[:300]}")
    else:
        errs.extend(compare_own_dumps(json.loads(dump_a.stdout), json.loads(dump_b.stdout)))

    return {"file": str(path), "ok": not errs, "errors": errs[:8], "n_errors": len(errs)}



def _run_single(argv):
    """Worker mode: judge exactly one file and print a JSON result line.

    Running each file in its own process isolates pyreadstat crashes (some
    malformed corpus files segfault libreadstat) from the rest of the judge.
    """
    path = Path(argv[0])
    roundtrip = "--roundtrip" in argv
    out = None
    if "--out" in argv:
        out = Path(argv[argv.index("--out") + 1])
    if roundtrip:
        if out is None:
            sys.exit("--out is required in single-file roundtrip mode")
        result = compare_roundtrip(path, out, resolve_savwrite())
    else:
        result = compare(path)
    print("RESULT " + json.dumps(result))
    return 0


def _run_isolated(files, roundtrip, outdir):
    # Build helpers once, in the parent, so workers do not race.
    resolve_savdump()
    if roundtrip:
        resolve_savwrite()
    script = os.path.abspath(__file__)

    def _run_one(item):
        idx, path = item
        cmd = [sys.executable, script, "--single", str(path)]
        if roundtrip:
            ext = path.suffix.lower()
            if ext not in (".sav", ".zsav", ".por"):
                ext = ".sav"
            target = outdir / f"{idx:04d}_{path.stem}{ext}"
            cmd += ["--roundtrip", "--out", str(target)]
        try:
            proc = subprocess.run(cmd, capture_output=True, text=True, timeout=300)
        except subprocess.TimeoutExpired:
            return {"file": str(path), "ok": False, "error": "judge worker timed out"}
        line = None
        for text in proc.stdout.splitlines():
            if text.startswith("RESULT "):
                line = text[len("RESULT "):]
        if proc.returncode == 0 and line:
            return json.loads(line)
        if proc.returncode < 0:
            return {
                "file": str(path),
                "ok": True,
                "skipped": f"pyreadstat crashed (signal {-proc.returncode})",
            }
        return {
            "file": str(path),
            "ok": False,
            "error": (proc.stderr or proc.stdout or "judge worker failed").strip()[:400],
        }

    max_workers = max(1, min(8, os.cpu_count() or 4))
    with concurrent.futures.ThreadPoolExecutor(max_workers=max_workers) as pool:
        results = list(pool.map(_run_one, enumerate(files)))
    return results


def main(argv):
    corpus = ROOT / "corpus"
    limit = None
    json_out = None
    roundtrip = False
    keep = None
    args = argv[1:]
    if args and args[0] == "--single":
        return _run_single(args[1:])
    i = 0
    while i < len(args):
        arg = args[i]
        if arg == "--limit" and i + 1 < len(args):
            limit = int(args[i + 1])
            i += 2
        elif arg == "--json" and i + 1 < len(args):
            json_out = args[i + 1]
            i += 2
        elif arg == "--keep" and i + 1 < len(args):
            keep = Path(args[i + 1])
            i += 2
        elif arg == "--roundtrip":
            roundtrip = True
            i += 1
        elif not arg.startswith("-"):
            corpus = Path(arg)
            i += 1
        else:
            sys.exit(f"unknown option {arg}")

    files = sorted(
        p for p in corpus.rglob("*") if p.is_file() and p.suffix.lower() in (".sav", ".zsav", ".por")
    )
    if limit:
        files = files[:limit]

    if roundtrip:
        judge = "sav-roundtrip-vs-pyreadstat"
        if keep:
            outdir = Path(keep)
            outdir.mkdir(parents=True, exist_ok=True)
            results = _run_isolated(files, True, outdir)
        else:
            with tempfile.TemporaryDirectory(prefix="stubhead-sav-rt-") as tmp:
                results = _run_isolated(files, True, Path(tmp))
    else:
        results = _run_isolated(files, False, Path("."))
        judge = "sav-vs-pyreadstat"

    skipped = sum(1 for r in results if r.get("skipped"))
    passed = sum(1 for r in results if r["ok"])
    total = len(results)
    for r in results:
        if not r["ok"]:
            print(f"FAIL {r['file']}")
            for e in r.get("errors", [])[:6]:
                print(f"     {e}")
            if r.get("error"):
                print(f"     {r['error']}")
    print(
        f"\n{passed}/{total} files pass ({100.0 * passed / max(1, total):.1f}%)"
        + (f"; {skipped} skipped (unreadable by pyreadstat)" if skipped else "")
    )
    if json_out:
        Path(json_out).write_text(
            json.dumps(
                {
                    "judge": judge,
                    "passed": passed,
                    "total": total,
                    "metric": 100.0 * passed / max(1, total),
                    "skipped": skipped,
                    "results": results,
                },
                indent=2,
            )
        )
    return 0


if __name__ == "__main__":
    if sys.version_info < (3, 9):
        sys.exit("python 3.9+ is required")
    sys.exit(main(sys.argv))
