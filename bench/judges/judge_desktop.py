#!/usr/bin/env python3
"""Independent verification judge for the Stubhead Tauri v2 Desktop app and release pipeline.

Verifies:
  1. `cargo test --manifest-path desktop/src-tauri/Cargo.toml` passes all unit tests
     covering dataset inspection, unlicensed demo run, 402 blocking on external `.sav`
     without an SBH1 key, activation/execution with a signed SBH1 key, HOST/INCLUDE/INSERT
     blocking, CSV/HTML/XLSX/SPV/PDF exports, and SPV archive inspection.
  2. `desktop/src-tauri/tauri.conf.json` schema, version, identifier, frontendDist,
     capabilities, and icon files (valid PNG/ICO/ICNS headers and non-empty bytes).
  3. `desktop/ui/index.html` asset links (`styles.css`, `app.js`) and key workbench
     and offline licence modal controls.
  4. `.github/workflows/release.yml` YAML syntax, tag-only trigger, 5-target CLI matrix,
     3-OS desktop matrix, macOS signing/notarisation (`MAC_CSC_LINK`, `codesign`,
     `notarytool`, `stapler`), Windows Azure Trusted Signing (`AZURE_CLIENT_SECRET`,
     `TRUSTED_SIGNING_ACCOUNT`, `Get-AuthenticodeSignature`), and strictly NO
     `self-hosted` runners on a public repository.

Output ends with a single JSON object: {judge, passed, total, metric}.
"""
from __future__ import annotations

import json
import os
import re
import subprocess
import sys
from pathlib import Path

BENCH = Path(__file__).resolve().parents[1]
REPO = BENCH.parent
DESKTOP_DIR = REPO / "desktop"
TAURI_DIR = DESKTOP_DIR / "src-tauri"
UI_DIR = DESKTOP_DIR / "ui"
RELEASE_YML = REPO / ".github" / "workflows" / "release.yml"
TARGET = Path(os.environ.get("CARGO_TARGET_DIR", REPO / "target-desktop"))

checks: list[tuple[str, bool, str]] = []


def check(name: str, ok: bool, detail: str = "") -> bool:
    checks.append((name, bool(ok), detail if not ok else ""))
    return bool(ok)


def load_yaml(path: Path) -> tuple[dict | None, str]:
    """Parse YAML using PyYAML in-process or via system python3 if venv lacks PyYAML."""
    try:
        import yaml  # type: ignore

        return yaml.safe_load(path.read_text(encoding="utf-8")), ""
    except ModuleNotFoundError:
        proc = subprocess.run(
            [
                "python3",
                "-c",
                "import json, sys, yaml; print(json.dumps(yaml.safe_load(open(sys.argv[1], encoding='utf-8'))))",
                str(path),
            ],
            capture_output=True,
            text=True,
            timeout=30,
        )
        if proc.returncode != 0:
            return None, (proc.stderr or proc.stdout).strip()[:400]
        return json.loads(proc.stdout), ""
    except Exception as exc:  # noqa: BLE001
        return None, f"{type(exc).__name__}: {exc}"


def verify_cargo_tests() -> None:
    manifest = TAURI_DIR / "Cargo.toml"
    if not check("cargo: desktop/src-tauri/Cargo.toml exists", manifest.exists(), str(manifest)):
        return

    env = dict(os.environ)
    env["CARGO_TARGET_DIR"] = str(TARGET)
    env.setdefault("CARGO_BUILD_JOBS", "3")
    env.setdefault("CARGO_INCREMENTAL", "0")

    proc = subprocess.run(
        [
            "cargo",
            "test",
            "--manifest-path",
            str(manifest),
            "--",
            "--nocapture",
        ],
        cwd=REPO,
        env=env,
        capture_output=True,
        text=True,
        timeout=600,
    )
    combined = (proc.stdout or "") + "\n" + (proc.stderr or "")
    check(
        "cargo: desktop unit tests compile and pass",
        proc.returncode == 0,
        combined.strip()[-1500:],
    )

    required_tests = [
        "inspect_demo_and_disk_sav_dataset",
        "run_syntax_allows_unlicensed_demo_and_computes_tables_and_charts",
        "run_syntax_blocks_external_sav_without_licence_with_402",
        "run_syntax_succeeds_with_signed_sbh1_key_and_rejects_expired",
        "blocks_host_include_and_insert_even_when_licensed",
        "export_output_writes_csv_html_xlsx_spv_pdf_and_inspect_spv_reads_back",
        "production_verifier_rejects_untrusted_keys",
    ]
    missing = [
        t for t in required_tests if not re.search(rf"test .*{re.escape(t)} \.\.\. ok", combined)
    ]
    check(
        "cargo: all required desktop engine tests passed",
        not missing,
        f"missing={missing}",
    )


