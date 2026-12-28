#!/usr/bin/env python3
"""Judge the date and time formats against PSPP's own test data.

In: PSPP's generators (tests/data/test-date-input.py and test-time-input.py)
write every spelling of a set of dates and work out each value themselves. The
commands are the ones in data-in.at.
Out: the tables PSPP printed for data-out.at, format by format.

  judge_dates.py [--json OUT]
"""
import argparse
import json
import os
import re
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
TESTS = ROOT / "tools" / "pspp" / "tests" / "data"
BIN = os.environ.get("STUBHEAD_BIN", str(ROOT.parent / "target" / "release" / "stubhead"))


def run(script, folder):
    (folder / "job.sps").write_text(script)
    r = subprocess.run([BIN, "run", "job.sps"], cwd=folder, capture_output=True, text=True, timeout=300)
    if r.returncode:
        print(f"exit {r.returncode}: {(r.stderr or r.stdout)[-300:]}")
    return r.returncode == 0


def rows(path):
    return path.read_text().splitlines() if path.exists() else []


def compare(label, got, want, shown, same):
    good = sum(same(g, w) for g, w in zip(got, want)) if len(got) == len(want) else 0
    if good < len(want) and shown[0] < 12:
        shown[0] += 1
        bad = next(((g, w) for g, w in zip(got, want) if not same(g, w)), (f"{len(got)} rows", f"{len(want)} rows"))
        print(f"{label}: {good}/{len(want)}, first difference: got {bad[0]!r}, expected {bad[1]!r}")
    return good


def as_number(got, want):
    try:
        return abs(float(got) - float(want)) < 0.005
    except ValueError:
        return False


def judge_input(tmp, shown):
    good = total = 0
    text = (TESTS / "data-in.at").read_text()
    calls = re.findall(r"tests/data/(test-(?:date|time)-input\.py) +(\w+) +([^\]]+)\]", text)
    assert len(calls) == 13, len(calls)
    for generator, kind, templates in calls:
        folder = tmp / f"in-{kind}"
        folder.mkdir()
        args = [a.strip("\"'") for a in re.findall(r"\"[^\"]*\"|'[^']*'|\S+", templates)]
        subprocess.run([sys.executable, str(TESTS / generator), kind, *args], cwd=folder, check=True)
        want = [w.strip() for w in rows(folder / "expout")]
        run(
            f"SET EPOCH 1930.\nDATA LIST NOTABLE FILE='{kind}.input'/x 1-40 ({kind}).\n"
            "FORMATS x (F20.2).\nSAVE TRANSLATE OUTFILE='out.csv' /TYPE=CSV.\n",
            folder,
        )
        good += compare(f"in {kind}", rows(folder / "out.csv"), want, shown, as_number)
        total += len(want)
    return good, total


def judge_output(tmp, shown):
    good = total = 0
    text = (TESTS / "data-out.at").read_text()
    for number, title in enumerate(["output valid dates", "time output", "output invalid dates"]):
        section = text.split(f"AT_SETUP([{title}])", 1)[1].split("AT_CLEANUP", 1)[0]
        section = section.replace("@&t@", "")
        reader = re.search(r"data list .*?/x[^\n]*\.\n(?:begin data\.\n.*?\nend data\.)", section, re.S).group(0)
        prints = re.findall(r"print outfile='([^']+)'/x\((\w+[.\d]*)\)(?: ' \| ' x\((\w+[.\d]*)\))?\.", section)
        tables = {
            name: body.splitlines()
            for name, body in re.findall(r"AT_CHECK\(\[cat ([\w.-]+)\], \[0\], \[dnl\n(.*?)\n\]\)", section, re.S)
        }
        cases = len(reader.split("begin data.\n")[1].splitlines()) - 1
        if "bad-date.out" in tables:
            # One file for every PRINT, all formats of a case together.
            lines, tables = tables["bad-date.out"], {}
            for i, (_, first, _) in enumerate(prints):
                tables[first] = lines[i :: len(prints)]
            prints = [(first, first, second) for _, first, second in prints]
        formats = [f for _, *pair in prints for f in pair if f]
        folder = tmp / f"out-{number}"
        folder.mkdir()
        for i, f in enumerate(formats):
            part = folder / str(i)
            part.mkdir()
            run(
                f"set epoch=1930.\n{reader}\nFORMATS x ({f}).\n"
                "SAVE TRANSLATE OUTFILE='out.csv' /TYPE=CSV /TEXTOPTIONS FORMAT=VARIABLE.\n",
                part,
            )
        for name, first, second in prints:
            assert len(tables[name]) == cases, (name, len(tables[name]), cases)
            for half, f in enumerate([first, second]):
                if not f:
                    continue
                want = [w.split(" | ")[half].strip() for w in tables[name]]
                want = ["" if w == "." else w for w in want]
                got = ["" if g.strip() == "." else g.strip() for g in rows(folder / str(formats.index(f)) / "out.csv")]
                good += compare(f"out {f}", got, want, shown, lambda g, w: g == w)
                total += len(want)
    return good, total


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--json")
    args = ap.parse_args()
    shown = [0]
    with tempfile.TemporaryDirectory() as tmp:
        read, readable = judge_input(Path(tmp), shown)
        wrote, writable = judge_output(Path(tmp), shown)
    good, total = read + wrote, readable + writable
    metric = 100.0 * good / total
    print(f"date-formats: {good}/{total} ({metric:.2f}%); read {read}/{readable}, printed {wrote}/{writable}")
    if args.json:
        Path(args.json).write_text(json.dumps({"judge": "date-formats", "passed": good, "total": total, "metric": metric}))
    return 0 if good == total else 1


if __name__ == "__main__":
    sys.exit(main())
