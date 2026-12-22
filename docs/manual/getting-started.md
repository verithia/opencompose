# Getting started

Build OpenCompose from source, create a starter sketch in the desktop app
and render a clip project with the CLI. You do not need a signed installer.

## What you need

- Rust 1.95.0 (edition 2024). This is the supported build baseline.
- Node.js LTS with npm. The GUI frontend uses SolidJS and Vite.
- The Tauri build dependencies for your platform. On macOS, install the Xcode
  Command Line Tools.
- Optionally, a SoundFont bank. The GUI bundle carries the MIT-licensed
  `FluidR3Mono_GM.sf3`, so GM presets play without a download. To render with
  an external bank from the CLI, pass `--soundfont <path>`. Projects that use
  only the native synth and plugins need no bank.

Rust 1.95.0 is the locally tested baseline, and CI checks this compiler on
macOS, Linux and Windows. Whether an older compiler can build the project is
not tested.

The native CI jobs also compile the GUI and CLI without MP3 export, the engine
once with plugin hosting and once with MP3 export, and the local
sample-provider runner. These jobs only compile the code. They do not show that
every platform, architecture or combination of optional features works at run
time.

SoundFont presets need no system library. The engine has its own reader and
player for them.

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
**File → Create starter sketch (score)** also works from the editor.

In the workspace chooser, click **Create starter sketch (score)** and choose a new
file name. The sketch uses built-in instruments. Press **Space** to play.
The chooser refuses to overwrite an existing file.

Choose **Open score project** to reopen the sketch. The standard **Open project
file** action opens clip projects, including the repository's `.ocp` examples.
To check and render them, build the CLI from the repository root in a
separate terminal.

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

In `examples/dynamic_eq.ocp` the test tone starts once per bar for four
bars. Compare the dynamic bands with the fixed gains on the master EQ.

```sh
./target/release/ocp render examples/dynamic_eq.ocp \
    --output /tmp/dynamic_eq.wav --sample-rate 48000
```

## The other commands

```sh
ocp check song.ocp                       # check the document
ocp validate song.ocp                    # check playback, media and effects
ocp fmt song.ocp > formatted.ocp          # keep the source and its comments
ocp export examples/dynamic_eq.ocp --format midi -o tone.mid
ocp midi2ocp input.mid -o song.ocp
```

`ocp fmt` prints canonical text while preserving `//` comments, normalizing
whitespace and declaration order. Compare the files before using `-w` to replace
the original. `ocp parse --json` and `ocp export --format json` both print the
authored project. See [Command line](cli.md) for details.

## Build the documentation site

```sh
scripts/docs.sh build    # the book into book/, the API reference into book/api/
scripts/docs.sh serve    # the book on http://127.0.0.1:3000
```

## Five things to try first

1. Run `ocp parse examples/opensynth_showcase.ocp` to see the tracks and
   placement counts. Run `validate` as shown above to check playback support.
   Success prints the input path.
2. Render the project. The `ocp render` command above writes the mix, including
   master processing, to a 48 kHz WAV offline.
3. Copy the example. In a text editor, find the instrument that uses `glass_pad`.
   Look up the source and destination of its first modulation slot.
4. Reduce `mod.1.amount` in the copy. Run `ocp check` and render the copy to a
   separate file to compare modulation depth.
5. Export stems. `ocp render examples/opensynth_showcase.ocp -o /tmp/mix.wav
   --stems /tmp/stems` writes channel and bus signals before master processing,
   plus a `stems.json` manifest. For this example, expect three instrument
   stems and two additional buses for insert processing. Check stderr for
   latency compensation warnings before combining files.

Next, read [The .ocp file](dsl.md). If you prefer to start in the app, read
[The window](gui.md).
