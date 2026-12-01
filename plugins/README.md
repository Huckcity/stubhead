# Editor and ecosystem plugins

| Plugin | Directory | State |
|---|---|---|
| VS Code (`.sps` syntax + run) | `plugins/vscode` | builds and packages with `vsce`; marketplace upload needs Adam's publisher account |
| JetBrains (`.sps` file type + run) | not started | M3 |
| SPSS extension bundle (Python) | not started | M3, calls the CLI |

Rules: plugins contain no engine code; they invoke the `stubhead` binary and
check its licence themselves where they expose paid behaviour.
