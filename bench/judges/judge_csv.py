#!/usr/bin/env python3
"""Judge SAVE TRANSLATE and GET DATA /TYPE=TXT with text files.

pyreadstat writes random survey files. Stubhead exports each one with random
options, and Python's csv module reads the text back: every cell must be the
value (or label) that went in. Then Stubhead imports its own file with the
encoding named, and pyreadstat compares the result with the original.

  judge_csv.py [--json OUT] [--seeds N]
"""
import argparse
import csv
import io
import json
import math
import os
import random
import subprocess
import sys
import tempfile
from pathlib import Path

import pandas as pd
import pyreadstat

ROOT = Path(__file__).resolve().parents[2]
BIN = os.environ.get("STUBHEAD_BIN", str(ROOT / "target/release/stubhead"))
LATIN = ["Yes", "No", "naïve café", "Tá, go maith", 'say "hi"', "a;b,c", "it's", "two\nlines", "tab\there", "  lead", "-", "007", "Straße"]
WIDE = ["日本語", "Łódź", "emoji 🙂", "Ωμέγα"]
LABELS = ["Very satisfied", "Neither, nor", 'The "best"', "Málaga", "50%"]
# Name in the syntax, Python codec, and whether it holds every letter.
ENCODINGS = [(None, "utf-8-sig", True), ("UTF8", "utf-8-sig", True), ("UTF16", "utf-16", True),
             ("UTF16BE", "utf-16", True), ("1252", "cp1252", False), ("Locale", "cp1252", False), ("iso-8859-15", "iso8859_15", False)]


def make(seed, folder):
    rng = random.Random(seed)
    name, codec, wide = rng.choice(ENCODINGS)
    words = LATIN + (WIDE if wide else [])
    n, k = rng.randint(1, 60), rng.randint(1, 10)
    data, labels, missing, var_labels = {}, {}, {}, {}
    for c in range(k):
        var = f"q{c + 1}"
        kind = rng.choice(["code", "float", "text", "big"])
        if kind == "text":
            data[var] = [rng.choice(words + [""]) for _ in range(n)]
            if rng.random() < 0.3:
                missing[var] = ["No"]
        else:
            draw = {"code": lambda: float(rng.randint(1, 5)), "big": lambda: float(rng.randint(-(10**12), 10**12)),
                    "float": lambda: rng.choice([rng.random(), rng.uniform(-1e6, 1e6), rng.randint(1, 99) / 4, 1e-7 * rng.random()])}[kind]
            data[var] = [math.nan if rng.random() < 0.1 else draw() for _ in range(n)]
            if kind == "code":
                labels[var] = {float(v): rng.choice(LABELS) for v in rng.sample(range(1, 6), 3)}
                if rng.random() < 0.5:
                    missing[var] = [{"lo": 5.0, "hi": 5.0}]
        if rng.random() < 0.5:
            var_labels[var] = f"Question {c + 1}, asked of all"
    frame = pd.DataFrame(data)
    sav = folder / f"in{seed}.sav"
    pyreadstat.write_sav(frame, str(sav), variable_value_labels=labels, missing_ranges=missing,
                         column_labels={v: var_labels.get(v, "") for v in data})
    tab = rng.random() < 0.3
    comma = rng.random() < 0.3
    opts = {
        "encoding": name, "codec": codec, "tab": tab, "decimal": "," if comma else ".",
        "delimiter": "\t" if tab else (";" if comma else ","), "qualifier": '"',
        "names": rng.choice([None, "NAMES", "LABELS"]), "cells": rng.random() < 0.5, "recode": rng.random() < 0.5,
        "keep": sorted(rng.sample(range(k), rng.randint(1, k))),
    }
    if not tab and rng.random() < 0.3:
        opts["delimiter"] = "|"
        opts["qualifier"] = "'"
    return sav, data, labels, missing, var_labels, opts


def is_missing(var, v, missing):
    if var not in missing:
        return False
    return v in missing[var] if isinstance(v, str) else v == 5.0


def expected(var, v, case, opts):
    _, _, labels, missing, _, _ = case
    if isinstance(v, float) and math.isnan(v):
        return " "
    if opts["recode"] and is_missing(var, v, missing):
        return "" if isinstance(v, str) else " "
    if opts["cells"] and v in labels.get(var, {}):
        return labels[var][v]
    return v


def same(got, want, decimal):
    if isinstance(want, str):
        return got == want
    try:
        return float(got.replace(decimal, ".")) == want
    except ValueError:
        return False


def run(script, folder):
    (folder / "job.sps").write_text(script)
    return subprocess.run([BIN, "run", "job.sps"], cwd=folder, capture_output=True, text=True, timeout=120)


