# Command line

`ocp` is the command-line tool for OpenCompose. It parses, checks, formats,
exports, renders and converts `.ocp` projects. It also inspects the plugin and
device registries that the engine uses.

```sh
cargo build --release -p oc-cli
./target/release/ocp --help
```

Every subcommand exits with a non-zero status on failure and prints the reason
on stderr. Two global flags work with any subcommand: `--debug` writes a
diagnostics log with debug detail, and `--perf` adds render and stage timings to
that log. `ocp` prints the log path on stderr.

## Subcommands

| Command | Purpose |
|---|---|
| `parse` | Read and check the project, then print a summary or its full JSON. |
| `check` | Check syntax, references, units and semantics without requiring media. |
| `validate` | Also check playback support, media and effect parameters. |
| `fmt` | Print or write the canonical formatting. |
| `export` | Export the project as JSON or a Standard MIDI File. |
| `render` | Offline mixdown to an audio file, optionally with stems. |
| `bounce` | Render one track's post-FX signal over a beat range. |
| `clip align` | Align take clips to a reference take and write offset and stretch. |
| `vocal analyze`, `vocal apply` | Analyze one audio clip's pitch, or bake its stored note decisions. |
| `level` | Preview leveler gain changes without changing the project. |
| `randomize` | Write seeded variations of a project's OpenSynth patch. |
| `play` | Stream a project through the audio device, with optional live MIDI. |
| `midi` | MIDI import, export, port listing, and monitoring. |
| `midi2ocp` | Convert a Standard MIDI File to `.ocp` (compact batch converter). |
| `batch-midi2ocp` | Convert a directory of SMFs to `.ocp`. |
| `batch-data` | Convert a directory of SMFs to (`.ocp`, WAV) dataset pairs. |
| `generate-midi` | Generate synthetic MIDI files. |
| `devices list` | List built-in devices and their parameter schemas. |
| `validate-builtin-effects` | Build the mixer graph without rendering audio. |
| `scan` | Scan installed plugin bundles; `--rescan` retries quarantined ones and `--bundle PATH` retries one bundle. |
| `resolve-plugin` | Resolve a plugin id, name or path with the renderer's registry. |
| `plugin-params` | Dump a VST3 or VST2 plugin's parameter inventory. |
| `plugin-preset import` | Import a `.ffp` preset into a VST3 plugin instance. |
| `plugin install` | Resolve, download, verify and install one catalog entry. |
| `plugin migrate-vst2` | Convert an opaque VST2 FXB bank to a VST3 preset. |
| `plugin conformance` | Run the VST3 conformance battery over every installed bundle. |
| `compile-project` | Compile a complete project JSON to canonical OCP. |
| `plugin-index` | Build, verify or key-sign the remote plugin index. |
| `sample` | Search a sample catalog and pull one sample. |
| `session` | Discover, start, attach to, and call tools on a desktop or standalone agent host ([Terminal sessions](../terminal-sessions.md)). |

## Describe a terminal tool call

Use `ocp session call NAME --id ID --description "Inspect the chorus"`
with your session's host, workspace, project, and conversation flags. Pass
the tool arguments on standard input or through `--file`.

