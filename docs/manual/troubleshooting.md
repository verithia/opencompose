# Troubleshooting

These are the failures users report most often. Each section starts with what
you see and then gives the fix.

## A plugin vanished and the project says "plugin not found"

The scanner caches its results in `~/.opencompose/plugin-scan-receipts.json`.
Two things can go wrong with that cache.

1. The receipts are stale or overwritten. Sessions that run at the same time
   overwrite each other's file. A receipts file written on a host that could
   not run the scan helper can hold a `failed` receipt for every plugin. Delete
   the file:

   ```sh
   rm ~/.opencompose/plugin-scan-receipts.json
   ```

   Then press **Rescan** in the **Plugins** sidebar tab. If you run
   sessions in parallel, give each one its own file with
   `OCP_PLUGIN_SCAN_RECEIPTS=/tmp/receipts-<task>.json`.

2. A timeout quarantined the bundle. A scan that runs out of time records
   `timed_out`, which hides the plugin for 24 hours. A plugin that stalls is
   not launched a second time, because it may be waiting on a dialog. `crashed`
   and `failed` receipts hide the plugin until you rescan it or its file
   changes. To rescan a quarantined plugin by hand:

   ```sh
   OCP_PLUGIN_RESCAN_QUARANTINED=1 ocp resolve-plugin "<plugin id or name>"
   ```

   If the bundle still fails to scan, reinstall it, or check that the host
   binary and the plugin are built for the same architecture.

## A plugin loads but renders silence

Some plugins load their sample content on a background thread and give no
signal when the load is complete. A note that starts before the load finishes
stays silent for its whole length.

- Give the plugin a wall-clock warm-up:
  `ocp render song.ocp -o out.wav --pre-roll 8`.
- `--reruns N --require-identical` proves that the render is reproducible. It
  does not prove that it is correct: two runs can both start too early and
  still be byte-identical. Check that the expected sample layer is audible.
- AudioUnit instruments and Intel VST2 instruments running under Rosetta
  receive an initial warm-up block without MIDI so they begin loading their
  saved state, and are reset before playback starts.
- For other formats, `--pre-roll` only waits for the given time. It renders no
  silence, so it does not advance the phase of free-running oscillators.

## Render fails on an effect parameter

```text
invalid typed effect parameter: high_gain=+2dB@8kHz (high_gain expects a gain in dB, such as high_gain=0dB)
unsupported effect parameter: high_shelf
```

Run `ocp check --json song.ocp` for syntax and reference errors, then
`ocp validate --json song.ocp` for playback preparation. If only the latter
fails, look for `project.preflight`. Check the device name, units and media.
Plugin loading and the actual sample rate can still affect a render.

Look up parameter names with `ocp devices list --json` or in
[Built-in devices](devices.md). Give units explicitly, as in `mix=18%`.
A combined gain and frequency can fail before it reaches the engine. For
a 2 dB high-shelf cut at 10 kHz, use `dynamic_eq` with `band4_enabled=true`,
`band4_type=high_shelf`, `band4_freq=10kHz`, `band4_gain=-2dB` and
`band4_q=0.707`. See [Effect compatibility](../dsl-compat.md) for legacy
effect shorthand rules.

## Audio clips: missing, wrong length or over budget

- `audio clip 'intro': file not found: /project/media/intro.flac` means the
  `sample:` path did not resolve. The path is relative to the `.ocp` file, and
  the DSL refuses absolute paths. `ocp validate` decodes every referenced clip,
  so run it before you render.
- A clip shorter than its media plays the start of the media up to the clip
  end. A clip longer than its media is silent after the media ends. A
  `stretch:` value outside `0.25`–`4.0` is refused.
- When you split or trim an audio clip with `tempo_follow: true`,
  OpenCompose preserves its current timing by turning tempo follow off and
  saving the active playback ratio as `stretch:`.
- Stretched media that does not fit the in-memory derived-media budget
  (256 MiB by default, set with `OCP_DERIVED_CACHE_MEMORY_BYTES`) spills to
  the derived-media cache on disk. The load fails when the disk cache cannot
  hold it either:

  ```text
  audio clips need 2600.0 MiB of spooled media, above the available disk
  capacity for the 256.0 MiB derived-media budget
  ```

  Shorten the clips, or raise the disk cap with `OCP_DERIVED_CACHE_BYTES`
  (2 GiB by default).
- If a sample is silent, check for a muted placement or track, and verify the
  sample path relative to the project folder.

## Mixer and routing

- `Bus routing cycle`: the `routes:` entries must form a directed acyclic
  graph. Remove the route that closes the loop.
- The validator and the GUI refuse a send above +12 dB. A send above unity
  drives the bus harder; to change the level, use the bus return fader.
- Soloing a bus keeps its upstream inputs and route to master audible while
  muting tracks that do not route into that bus. If an expected track goes
  silent under a solo, check its output and send routes.

## Plugin format quirks

- **AudioUnit (macOS):** OpenCompose hosts instruments (`aumu`), effects
  (`aufx`), and music effects (`aumf`) with one stereo output; generator,
  mixer, panner, output, and format-converter units are not hosted. AUv2 does
  not support per-note MPE expression (channel pitch bend and pressure still
  work). See [AudioUnit hosting](../au-hosting.md).
- **VST3:** Some VST3 plugins do not consume raw MIDI CC directly; automate
  the plugin's exposed parameters instead. MIDI 2.0 is not passed through, and
  tempo/meter changes arrive at block boundaries. Plugins that store extra
  non-standard state streams may not round-trip every setting.
- **Multi-output instruments:** Both offline rendering and streaming capture
  auxiliary outputs; if a loaded instrument cannot provide a requested output
  pair, only the main pair plays with a warning.
- **Native plugin editors:** Qualified on macOS; automation updates plugin
  parameters once per audio block during playback.

## The window is blank (source builds)

A development build loads its UI from Vite. Start the app with
`npm run tauri dev` from `crates/oc-gui/frontend` so Tauri starts Vite and
prints startup errors in the terminal. Before a standalone Cargo release build,
run `npm run build` in the same directory so the frontend assets are embedded.

## The VS Code extension cannot find the language server

The extension starts `ocp-lsp`. Build it with `cargo build` (or
`cargo build --release`). Then either put `ocp-lsp` on your `PATH`, or set
`opencompose.lsp.path` in the extension settings to the absolute path of the
binary. With the setting empty, the extension first tries the development path
relative to the extension directory. An explicit path is the reliable choice.

## Export a diagnostic bundle

Press **Mod+Shift+D**, or click **Export diagnostics…** on the
**Help & About** page of Preferences. Choose where to save
`opencompose-diagnostics-<stamp>.tar.gz`. The app writes the archive and shows
it in its folder. Attach the file to your report.

The archive is a gzipped tar with these entries:

| Entry | Contents |
|---|---|
| `manifest.json` | Generation time, app version, build profile, and the `included` or `missing` status of every entry with a reason |
| `logs/recent.log` | The in-app log |
| `project/project.ocp` | The current project source, if available |
| `environment.json` | OS, architecture, OS version, app version, build profile, project path, log path |
| `plugins/scan-summary.json` | Plugin scan summary |
| `errors/last-error.txt` | The last error, if any |

A section that could not be collected appears in the manifest as `missing`,
with the reason.
