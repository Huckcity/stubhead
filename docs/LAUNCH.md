# Launch drafts (for Adam to post)

Numbers must be filled from a full scoreboard run of the released build. Never
ship a draft with older numbers.

## Show HN

**Show HN: Stubhead – run SPSS files and syntax without an SPSS licence**

Most research agencies and university survey teams still keep their data in
`.sav` files and their deliverables in `.sps` syntax, then pay IBM four figures
per seat to open them. We built Stubhead: a workbench and CLI that reads and
writes `.sav`/`.zsav`, runs the syntax, and produces the tables — in a browser,
on Linux/macOS/Windows, and in CI.

What is judged, not asserted:
- system-file reading/writing against ReadStat/pyreadstat over a real corpus
  (N files, M% identical)
- syntax against PSPP's own 1,364-case test suite (N%)
- statistics against independent SciPy/statsmodels recomputation (N%)
- end to end: real files → DESCRIPTIVES ALL → numpy (N/N cells)

Free tier: browser viewer/checker and the demo workbench. Pro is £390/seat/yr,
published, no sales call. What does not work yet: [honest list from README].

## r/statistics / r/AskStatistics

A short version of the above, leading with the file-compatibility results and
asking for the procedures that block migration. No pricing in the first
paragraph.

## LinkedIn / research-ops groups

For teams with a decade of `.sps` templates: a workbench that runs them headless
and exports tables, with the conformance numbers linked.

## Marketplace listings (after the plugin exists)

* JetBrains Marketplace: a `.sav`/`.sps` file-type + run panel.
* VS Code Marketplace: syntax highlighting + run command.
Both link to the paid CLI/desktop licence, like the estate's other listings.
