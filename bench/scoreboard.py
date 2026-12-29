#!/usr/bin/env python3
"""Run every Stubhead judge, write docs/SCOREBOARD.md and append history.

Usage: bench/scoreboard.py [--sample N]
"""
import json
import subprocess
import sys
from datetime import datetime, timezone
from pathlib import Path

ROOT = Path(__file__).resolve().parent
JUDGES = ROOT / "judges"
OUT = ROOT / "out"
DOCS = ROOT.parent / "docs"


def run_judge(name, argv, json_name):
    out = OUT / json_name
    proc = subprocess.run(
        [sys.executable, str(JUDGES / f"{name}.py"), "--json", str(out)] + argv,
        capture_output=True,
        text=True,
        timeout=3600,
    )
    if not out.exists():
        print(proc.stdout[-2000:])
        print(proc.stderr[-2000:], file=sys.stderr)
        return {"judge": name, "passed": 0, "total": 0, "metric": 0.0, "error": "no output"}
    data = json.loads(out.read_text())
    print(f"{name}: {data.get('passed')}/{data.get('total')} ({data.get('metric', 0):.1f}%)")
    return data


def main(argv):
    sample = None
    if "--sample" in argv:
        sample = argv[argv.index("--sample") + 1]
    OUT.mkdir(exist_ok=True)
    DOCS.mkdir(exist_ok=True)

    rows = []
    sav_args = ["--limit", sample] if sample else []
    # Judge scripts live in bench/judges and expect the repo root as cwd.
    import os

    os.chdir(ROOT)
    rows.append(run_judge("judge_sav", sav_args, "sav.json"))
    pspp_args = ["--limit", sample] if sample else []
    rows.append(run_judge("judge_pspp", pspp_args, "pspp.json"))
    for name in [
        "judge_stats",
        "judge_ctables",
        "judge_spv",
        "judge_charts",
        "judge_pdf",
        "judge_desktop",
        "judge_web",
        "judge_e2e",
        "judge_excel",
        "judge_csv",
        "judge_dates",
        "judge_excel_export",
    ]:
        if (JUDGES / f"{name}.py").exists():
            rows.append(run_judge(name, [], f"{name.split('_', 1)[1]}.json"))

    now = datetime.now(timezone.utc).strftime("%Y-%m-%d %H:%M UTC")
    lines = [
        "# Scoreboard",
        "",
        f"Last run: {now}",
        "",
        "| Judge | Passed | Total | Metric |",
        "|---|---:|---:|---:|",
    ]
    for r in rows:
        lines.append(
            f"| {r['judge']} | {r.get('passed', 0)} | {r.get('total', 0)} | {r.get('metric', 0):.1f}% |"
        )
    lines.append("")
    hist = DOCS / "SCOREBOARD.md"
    if hist.exists():
        old = hist.read_text()
        if "| date |" not in old:
            old += "\n## History\n\n| date | " + " | ".join(r["judge"] for r in rows) + " |\n"
            old += "|---|" + "---|" * len(rows) + "\n"
        old += f"| {now} | " + " | ".join(f"{r.get('metric', 0):.1f}%" for r in rows) + " |\n"
        body = old.split("## History")[-1].lstrip("\n")
        head = "\n".join(lines)
        hist.write_text(head + "\n## History\n\n" + body)
    else:
        lines.append("## History")
        lines.append("")
        lines.append("| date | " + " | ".join(r["judge"] for r in rows) + " |")
        lines.append("|---|" + "---|" * len(rows))
        lines.append(f"| {now} | " + " | ".join(f"{r.get('metric', 0):.1f}%" for r in rows) + " |")
        hist.write_text("\n".join(lines) + "\n")
    print(f"wrote {hist}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
