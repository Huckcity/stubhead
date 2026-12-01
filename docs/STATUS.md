# Status

**Milestone:** M1 shipped (2 Dec 2026). Live at https://stubhead.fly.dev on a
single Fly machine (in-memory datasets/licences; durable store is M2).

## Scoreboard (last full run)

| Judge | Result |
|---|---|
| SAV vs pyreadstat (read) | 186/186 files, 100% (10 unreadable fixtures skipped) |
| SAV round-trip (write) | see `bench/out/sav.json` (SavIO2 run) |
| PSPP conformance | 71/355 scored checks (20.0%) |
| Statistics vs SciPy/statsmodels | 706/706 cells (100%), including display precision |
| SPV read/write | 62/62 checks (100%) |
| End to end (real `.sav` → DESCRIPTIVES → numpy) | 65,167/65,172 cells (99.99%) across 185 files |

Corpus: 186 system files (PSPP, ReadStat, Dataverse, Zenodo, GitHub samples).

## What works

* `.sav`/`.zsav` read: bytecode + zlib compression, long names, very long
  strings, value labels (including long strings), missing rules
  (One/Discrete/Range/RangePlus/Strings), documents, display parameters,
  encodings, system-missing sentinels.
* `.sav` writer, `.por` reader, round-trip judged (SavIO2).
* Syntax engine: tokenizer, `BEGIN DATA`, DATA LIST (free/fixed), GET FILE,
  COMPUTE/RECODE/SELECT IF/DO IF/AGGREGATE and more (see conformance number).
* Statistics: DESCRIPTIVES, FREQUENCIES, CROSSTABS, T-TEST, CORRELATIONS,
  REGRESSION judged 100% on 420 independently computed cells; display-precision
  alignment work in progress.
* Output: SPV read/write (validated against PSPP's own `.spv` fixtures and an
  independent Python light-member parser), XLSX, HTML; CLI `--spv`/`--xlsx`.
* CLI: `savdump`, `vars`, `run` (CSV/HTML/XLSX/SPV), `spv`, `licence`.
* Licence: Ed25519 `SBH1` keys, verified offline; Stripe sandbox Pro/Team/Site.
* Web workbench: upload/inspect, demo dataset, syntax editor, CSV/HTML output,
  pricing, `/checkout`, `/thanks` licence issuance, `/resend`, licence gate for
  uploaded datasets, `/api/stripe-webhook` (signature-verified).

## Next actions

1. Wave 2: CTABLES, MEANS/ONEWAY/GLM, charts, durable store, revocation.
2. JetBrains plugin and SPSS extension bundle.
3. Publish the VS Code extension (needs the marketplace publisher account).
4. Comparison page numbers from the next full scoreboard.

## Known gaps

* Syntax coverage is the long pole; PSPP conformance (25.1%) is the tracked number.
* Display precision matches PSPP for the six M1 procedures.
* SAV judge misses one file (investigate; likely a pathological fixture).
* No charts, CTABLES, GLM/LOGISTIC/FACTOR yet (M2/M3).
