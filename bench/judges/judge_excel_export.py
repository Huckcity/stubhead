#!/usr/bin/env python3
"""Judge SAVE TRANSLATE /TYPE=XLS /VERSION=12.

pyreadstat writes random survey files with dates, times, labels and missing
values. Stubhead writes each to a workbook, then appends a second sheet with
other options, or replaces a sheet in a workbook that openpyxl made. openpyxl
reads every sheet back: each cell must be the value (or label) that went in,
dates must be real dates, and the sheets that were there before must be the
same. Then Stubhead imports the first sheet and pyreadstat compares it with
the original. With LibreOffice installed, it re-saves the workbooks and the
cells are compared once more.

  judge_excel_export.py [--json OUT] [--seeds N] [--no-office]
"""
import argparse
import datetime as dt
import json
import math
import os
import random
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

import openpyxl
import pandas as pd
import pyreadstat

ROOT = Path(__file__).resolve().parents[2]
BIN = os.environ.get("STUBHEAD_BIN", str(ROOT / "target/release/stubhead"))
WORDS = ["Yes", "Tá", "naïve café", "a & b", "<b>", 'say "hi"', "it's", "two\nlines", "  lead", "日本語", "🙂", "&lt;", "=1+1", "007", "-", ""]
LABELS = ["Very satisfied", 'The "best"', "Málaga", "50%", "a<b"]
EPOCH = dt.datetime(1582, 10, 14)
# Format, a value for it, and the kind of cell it must be.
KINDS = {
    "code": ("F1.0", lambda r: r.randint(1, 5), "number"),
    "float": ("F12.4", lambda r: r.choice([r.random(), r.uniform(-1e6, 1e6), 1e-7 * r.random(), 1e18 * r.random()]), "number"),
    "comma": ("COMMA14.2", lambda r: r.uniform(-1e6, 1e6), "number"),
    "dollar": ("DOLLAR14.2", lambda r: r.randint(1, 10**6) / 100, "number"),
    "pct": ("PCT8.1", lambda r: r.randint(0, 1000) / 10, "number"),
    "date": ("DATE11", lambda r: 86400 * r.randint(115861, 200000), "date"),
    "edate": ("EDATE10", lambda r: 86400 * r.randint(115861, 200000), "date"),
    "adate": ("ADATE10", lambda r: 86400 * r.randint(115861, 200000), "date"),
    "sdate": ("SDATE10", lambda r: 86400 * r.randint(115861, 200000), "date"),
    "old": ("DATE11", lambda r: 86400 * r.randint(100000, 115860), "text date"),
    "early": ("DATE11", lambda r: 86400 * r.randint(115861, 115925), "date"),
    "datetime": ("DATETIME20", lambda r: r.randint(86400 * 115921, 86400 * 200000), "date"),
    "time": ("TIME8", lambda r: r.randint(0, 200000), "time"),
}


def make(seed, folder):
    rng = random.Random(seed)
    n, k = rng.randint(1, 50), rng.randint(1, 12)
    data, formats, kinds, labels, missing, var_labels = {}, {}, {}, {}, {}, {}
    for c in range(k):
        var = f"q{c + 1}"
        kind = rng.choice(["text", "text", *KINDS])
        kinds[var] = kind
        if kind == "text":
            data[var] = [rng.choice(WORDS) for _ in range(n)]
            if rng.random() < 0.3:
                missing[var] = ["007"]
        else:
            formats[var], draw, _ = KINDS[kind]
            data[var] = [math.nan if rng.random() < 0.1 else float(draw(rng)) for _ in range(n)]
            if kind == "code":
                labels[var] = {float(v): rng.choice(LABELS) for v in rng.sample(range(1, 6), 3)}
                if rng.random() < 0.5:
                    missing[var] = [{"lo": 5.0, "hi": 5.0}]
        if rng.random() < 0.5:
            var_labels[var] = f"Question {c + 1} <asked> of \"all\" & sundry"
    sav = folder / f"in{seed}.sav"
    pyreadstat.write_sav(pd.DataFrame(data), str(sav), variable_value_labels=labels, missing_ranges=missing,
                         variable_format=formats, column_labels={v: var_labels.get(v, "") for v in data})
    return rng, {"sav": sav, "n": n, "data": data, "kinds": kinds, "labels": labels, "missing": missing, "var_labels": var_labels}


def options(rng, case, sheet):
    names = list(case["data"])
    keep = sorted(rng.sample(names, rng.randint(1, len(names))), key=names.index)
    return {"sheet": sheet, "names": rng.choice([None, "NAMES", "LABELS"]), "cells": rng.random() < 0.4,
            "recode": rng.random() < 0.5, "keep": keep}


