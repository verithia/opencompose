# OpenCompose DSL for VS Code

Syntax highlighting, live diagnostics, hover documentation, and completion for
`.ocp` (OpenCompose) music project files.

## Features

- Syntax highlighting for authored `.ocp` projects (`@project`, `@preset`,
  `@clip`, `@track`, `@bus`, `@master`, `@section`, `@group`)
- Live diagnostics, hover help, and code completion powered by `ocp-lsp`
- Comment toggling (`Cmd+/` / `Ctrl+/`)
- Bracket matching, auto-closing, smart indentation, and `@` block folding

## Highlighted elements

| Element | Example |
|---|---|
| Declarations | `@project` `@preset` `@clip` `@track` `@bus` `@master` `@section` `@group` |
| Properties | `tempo:` `source:` `plugin:` `volume:` `pan:` `send:` |
| Clip placements | `clip: groove [1:1 - 2:1]` |
| Event positions | `@0 C4 q` `@1.5 rest 8th` `@2 cc64 127` |
| Pitches | `C4` `Bb3` `F#5` |
| Durations | `q` `h.` `8th` `16th~q` |
| Dynamics | `pp` `mf` `ff` |
| Articulations | `legato` `staccato` `pizzicato` |
| Drums | `kick` `snare` `hat_closed` |
| Strings | `"My Song"` |
| Numbers & units | `-3dB` `25%` `440Hz` `100ms` |
| Comments | `// comment` |

Define clips at the top level and reference them from tracks with `clip:`.
Start each timed event with an explicit `@position`.

## Language server (`ocp-lsp`)

Build the language server from the repository root and place it on `PATH`, or
set `opencompose.lsp.path` in VS Code settings:

```sh
cargo build --release -p oc-lsp --bin ocp-lsp
```

When `opencompose.lsp.path` is empty, the extension checks local repository
builds (`target/release/ocp-lsp`, `target/debug/ocp-lsp`) and then falls back
to `ocp-lsp` on `PATH`.

## Build, test, and package

```sh
cd editors/vscode-ocp
npm ci
npm test
npx vsce package
code --install-extension opencompose-0.1.0.vsix
```

## License

Dual-licensed under either [MIT](LICENSE-MIT) or [Apache 2.0](LICENSE-APACHE),
at your option.
