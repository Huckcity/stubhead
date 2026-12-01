# Status

**Milestone:** M1 in progress (day 1).

## What works

* Workspace with frozen contracts in `crates/core` (data model, formats,
  missing rules, output IR, session, command tokens).
* `stubhead-sav` reads uncompressed, bytecode and ZLIB `.sav` files: long names,
  very long strings, value labels (including long-string labels), missing rules,
  documents, display parameters, encodings. Judge: 13/13 local fixtures against
  pyreadstat.
* `stubhead-syntax` tokenizer handles strings, comments, numbers, `BEGIN DATA`
  blocks; commands execute one at a time.
* `stubhead-stats` implements DESCRIPTIVES and FREQUENCIES (v0).
* `stubhead-output` renders tables to PSPP-style CSV and HTML.
* `stubhead` CLI: `savdump`, `vars`, `tokens`, `run`.
* Scoreboard: `bench/scoreboard.py` → `docs/SCOREBOARD.md`.
* PSPP Autotest conformance harness (`bench/judges/judge_pspp.py`).

## Numbers (last scoreboard run)

| Judge | Result |
|---|---|
| SAV vs pyreadstat | 13/13 (100%) |
| PSPP conformance | 0/150 (0%) — M1 procedures/transformations still being built |

## Next actions

1. w1: writer + `.por` + expanded corpus.
2. w2: transformations (COMPUTE, IF, RECODE, SELECT IF, DO IF, AGGREGATE, SORT).
3. w3: judged M1 procedures.
4. w4: `.spv` writer/reader and XLSX export.
5. Orchestrator: web viewer skeleton, demo data, licence/Stripe sandbox.

## Resume

Read this file and `docs/CHARTER.md`, run `bench/scoreboard.py`, continue the
orchestrator queue in `docs/WORKSTREAMS.md`.