def command(o, tail):
    return ("SAVE TRANSLATE OUTFILE='out.xlsx' /TYPE=XLS /VERSION=12\n"
            + (f"  /EXCELOPTIONS SHEET='{o['sheet']}'\n" if o["sheet"] != "Sheet1" else "")
            + (f"  /FIELDNAMES VALUE={o['names']}\n" if o["names"] else "")
            + f"  /CELLS={'LABELS' if o['cells'] else 'VALUES'} /MISSING={'RECODE' if o['recode'] else 'IGNORE'}\n"
            + f"  /KEEP={' '.join(reversed(o['keep']))} {tail}.\n")


def is_missing(case, var, v):
    return var in case["missing"] and (v == "007" if isinstance(v, str) else v == 5.0)


def right(case, var, v, o, cell, office=False):
    got, kind = cell.value, case["kinds"][var]
    if v == "" or (isinstance(v, float) and math.isnan(v)) or (o["recode"] and is_missing(case, var, v)):
        return got is None
    if o["cells"] and v in case["labels"].get(var, {}):
        return got == case["labels"][var][v]
    if isinstance(v, str):
        return cell.data_type == "s" and got == v
    want = KINDS[kind][2]
    if want == "number":
        return isinstance(got, (int, float)) and math.isclose(got, v, rel_tol=1e-14 if office else 0) and not cell.is_date
    if want == "text date":
        return got == (EPOCH + dt.timedelta(seconds=v)).strftime("%d-%b-%Y").upper()
    if want == "date":
        # LibreOffice has no 29 February 1900, so its earlier dates are a day off.
        if office and kind == "early":
            return isinstance(got, dt.date)
        if isinstance(got, dt.date) and not isinstance(got, dt.datetime):
            got = dt.datetime(got.year, got.month, got.day)
        return isinstance(got, dt.datetime) and abs((got - EPOCH).total_seconds() - v) < 0.001
    # openpyxl gives a duration, a time of day, or a number of days.
    if isinstance(got, dt.time):
        got = dt.timedelta(hours=got.hour, minutes=got.minute, seconds=got.second, microseconds=got.microsecond)
    return isinstance(got, dt.timedelta) and abs(got.total_seconds() - v) < 0.001


def cells(o, case):
    return len(o["keep"]) * (case["n"] + (1 if o["names"] else 0))


def check_sheet(book, o, case, office=False):
    total = cells(o, case)
    if o["sheet"] not in book.sheetnames:
        return 0, total, [f"no sheet {o['sheet']}: {book.sheetnames}"]
    sheet = book[o["sheet"]]
    first = 2 if o["names"] else 1
    good, bad = 0, []
    if not office and (sheet.max_row > case["n"] + first - 1 or sheet.max_column > len(o["keep"])):
        bad.append(f"{sheet.dimensions} is too big")
    for c, var in enumerate(o["keep"], 1):
        if o["names"]:
            want = case["var_labels"].get(var, var) if o["names"] == "LABELS" else var
            ok = sheet.cell(1, c).value == want
            good += ok
            bad += [] if ok else [f"heading {sheet.cell(1, c).value!r}, expected {want!r}"]
        for r, v in enumerate(case["data"][var]):
            cell = sheet.cell(first + r, c)
            ok = right(case, var, v, o, cell, office)
            good += ok
            bad += [] if ok else [f"{o['sheet']} {var}[{r}] {case['kinds'][var]}: {cell.value!r}, expected {v!r}"]
    return good, total, bad


def template(path):
    """A workbook of the user's own, with things that are easy to break."""
    book = openpyxl.Workbook()
    report = book.active
    report.title = "Report"
    report["A1"] = "=SUM(Data!A1:A9)"
    report["B1"] = dt.date(2026, 12, 29)
    report["B1"].number_format = "d mmmm yyyy"
    report["C1"] = "bold"
    report["C1"].font = openpyxl.styles.Font(bold=True, color="FF0000")
    data = book.create_sheet("Data")
    for row in range(1, 10):
        data.append([row, row * 2])
    data["A1"].comment = openpyxl.comments.Comment("a note", "someone")
    data.add_table(openpyxl.worksheet.table.Table(displayName="T1", ref="D1:E3"))
    data["D1"], data["E1"] = "x", "y"
    chart = openpyxl.chart.BarChart()
    chart.add_data(openpyxl.chart.Reference(data, min_col=1, min_row=1, max_row=9))
    report.add_chart(chart, "E5")
    book.defined_names["block"] = openpyxl.workbook.defined_name.DefinedName("block", attr_text="Data!$A$1:$B$9")
    book.save(path)


def snapshot(path, name):
    book = openpyxl.load_workbook(path)
    sheet = book[name]
    return [[(c.value, c.number_format, c.font.b) for c in row] for row in sheet.iter_rows()], len(sheet._charts)


def run(script, folder):
    (folder / "job.sps").write_text(script)
    return subprocess.run([BIN, "run", "job.sps"], cwd=folder, capture_output=True, text=True, timeout=120)


