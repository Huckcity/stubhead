# Workstreams

Owner model: one agent owns one directory and its judge. The orchestrator owns
`crates/core`, `crates/cli`, `bench/scoreboard.py`, `docs/` and integration.

| Workstream | Owns | Judge | Current number | Target |
|---|---|---|---|---|
| w1 sav-io | `crates/sav`, `bench/judges/judge_sav.py`, `bench/corpus/sav` | pyreadstat/ReadStat | 186/186 read and round-trip (10 unreadable skipped) | 300-file corpus when quotas reset |
| w2 syntax | `crates/syntax` | PSPP Autotest | 89/355 (25.1%) | ≥ 50% M2 |
| w3 stats | `crates/stats` | SciPy/statsmodels/R | 706/706 cells (100%) | M2 procedures (MEANS/ONEWAY/GLM/LOGISTIC/FACTOR) |
| w4 output | `crates/output` | `.spv` round-trip, openpyxl | 62/62 | charts + chart members |
| w5 web | `site` | browser e2e | live on Fly, paid flow proven | durable store, seats |

## Orchestrator queue

1. Wave 2 dispatch: CTABLES/banner tables, MEANS/ONEWAY/GLM/LOGISTIC, charts,
   durable licence/dataset store with revocation.
2. Corpus top-up to 300+ files when Dataverse/Zenodo quotas reset.
3. JetBrains plugin + SPSS extension bundle; VS Code marketplace upload.
4. Publish the comparison page from a fresh full scoreboard run.
