# AI assistant and agent API

While the desktop app (or headless host) runs, it serves a loopback HTTP and
MCP API. External scripts and agents use it to inspect and edit the open
project without screen automation, while the built-in AI panel uses the same
tool catalog.

## Connecting

The app starts the loopback server on launch (`http://127.0.0.1:38642` by
default, or the first free port among the next 20; override with
`OPENCOMPOSE_AGENT_PORT`). Connection details (`port`, `token`, `pid`,
`version`) are written to `~/.opencompose/agent.json`; send the token as
`X-OpenCompose-Token: <token>` or `Authorization: Bearer <token>`.

- **Terminal & external agent workflows:** use `ocp session` to start a
  windowless host or attach to a live desktop session (see
  [Run session tools from a terminal](../terminal-sessions.md)).
- **Direct HTTP & MCP integration:** see [Agent surface](../agent-surface.md)
  for the complete HTTP routes (`/health`, `/tools`, `/call`, `/mcp`,
  `/ai/turn`, `/ai/steer`, `/ai/cancel`), 409 lock semantics, and MCP protocol
  details.

To browse production guides and listening exercises, call `read_skill` with
`id: "production-curriculum"` (optionally filtered by `topic`).

## Editing a project

You can edit visually in the timeline, clip editor, preset editor, and mixer,
or edit `.ocp` text directly in the **DSL** sidebar. If an external or agent
edit updates the project while you have an unapplied draft, the editor keeps
your draft available to copy before reloading. A playback warning means the
source can be saved even though the current mix cannot yet be rendered.

`project_new` and `project_open` create and open `.ocp` projects. Ask the
assistant to inspect `project_get`, extract the target clip or owner with
`project_extract`, insert new top-level definitions with `project_insert`,
validate the change, and compare the same listening window before and after.
Use `clip_operation` with `action: "mute"`, `"unmute"`, `"move"`, `"trim"`,
`"split"`, `"duplicate"`, or `"make_unique"` for single-placement operations.
A duplicate starts immediately after the full placement. For example, a
two-bar placement marked `x3` produces its copy six bars later in a steady
meter. A split keeps the original line comment on the left piece.
Each independent edit can be undone separately. Rewind acts on a whole turn.

