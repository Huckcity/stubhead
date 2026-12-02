# Workstreams

Owner model: one agent owns one directory and its judge. The orchestrator owns
`crates/core`, `crates/cli`, `bench/scoreboard.py`, `docs/` and integration.

| Workstream | Owns | Judge | Current number | Target |
|---|---|---|---|---|
| w1 sav-io | `crates/sav`, `bench/judges/judge_sav.py`, `bench/corpus/sav` | pyreadstat/ReadStat | 186/186 read and round-trip (10 unreadable skipped) | 300-file corpus (M4) |
| w2 syntax | `crates/syntax` | PSPP Autotest | 216/373 (57.9%) | ≥ 65% (M4) |
| w3 stats | `crates/stats`, `bench/judges/judge_stats.py` | SciPy/statsmodels/lifelines | 1,657/1,657 cells (100.0%, 18 procedures) | M4: additional specialized procedures |
| w3b ctables | `crates/ctables`, `bench/judges/judge_ctables.py` | numpy/scipy + PSPP | 35/35 cases (100.0%, incl. MRSETS) | M4: stacked significance formatting |
| w4 output | `crates/output`, `bench/judges/judge_spv.py`, `bench/judges/judge_charts.py`, `bench/judges/judge_pdf.py` | SPV + Chromium + openpyxl + pypdf | 62/62 SPV + 117/117 Charts + 37/37 PDF (100.0%) | M4: custom report themes |
| w5 web | `site`, `plugins/`, `bench/judges/judge_web.py` | HTTP e2e + Python SDK | 28/28 (100.0%), live at `https://stubhead.com` | M4: Tauri desktop, SSO, receipt emails |

## Orchestrator queue (M4)

1. Desktop Tauri wrapper sharing the `stubhead` CLI/engine and offline `SBH1` licences.
2. Corpus top-up to 300+ files + extended fuzzing per parser (`sav`, `por`, `spv`, `syntax`).
3. Code-signed macOS/Windows releases (tag-only CI) and VS Code / Open VSX / JetBrains marketplace publishing.
4. Site-tier SSO + transactional receipt emails + PSPP conformance ≥ 65%.