For `ocp session batch --id ID`, add an optional `description` beside `tool`
and `args` on each entry. Keep the title to one line of plain text with at
most 160 Unicode characters, and omit paths, source and credentials. The
conversation can save the title with the call. The same request ID requires
the same descriptions on a retry. [Terminal session workflow](../terminal-sessions.md#edit-undo-and-retrieve-an-audition)

## Inspect and check

```sh
ocp parse examples/opensynth_showcase.ocp
ocp parse --json examples/demo_ballad.ocp > /tmp/ballad.json
ocp check examples/demo_full_featured.ocp
ocp check --json examples/demo_ballad.ocp
ocp validate examples/opensynth_showcase.ocp
ocp fmt examples/demo_ballad.ocp
ocp fmt -w song.ocp
```

`parse` reports the project name, counts of tracks, clips, buses, and sections,
and the number of placements on each track. `--json` prints the project data.
Use `check` while editing, even when samples or plugins are unavailable.

`validate` also prepares playback, checks media references (including missing
`sample=` assets referenced by active SFZ presets), decodes sample
clips and checks effect parameters. For example, a controller event can be
valid to save while playback still refuses it. Keep the source, remove the
unsupported event from a copy and run the check again. A successful preflight
does not guarantee that an external plugin will load.

On success `check` and `validate` print `Valid:` and the input path. With
`--json` both return `valid` and `diagnostics`. Filter by `code` and `severity`.
When present, `start` and `end` mark a half-open range of UTF-8 bytes.
`project.preflight` means the document passed and playback preparation failed.

For SFZ mappings, `sampler.unmapped_note` is a warning and
`sampler.partial_sequence` is informational. Both leave `valid: true` when
the rest of preflight succeeds. The diagnostic names the affected clip part,
placement, effective MIDI note and velocity. `sampler_coverage` reports totals.
To list individual occurrences, run
`ocp validate --json --sampler-offset 0 song.ocp`. For the next page, add the
number of returned `occurrences` to `sampler_coverage.page.offset` and stop
when you reach `sampler_coverage.page.total`.

`fmt` writes canonical text to stdout while preserving `//` comments and
normalizing whitespace and declaration order. With `-w` it rewrites the file.

## Export

```sh
ocp export examples/demo_ballad.ocp --format json -o /tmp/ballad.json
ocp export examples/dynamic_eq.ocp --format midi -o /tmp/tone.mid
```

`--format` accepts `json` and `midi`.

- JSON contains the same project data as `parse --json`, including clip
  definitions and placements. Without `-o` it goes to stdout.
- MIDI requires `--output`. The same writer as `ocp midi export` writes the
  whole project in format 1 at 480 PPQ. This example exports four notes.
  The tone generator and master EQ stay in the project. Export refuses
  per-note bends, expression and articulations that it cannot preserve.
  Simplify a copy or render audio to keep the performance.

MusicXML export is not supported (`--format musicxml` exits with an argument
error).

`compile-project` goes the other way. It reads a complete, canonical project
JSON (a file path, or `-` for stdin), validates it, and prints OCP. It fails
unless the serializer reproduces exactly the same project state when the OCP is
parsed again.

```sh
ocp parse --json song.ocp > song.json
ocp compile-project song.json > song2.ocp
```

## Render

Render an `.ocp` project to WAV, FLAC, or MP3 (relative media paths resolve
from the project file's directory). `render` and `bounce` also accept binary
OCPC project snapshots.

Supply the path to your own bank when using `--soundfont`. The examples use `soundfonts/bank.sf2`.

```sh
ocp render examples/opensynth_showcase.ocp -o /tmp/showcase.wav --sample-rate 48000
ocp render song.ocp -o /tmp/song.wav --soundfont soundfonts/bank.sf2
ocp render song.ocp -o /tmp/mix.wav --stems /tmp/stems
ocp render song.ocp -o /tmp/song.wav --reruns 3 --require-identical
```

| Option | Meaning |
|---|---|
| `-o, --output PATH` | Output file. Defaults to `output.` plus the container's extension, for example `output.wav`. |
| `--format CONTAINER` | Container to write; defaults to the project's export setting, then WAV. |
| `--sample-rate HZ` | Sample rate, 8000 to 192000. Defaults to the project's export rate, then 44100. |
| `--soundfont PATH` | Fallback SoundFont for tracks with no project-owned instrument; also read from `OCP_SOUNDFONT`. |
| `--per-track-mix` | Render tracks independently through the full mix graph. |
| `--output-gain-db DB` | Fixed non-positive output headroom for per-track rendering. |
| `--minimum-duration-seconds S` | Minimum export length (0 to 600 s); events are never trimmed. |
| `--reruns N` | Render in N isolated plugin instances and compare the outputs. |
| `--require-identical` | Fail unless every rerun is byte-identical. |
| `--tail-seconds S` | Keep at most S seconds of combined release and effects after the arrangement. Omit for the full tail. Zero cuts at the end of the arrangement. |
| `--pre-roll S` | Silent wall-clock warm-up per plugin instance (0 to 600 s, default 4). |
| `--stems DIR` | Write pre-master files for playback channels and buses, plus `stems.json`. |
| `--stem-bus NAME` | With `--stems`, keep only the named bus stems; repeat it for several buses. The whole graph still runs. |
| `--no-track-stems` | With `--stems`, leave out the track stems. |
| `--stem-pre-master` | With `--stems`, also write the signal before the master effects and fader. |
| `--no-stem-analysis` | With `--stems`, skip the peak, RMS and LUFS analysis in `stems.json`; those fields are `null`. The audio and the project's loudness normalization do not change. |
| `--no-loudness-normalisation` | Ignore `loudness:` on the master. |
| `--sample-format`, `--bit-depth` | WAV or FLAC sample depth. |
| `--flac-level`, `--mp3-bitrate`, `--mp3-vbr` | FLAC compression and MP3 rate settings. |
| `--dither`, `--no-dither` | Turn WAV dither on, or off even when the project enables it. |
| `--resample-quality STEP` | Resampling quality step, 0 (fastest) to 7 (best). |
| `--report` | Print peak, true peak, RMS, crest and integrated loudness of the rendered file. |
| `--allow-partial` | Allow exporting when an active SFZ sampler references missing sample files, printing a partial-export notice. |

One arrangement track can feed several playback channels, so `render` reports
arrangement rows and render streams separately. Placements of the same
clip instrument share a channel stem, after their independent audio and tails
have been processed. Instrument inserts can also generate extra bus stems. Use `mix_sum_member` in `stems.json` to choose
which files to sum and avoid doubling a source and its processed signal.
Review latency compensation warnings on stderr even when export succeeds.

`--stems` performs a single export pass. You cannot combine it with
`--reruns`, `--require-identical`, `--per-track-mix` or `--output-gain-db`.

`--report` decodes the written WAV, FLAC, or MP3. The mix reading shows the
level before quantization, so lossy encoding or clipping can change the
measured file level. With `--stems` it reports the mix; with `--reruns` it
reports the run that was kept.

To write a few diagnostic stems without track stems or metering:

```sh
ocp render song.ocp -o mix.wav --stems taps \
  --stem-bus drums --stem-bus music --no-track-stems \
  --stem-pre-master --no-stem-analysis
```

The named buses must exist before any built-in device loads. The full routing,
sidechains and master processing still run. The selected stems may not add up
to the full mix, and `pre_master` already contains everything, so never add it
to other stems.

A stem export encodes and checks every file, including the mix, in temporary
storage before it replaces the published files. If a stem is refused, the
previous files stay as they were. If replacing a file fails, the replacements
are undone; other files in the folder are left alone.

Containers, bit depths, dither and the MP3 rate and bitrate tables are in
[Export format](../export-format.md). The flags override the project's export
settings.

A plugin that loads its content asynchronously can render silence if a note
starts before the content is ready. `--pre-roll` gives plugins wall-clock
warm-up time before rendering starts (`--pre-roll 0` disables warm-up). AudioUnit
and Rosetta Intel VST2 instruments receive an initial warm-up block and reset
before playback starts, while other formats wait without advancing oscillator
phase. `--reruns N --require-identical` checks reproducibility rather than
async load completion; see [Troubleshooting](troubleshooting.md).

## Bounce

```sh
ocp bounce song.ocp --track lead --from 9:1 --to 17:1 --output /tmp/lead.wav
```

Choose a track with a unique name and at least one active sound source.
If a clip plays several instruments, the file includes all of them. If the
same clip plays on other tracks, only placements on this track contribute.
Repeated placements and overlapping parts keep their timing and level.

For an authored project, bounce checks references across the document and
prepares the chosen row with its upstream sources. Placement processing and
sampler media checks follow that scope.

`bounce` writes a 32-bit float stereo WAV. Each signal is taken after the
track inserts and before the fader. The engine processes the preceding
audio to preserve instrument and effect state. Sends, buses and master
processing are excluded. For authored Clips the file includes supported
built-in main-output inserts. Keep a pre-FX split or an insert with an
external detector live and render the mix for those cases.
`--from` and `--to` take
`bar:beat[:subdivision]`. The range includes its start and excludes its end.

| Option | Meaning |
|---|---|
| `--track NAME` | Track whose signal is rendered (required). |
| `--from POS` | First beat of the range, as `bar:beat[:subdivision]`. |
| `--to POS` | End of the range (exclusive), same notation. |
| `-o, --output PATH` | Output WAV, 32-bit float (required). |
| `--sample-rate HZ` | Rate to render at. Defaults to the project's export rate, then 44100. |
| `--soundfont PATH` | Fallback SoundFont for tracks with no project-owned instrument; also read from `OCP_SOUNDFONT`. |

The file preserves peaks above 0 dBFS. No dither, loudness normalization or
clipping is applied. Lower the monitor level before auditioning a hot bounce.
The semantics and FX-baking rules are in
[Bounce and consolidate](../audio-clip.md#11-bounce-and-consolidate).

## Align takes

```sh
ocp clip align song.ocp lead-take take-a take-b
ocp clip align song.ocp lead-take take-a --output aligned.ocp
ocp clip align song.ocp lead-take take-a --dry-run
ocp clip align song.ocp lead-take take-a --invert
```

`clip align` compares takes against a reference. Place each sample clip
once without looping. Keep the reference at its original start, rate, and
polarity. Alignment measures the original file; remove `source_range:`, reverse
playback, speed changes, `keep_pitch: false`, pitch shifts, warping, and stereo
offsets before alignment. Muted takes are included in the measurement.

The command writes the head trim to the placement's `offset:` and the rate
correction to the sample clip's `stretch:`. It reports the aligned correlation.
With `--invert` it sets `invert: true` below `-0.25` and clears inversion
otherwise.

`--sample-rate` sets the analysis rate (default 48000). The seconds and ratios
it writes do not depend on that rate. Every take is analyzed before anything is
written, so one failed take leaves the project untouched. By default the
command rewrites the input file; `--output` writes somewhere else, and
`--dry-run` only reports.

The correction is a linear map (one fixed start offset plus one constant
playback rate) without non-linear time warping. Ratios outside `0.25..=4.0` are
refused rather than clamped, and tempo corrections beyond ±10 % print a warning.
See [Comping](../comping.md) for details.

## Leveler preview

```sh
ocp level song.ocp --track lead
ocp level song.ocp --track lead --json
```

Choose a uniquely named track with one active instrument source.
Put `leveler` last in the instrument's main output chain. The
preview requires one isolated, active chain without bypassed inserts,
sidechains, or extra sends.

The preview renders the input with the preceding inserts and temporarily
removes the leveler. It applies the device's detector to that signal at 10 ms
intervals, thinning points that linear gain interpolation reproduces within
0.05 dB. The report includes gain range, control ticks, and point counts before
and after thinning.

| Option | Meaning |
|---|---|
| `--track NAME` | Track to preview (required) |
| `--json` | Print a structured report with `project_out` set to `null` |
| `--sample-rate HZ` | Analysis rate, default 48000 |
| `--soundfont PATH` | SoundFont for sources that need a bank |

Preview only; the project file and leveler remain unchanged. Run the preview
again after a settings change. See [Vocal compression](../vocal-comp.md) for
the detector law and measured error.

## Play and MIDI

```sh
ocp midi list
ocp midi monitor --input "IAC Driver Bus 1"
ocp play song.ocp
ocp play song.ocp --midi-in "IAC Driver Bus 1" --midi-out "IAC Driver Bus 1" --midi-clock --midi-thru
```

`midi list` prints the input and output ports with their indices. Wherever a
port is expected you can give its name or its index. `midi monitor` prints
timestamped events.

`play` renders the project offline and streams the result through the audio
device the desktop app has saved in its settings. Live play covers built-in,
OpenSynth and SoundFont tracks. A track whose instrument is a hosted plugin is
not part of it; see [Live MIDI](../midi-live.md).

```sh
ocp midi import song.mid --out song.ocp --json-summary
ocp midi import song.mid --out song.ocp --split-channels --keep-empty
ocp midi export song.ocp --out song.mid --format 1 --ppq 480 --tracks 0-2 --json-report
ocp midi2ocp song.mid -o song.ocp
ocp batch-midi2ocp midi/ -o ocp_out/ --flatten
ocp batch-data midi/ -o training_data/ --soundfont soundfonts/bank.sf2
ocp generate-midi -o data/midi_raw -c 100 --seed 42
```

`midi import` can split channels, keep empty tracks and report the import.
Run `ocp check` first. A controller event may survive import and MIDI export
even when playback refuses it. For `--tracks`, select rows that map to a
contiguous set of MIDI sources. If another row shares a source, export the
whole project.

`midi2ocp` uses the data pipeline's conversion rules and writes to stdout
without `-o`. `batch-data` requires a SoundFont and renders a WAV for each
`.ocp` it writes.

## Devices and plugins

```sh
ocp devices list
ocp devices list --json
ocp validate-builtin-effects song.ocp --sample-rate 48000
ocp resolve-plugin "org.surge-synth-team.surge-xt"
ocp plugin-params "/Library/Audio/Plug-Ins/VST3/Example.vst3"
ocp plugin-params "/Library/Audio/Plug-Ins/VST/Example.vst"
ocp plugin-params "org.example.eq" --json
ocp plugin-preset import "org.example.eq" preset.ffp
ocp plugin migrate-vst2 old.fxb --source-name Example --plugin Example.vst3 -o new.vstpreset
ocp plugin conformance
ocp plugin conformance --plugin "/Library/Audio/Plug-Ins/VST3/Example.vst3" --format json
```

`devices list` prints each device's id, category, parameter count, and display
name from the shared catalog. Use `--json` for stable machine-readable output.

`validate-builtin-effects` builds the audio graph as a DSP preflight without
rendering. It keeps external plugins in their original slots without loading them.
Automation and detector routes keep their effect slots. Author insert settings
with the declared parameters and units for each built-in effect.

`resolve-plugin` expects exactly one match across VST3, VST2, CLAP, LV2 and the
built-in devices, and prints the match's metadata as JSON. On macOS, an
AudioUnit component id (such as `aufx:lpas:appl`), a bundle path or `au:Name`
is looked up in the system's AudioUnit registry. A match found by id or name
has an empty path.

`plugin-params` loads a VST3 or VST2 plugin and prints every parameter. For a
VST3 plugin the table shows id, name, unit, range, default, step count and
flags. For a VST2 plugin it shows index, name, label, default and current
value; VST2 values are normalized to 0..1. When a VST3 with the same name is
also installed, pass the `.vst` path to select the VST2 build.

`plugin-preset import` reads a `.ffp` preset and applies its parameter values
to the named VST3 plugin. It reports how many parameters it parsed, mapped and
applied, and lists the unmapped, rejected and read-back-mismatched ones.
`--json` emits the report.

`plugin migrate-vst2` turns a VST2 FXB bank into a VST3 preset. The bank must
be opaque, with its first program active. Give the original VST2 plugin's name,
from which the VST3 class id is derived, and the installed VST3 bundle. The
command picks the matching class, or a replacement the bundle declares when
there is exactly one. It writes a new `.vstpreset` once a fresh instance has
loaded the converted state; name that file in `vst3_state_file`. It fails if
the bundle has no matching class, the state does not check out, or the output
file exists. The conversion runs in a separate process with a ten-second
limit.

`plugin conformance` runs one child process per VST3 bundle and prints the
per-step results as a table, JSON or Markdown. The battery and the JSON schema
are in [VST3 conformance](../vst3-conformance.md).

## Plugin index

```sh
ocp plugin-index keygen --out /tmp/index-keys
ocp plugin-index build --catalog catalog.json --out dist/ --key /tmp/index-keys/plugin-index.key
ocp plugin-index verify dist/ --public-key /tmp/index-keys/plugin-index.pub
```

`keygen` creates an Ed25519 keypair. `build` writes `index.json`, its
signature and the compressed catalog. `verify` checks the signature and the
catalog hash.

## Samples

```sh
ocp sample search "snare drum" --kind drum --limit 5
ocp sample search "vinyl loop" --min-seconds 1 --max-seconds 4 --channels 2 --json
ocp sample pull "commons:File:Snare drum unmuffled.ogg" --dest media/samples
FREESOUND_API_KEY=... ocp sample search "riser" --provider freesound
```

`search` lists each result with its kind, duration, channels, sample rate,
license, and credit line. When a result's license is refused, it says why.

`pull` resolves the id and downloads the file, then verifies the declared size
and sha256. It writes the audio, a `.json` sidecar with the license and credit
line, and a receipt.

Wikimedia Commons is the default provider and needs no key. Freesound needs an
API key and serves a 128 kbps preview. The GUI's Samples panel can connect to
Freesound through OAuth2 and download the original file. `ocp sample providers`
lists the providers this build knows. The store layout, license rules, and tool
names are in [Samples](../samples.md).

`ocp sample slices loop.wav --first-key 60` prints an SFZ patch with one region
per WAVE cue point; `--gated` follows note length and `--json` prints the frame
ranges instead. See [Sampler](../sampler.md).

## Range render and analysis

The windowed render, audio analysis, and A/B comparison tools (`render_range`,
`audio_analyze`, `audio_compare`) belong to the running desktop/headless agent
surface rather than `ocp` subcommands; see
[AI assistant and agent API](agents.md).
