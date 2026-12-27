#!/usr/bin/env python3
"""Judge GET DATA /TYPE=XLSX: workbooks written by openpyxl, read by Stubhead,
saved as .sav and read back with pyreadstat. Every variable name, label, type
and cell is compared with what was put in.

With LibreOffice installed, each workbook is also re-saved by it, so the same
data are read from a second writer's XML. Python's rules below are written from
IBM's documentation, not from the Rust code.

  judge_excel.py [--json OUT] [--seeds N] [--no-office]
"""
import argparse
import datetime as dt
import json
import math
import os
import random
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

import openpyxl
import pyreadstat
from openpyxl.utils import get_column_letter

ROOT = Path(__file__).resolve().parents[2]
BIN = os.environ.get("STUBHEAD_BIN", str(ROOT / "target/release/stubhead"))
WORDS = ["Yes", "No", "Tá", "naïve café", "a & b", "<b>", 'say "hi"', "it's", "two\nlines", "  lead", "x;y", "日本語", "&lt;", "-", "007"]
HEADERS = ["Q1", "Age group", "2026 total", "Weight (kg)", "Name", "name", "q-3", "ALL", "Région", "Q5.", "_id", "a" * 80, "Q1", "#7", None]
RESERVED = {"ALL", "AND", "BY", "EQ", "GE", "GT", "LE", "LT", "NE", "NOT", "OR", "TO", "WITH"}
EPOCH = dt.datetime(1582, 10, 14)


def seconds(d):
    if not isinstance(d, dt.datetime):
        d = dt.datetime(d.year, d.month, d.day)
    return (d - EPOCH).total_seconds()


def value(rng, kind):
    if kind == "int":
        return rng.randint(-5, 120)
    if kind == "code":
        return rng.randint(1, 5)
    if kind == "big":
        return rng.randint(10**9, 10**13)
    if kind == "float":
        return rng.choice([rng.random(), rng.uniform(-1e6, 1e6), rng.randint(1, 99) / 4, 1e-7 * rng.random()])
    if kind == "text":
        return rng.choice(WORDS)
    if kind == "long":
        return rng.choice(["short", "verbatim " * rng.randint(40, 300) + "end"])
    if kind == "bool":
        return rng.random() < 0.5
    if kind == "date":
        return dt.date(1900, 3, 1) + dt.timedelta(days=rng.randint(0, 60000))
    if kind == "datetime":
        return dt.datetime(1990, 1, 1) + dt.timedelta(seconds=rng.randint(0, 10**9))
    if kind == "time":
        return dt.time(rng.randint(0, 23), rng.randint(0, 59), rng.randint(0, 59))
    if kind == "mostly":
        return "n/a" if rng.random() < 0.04 else rng.randint(1, 9)
    if kind == "mixed":
        return value(rng, rng.choice(["int", "float", "text", "date", "time"]))
    raise ValueError(kind)


KINDS = ["int", "code", "big", "float", "text", "long", "bool", "date", "datetime", "time", "mostly", "mixed"]


def var_name(header, position, used):
    kept = "".join(c for c in header or "" if c.isalnum() or c in "._$#@").strip(".")
    if not any(c.isalnum() for c in kept):
        name = f"V{position}"
    else:
        name = kept if kept[0].isalpha() or kept[0] == "@" else "@" + kept
        if kept.upper() in RESERVED:
            name = "@" + name
        while len(name.encode()) > 60:
            name = name[:-1]
    if name.lower() in used:
        name = next(f"{name}_{c}" for c in "ABCDEFGH" if f"{name}_{c}".lower() not in used)
    used.add(name.lower())
    return name


def family(v):
    if isinstance(v, (bool, str)):
        return "text"
    if isinstance(v, (int, float)):
        return "number"
    return "time" if isinstance(v, dt.time) else "moment"


def as_text(v):
    if isinstance(v, bool):
        return "TRUE" if v else "FALSE"
    if isinstance(v, str):
        return v
    if isinstance(v, (int, float)):
        return None  # compared as a number
    if isinstance(v, dt.time):
        return v.strftime("%H:%M:%S")
    if isinstance(v, dt.datetime) and v.time() != dt.time():
        return v.strftime("%d-%b-%Y %H:%M:%S").upper()
    return v.strftime("%d-%b-%Y").upper()


