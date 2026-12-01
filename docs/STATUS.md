# Status

**Milestone:** M1 in progress. Engines are judged; the workbench and the paid
flow are being verified. Deployment target: Fly app `stubhead`
(`https://stubhead.fly.dev`) with the Bun server + Rust binary image.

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

1. Finish agent waves: SAV round-trip, syntax conformance, display precision,
   web fixes (demo starter syntax, Fly bind).
2. Full scoreboard on the integrated build; update README/COMPARISON numbers.
3. Deploy to Fly, set `STUBHEAD_SIGNING_KEY_PEM` and the webhook secret, switch
   the payment links to `https://stubhead.fly.dev/thanks`.
4. Complete a sandbox purchase end to end on the deployed host; verify the key
   with `stubhead licence verify` and run syntax with it.
5. Public repo + release tag once the numbers are final; memory entry.

## Known gaps

* Syntax coverage is the long pole; PSPP conformance is the tracked number.
* Table display precision now follows PSPP conventions for the six M1 procedures.
* SAV judge misses one file (investigate; likely a pathological fixture).
* No charts, CTABLES, GLM/LOGISTIC/FACTOR yet (M2/M3).
