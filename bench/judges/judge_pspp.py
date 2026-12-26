#!/usr/bin/env python3
"""PSPP Autotest conformance judge for the Stubhead syntax and stats engines.

PSPP's test suite embeds, for each case, the `.sps` input and the exact CSV
output PSPP produces. This harness extracts those pairs, runs Stubhead with the
same input in a temporary directory, and compares the output table for table.
It is an independent oracle: the expected text was produced by PSPP, not by us.

Usage: judge_pspp.py [--limit N] [--json out.json] [--filter substring] [--stdout-only]

Since v0.5.2 the denominator also includes checks of the form `pspp -o pspp.csv
x.sps` followed by `cat pspp.csv`: Stubhead's CSV stdout for x.sps is compared
with the file PSPP wrote. --stdout-only leaves them out, which gives the
denominator published up to v0.5.1 (373).
"""
import json
import os
import re
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
TESTS = ROOT / "tools" / "pspp" / "tests"
BIN = os.environ.get("STUBHEAD_BIN", str(ROOT.parent / "target" / "release" / "stubhead"))


def strip_m4(text):
    """Remove dnl comments and unwrap the common quoting used in .at files."""
    lines = [ln for ln in text.splitlines() if not ln.lstrip().startswith("dnl")]
    return "\n".join(lines)


def parse_macros(text):
    macros = {}
    for m in re.finditer(r"m4_define\(\[([^\]]+)\],\s*\[(.*?)\]\)", text, re.S):
        macros[m.group(1)] = m.group(2)
    return macros


def expand(text, macros):
    for name, body in macros.items():
        text = re.sub(r"\b" + re.escape(name) + r"\b", body, text)
    return text


def parse_m4_args(text, start):
    """Parse m4 macro call arguments starting after '(' with balanced [...] quoting."""
    args = []
    n = len(text)
    i = start
    while i < n:
        while i < n and text[i] in " \t\r\n":
            i += 1
        if i >= n or text[i] == ")":
            return args, min(i + 1, n)
        if text[i] == "[":
            depth = 0
            buf = []
            while i < n:
                ch = text[i]
                if ch == "[":
                    if depth > 0:
                        buf.append(ch)
                    depth += 1
                    i += 1
                elif ch == "]":
                    depth -= 1
                    if depth > 0:
                        buf.append(ch)
                    i += 1
                    if depth == 0:
                        break
                else:
                    buf.append(ch)
                    i += 1
            val = "".join(buf)
            # Unwrap one additional m4 double-quote layer [[...]] when balanced.
            if val.startswith("[") and val.endswith("]"):
                inner = val[1:-1]
                d = 0
                ok = True
                for ch in inner:
                    if ch == "[":
                        d += 1
                    elif ch == "]":
                        d -= 1
                        if d < 0:
                            ok = False
                            break
                if ok and d == 0:
                    val = inner
            args.append(val)
            while i < n and text[i] in " \t\r\n":
                i += 1
            if i < n and text[i] == ",":
                i += 1
            elif i < n and text[i] == ")":
                return args, i + 1
        else:
            j = i
            while j < n and text[j] not in ",)":
                j += 1
            args.append(text[i:j].strip())
            i = j
            if i < n and text[i] == ",":
                i += 1
            elif i < n and text[i] == ")":
                return args, i + 1
    return args, i


def iter_m4_calls(text, name):
    """Yield argument lists for every `name(...)` call in `text`."""
    pattern = re.compile(r"\b" + re.escape(name) + r"\(")
    pos = 0
    while True:
        m = pattern.search(text, pos)
        if not m:
            break
        args, end = parse_m4_args(text, m.end())
        yield args
        pos = max(end, m.end())


def at_blocks(path):
    text = strip_m4(path.read_text(errors="replace"))
    macros = parse_macros(text)
    if path.name == "get-data-spreadsheet.at":
        # These cases are the body of CHECK_SPREADSHEET_READER, which Autotest
        # runs once for GNM and once for ODS. Score the ODS run.
        text = text.replace("$1", "ODS")
    for block in re.split(r"AT_SETUP\(", text)[1:]:
        title_match = re.match(r"\[([^\]]*)\]", block)
        title = title_match.group(1) if title_match else "?"
        body = block.split("AT_CLEANUP")[0]
        files = {}
        for args in iter_m4_calls(body, "AT_DATA"):
            if len(args) >= 2:
                content = strip_m4(expand(args[1], macros)).replace("@&t@", "")
                files[args[0].strip()] = content
        checks = []
        for args in iter_m4_calls(body, "AT_CHECK"):
            if not args:
                continue
            if len(args) < 2 or not args[1].strip().isdigit():
                # `AT_CHECK([pspp save.sps])` (or status `ignore`): not scored,
                # but Autotest still runs it, and later checks read the files it
                # writes. Keep it as a run-only step, in order.
                checks.append((args[0].strip(), None, ""))
                continue
            if len(args) >= 2:
                command = args[0].strip()
                status = int(args[1].strip())
                expected = args[2] if len(args) >= 3 else ""
                expected = expand(expected, macros).replace("@&t@", "")
                # PSPP wraps literals with a leading `dnl` line to protect quoting.
                expected = "\n".join(
                    line for line in expected.splitlines() if line.strip().lower() != "dnl"
                )
                checks.append((command, status, expected))
        yield {"title": title, "files": files, "checks": checks}


