# Workstreams

Owner model: one agent owns one directory and its judge. The orchestrator owns
`crates/core`, `crates/cli`, `bench/scoreboard.py`, `docs/` and integration.

| Workstream | Owns | Judge | Current number | Target |
|---|---|---|---|---|
| w1 sav-io | `crates/sav`, `bench/judges/judge_sav.py`, `bench/corpus/sav` | pyreadstat/ReadStat | 186/186 read and round-trip (10 unreadable skipped) | 300-file corpus |
| w2 syntax | `crates/syntax` | PSPP Autotest | 188/373 (50.4%) | ≥ 65% M3 |
| w3 stats | `crates/stats`, `bench/judges/judge_stats.py` | SciPy/statsmodels | 1,252/1,252 cells (100.0%, 12 procedures) | M3: RELIABILITY, SURVIVAL, MIXED |
| w3b ctables | `crates/ctables`, `bench/judges/judge_ctables.py` | numpy/scipy + PSPP | 24/24 cases (100.0%) | MRSETS multi-response sets (M3) |
| w4 output | `crates/output`, `bench/judges/judge_spv.py`, `bench/judges/judge_charts.py` | SPV + Chromium + openpyxl | 62/62 SPV + 90/90 Charts (100.0%) | PDF export & boxplot/QQ charts (M3) |
| w5 web | `site`, `bench/judges/judge_web.py` | HTTP e2e + Chromium | 20/20 (100.0%), live on Fly with persistent SQLite | M3: email delivery, SSO (Site tier) |

## Orchestrator queue (M3)

1. Wave 3 dispatch: `RELIABILITY`, `SURVIVAL`, `MIXED`, `MRSETS` in CTABLES, boxplot/QQ charts, PDF export.
2. Desktop Tauri wrapper sharing `stubhead` CLI/engine; JetBrains plugin + SPSS Python extension bundle.
3. Corpus top-up to 300+ files + 1-hour fuzz runs per parser (`sav`, `por`, `spv`, `syntax`).
4. Comparison and SPSS migration pages built from the M3 full scoreboard.