def as_number(v, fam):
    if fam == "number":
        if isinstance(v, str):
            return float(v) if re.fullmatch(r"\d+", v) else math.nan
        return float(v) if family(v) == "number" else math.nan
    if family(v) != fam:
        return math.nan
    return v.hour * 3600 + v.minute * 60 + v.second if fam == "time" else seconds(v)


def column_type(values, percent):
    fams = [family(v) for v in values if v is not None]
    if not fams:
        return "number"
    best = max(["text", "time", "moment", "number"], key=fams.count)
    share = fams.count(best)
    ok = share == len(fams) if percent is None else share * 100 >= percent * len(fams)
    return best if ok else "text"


def make_case(seed, folder):
    rng = random.Random(seed)
    n, k = rng.randint(1, 60), rng.randint(1, 14)
    kinds = [rng.choice(KINDS) for _ in range(k)]
    data = [[None if rng.random() < 0.1 else value(rng, kinds[c]) for c in range(k)] for _ in range(n)]
    data[-1][-1] = value(rng, kinds[-1])
    data[0][0] = value(rng, kinds[0])
    headers = [rng.choice(HEADERS) for _ in range(k)]
    names = rng.random() < 0.85
    headers[0] = headers[0] or "First"
    book = openpyxl.Workbook()
    book.active.title = "Notes"
    book.active["A1"] = "not this one"
    sheet = book.create_sheet("Wave 1 & 2")
    if rng.random() < 0.3:
        book.create_chartsheet("Chart", 1)
    where = rng.choice(["full", "range"])
    r0, c0 = (rng.randint(1, 4), rng.randint(1, 30)) if where == "range" else (1, 1)
    if where == "range":
        sheet.cell(r0 + n + 3, c0 + k + 2, "outside the range")
    rows = ([headers] if names else []) + data
    for r, row in enumerate(rows):
        for c, v in enumerate(row):
            if v is None:
                continue
            cell = sheet.cell(r0 + r, c0 + c, v)
            if isinstance(v, (dt.date, dt.datetime)) and rng.random() < 0.5:
                cell.number_format = "dd/mm/yyyy hh:mm" if isinstance(v, dt.datetime) else "[$-809]d mmmm yyyy;@"
            elif isinstance(v, int) and not isinstance(v, bool) and rng.random() < 0.2:
                cell.number_format = rng.choice(["0", "#,##0.00", '"£"#,##0', "0%"])
    hidden_rows, hidden_cols = set(), set()
    if n > 3 and k > 2 and rng.random() < 0.4:
        hidden_rows = set(rng.sample(range(1, n - 1), rng.randint(1, min(3, n - 2))))
        hidden_cols = {rng.randint(1, k - 2)}
        for r in hidden_rows:
            sheet.row_dimensions[r0 + r + (1 if names else 0)].hidden = True
        for c in hidden_cols:
            sheet.column_dimensions[get_column_letter(c0 + c)].hidden = True
    path = folder / f"case{seed}.xlsx"
    book.save(path)
    # The command.
    skip = bool(hidden_rows) and rng.random() < 0.7
    percent = rng.choice([None, 95.0, 60.0])
    index = book.sheetnames.index("Wave 1 & 2") + 1
    subs = [rng.choice(["/SHEET=NAME 'Wave 1 & 2'", f"/SHEET=INDEX {index}"])]
    if where == "range":
        last = f"{get_column_letter(c0 + k - 1)}{r0 + len(rows) - 1}"
        subs.append(f"/CELLRANGE=RANGE '{get_column_letter(c0)}{r0}:{last}'")
    else:
        subs.append("/CELLRANGE=FULL")
    subs.append(f"/READNAMES={'ON' if names else 'OFF'}")
    if percent:
        subs.append(f"/DATATYPEMIN PERCENTAGE={percent}")
    subs.append(f"/HIDDEN IGNORE={'YES' if skip else 'NO'}")
    keep_c = [c for c in range(k) if not (skip and c in hidden_cols)]
    keep_r = [r for r in range(n) if not (skip and r in hidden_rows)]
    used, want = set(), []
    for i, c in enumerate(keep_c):
        header = headers[c] if names else None
        values = [data[r][c] for r in keep_r]
        want.append((var_name(header, i + 1, used), header, column_type(values, percent), values))
    return path, subs, want


