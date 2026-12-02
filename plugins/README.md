# Editor and ecosystem plugins

| Plugin | Directory | State |
|---|---|---|
| VS Code (`.sps` syntax + run) | `plugins/vscode` | v0.2.0 — full M1–M3 grammar, `node test/parser.test.js` passes; packages with `vsce` |
| JetBrains (`.sps` file type + run) | `plugins/jetbrains` | v0.2.0 — IntelliJ Platform plugin scaffold (`com.stubhead.sps`), ready for `gradle buildPlugin` & `JETBRAINS_TOKEN` publish |
| SPSS Python extension bundle | `plugins/python` | v0.3.0 — zero-dep CLI wrapper (`read_sav`, `read_sav_df`, `run`, `read_spv`, `licence_status`, `spss_compat.Submit`) with full unittest suite |

Rules: plugins contain no engine code; they invoke the `stubhead` binary and
check its licence themselves where they expose paid behaviour.