Ask the assistant to use `query` and `edit` for a local change to a chord,
note velocities or existing automation keys. Specify whether the change
should reach every use of the clip, one placement with all its repeats, or
one repeat. A local change that needs a split or a copy requires explicit
authorization. Use an explicit insertion to add an automation keyframe.
[Local queries and edits](../agent-surface.md#local-queries-and-edits)

### Sample clips

For sample clips, inspect the clip target with `project_get` and
`project_extract`, detect beat or onset slices with `audio_clip_transients`,
audition the raw file with `audition_clip_source`, and edit speed, pitch,
formants, warp anchors, trim, or output routes through `edit_subtree` and
`clip_operation`. The `align-and-stretch-audio` skill has ratio examples.
Audition the same range before and after the edit.

## What you can ask for

| Area | Examples |
|---|---|
| Project | read the document, list tracks/presets, inspect a subtree, validate a candidate edit, set the tempo and meter maps |
| Edit | change mix, add/remove effects, add/remove buses and routes, create, duplicate and rename tracks and presets |
| Transport | play, pause, stop, seek, read transport state |
| Render | render a window of the mix with optional per-track stems, or export the whole song's stems |
| Analysis | measure a WAV, compare two renders |
| MIDI | preview, apply and export MIDI |
| Handoff | import same-origin WAV stems and optional MIDI into a saved empty project |
| History | undo, redo, read the undo state, list the undo history |
| Registry | list devices and their parameters, search the plugin catalog |

To hand an exported arrangement to the agent:

1. Save an empty project.
2. Put the aligned WAVs, and the MIDI if you have it, in a `handoff` folder next
   to the project file.
3. Ask the agent to import them with `import_aligned_stems`.

To pick files from another folder yourself, use
**File → Import Aligned Stems…**.

`render_range` behaves differently with and without `tracks`:

- Without `tracks`, it returns an exact slice of the full mix, including effect
  tails that started before the window. Give either `start`/`end` in seconds or
  `start_bar`/`end_bar` (counted from one), never both. The window is at most
  600 s. Bars resolve through the written tempo and meter maps.
- With `tracks`, use zero-based track indices in project order (matching
  `authored.project.tracks` from `project_get`). Selected tracks are rendered
  with all their placements and instruments while other tracks are isolated
  (retaining required sidechain feeds). `audition_range` uses the same
  selection.
- When you omit `path`, a full-mix audition can warm up effects from a later
  point in the project. If present, `audition_start_s` gives that mixer start
  in seconds. The excerpt still begins at the requested time. For a precise
  comparison with a continuous render, supply `path` or use `render_range`.
- `stems: true` combines the source taps for each visible track. If a sample
  shared by several rows cannot be attributed to a single row, the stem
  request is refused. Omit `tracks` to capture stems from the full mix.

`audio_analyze` returns sample peak, RMS, crest, integrated LUFS (null when it is
undefined), true peak, ten octave bands, spectral peaks, stereo correlation and
mid/side ratio, silent regions and sounding sections.

To check a bass note, request `band_window: {start: 1, duration: 2, low_hz: 30, high_hz: 60}` from `audio_analyze`. Read `channel_mean_dbfs` for the mean power across channels. If the reading is unavailable, check its reason and try a longer window or the original recording.

For time-local stereo measurements, pass `stereo_evidence: {start: 0, duration: 1}`
and use the full-rate source file. The signed level difference is positive when
the left channel dominates. Check coverage, channel provenance and reading
validity before interpreting phase, coherence or mono-fold loss. [Offline audio measurements](../agent-surface.md#offline-audio-measurements)

`audio_compare` returns level and per-octave deltas, third-octave, MFCC, and
LSD shape terms, maximum sample difference, correlation and alignment lag,
banded-DTW summary, pitch diagnostics, and onset/event-rate metrics.
Whole-file comparisons require equal sample rates and frame counts by default.
Pass `allow_mismatch: true` to allow conversion and compare the aligned overlap.

To measure timing without shifting the waveform, capture a full-graph
`render_range` with `stems: true` and `float_wav: true`. Compare two of its
WAVs with `alignment: "project_clock"`. The result reports the measured lag,
zero applied shift, source identities, and the exact shared frame span.

In the panel, read the comparison score together with the percentage of its
weight that the available measurements cover. Short passages can have a
measured RMS difference with unavailable octave comparisons. Open **Raw JSON**
for per-band coverage, exact readings and limits in `measurement_validity`.
A measured zero means the available reading is zero. A null reading is
unavailable. Measurement support is unknown in saved results without
recognized validity metadata.

For long files, compare passages. Set `duration` in seconds (up to 30) and
use `reference_start` and `candidate_start` to line up the same phrase.
Both files must contain the entire passage. The candidate is resampled to the
reference rate when needed, and `comparison_sample_rate` reports the rate used.
Set `allow_mismatch: false` to require equal sample rates and frame counts for
passages too. If the comparison exceeds its
memory or analysis limits, shorten the passage. For matched listening without
scores, set `listen: true` and `listening_only: true` with a duration of
0.4 to 8 seconds.

## Atomic batches and undo

A batch of agent edits lands in the project as a single undoable change, or not
at all:

- `transaction_begin` snapshots the current document and returns the base
  revision. `transaction_commit` publishes the accumulated changes as one
  revision and one undo entry; `transaction_rollback` discards them and
  restores the starting document.
- A failed mutation leaves earlier edits in the batch untouched and returns an
  error to the caller.
- Each AI panel turn or headless turn commits its edits when the turn finishes
  (including on cancel, timeout, or round cap), so completed work is preserved.
- In the AI panel, recalling one of your messages cuts the conversation before
  that message and optionally rewinds the project history back to that point
  (asking for confirmation if non-agent edits would also be undone).
- Mutation tools accept `expected_revision` so stale edits fail safely without
  overwriting newer work. For full transaction and recovery details, see
  [Agent feedback loop](../agent-loop.md).

## The built-in AI panel

The **AI** sidebar tab is a chat client with the same tools, minus host-level
operations that reach outside the project.

- It offers every catalog tool the panel policy enables, plus three panel-local
  tools: `edit_subtree`, `plan_update`, and `ask_user`.
- The panel does not offer plugin scan/load, native plugin windows, writing
  plugin state to disk, SoundFont install/removal, content-library writes,
  unbounded whole-song `render_offline`/`render_stems` (use `render_range` with
  `stems` instead), audio device configuration, device-level mute, filesystem
  listings, or host capability queries. The panel can install signed catalog
  plugins or managed separator runtimes via `plugin_pull`.
- `edit_subtree` validates and replaces one complete subtree according to the
  conversation's permission mode: **Ask** waits for your approval on a diff
  card, **Review** records the diff and applies it, and **Auto** applies it
  directly. Each applied replacement is one undo entry inside the turn's batch.
- Type `/goal <text>` to set the conversation goal, and use the clear button on
  the goal chip to remove it. The goal and plan are saved with the conversation,
  restored when rewinding, and copied when branching.
  The built-in agent can update the goal. Follow-up messages do not
  automatically change it. An external agent manages its own goal.
- Automatic summaries preserve earlier listening examples. If a new excerpt
  would exceed the request limit, try a shorter one. For a comparison, both
  excerpts must fit. If a file the model heard has changed or is missing,
  restore it before retrying. You can also start a new conversation or
  explicitly compact the current one, which can remove older examples.
- `ask_user` asks a focused question (up to six short options or optional free
  text up to 4,000 characters) when a decision is yours.
- Before guessing a name, the agent searches the project with `project_search`
  (tracks, presets, clips, buses, sections, markers, and effects) to obtain
  exact addressable paths.
- A turn is limited to 64 model rounds and 32 tool calls per round. A turn that
  reaches the round cap commits the edits it applied. A budget row appears for
  the last four rounds, and when the context share reaches 60 % and 75 %.
- Provider settings require HTTPS, except on loopback. Keys are stored in the OS
  credential store, never in the project or in YAML. Settings that are not
  secret live in `~/.opencompose/ai-providers.yaml`.
- The panel sends the selected project context and the recent conversation to
  your provider. For a model configured to accept audio, the request can also
  carry audio you attach and rendered excerpts returned by `audition_range`.
  [Agent feedback loop](../agent-loop.md) describes the audio limits and how audio
  is delivered. The panel gives the model no shell, no arbitrary file access and
  no unrestricted network access.

Tool contracts and the provider policy are described in
[AI and plugins](../ai-and-plugins.md).
