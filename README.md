# OpenCompose

English · [简体中文](README.zh-CN.md)

OpenCompose is a desktop DAW, a text format (`.ocp`) for music projects, and an
audio engine. Arrange music visually in the desktop timeline, edit `.ocp` source
directly, or collaborate with an AI assistant on the same project.

[Source](https://github.com/verithia/opencompose) · [Issues](https://github.com/verithia/opencompose/issues) · [User manual](docs/manual/README.md)

- **Arrange and edit** with reusable multi-instrument clips, track placements,
  split/duplicate gestures, tempo and meter maps, markers, a piano roll with a
  velocity lane and note transforms, automation, and sample clip routing.
- **Design sounds** with OpenSynth (including custom LFO contours and full voice
  modulation), the SFZ/WAV sampler, drum kits, and SoundFonts. Host CLAP, VST3,
  VST2, LV2, and (on macOS) AudioUnit plugins.
- **Mix and render** with track and bus meters, sends, 34 built-in devices,
  sidechain routing, delay compensation, and offline mix or stem export.
- **Work with an assistant** through the built-in AI panel, headless agent host,
  or external agent sessions (`ocp session` and local HTTP/MCP). External tool
  calls stream live into an open desktop session as individual expanded entries.

## Quick start

Install Rust 1.95.0, Node.js LTS with npm, and your platform's Tauri build
dependencies. See [Getting started](docs/manual/getting-started.md) for details.

### Run the desktop app

```sh
cd crates/oc-gui/frontend
npm ci
npm run tauri dev -- --release
```

In the workspace chooser:

- Select **Open project file…** to open an existing project such as
  [examples/opensynth_showcase.ocp](examples/opensynth_showcase.ocp), then press
  **Space** to play.
- Select **New project** to create an empty project, or **Create starter
  sketch** for a four-bar, three-track built-in synth sketch with no downloads.

### Validate, format, and render from the CLI

From the repository root, build `ocp` and render the
[OpenSynth showcase](examples/opensynth_showcase.ocp):

```sh
cargo build --release -p oc-cli
./target/release/ocp validate examples/opensynth_showcase.ocp
./target/release/ocp fmt examples/opensynth_showcase.ocp
./target/release/ocp render examples/opensynth_showcase.ocp -o showcase.wav
```

`ocp fmt` formats `.ocp` projects canonically while preserving `//` comments.
On Windows, run `target\release\ocp.exe`. For a standalone CLI render that uses
a SoundFont, pass the bank with `--soundfont <path>`.

## Run a session from the terminal

Use the AI panel for OpenCompose's own agent loop. If your script or external
agent chooses the tools, use `ocp session`. Tool calls work without a model API
key. From the repository root, build both binaries and add them to your shell's
search path. The examples use Bash and `jq`.

```sh
(cd crates/oc-gui/frontend && npm ci && npm run build)
cargo build --release -p oc-cli -p oc-gui
export PATH="$PWD/target/release:$PATH"
```

### Start without a window

This example copies the showcase into a temporary workspace, starts a read-only
host, reads the project summary, and shuts down the host. The workspace and
profile remain in the temporary directory.

```bash
(
  set -e
  work=$(mktemp -d)
  export OPENCOMPOSE_CONFIG_DIR="$work/profile" OPENCOMPOSE_AGENT_PORT=0
  cp examples/opensynth_showcase.ocp "$work/song.ocp"
  ready=$(ocp session start --workspace "$work" --project "$work/song.ocp" --title Sketch)
  session() {
    ocp session --host "$(jq -r .host <<<"$ready")" --session "$(jq -r .session <<<"$ready")" \
      --workspace "$work" --project "$work/song.ocp" "$@"
  }
  trap 'session shutdown' EXIT
  session status
  echo '{"view":"summary"}' | session call project_get --id inspect
)
```

For ongoing work, use a saved project inside your workspace. Add
`--allow-edits` to `start` to request write access. To resume, use
`--session ID` in place of `--title Sketch` with the same profile and project.

### Connect to the desktop

Quit any existing instance. From the repository root, start the desktop with
attachment enabled:

```sh
(cd crates/oc-gui/frontend && OPENCOMPOSE_SESSION_ATTACH=1 npm run tauri dev -- --release)
```

Open a saved project and select or create a conversation in the AI panel (no
model provider is required). In another terminal with the same profile and CLI
on `PATH`, discover the active session:

```bash
ready=$(ocp session discover)
echo "$ready" | jq '{mode, workspace, project, session, host}'
```

Check that `mode` is `desktop` and that `workspace`, `project`, `session`, and
`host` match your selection. Attach to inspect or edit the live document
(including unsaved changes). Tool calls appear live in the AI panel as
individual expanded entries; `detach` disconnects while the desktop stays open
and controls saving.

```bash
session() {
  ocp session --host "$(jq -r .host <<<"$ready")" --session "$(jq -r .session <<<"$ready")" \
    --workspace "$(jq -r .workspace <<<"$ready")" --project "$(jq -r .project <<<"$ready")" "$@"
}
session attach
session tools | jq '.tools[] | select(.available) | .name'
session detach
```

See [Terminal sessions](docs/terminal-sessions.md) for edits, undo, and audio
artifacts. For direct integrations, see the
[local HTTP and MCP server](docs/agent-surface.md). To run OpenCompose's own
agent without a window, start `OPENCOMPOSE_HEADLESS=1 oc-gui` and follow the
[headless host guide](docs/agent-loop.md#headless-agent-host) for
`POST /ai/turn`.

## Language server and editor support

The `.ocp` language crates (`oc-device-schema`, `oc-dsl`, `oc-lsp`) and the VS
Code extension (`editors/vscode-ocp`) ship alongside the DAW on the same
`0.1.0` version:

```sh
cargo build --release -p oc-lsp --bin ocp-lsp
(cd editors/vscode-ocp && npm ci && npm test)
```

See [editors/vscode-ocp/README.md](editors/vscode-ocp/README.md) for VSIX
packaging and editor configuration.

## Documentation

- [User manual](docs/manual/README.md) · [The window](docs/manual/gui.md) · [Command line](docs/manual/cli.md)
- [The .ocp format](docs/manual/dsl.md) · [OpenSynth](docs/manual/synth.md) · [Plugins](docs/manual/plugins.md)
- [Agent surface](docs/agent-surface.md) · [Terminal sessions](docs/terminal-sessions.md) · [AI and plugins](docs/ai-and-plugins.md)
- [Component reference](docs/components/index.md) · [Contributing](docs/contributing.md) · [Release packaging](docs/release.md)

## License

OpenCompose is licensed under the
[GNU Affero General Public License v3.0 or later](LICENSE) (AGPL-3.0-or-later).
If you distribute a modified version, or let others use it over a network, you
must publish its complete source code under the same license.

The language components are licensed under either [Apache 2.0](LICENSE-APACHE)
or [MIT](LICENSE-MIT), at your option, so editors and other tools can read and
write `.ocp` projects without adopting the AGPL:

- `crates/oc-dsl` — the `.ocp` grammar, parser, formatter, and serializer
- `crates/oc-device-schema` — the device and synth parameter schema the parser validates against
- `crates/oc-lsp` — the language server (`ocp-lsp`)
- `crates/oc-test-support` — test instrumentation the language crates use
- `editors/vscode-ocp` — the VS Code extension

Each crate's `Cargo.toml` states its license. Third-party dependencies and
bundled assets keep their own licenses; their notices are collected in
[`THIRD_PARTY_LICENSES.txt`](crates/oc-gui/frontend/src-tauri/resources/THIRD_PARTY_LICENSES.txt),
which the app shows on the **Help & About** page.

**Your music is yours.** Projects, audio, MIDI, and other works you create with
OpenCompose belong to you. The license covers the software, not what you make
with it, and places no restriction on commercial use of your work.

"OpenCompose" and the OpenCompose logo identify this project. The software
licenses do not grant permission to use them; a modified version must use a
different name.
