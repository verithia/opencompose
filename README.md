# OpenCompose

English · [简体中文](README.zh-CN.md)

OpenCompose is a desktop DAW, a text format for music projects, and an audio
engine. Use the desktop timeline and agent tools to arrange music. Use the
command line to check and render the clip projects in this repository.

Source and issue tracker are on [GitHub](https://github.com/verithia/opencompose).

- **Arrange and edit** with the timeline, piano roll, pattern clips, automation,
  audio waveforms, and clip fade handles.
- **Design sounds** with OpenSynth, the sampler, drum kits, and SoundFonts. Host
  CLAP, VST3, VST2, AudioUnit, and LV2 plugins where supported.
- **Mix and render** with track and bus meters, sends, built-in effects,
  sidechain routing, and offline mix and stem export.
- **Work with an assistant** through the built-in AI panel or the local MCP
  surface. The panel can propose project edits for review.

## Quick start

Install Rust 1.95.0, Node.js LTS with npm, and your platform's Tauri build
dependencies. See [Getting started](docs/manual/getting-started.md) for details.

Run the desktop app from source:

```sh
cd crates/oc-gui/frontend
npm ci
npm run tauri dev -- --release
```

In the workspace chooser, select **Open project file** to open a clip example
or **New project** to start an empty clip project. For a score with built-in
instruments, choose **Create starter sketch (score)**, enter a new file name
and press **Space** to play. Use **Open score project** to reopen it.

From the repository root, build the CLI and render the
[OpenSynth showcase](examples/opensynth_showcase.ocp).

```sh
cargo build --release -p oc-cli
./target/release/ocp validate examples/opensynth_showcase.ocp
./target/release/ocp render examples/opensynth_showcase.ocp -o showcase.wav
```

On Windows, run `target\release\ocp.exe`. For a standalone CLI render that
uses a SoundFont, pass the bank with `--soundfont <path>`.

## Run a session from the terminal

Use the AI panel for OpenCompose's own agent loop. If your script or external
agent chooses the tools, use `ocp session`. Tool calls work without a model
API key. From the repository root, build both binaries and add them to
your shell's search path. The examples use Bash and jq.

```sh
(cd crates/oc-gui/frontend && npm ci && npm run build)
cargo build --release -p oc-cli -p oc-gui
export PATH="$PWD/target/release:$PATH"
```

### Start without a window

This example copies the showcase into a temporary workspace, starts a
read-only host, reads the project summary and shuts down the host. The
workspace and profile remain in the temporary directory.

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

Quit any existing instance. From the repository root, start the desktop with attachment enabled.

```sh
(cd crates/oc-gui/frontend && OPENCOMPOSE_SESSION_ATTACH=1 npm run tauri dev -- --release)
```

Open a saved project and select or
create a conversation in the AI panel. In another terminal with the same
profile and CLI on `PATH`, run the following.

```bash
ready=$(ocp session discover)
echo "$ready" | jq '{mode, workspace, project, session, host}'
```

Check that the mode is `desktop` and the workspace, project, conversation
and host match your selection. Then list available tools and disconnect.
The desktop stays open and controls saving.

```bash
session() {
  ocp session --host "$(jq -r .host <<<"$ready")" --session "$(jq -r .session <<<"$ready")" \
    --workspace "$(jq -r .workspace <<<"$ready")" --project "$(jq -r .project <<<"$ready")" "$@"
}
session attach
session tools | jq '.tools[] | select(.available) | .name'
session detach
```

See [Terminal sessions](docs/terminal-sessions.md) for edits and audio
artifacts. For direct integrations, see the [local HTTP and MCP server](docs/agent-surface.md).
To run OpenCompose's agent without a window, start
`OPENCOMPOSE_HEADLESS=1 oc-gui` and follow the
[headless host guide](docs/agent-loop.md#headless-agent-host) for `POST /ai/turn`.

## Documentation

- [User manual](docs/manual/README.md) for desktop workflows, shortcuts, and CLI commands.
- [The OCP format](docs/manual/dsl.md) for project syntax and examples.
- [Plugins](docs/manual/plugins.md) for host compatibility and the plugin catalog.
- [AI and plugins](docs/ai-and-plugins.md) for provider setup and instrument presets.
- [Component reference](docs/components/index.md) for the Rust workspace.
- [Contributing](docs/contributing.md) and [Release packaging](docs/release.md) for development and distribution.

## License

OpenCompose is licensed under the
[GNU Affero General Public License v3.0 or later](LICENSE) (AGPL-3.0-or-later).
If you distribute a modified version, or let others use it over a network, you
must publish its complete source code under the same license.

The language components are licensed under either [Apache 2.0](LICENSE-APACHE)
or [MIT](LICENSE-MIT), at your option, so editors and other tools can read and
write `.ocp` projects without adopting the AGPL:

- `crates/oc-dsl` — the `.ocp` grammar, parser, formatter and serializer
- `crates/oc-device-schema` — the device and synth parameter schema the parser validates against
- `crates/oc-lsp` — the language server
- `crates/oc-test-support` — test instrumentation the language crates use
- `editors/vscode-ocp` — the VS Code extension

Each crate's `Cargo.toml` states its license. Third-party dependencies and
bundled assets keep their own licenses; their notices are collected in
[`THIRD_PARTY_LICENSES.txt`](crates/oc-gui/frontend/src-tauri/resources/THIRD_PARTY_LICENSES.txt),
which the app shows on the **Help & About** page.

**Your music is yours.** Projects, audio, MIDI and other works you create with
OpenCompose belong to you. The license covers the software, not what you make
with it, and places no restriction on commercial use of your work.

"OpenCompose" and the OpenCompose logo identify this project. The software
licenses do not grant permission to use them; a modified version must use a
different name.