def check(case, folder):
    sav, data, _, _, var_labels, o = case
    names = [list(data)[i] for i in o["keep"]]
    n = len(data[names[0]])
    total = 2 * n * len(names) + (len(names) if o["names"] else 0)
    out = folder / "out.csv"
    out.unlink(missing_ok=True)
    text = f" DELIMITER='{o['delimiter']}' QUALIFIER=\"{o['qualifier']}\"" if o["delimiter"] == "|" else ""
    script = (
        f"GET FILE='{sav}'.\nSAVE TRANSLATE OUTFILE='out.csv'\n  /TYPE={'TAB' if o['tab'] else 'CSV'}\n"
        + (f"  /ENCODING='{o['encoding']}'\n" if o["encoding"] else "")
        + f"  /MAP /REPLACE\n  /TEXTOPTIONS DECIMAL={'COMMA' if o['decimal'] == ',' else 'DOT'}{text}\n"
        + (f"  /FIELDNAMES VALUE={o['names']}\n" if o["names"] else "")
        + f"  /MISSING={'RECODE' if o['recode'] else 'IGNORE'}\n  /KEEP={' '.join(reversed(names))}\n"
        + f"  /CELLS={'LABELS' if o['cells'] else 'VALUES'}.\n"
    )
    r = run(script, folder)
    if r.returncode or not out.exists():
        return 0, total, [f"exit {r.returncode}: {(r.stderr or r.stdout)[-300:]}"]
    raw = out.read_bytes().decode(o["codec"])
    table = list(csv.reader(io.StringIO(raw, newline=""), delimiter=o["delimiter"], quotechar=o["qualifier"]))
    # csv skips nothing, but gives [] for a line holding one empty field.
    table = [row or [""] for row in table]
    good, bad = 0, []
    if o["names"]:
        head = table.pop(0)
        for var, got in zip(names, head):
            want = var_labels.get(var, var) if o["names"] == "LABELS" else var
            good += got == want
            bad += [] if got == want else [f"heading {got!r}, expected {want!r}"]
    if len(table) != n or any(len(row) != len(names) for row in table):
        return good, total, bad + [f"{len(table)} rows of {set(map(len, table))}, expected {n} of {len(names)}"]
    for r_, row in enumerate(table):
        for var, got in zip(names, row):
            want = expected(var, data[var][r_], case, o)
            ok = same(got, want, o["decimal"])
            good += ok
            bad += [] if ok else [f"{var}[{r_}]: {got!r}, expected {want!r}"]
    # And back in. A line break inside quotes and labels in place of numbers
    # can't come back through GET DATA, so those files stop here.
    if "\n" in "".join(v for var in names for v in data[var] if isinstance(v, str)) or o["cells"]:
        return good, total - n * len(names), bad
    delimiter = "\\t" if o["tab"] else o["delimiter"]
    variables = " ".join(f"{v} {'A60' if isinstance(data[v][0], str) else 'F20.8'}" for v in names)
    enc = f"/ENCODING='{o['encoding']}'" if o["encoding"] else ""
    # The file doesn't say which code page it is in, and only the name does.
    r = run(
        f"SET DECIMAL={'COMMA' if o['decimal'] == ',' else 'DOT'}.\nGET DATA /TYPE=TXT /FILE='out.csv' {enc} /ARRANGEMENT=DELIMITED\n"
        f"  /DELCASE=LINE /DELIMITERS=\"{delimiter}\" /QUALIFIER={chr(39) + chr(34) + chr(39) if o['qualifier'] == chr(34) else chr(34) + chr(39) + chr(34)}\n"
        f"  /FIRSTCASE={2 if o['names'] else 1} /VARIABLES={variables}.\nSAVE OUTFILE='back.sav'.\n",
        folder,
    )
    if r.returncode:
        return good, total, bad + [f"back: exit {r.returncode}: {(r.stderr or r.stdout)[-300:]}"]
    back, _ = pyreadstat.read_sav(str(folder / "back.sav"))
    if len(back) != n:
        return good, total, bad + [f"back: {len(back)} rows, expected {n}"]
    for var in names:
        for r_, got in enumerate(back[var].tolist()):
            want = expected(var, data[var][r_], case, o)
            if isinstance(want, str) and not isinstance(data[var][r_], str):
                ok = isinstance(got, float) and math.isnan(got)
            elif isinstance(want, str):
                # GET DATA drops the spaces around a value.
                ok = (got or "").strip() == want.strip()
            else:
                ok = got == want
            good += ok
            bad += [] if ok else [f"back {var}[{r_}]: {got!r}, expected {want!r}"]
    return good, total, bad


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--json")
    ap.add_argument("--seeds", type=int, default=300)
    args = ap.parse_args()
    good = total = failures = 0
    with tempfile.TemporaryDirectory() as tmp:
        tmp = Path(tmp)
        for seed in range(args.seeds):
            case = make(seed, tmp)
            g, t, bad = check(case, tmp)
            good, total = good + g, total + t
            if bad and failures < 12:
                print(f"seed {seed} {case[-1]}\n   " + "\n   ".join(bad[:4]))
            failures += bool(bad)
    metric = 100.0 * good / total if total else 0.0
    print(f"csv-files: {good}/{total} ({metric:.2f}%), {failures} of {args.seeds} files with a difference")
    if args.json:
        Path(args.json).write_text(json.dumps({"judge": "csv-files", "passed": good, "total": total, "metric": metric}))
    return 0 if failures == 0 else 1


if __name__ == "__main__":
    sys.exit(main())