def same(v, fam, got, rel):
    if fam == "text":
        got = got or ""
        if v is None:
            return got == ""
        text = as_text(v)
        if text is None:
            return math.isclose(float(got), v, rel_tol=max(rel, 1e-14))
        return got == text.rstrip(" ")
    x = math.nan if v is None else as_number(v, fam)
    if got is None or (isinstance(got, float) and math.isnan(got)):
        return math.isnan(x)
    return math.isclose(float(got), x, rel_tol=rel, abs_tol=5e-4 if fam == "time" else 0)


def check(path, subs, want, folder, rel):
    """(cells right, cells checked, first problems)"""
    sav = folder / "out.sav"
    sav.unlink(missing_ok=True)
    script = folder / "job.sps"
    script.write_text(
        "GET DATA /TYPE=XLSX\n  /FILE='" + str(path) + "'\n  " + "\n  ".join(subs) + ".\n"
        f"SAVE OUTFILE='{sav}'.\n"
    )
    total = sum(2 + len(values) for *_, values in want)
    run = subprocess.run([BIN, "run", str(script)], capture_output=True, text=True, timeout=120)
    if run.returncode or not sav.exists():
        return 0, total, [f"exit {run.returncode}: {(run.stderr or run.stdout)[-300:]}"]
    df, meta = pyreadstat.read_sav(str(sav), disable_datetime_conversion=True)
    if len(meta.column_names) != len(want) or meta.number_rows != len(want[0][3]):
        return 0, total, [f"shape {meta.number_rows}x{len(meta.column_names)}, expected {len(want[0][3])}x{len(want)}"]
    good, bad = 0, []
    for i, (name, header, fam, values) in enumerate(want):
        got = meta.column_names[i]
        label = meta.column_labels[i] or None
        checks = [(got == name, f"name {got!r}, expected {name!r}"),
                  (label == (header if header != name else None), f"{name}: label {label!r}, header {header!r}")]
        numeric = meta.original_variable_types[got][0] != "A"
        if numeric != (fam != "text"):
            checks += [(False, f"{name}: {meta.original_variable_types[got]}, expected {fam}")] * len(values)
        else:
            column = df.iloc[:, i].tolist()
            checks += [(same(v, fam, g, rel), f"{name}[{r}]: {g!r}, expected {v!r}") for r, (v, g) in enumerate(zip(values, column))]
        good += sum(ok for ok, _ in checks)
        bad += [msg for ok, msg in checks if not ok]
    return good, total, bad


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--json")
    ap.add_argument("--seeds", type=int, default=150)
    ap.add_argument("--no-office", action="store_true")
    args = ap.parse_args()
    office = None if args.no_office else shutil.which("soffice")
    good = total = failures = 0
    with tempfile.TemporaryDirectory() as tmp:
        tmp = Path(tmp)
        cases = [make_case(seed, tmp) for seed in range(args.seeds)]
        writers = [("openpyxl", tmp, 1e-15)]
        if office:
            (tmp / "office").mkdir()
            # One run converts about 240 files and then stops.
            for at in range(0, len(cases), 100):
                subprocess.run(
                    [office, f"-env:UserInstallation=file://{tmp}/profile", "--headless", "--convert-to",
                     "xlsx:Calc MS Excel 2007 XML", "--outdir", str(tmp / "office"),
                     *[str(p) for p, *_ in cases[at : at + 100]]],
                    capture_output=True, timeout=900, check=True,
                )
            # LibreOffice writes 15 significant digits.
            writers.append(("libreoffice", tmp / "office", 1e-14))
        for writer, folder, rel in writers:
            for path, subs, want in cases:
                g, t, bad = check(folder / path.name, subs, want, tmp, rel)
                good, total = good + g, total + t
                if bad and failures < 12:
                    print(f"{writer} {path.stem} {' '.join(subs)}\n   " + "\n   ".join(bad[:4]))
                failures += bool(bad)
    metric = 100.0 * good / total if total else 0.0
    print(f"excel-import: {good}/{total} ({metric:.2f}%), {failures} workbook(s) with a difference, writers: {', '.join(w for w, *_ in writers)}")
    if args.json:
        Path(args.json).write_text(json.dumps({"judge": "excel-import", "passed": good, "total": total, "metric": metric}))
    return 0 if failures == 0 else 1


if __name__ == "__main__":
    sys.exit(main())
