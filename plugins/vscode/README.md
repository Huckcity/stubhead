# Stubhead for VS Code

Syntax highlighting and one-key runs for SPSS `.sps` syntax using the
[Stubhead](https://stubhead.com) engine.

* `.sps` syntax highlighting (commands, functions, system variables, strings,
  operators, `*` and `/* */` comments).
* **Stubhead: Run syntax file** (`stubhead.runFile`) runs the open file and
  renders its tables in a side panel.
* **Stubhead: Run selected syntax** (`stubhead.runSelection`) runs the
  selection, or the whole file when nothing is selected.
* Settings: `stubhead.binaryPath` (default `stubhead`) and `stubhead.licence`
  (falls back to a key installed with `stubhead licence activate`).

## Requirements

A Stubhead binary on `PATH`, or set `stubhead.binaryPath` to its absolute path:

```sh
cargo install --path crates/cli      # from the Stubhead repository
# or download a release binary
```

Running syntax needs a Pro licence; the syntax highlighting and viewer do not.

## Development

```sh
node test/parser.test.js
npx @vscode/vsce package            # produces stubhead-sps-0.1.0.vsix
```

## Licence

AGPL-3.0-or-later. The extension talks to the CLI over a child process; it
contains no engine code.
