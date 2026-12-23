# oc-cli

The `ocp` binary: parsing, validation, formatting, export, rendering, MIDI
conversion and the plugin and device registries.

## What it owns

The command surface described in [Command line](../manual/cli.md). The crate is
both a binary and a thin library, so integration tests can drive the real build
path instead of a copy of it:

| Module | Owns |
|---|---|
| `main` | The clap command tree and one function per subcommand. |
| `project` | Reads authored documents, checks diagnostics, formats canonical text and publishes edits. |
| `midi_project` | Converts selected placements and supported controller events for MIDI export. |
| `midi` | Port listing and monitoring. |
| `samples` | Finds the original sample behind a placement for analysis, alignment and tuning. |
| `play` | Streaming playback through the audio device, with optional live MIDI. |
| `plugin_index` | Building, verifying and signing the remote plugin index: catalog parsing, archive download, manifest and signature. |

`check` uses the same document diagnostics as the language server.
`validate` adds playback preparation and media and effect checks.
`parse --json` and `export --format json` return the authored project.
`compile-project` verifies that formatting and reopening preserve that state
before publishing text.

Rendering consumes a prepared score. Only `render` and `bounce` also read
binary OCPC snapshots. A unique track name selects one arrangement row in
an authored document. Bounce and level inspection resolve playback sources
through the lowering contribution map. Bounce sums every active part on
the row. Level inspection still needs a single source. The temporary score
that isolates placements is never written back to the document.

## Key types

| Type | Role |
|---|---|
| `Commands` | The clap enum: one variant per subcommand. |
| [`Catalog`](../api/oc_cli/plugin_index/struct.Catalog.html), `Entry`, `Manifest`, `SignatureInfo` | The signed plugin index format. |
| `BuildOptions`, `InstallKind` | How an index is built and how an entry is installed. |
| `PlayOptions` | The playback command's resolved settings. |

## Depends on

Every runtime crate: `oc-dsl`, `oc-engine`, `oc-synth`, `oc-host`, `oc-dsp`,
`oc-data`, `oc-diag` and `oc-build-parity`.

## Rules

- The CLI is a wrapper. If a subcommand needs behaviour the engine does not
  have, add it to the engine (or the crate that owns it) and call it from here.
- Exit codes are part of the contract: `0` success, non-zero with a reason on
  stderr for every failure. Tests assert on both.
- A flag that changes rendered output must say so in `--help` and be covered by
  the render tests; `--no-loudness-normalisation` and `--resample` are the
  examples the render gate depends on.
- Do not print absolute workspace paths in normal output. The commands are used
  from scripts.
- Keep `--json` output stable; the agent surface and the tests both parse it.

## API

[`api/oc_cli/`](../api/oc_cli/index.html).
