# Workstreams

Owner model: one agent owns one directory and its judge. The orchestrator owns
`crates/core`, `crates/cli`, `bench/scoreboard.py`, `docs/` and integration.

| Workstream | Owns | Judge | Current number | Target |
|---|---|---|---|---|
| w1 sav-io | `crates/sav`, `bench/judges/judge_sav.py`, `bench/corpus/sav` | pyreadstat/ReadStat | 13/13 (100%) on 13 fixtures | ≥ 98% on ≥ 300 files |
| w2 syntax | `crates/syntax` | PSPP Autotest | 0/150 (0%) | ≥ 25% M1, ≥ 50% M2 |
| w3 stats | `crates/stats` | SciPy/statsmodels/R | M1 procedures not judged yet | ≥ 90% values |
| w4 output | `crates/output`, `crates/spv` | `.spv` round-trip, openpyxl | not started | exporter round-trip green |
| w5 web | `site`, `crates/wasm` | browser e2e | not started | viewer + run + paywall |

## Orchestrator queue

1. Corpus expansion (PSPP, ReadStat, public `.sav`).
2. M1 web skeleton + demo data.
3. Stripe sandbox tier.
4. Integration and scoreboard after every wave.