def verify_tauri_config_and_icons() -> None:
    conf_path = TAURI_DIR / "tauri.conf.json"
    if not check("tauri: tauri.conf.json exists", conf_path.exists(), str(conf_path)):
        return

    try:
        conf = json.loads(conf_path.read_text(encoding="utf-8"))
    except Exception as exc:  # noqa: BLE001
        check("tauri: tauri.conf.json parses as valid JSON", False, str(exc))
        return
    check("tauri: tauri.conf.json parses as valid JSON", True)

    check(
        "tauri: productName, identifier, and version set",
        conf.get("productName") == "Stubhead"
        and conf.get("identifier") == "com.stubhead.desktop"
        and bool(conf.get("version")),
        f"got productName={conf.get('productName')!r} identifier={conf.get('identifier')!r} version={conf.get('version')!r}",
    )

    frontend_dist = conf.get("build", {}).get("frontendDist")
    dist_path = (TAURI_DIR / frontend_dist).resolve() if isinstance(frontend_dist, str) else None
    check(
        "tauri: build.frontendDist resolves to existing desktop/ui directory",
        dist_path is not None and dist_path.is_dir() and (dist_path / "index.html").exists(),
        f"frontendDist={frontend_dist!r}",
    )

    windows = conf.get("app", {}).get("windows", [])
    check(
        "tauri: app defines main window with global Tauri IPC",
        bool(windows) and conf.get("app", {}).get("withGlobalTauri") is True,
        f"windows={len(windows)} withGlobalTauri={conf.get('app', {}).get('withGlobalTauri')!r}",
    )

    cap_path = TAURI_DIR / "capabilities" / "default.json"
    cap_ok = False
    if cap_path.exists():
        cap = json.loads(cap_path.read_text(encoding="utf-8"))
        perms = set(cap.get("permissions", []))
        cap_ok = "dialog:allow-open" in perms and "dialog:allow-save" in perms
    check("tauri: capabilities/default.json grants dialog open/save permissions", cap_ok, str(cap_path))

    icons = conf.get("bundle", {}).get("icon", [])
    check("tauri: bundle.icon lists PNG, ICO, and ICNS assets", len(icons) >= 5, f"icons={icons}")

    bad_icons: list[str] = []
    for rel in icons:
        p = TAURI_DIR / rel
        if not p.exists() or p.stat().st_size < 100:
            bad_icons.append(f"{rel}:missing_or_empty")
            continue
        head = p.read_bytes()[:8]
        if rel.endswith(".png") and not head.startswith(b"\x89PNG\r\n\x1a\n"):
            bad_icons.append(f"{rel}:bad_png_header")
        elif rel.endswith(".ico") and not head.startswith(b"\x00\x00\x01\x00"):
            bad_icons.append(f"{rel}:bad_ico_header")
        elif rel.endswith(".icns") and not head.startswith(b"icns"):
            bad_icons.append(f"{rel}:bad_icns_header")
    check("tauri: all configured icons exist with valid binary signatures", not bad_icons, f"bad={bad_icons}")


def verify_ui_assets() -> None:
    index_path = UI_DIR / "index.html"
    if not check("ui: desktop/ui/index.html exists", index_path.exists(), str(index_path)):
        return
    html = index_path.read_text(encoding="utf-8")

    refs = re.findall(r'(?:href|src)=["\'](\./[^"\']+)["\']', html)
    missing_refs = [r for r in refs if not (UI_DIR / r).exists() or (UI_DIR / r).stat().st_size == 0]
    check(
        "ui: index.html links existing non-empty local assets (styles.css, app.js)",
        "./styles.css" in refs and "./app.js" in refs and not missing_refs,
        f"refs={refs} missing={missing_refs}",
    )

    required_ids = [
        "btn-open-file",
        "btn-load-demo",
        "syntax-editor",
        "btn-run",
        "variable-list",
        "output-formatted-view",
        "licence-dialog",
        "licence-key-input",
        "btn-activate-key",
    ]
    missing_ids = [i for i in required_ids if f'id="{i}"' not in html]
    check(
        "ui: index.html includes workbench, export, and offline licence modal controls",
        not missing_ids and all(f'data-export="{fmt}"' in html for fmt in ("csv", "html", "xlsx", "spv", "pdf")),
        f"missing_ids={missing_ids}",
    )


