# Workstreams

Owner model: one agent owns one directory and its judge. The orchestrator owns
`crates/core`, `crates/cli`, `bench/scoreboard.py`, `docs/` and integration.

| Workstream | Owns | Judge | Current number | Target |
|---|---|---|---|---|
| w1 sav-io | `crates/sav`, `bench/judges/judge_sav.py`, `bench/generate_m4_corpus.py` | pyreadstat/ReadStat | 340/340 read & round-trip (100.0%; 10 unreadable skipped) | M4 target met (≥ 300) |
| w2 syntax | `crates/syntax` | PSPP Autotest | 291/532 (54.7%; 258/373 on the old denominator) | M4 target met (≥ 65%) |
| w3 stats | `crates/stats`, `bench/judges/judge_stats.py` | SciPy/statsmodels/lifelines/NIST | 1,885/1,885 cells (100.0%, 19 procedures + NIST StRD) | M4 target met |
| w3b ctables | `crates/ctables`, `bench/judges/judge_ctables.py` | numpy/scipy + PSPP | 50/50 cases (100.0%, multi-banner APA + bases) | M4 target met |
| w4 output | `crates/output`, `bench/judges/judge_spv.py`, `bench/judges/judge_charts.py`, `bench/judges/judge_pdf.py` | SPV + Chromium + openpyxl + pypdf | 62/62 SPV + 117/117 Charts + 37/37 PDF (100.0%) | M4 target met |
| w4 desktop | `desktop/`, `.github/workflows/release.yml`, `bench/judges/judge_desktop.py` | Tauri backend + workflow check | 22/22 (100.0%, signed macOS/Windows CI ready) | M4 target met |
| w5 web | `site`, `plugins/`, `bench/judges/judge_web.py` | HTTP e2e + OIDC IdP + email sink + Python SDK | 42/42 (100.0%), live at `https://stubhead.com` | M4 target met |

## Post-M4 backlog

1. Publish `stubhead.stubhead-sps` `0.3.0` to Visual Studio Marketplace after creating publisher `stubhead` (reCAPTCHA).
2. Expand JetBrains plugin packaging with Gradle wrapper and publish to JetBrains Marketplace (`JETBRAINS_TOKEN`).
3. Growth & search conversion pass once `v0.4.0` signed desktop installers and `/download` are indexed.
