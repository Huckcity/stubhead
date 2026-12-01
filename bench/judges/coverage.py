#!/usr/bin/env python3
"""Command coverage report for the PSPP Autotest corpus.

Counts how many scored checks each SPSS command appears in, so the syntax
workstream can prioritise by weight rather than by guesswork.

Usage: coverage.py [--top N] [--json out.json]
"""
import collections
import json
import re
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import judge_pspp  # noqa: E402

TESTS = Path(__file__).resolve().parents[1] / "tools" / "pspp" / "tests"


def commands_in(source: str):
    """Rough command names from an .sps source (commands end with '.')."""
    names = []
    text = re.sub(r"/\*.*?\*/", " ", source, flags=re.S)
    # Strip quoted strings so their contents don't look like commands.
    text = re.sub(r"'([^']|'')*'", "''", text)
    text = re.sub(r'"([^"]|"")*"', '""', text)
    for statement in re.split(r"\.\s*(?:\n|$)", text):
        statement = statement.strip()
        if not statement:
            continue
        first = statement.split()[0].upper()
        if re.fullmatch(r"[A-Z@#$][A-Z0-9@#$_.]*", first):
            names.append(first)
        # Sub-commands (BEGIN DATA, END IF, END LOOP, DO IF ...) matter too.
        for sub in ("DATA LIST", "BEGIN DATA", "END IF", "END LOOP", "DO IF", "DO REPEAT"):
            if statement.upper().startswith(sub):
                names.append(sub.split()[0])
    return names


def main(argv):
    top = 40
    json_out = None
    i = 1
    while i < len(argv):
        if argv[i] == "--top":
            top = int(argv[i + 1]); i += 2
        elif argv[i] == "--json":
            json_out = argv[i + 1]; i += 2
        else:
            i += 1

    weighted = collections.Counter()
    tests = collections.Counter()
    for path in sorted(TESTS.rglob("*.at")):
        for case in judge_pspp.at_blocks(path):
            # Only count tests with at least one scored CSV check.
            scored = 0
            for command, status, expected in case["checks"]:
                marker = judge_pspp.normalize(expected).lower()
                if status == 0 and "format=csv" in command and marker not in (
                    "",
                    "ignore",
                    "stdout",
                    "stderr",
                    "expout",
                ):
                    scored += 1
            if not scored:
                continue
            seen = set()
            for name, source in case["files"].items():
                if not name.endswith(".sps"):
                    continue
                for cmd in commands_in(source):
                    if cmd not in seen:
                        seen.add(cmd)
                        weighted[cmd] += scored
                        tests[cmd] += 1

    rows = weighted.most_common(top)
    print(f"{'Command':<16}{'Checks':>10}{'Tests':>8}")
    for cmd, w in rows:
        print(f"{cmd:<16}{w:>10}{tests[cmd]:>8}")
    if json_out:
        Path(json_out).write_text(
            json.dumps(
                [{"command": c, "checks": w, "tests": tests[c]} for c, w in weighted.most_common()],
                indent=2,
            )
        )
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