def verify_release_workflow() -> None:
    if not check("ci: .github/workflows/release.yml exists", RELEASE_YML.exists(), str(RELEASE_YML)):
        return
    raw = RELEASE_YML.read_text(encoding="utf-8")
    data, err = load_yaml(RELEASE_YML)
    if not check("ci: release.yml is valid YAML", isinstance(data, dict), err):
        return
    assert isinstance(data, dict)

    # PyYAML 1.1 may parse unquoted `on:` as boolean True (serialized as "true" via JSON)
    on_block = data.get("on") or data.get(True) or data.get("true") or {}
    tags = (on_block.get("push") or {}).get("tags", []) if isinstance(on_block, dict) else []
    check("ci: release.yml triggers on v* tags only", tags == ["v*"] and list(on_block.keys()) == ["push"], f"on={on_block!r}")

    # Strictly forbid self-hosted runners on public repo
    check(
        "ci: release.yml uses GitHub-hosted runners ONLY (zero self-hosted)",
        "self-hosted" not in raw.lower(),
        "found self-hosted reference in release.yml",
    )

    jobs = data.get("jobs", {})
    cli_job = jobs.get("build-cli") or jobs.get("build") or {}
    cli_matrix = cli_job.get("strategy", {}).get("matrix", {}).get("include", [])
    cli_targets = {item.get("target") for item in cli_matrix if isinstance(item, dict)}
    expected_cli_targets = {
        "x86_64-unknown-linux-musl",
        "aarch64-unknown-linux-musl",
        "aarch64-apple-darwin",
        "x86_64-apple-darwin",
        "x86_64-pc-windows-msvc",
    }
    check(
        "ci: CLI matrix preserves all 5 release targets",
        expected_cli_targets.issubset(cli_targets),
        f"missing={sorted(expected_cli_targets - cli_targets)}",
    )

    desktop_job = jobs.get("build-desktop") or {}
    desktop_matrix = desktop_job.get("strategy", {}).get("matrix", {}).get("include", [])
    desktop_oses = {item.get("os") for item in desktop_matrix if isinstance(item, dict)}
    expected_desktop_oses = {"ubuntu-24.04", "macos-15", "windows-2025"}
    check(
        "ci: build-desktop job targets ubuntu-24.04, macos-15, and windows-2025",
        expected_desktop_oses.issubset(desktop_oses),
        f"got={sorted(desktop_oses)}",
    )

    check(
        "ci: macOS code signing & notarisation wired via MAC_CSC_LINK, codesign, notarytool, stapler",
        all(
            tok in raw
            for tok in (
                "secrets.MAC_CSC_LINK",
                "codesign",
                "xcrun notarytool submit",
                "xcrun stapler staple",
            )
        ),
        "missing macOS signing/notarisation steps",
    )

    check(
        "ci: Windows Azure Trusted Signing wired via AZURE_CLIENT_SECRET, TRUSTED_SIGNING_ACCOUNT, Get-AuthenticodeSignature",
        all(
            tok in raw
            for tok in (
                "secrets.AZURE_CLIENT_SECRET",
                "vars.TRUSTED_SIGNING_ACCOUNT",
                "vars.TRUSTED_SIGNING_ENDPOINT",
                "vars.TRUSTED_SIGNING_PROFILE",
                "azure/trusted-signing-action@v0.5.11",
                "Get-AuthenticodeSignature",
            )
        ),
        "missing Windows Trusted Signing wiring",
    )


def emit(result: dict, json_out: Path | None) -> None:
    text = json.dumps(result, indent=2)
    if json_out is not None:
        json_out.parent.mkdir(parents=True, exist_ok=True)
        json_out.write_text(text + "\n", encoding="utf-8")
    print(json.dumps(result))


def finish(json_out: Path | None) -> int:
    passed = sum(1 for _, ok, _ in checks if ok)
    total = len(checks)
    for name, ok, detail in checks:
        if not ok:
            print(f"FAIL {name}" + (f" — {detail}" if detail else ""))
    result = {
        "judge": "desktop-tauri",
        "passed": passed,
        "total": total,
        "metric": round(100.0 * passed / max(1, total), 2),
    }
    emit(result, json_out)
    return 0 if passed == total else 1


def main(argv: list[str]) -> int:
    json_out: Path | None = None
    i = 0
    while i < len(argv):
        if argv[i] == "--json" and i + 1 < len(argv):
            json_out = Path(argv[i + 1])
            i += 2
        else:
            i += 1

    verify_cargo_tests()
    verify_tauri_config_and_icons()
    verify_ui_assets()
    verify_release_workflow()
    return finish(json_out)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