def normalize(text):
    lines = []
    for line in text.splitlines():
        line = line.rstrip()
        if not line:
            continue
        lines.append(line)
    return "\n".join(lines)


CAT_CSV = True


def run_case(case, tmp: Path):
    for name, content in case["files"].items():
        (tmp / name).write_text(content)
    # Copy fixtures the test expects from the PSPP tree.
    for needed in re.findall(r"FILE\s*=\s*'([^']+)'", "\n".join(case["files"].values())):
        base = needed.split("/")[-1]
        if not (tmp / base).exists():
            for found in TESTS.rglob(base):
                (tmp / base).write_bytes(found.read_bytes())
                break

    results = []
    csv_source = {}
    for command, status, expected in case["checks"]:
        words = command.split()
        sps = next((w for w in words if w.endswith(".sps")), None)
        cat = re.fullmatch(r"cat\s+(\S+\.csv)", command.strip())
        if CAT_CSV and cat and status == 0 and cat.group(1) in csv_source:
            # Re-run the script that wrote this CSV and score its stdout.
            sps = csv_source[cat.group(1)]
            command = f"pspp -O format=csv {sps}"
            words = command.split()
        elif "pspp" in words and sps:
            for k, w in enumerate(words[:-1]):
                if w == "-o" and words[k + 1].endswith(".csv"):
                    csv_source[words[k + 1]] = sps
        if "pspp" not in words or not sps or sps not in case["files"]:
            continue
        m = re.search(r"-O\s+format=(\w+)", command)
        marker = normalize(expected).lower()
        scored = (
            # PSPP's default is its box output; `-o file.csv` writes to a file.
            m is not None
            and m.group(1).lower() == "csv"
            # Error-path checks are not scored yet.
            and status == 0
            # Autotest placeholders, not literal output.
            and marker not in ("", "ignore", "stdout", "stderr", "expout")
        )
        if not scored:
            # Run it anyway, unscored, as Autotest does: a later check may read
            # the file this step saves (SAVE, EXPORT, MSAVE, ...).
            try:
                subprocess.run(
                    [BIN, "run", sps], cwd=tmp, capture_output=True, text=True, timeout=60
                )
            except subprocess.TimeoutExpired:
                pass
            continue
        proc = subprocess.run(
            [BIN, "run", sps],
            cwd=tmp,
            capture_output=True,
            text=True,
            timeout=60,
        )
        got = proc.stdout
        ok = proc.returncode == 0 and normalize(got) == normalize(expected)
        first_diff = None
        if not ok:
            exp_lines = normalize(expected).splitlines()
            got_lines = normalize(got).splitlines()
            for i in range(max(len(exp_lines), len(got_lines))):
                e = exp_lines[i] if i < len(exp_lines) else "<missing>"
                g = got_lines[i] if i < len(got_lines) else "<missing>"
                if e != g:
                    first_diff = f"line {i + 1}: expected {e!r} got {g!r}"
                    break
            if proc.returncode != 0:
                first_diff = (proc.stderr or "error").strip().splitlines()[-1][:200]
        results.append(
            {
                "check": command,
                "ok": ok,
                "diff": first_diff,
            }
        )
    return results


def main(argv):
    limit = None
    json_out = None
    filt = ""
    i = 1
    while i < len(argv):
        if argv[i] == "--limit":
            limit = int(argv[i + 1]); i += 2
        elif argv[i] == "--json":
            json_out = argv[i + 1]; i += 2
        elif argv[i] == "--stdout-only":
            global CAT_CSV
            CAT_CSV = False; i += 1
        elif argv[i] == "--filter":
            filt = argv[i + 1]; i += 2
        else:
            i += 1

    cases = []
    for path in sorted(TESTS.rglob("*.at")):
        for case in at_blocks(path):
            if filt and filt.lower() not in (str(path) + case["title"]).lower():
                continue
            cases.append((path, case))
    scored = 0
    passed = 0
    failures = []
    total_checks = 0
    with tempfile.TemporaryDirectory() as td:
        for path, case in cases:
            if limit and scored >= limit:
                break
            tmp = Path(td)
            for f in tmp.iterdir():
                if f.is_file():
                    f.unlink()
            try:
                results = run_case(case, tmp)
            except Exception as e:  # noqa: BLE001
                failures.append({"test": case["title"], "error": str(e)[:200]})
                continue
            for r in results:
                total_checks += 1
                scored += 1
                if r["ok"]:
                    passed += 1
                else:
                    failures.append(
                        {
                            "test": case["title"],
                            "file": str(path.relative_to(TESTS)),
                            "diff": r["diff"],
                        }
                    )
            if limit and scored >= limit:
                break

    pct = 100.0 * passed / max(1, total_checks)
    for f in failures[:30]:
        print(f"FAIL {f.get('test')}: {f.get('diff') or f.get('error')}")
    print(f"\n{passed}/{total_checks} PSPP checks pass ({pct:.1f}%)")
    summary = {
        "judge": "pspp-conformance",
        "passed": passed,
        "total": total_checks,
        "metric": pct,
        "failures": failures[:500],
    }
    if json_out:
        Path(json_out).write_text(json.dumps(summary, indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
