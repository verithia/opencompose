# Getting started

Build OpenCompose from source, create a starter sketch in the desktop app,
and render a project with the CLI. You do not need a signed installer.

## What you need

- Rust 1.95.0 (edition 2024). This is the supported build baseline.
- Node.js LTS with npm.
- The Tauri build dependencies for your platform. On macOS, install the Xcode
  Command Line Tools.
- Optionally, a SoundFont bank. The desktop bundle includes the MIT-licensed
  `FluidR3Mono_GM.sf3`, so GM presets play without a download. To render with
  an external bank from the CLI, pass `--soundfont <path>`. Projects that use
  only OpenSynth and plugins need no bank.

SoundFont presets require no external system library; the engine reads and
plays them directly.

## Build and run the GUI

From the repository root, install the frontend dependencies and run the Tauri
development command. Tauri starts Vite and waits for it before it opens the
app.

```sh
cd crates/oc-gui/frontend
npm ci
npm run tauri dev -- --release
```

With a project open, choose **File → Switch workspace…** to return to the folder
and project lists from startup. Closing the chooser leaves your project open.
**File → Create starter sketch** also works from the editor.

In the workspace chooser, click **Create starter sketch** and choose a new
file name. The sketch uses built-in instruments. Press **Space** to play.
The chooser refuses to overwrite an existing file.

Choose **Open project file…** to reopen the sketch or open any of the
repository's `.ocp` examples. To check and render them, build the CLI from the
repository root in a separate terminal.

```sh
# CLI
cargo build --release -p oc-cli
./target/release/ocp --help
```

The binary is `ocp`. A plain `cargo build --release` also builds the language
server `ocp-lsp`, which the VS Code extension uses.

## The command-line example

Start with `examples/opensynth_showcase.ocp`. It is about a hundred lines long
and uses three OpenSynth patches, with no SoundFont and no plugins.

```sh
./target/release/ocp validate examples/opensynth_showcase.ocp
./target/release/ocp render examples/opensynth_showcase.ocp \
    --output /tmp/showcase.wav --sample-rate 48000
```

You can also render `examples/dynamic_eq.ocp`, which plays a four-bar test
tone through a six-band dynamic master EQ so you can hear dynamic bands
alongside fixed EQ boosts and cuts:

```sh
./target/release/ocp render examples/dynamic_eq.ocp \
    --output /tmp/dynamic_eq.wav --sample-rate 48000
```

## Other useful commands

```sh
ocp check song.ocp                       # check the document
ocp validate song.ocp                    # check playback, media and effects
ocp fmt song.ocp > formatted.ocp         # format while keeping // comments
ocp export examples/dynamic_eq.ocp --format midi -o tone.mid
ocp midi2ocp input.mid -o song.ocp
```

`ocp fmt` prints canonical text while preserving `//` comments, normalizing
whitespace and declaration order. Compare the files before using `-w` to replace
the original. `ocp parse --json` and `ocp export --format json` both print the
authored project. See [Command line](cli.md) for details.

## Five things to try first

1. Run `ocp parse examples/opensynth_showcase.ocp` to see the tracks and
   placement counts. Run `validate` as shown above to check playback support;
   success prints the input path.
2. Render the project. The `ocp render` command above renders the full
   mix—including master effects—to a 48 kHz WAV file.
3. Copy the example. In a text editor, find the instrument that uses `glass_pad`.
   Look up the source and destination of its first modulation slot.
4. Reduce `mod.1.amount` in the copy. Run `ocp check` and render the copy to a
   separate file to compare modulation depth.
5. Export stems. `ocp render examples/opensynth_showcase.ocp -o /tmp/mix.wav
   --stems /tmp/stems` writes channel and bus signals before master processing,
   plus a `stems.json` manifest. For this example, expect three instrument
   stems and two additional buses for insert processing. Check stderr for any
   render or latency warnings before combining files.

Next, read [The .ocp file](dsl.md). If you prefer to start in the app, read
[The window](gui.md).