def check(seed, folder, office_dir):
    rng, case = make(seed, folder)
    out = folder / "out.xlsx"
    out.unlink(missing_ok=True)
    first = options(rng, case, rng.choice(["Sheet1", "Wave 1 & 2", "data"]))
    second = options(rng, case, "Étiquettes <2>")
    total = cells(first, case) + cells(second, case)
    get = f"GET FILE='{case['sav']}'.\n"
    before = None
    if seed % 3 == 0:
        first["sheet"] = "data"
        template(out)
        before = snapshot(out, "Report")
        total += 1
        script = get + command(first, "/APPEND") + command(second, "/APPEND")
    else:
        script = get + command(first, "/REPLACE") + command(second, "/APPEND")
    r = run(script, folder)
    if r.returncode or not out.exists():
        return 0, total, [f"exit {r.returncode}: {(r.stderr or r.stdout)[-300:]}"], None
    good, bad = 0, []
    if before:
        ok = snapshot(out, "Report") == before
        good += ok
        bad += [] if ok else ["the Report sheet changed"]
        first["sheet"] = "Data"
    book = openpyxl.load_workbook(out, rich_text=False)
    for o in (first, second):
        g, _, b = check_sheet(book, o, case)
        good, bad = good + g, bad + b
    shutil.copy(out, office_dir / f"case{seed}.xlsx")
    # And back in, when the sheet holds values and names.
    if first["cells"] or first["names"] != "NAMES":
        return good, total, bad, (case, first, second)
    total += case["n"] * len(first["keep"])
    # Dates before 1900 come back as text, so their columns can't be compared.
    r = run(f"GET DATA /TYPE=XLSX /FILE='out.xlsx' /SHEET=NAME '{first['sheet']}' /READNAMES=ON.\nSAVE OUTFILE='back.sav'.\n", folder)
    if r.returncode:
        return good, total, bad + [f"back: {(r.stderr or r.stdout)[-300:]}"], (case, first, second)
    back, _ = pyreadstat.read_sav(str(folder / "back.sav"), disable_datetime_conversion=True)
    for var in first["keep"]:
        got = back[var].tolist() if var in back else []
        got += [None] * (case["n"] - len(got))
        for i, (v, g) in enumerate(zip(case["data"][var], got)):
            gone = v == "" or v != v or (first["recode"] and is_missing(case, var, v))
            if gone:
                ok = g in ("", None) or g != g
            elif case["kinds"][var] == "old":
                ok = g == (EPOCH + dt.timedelta(seconds=v)).strftime("%d-%b-%Y").upper()
            elif isinstance(v, str):
                ok = g == v
            else:
                ok = isinstance(g, float) and math.isclose(g, v, rel_tol=0, abs_tol=0.001 if KINDS[case["kinds"][var]][2] != "number" else 0)
            good += ok
            bad += [] if ok else [f"back {var}[{i}] {case['kinds'][var]}: {g!r}, expected {v!r}"]
    return good, total, bad, (case, first, second)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--json")
    ap.add_argument("--seeds", type=int, default=300)
    ap.add_argument("--no-office", action="store_true")
    ap.add_argument("--keep", help="copy the workbooks to this folder")
    args = ap.parse_args()
    office = None if args.no_office else shutil.which("soffice")
    good = total = failures = 0
    with tempfile.TemporaryDirectory() as tmp:
        tmp = Path(tmp)
        books = tmp / "books"
        books.mkdir()
        done = {}
        for seed in range(args.seeds):
            g, t, bad, case = check(seed, tmp, books)
            good, total = good + g, total + t
            if case:
                done[seed] = case
            if bad and failures < 12:
                print(f"seed {seed}\n   " + "\n   ".join(bad[:4]))
            failures += bool(bad)
        if args.keep:
            shutil.copytree(books, args.keep, dirs_exist_ok=True)
        if office:
            (tmp / "office").mkdir()
            names = [str(books / f"case{s}.xlsx") for s in done]
            # One run converts about 240 files and then stops.
            for at in range(0, len(names), 100):
                subprocess.run([office, f"-env:UserInstallation=file://{tmp}/profile", "--headless", "--convert-to",
                                "xlsx:Calc MS Excel 2007 XML", "--outdir", str(tmp / "office"), *names[at : at + 100]],
                               capture_output=True, timeout=900, check=True)
            for seed, (case, first, second) in done.items():
                book = openpyxl.load_workbook(tmp / "office" / f"case{seed}.xlsx")
                bad = []
                for o in (first, second):
                    g, t, b = check_sheet(book, o, case, office=True)
                    good, total, bad = good + g, total + t, bad + b
                if bad and failures < 12:
                    print(f"libreoffice, seed {seed}\n   " + "\n   ".join(bad[:4]))
                failures += bool(bad)
    metric = 100.0 * good / total if total else 0.0
    print(f"excel-export: {good}/{total} ({metric:.2f}%), {failures} workbook(s) with a difference, readers: openpyxl{', libreoffice' if office else ''}")
    if args.json:
        Path(args.json).write_text(json.dumps({"judge": "excel-export", "passed": good, "total": total, "metric": metric}))
    return 0 if failures == 0 else 1


if __name__ == "__main__":
    sys.exit(main())
