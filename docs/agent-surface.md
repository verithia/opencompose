# Agent surface

A running OpenCompose serves one HTTP server on the loopback interface. A
script, an editor or a model uses it to read and edit the open project without
screen automation, and the built-in AI panel calls the same tool catalog. For a
walkthrough from the user's side, read [AI assistant and agent API](manual/agents.md);
the design contract is in [Agent feedback loop](agent-loop.md).

## One server, three surfaces

| Surface | Route | What it is |
|---|---|---|
| MCP | `POST /mcp` | JSON-RPC 2.0 at protocol `2024-11-05`: `initialize`, `tools/list`, `tools/call`. |
| Direct call | `POST /call` | One tool per request: `{"tool": "...", "args": { ... }}`. |
| Panel | `GET /ai/tools`, `GET /ai/toolsets`, `POST /ai/complete` | The tools the built-in AI panel is offered, its tool sets, and one provider turn on its behalf. |

`GET /health` answers without a token. `GET /tools` returns the full catalog.

All three surfaces read `tool_registry::catalog`. Each `ToolSpec` pairs a
description and a JSON schema with a typed `ToolId`. The identity table owns
the wire name, the area, panel visibility, the mutation flag and the approval
policy. Backend dispatch matches `ToolId` exhaustively, and every provider
receives the same advertised schema. Bundled tool sets refer to these
identities; saved user tool sets keep their wire names.

Reference and transport tools use typed request structs both to decode a
request and to generate its schema. For compatibility, their external decoder
keeps optional `null` values and ignores extension fields. The panel applies its
advertised object schema and rejects unknown fields. A tool without parameters
ignores whatever payload an external caller sends, while its panel schema
accepts only an empty object. A decode failure keeps a typed tool identity, an
error code and the known field internally, and the existing transport responses
and reference results keep their wire shape.

```text
tool_registry::catalog  ──►  /tools, /mcp tools/list, /ai/tools
        │                              │
        ▼                              ▼
agent_api::dispatch  ◄──  POST /call, POST /mcp tools/call, panel calls
```

## Describe an external tool call

To give a tool row a title in the conversation, send `description` beside
`tool` and `args` in `POST /call`. The tool receives the argument object as
usual.

```json
{"tool":"project_get","args":{"view":"summary"},"description":"Inspect the chorus arrangement"}
```

For MCP, put the title in `params._meta["opencompose/description"]`.

```json
{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"project_get","arguments":{"view":"summary"},"_meta":{"opencompose/description":"Inspect the chorus arrangement"}}}
```

Use one line of plain text with at most 160 Unicode characters. Omit paths,
source, credentials, and other private text. A description that fails
validation returns HTTP 400 with `kind: "invalid_description"` on `/call`,
or JSON-RPC error `-32602` on MCP. Omit the description or send `null` to
use the tool summary.

The desktop shows live activity and saves the completed row in the
conversation selected when the call starts. To bind a direct call to a
specific saved conversation, send `session_id` and its absolute `project_path`
alongside the tool and arguments. If the call has no conversation, there is
nowhere to show or save the title. For terminal usage, see [Terminal sessions](terminal-sessions.md#edit-undo-and-retrieve-an-audition).

## Offline audio measurements

Read `measurement_validity` inside `/call`'s `result`, or parse the JSON in
MCP's `result.content[0].text`. The schema `oc.audio_measurement_validity.v1`
applies to `audio_analyze` reports for levels and spectrum, `level_window`
and `mono_fold`, and to `audio_compare` reports with metrics. Check the
nested `valid`, `value`, `reason` and coverage fields before using a
measurement. A null value may carry a bound. Successful calls can contain
unavailable measurements.

The comparison sidecar describes the input and aligned PCM geometry. An
exact level delta is measured before alignment. The coverage-aware
`measurement_validity.score` reports the aggregate and eligible weight.
The legacy `score` fields retain their historical definitions. For an older
report without a recognized validity schema, treat measurement support
as unknown.

In a terminal session, capture the master, a return and the summed signal
driving a sidechain in one `render_range` call. Request `capture_buses: ["room"]`
and `capture_detectors: ["bus(room).fx1.sidechain1"]` with `stems`, `float_wav`
and `retain_audio` enabled. These taps share 16 slots with priority rows in
`retain_tracks`. Inspect `retention_manifest` before comparing the returned
`native_reference` values.

For simultaneous source and insert measurements, add `capture_stages` with
complete tap selectors such as `bus(room).tap(source)` and `bus(room).tap(fx1)`.
Use the common render window for every tap. Each stage uses one explicit slot.

A listening window starts on the project timeline. A whole exported file
can have extra leading frames to align the paths before the master inserts.
For a sample comparison use synchronized capture rather than slicing the
export at an unadjusted time. Plain stem exports retain their file origin.

To hear a single return, pass `bus(room).range(0s,2s)` as the selector to
`audition_range` or `render_range`. The return follows the bus fader. Sidechain
inputs stay connected. The host uses the same latency compensation and declared
export rate as the synchronized bus capture, falling back to the device rate
when the project has no rate. Intentional delays and echoes stay in the sound.
The listening copy can use a lower rate. For timing comparisons use the
synchronized references from the same capture.

To trace a level change, compare two points on the same performance. Use
`placement(a).instrument(lead).tap(source)` for its main output after placement
trim and before inserts. Switch to `.tap(fx1)` for the first insert or
`.tap(post_fx)` for the last one, before output pan, fader and sends.
`bus(room).tap(source).range(0s,2s)` gives the bus input sum.
`bus(room).tap(post_fx).range(0s,2s)` gives the processed signal before
the bus fader. These single taps keep the detector feeds and project rate.
An instrument can select a connected output by number or verified unique
name, for example `placement(a).instrument(kit).out("Bus 2").tap(source)`.
Use the number if a device supplies no names. Inspect
`clip_evidence.signal_selector` to identify the requested signal.

With `alignment: "project_clock"`, `audio_compare` requires synchronized render
artifacts and compares their complete native frame spans. Read `project_clock`
for clock and source metadata. `alignment.measured_lag_samples` is positive
when the candidate is late. The applied shift is zero. When the lag evidence
is unavailable, the measured lag is null.

To compare a committed edit, pass the two `clock.capture_id` values as
`revision_pair` in reference and candidate order. Capture the same output
and frame range on both sides. The host checks the selected signal and its
inputs, including sidechains. `project_clock.dependency_changes` lists media
added or removed by the edit. Replacing bytes behind an existing sample
reference invalidates the comparison. Save a new take under a new name.

When tempo or meter changes, include `musical_range: "project.range(5:1,7:1)"`
with the ordered revision pair. The host measures each interval at its own
clock and reports both durations. It omits waveform similarity and lag.
For an anonymous, level-matched judgment, use the
[blind listening procedure](terminal-sessions.md#blind-listening) in a session.

When the panel abbreviates a large report for the provider, the bounded
`measurement_validity_preview` carries selected measurement statuses and
the score summary. For comparisons, `sample.max_abs_difference` is the largest
absolute sample difference in the aligned overlap. A zero there only covers
the compared frames, channels and rate. To inspect full bands and scores,
read the raw tool result or page it with `read_toolcall`.

For one frequency interval, pass `band_window: {start: 0.1, duration: 0.5,
low_hz: 14000, high_hz: 18000}` to `audio_analyze`. Set `path` to the retained
`native_reference` when available. A 16 kHz listening copy can only carry
frequencies up to 8 kHz. Check `listening_derivation` for its channel selection,
resampling and bandwidth ceiling. These limits describe the file format.
Recorded source bandwidth can be lower.

Call `audio_analyze` with `stereo_evidence: {start: 0, duration: 1}` for signed
stereo measurements on a passage up to four seconds. Read the
`oc.audio_stereo_evidence.v1` report in `stereo_evidence`. It provides the
native channel provenance, source-frame spans, band coverage and per-window
readings for level difference, phase, coherence, mid/side power and mono-fold
loss. The panel's `stereo_evidence_preview` includes band coverage and one
example frame when the report requires paging. [Stereo measurement definitions](agent-loop.md#2-audio_analyze--numbers-instead-of-guesses)

## The catalog

<!-- tool-registry: mcp=137 panel=109 -->

The catalog has one entry per MCP tool. The built-in panel adds three
panel-local tools whose handlers live in the agent loop and not in `dispatch`:

- `edit_subtree` proposes a subtree replacement for you to accept. In a turn
  with nobody to ask, it applies the replacement in that turn.
- `plan_update` records the conversation's goal and plan.
  Expand **Notes and sources** under a step to see historical tool and audio
  references, the agent's judgment and why it rejected a trial. Marking a step
  done records progress. Recheck the current project before relying on a past
  result. See [plan and goal state](ai-sessions.md).
- `ask_user` asks you one question when the decision is yours. In a headless
  turn it answers at once that no user is available (see
  [Agent feedback loop](agent-loop.md)).

The tools are grouped by area: project and arrangement, tracks, presets,
effects, devices, buses, transport, render, analysis, MIDI, plugins and the
plugin index, SoundFonts, samples, content, sessions, undo, transactions,
skills, audio, and system capability.

`project_search` is the read-only name lookup on both surfaces. Before a caller
guesses the name of a track, preset, pattern, bus, section, marker, effect or
phrase, it searches with the words it knows. It gets back a bounded list of hits,
each with an addressable `path`; for sections and markers the `path` points
into `sections`.

### Find controls for the current task

Start with `devices_catalog {}` for built-in mixer device IDs and control
counts. Use `{"device":"delay","intent":"time"}` for the delay schema or
`{"target":"bus:echo","effect_index":0,"intent":"time"}` for an existing
insert. The insert query reports the authored value in its physical unit and
puts the applicable controls first. Free delay times are in milliseconds.
Synced times are in quarter notes.

Use `{"preset":"lead","intent":"decay"}` to see an OpenSynth envelope and
its relevant controls. Use `{"preset":"bass","intent":"glide"}` (also
`portamento`) to find mono, glide time and legato. OpenSynth intent results
put relevant controls on the current signal path first, then show relevant
controls that may require a setting change before you can hear them.
`key` finds an exact parameter, such as
`"amp.release"` or `"mod.3.amount"`, and includes enumeration choices when
available. In a clip project, pass the returned `path`, such as
`"preset:1"`, to `project_extract` and use that path for your replacement.
A row's `activity` and `requires` fields describe the conditions
for hearing a change. The `value_source` identifies authored values, schema
defaults and unknown values. A file-backed state with unspecified values
returns `external_state_unread` and marks those values unknown. Use
`instrument: "builtin.open_synth"` with a prefix or group to read the
underlying schema and indexed family templates.

Use `plugins_params` with a loaded external preset and optionally `intent`
or `query`. Pass `id` for an exact native parameter lookup. The result
includes the plugin's names, display values and reported access flags.
`include_read_only: true` also lists read-only or hidden controls when their
flags are known. A discovery call can read an existing instance and never
loads a plugin or opens an editor.

Ranked results start with up to eight controls. For a further page, keep
the same filters and pass `next_offset` as `offset`. For a project-state
query, also pass the returned `revision` and `content_epoch` as
`expected_revision` and `expected_content_epoch`. Restart if the project
changes. A row's `key` or native `id` identifies the parameter each time
you read or edit it.

## Edit receipts

For an external [terminal session](terminal-sessions.md#find-a-lost-request),
use `recent` to find a lost request ID and `progress ID` to recover its
receipt. Keep request IDs opaque. Refresh the live project before editing.

The panel, `/call` and MCP share the same edit replies. Use the top-level
`revision` to identify a committed change. Inside a transaction several
operations can share a revision. Use `content_epoch` when supplied to
distinguish their provisional states. Check for a refusal or a save warning
before treating an edit as durable.

Clients that read `project`, `snapshot` or `diff` from a score edit, undo
or redo must refresh the relevant subtree with `project_extract`. Use
`project_get` for an explicit snapshot. New and Open return the file path
and revision. Use `sections_list` for the arrangement after editing a section.
Plug-in edits keep their program or state metadata. A desktop
connected to the same document receives a separate update against its base.
This lets the client confirm an edit without copying the project into every
tool result and conversation turn.

## Clip projects

All `.ocp` projects use Authored Clip Mode. Desktop **New project**,
**Create starter sketch**, and **Open project file…** open and create authored
clip documents. In an external client, `project_new` and `project_open` default
to Authored Clip Mode (with an absolute path and the current revision;
`clips: true` is accepted for compatibility and `clips: false` is rejected). A
new project starts empty unless `template: "starter"` is supplied. The panel
edits the open document.

1. Start with `project_get` using `{"view":"summary"}` for the revision,
   content epoch, counts and playback gap. Pass the returned revision and epoch
   as `expected_revision` and `expected_content_epoch` on every page. Start with
   `view: "targets"` or narrow to a detail view, such as `events` with an
   instrument's `owner_id`, `active_range` for placements intersecting
   `start_bar`..`end_bar`, or `coincident_triggers` for simultaneous triggers
   across overlapping placements. Use `next_offset` as the next `offset` until it
   becomes null. Pages return at most 50 rows and 8,000 encoded bytes. Start a
   new summary if a page reports a stale read. A request with no fields still
   returns the full snapshot when it fits the transport limit.
   `project_dsl` returns exact source. IDs belong to the current document and
   can change after structural edits.
2. Choose a `path` from the targets. The supported kinds are `clip`,
   `placement`, `instrument`, `preset`, `effect`, `track` and `bus`.
   `project_extract` takes this path, for example `clip:2` when the current
   ID is 2. The extract includes the final inline comment. Keep it on
   its original line when adding children. Separate comment lines after
   the declaration stay outside the edit.
   Use `project_insert` to append or insert new top-level definitions
   without rewriting `project`; it returns the newly allocated target IDs. Use
   `project` only for a complete replacement.
3. Use [`query` and `edit`](#local-queries-and-edits) to inspect and transform
   a passage. For a source replacement that should affect one placement of a
   shared clip, first call `clip_operation` with `action: "make_unique"`,
   `name`, `placement_id`, `expected_revision` and `expected_content_epoch`.
   Read the copied definition's ID before editing it. To move a placement, use
   `action: "move"` with `track_id` and `start` such as `3:1` in place of
   `name`. `clip_operation` also supports `action: "mute"`, `"unmute"`,
   `"trim"`, `"split"` (at `at` beat/bar), and `"duplicate"` (with optional
   `delta_quarters`).
4. Validate the replacement with `project_validate` using `path` and `dsl`.
   Check `valid` and inspect the diagnostic span on failure. In the panel,
   propose `edit_subtree` with `path` and `new_dsl`. Check `applied`.
   External clients use `project_edit` with `path`, `dsl`, `expected_revision`
   and the `base` returned by `project_extract`, `project_context`,
   `project_get`, or `project_dsl`. You can also send the full current
   source as `expected_dsl`. Choose one form per call. Check the receipt and
   start a new summary when you need refreshed targets.
5. A valid clip can still have a `playback_gap`. Resolve it before rendering.
   Compare the same window before and after the edit using distinct paths.
   Save the returned paths and `clip_evidence`. Use `audio_reference_attach`
   to import a workspace audio file into the conversation archive for
   `audio_analyze`, `audio_compare`, `analyze_notes`, `audition_clip_source`,
   and `audio_clip_transients`. Check levels with `audio_analyze` and use
   `audition_range` (with optional `tracks`, `exclude_tracks`, `clip_id`,
   `placement_id`, `instrument_id`, `output_id`, or `dry: true`) for a
   listening excerpt; when truncated, `audition_range` returns `next_start_s`
   for contiguous paging and retains the full render in `source_render`.
   For isolated rows or placements, SFZ checks follow the selected instruments
   and their sidechain feeds. If `partial_render` is true, inspect
   `missing_sfz_samples` before comparing the result with a reference.
   A missing sample in an unrelated row does not invalidate that selection.
   A full-mix render checks every unmuted placement.

Use `render_compat_report` to check sampler coverage across the current
project. `sampler.unmapped_note` flags an effective key or velocity that has
no region. `sampler.partial_sequence` marks a possible gap in a round-robin
cycle. Both are advisory. Use `sampler_offset: 0` to list individual events,
then add the number of returned `occurrences` to `sampler_coverage.page.offset`
until you reach `sampler_coverage.page.total`. Restart after a project edit.
If a full-placement range returns `sampler_coverage`, it describes the
selected performance sources, including retained sidechain feeds. Use the
compatibility report for coverage when listening to a short time window.

Edit acknowledgements and validation return at most eight warnings within
a 3 KiB array. For more, pass `next_warning_offset` as `warning_offset`
to `project_validate` with the same path and replacement. Compare revisions
between pages and restart after any change. The total is `warning_count`
when paged. A single oversized clip warning keeps its code and source span
with `oversized: true`. Use the span to inspect the source. Errors still
refuse the edit.

For hosted instrument automation, keep the native parameter ID and
`receiver:` class selector when editing a captured clip. Changing the label
keeps the same target. If the receiver changes, `project_validate` reports
the warning `authored.hosted_receiver_changed`, and
`project_get.authored.dormant_hosted_automation` lists the inactive clip IDs
when present. The source remains editable and the inactive clip emits no
parameter writes.

### Agent write shorthand

A saved Clip project defines each clip at the top level and places it with
`clip: NAME` on a track. Every timed event has a clip-local onset. Use this
form for full document source, reads and saved files.

The agent write adapter accepts inline clip bodies in track DSL submitted
through `project_insert` or a scoped track replacement. The adapter also
expands fixed `step:` and `step: follow` when writing clip bodies. Each
instrument starts at quarter zero. Explicit positions reset its cursor.
A fixed step advances from the onset by that amount. Follow mode, also used
when no step is supplied, advances by the written duration. Supply a position
or a fixed step if the next onset cannot be derived from a duration.

For example, with a `piano` preset already in the project, pass this track
block to `project_insert`.

```text
@track Keys
  @clip groove [1:1 - 2:1] | step: 8th
    - keys | preset: piano
      C4 q
      E4 8th
```

The resulting source has a separate definition and placement. The fixed step
puts the second onset half a quarter after the first.

```ocp
@preset piano | source: soundfont, program: 0
@clip groove
  - keys | preset: piano
    @0 C4 q
    @0.5 E4 8th
@track Keys
  clip: groove [1:1 - 2:1]
```

A complete replacement for `project` follows. The track plays two passes.

```ocp
@ocp "0.1.0"
@project "First pass"
  tempo: 110
@preset keys | source: builtin, plugin: "builtin.open_synth"
@clip line
  - voice | preset: keys
    @0 C4 q
    @2 [E4 G4] h mf
@track Keys
  clip: line [1:1 - 2:1], x2
```

The desktop provides visual editing (Clip Editor, Presets, Drum Pads, Mixer
with 34 built-in devices, Tempo/Meter lane, and Markers) alongside DSL source
editing. The panel groups clip edits in a batch and offers `undo`.
External clients can also call `redo` outside a batch. Each tool can step
only across its own caller's edits. If the next entry belongs to another
session or to the person at the desktop, read the project again and revise
the proposal. The person can still use the full desktop history.

A read in the same
model reply as an edit cannot refresh a stale proposal. Read the current
project and use that result in the next reply. `GET /ai/tools` applies the same workspace and tool set filters
as the panel. The full MCP catalog remains discoverable, and legacy score-only
tool requests return a refusal.

### Local queries and edits

Call `query` with `op: "overview"` for every placement intersecting a project
window. `continues_from_left` and `continues_to_right` identify placements
that extend past the window. Use `op: "placements"`
to select placement intervals by start or overlap, and `op: "events"` for
authored event or automation point lines. Set `resolved: true` on an events
query to include exact source and project coordinates in quarters where
applicable. Use `op: "unused_clips"` with `selector: "project"` to list
top-level clips without placements. Muted placements count as uses.

The selector starts with `project`, `track(Keys)`, `clip(line)` or
`placement(id)`. Add `.pass(2)` to a placement for its second repeat. Add
`.instrument(voice)` to a clip or placement to choose its event sequence.
Put `.range(start,end)` last. For an arrangement selector, `.section(chorus)`
can supply the range. Quote names with spaces or punctuation and names made
up of digits, as in `clip("Lead A")`. Unquoted numbers are IDs from a current
read. A clip definition uses local quarters, such as `range(0q,4q)`.
Arrangement selectors use the project clock, such as `range(5:1,7:1)`.

Ranges include the start and exclude the end. The default `onset` selects
events that start in the window. Use `range(start,end,overlap)` to include
held events already in progress. Overlap selects the whole written event.
Automation points use the same half-open position test in either mode.

Keep the same selector and projection across pages. Pass `next_cursor` as
`cursor`, `next_offset` as `offset`, and `document_start`, `expected_revision` and
`expected_content_epoch`, copied from the first response's `document_start`,
`revision` and `content_epoch`. Use the same three guard fields on every
`edit`. If the response includes `event_base`, echo it to allow independent
changes elsewhere. The host checks the selected owner, occurrence or use
count and every matching event, including those beyond the returned page.
Refresh the query on conflict. Without this field the revision must match.

Use `edit` with `op: "batch"` and `selector: "project"` to group
declaration edits and event transforms in one change. Pass the current
`document_start`, `expected_revision` and `expected_content_epoch` on the
outer request. To change a whole declaration, give `replace` or `remove` a selector such
as `preset(keys)`, `clip(line).instrument(voice)`, `track(Keys)`,
`placement(first)` or `bus(room)`. Give `replace` and `insert` the complete
`dsl`. An insert appends top-level declarations. A later insertion can supply
a name referenced by an earlier operation.

To rewrite just the attacks in one instrument, put a local `replace` entry
in `changes`. For example, this replaces the events starting in the first
quarter of the clip and leaves notes sustained from outside the window alone.

```json
{"op":"replace","selector":"clip(line).instrument(voice).range(0q,1q)","dsl":"@0q C4 8th v=80\n@1/2q E4 8th v=72"}
```

Select an existing set of attacks using the default `onset` mode. To edit
one repeat, use a selector such as
`placement(a).pass(2).instrument(voice).range(5:1,5:2)` and include
`make_unique: true` on the entry if isolation is needed. The selector uses
project time for a pass. Each new row still needs an explicit clip-local
position that falls inside the selected window. Use `transform_points`
to change automation keys.

Use `query` to inspect the controls and inputs of one receiver.

- `{"op":"effective_automation","selector":"bus(room)","at":"2:1"}`
  returns the authored writers in effect at that exact project position.
  Inspect `target_value.value` together with `target_value.domain`.
  The value represents the target before runtime smoothing and modulation.
  The query accepts `master`, a bus or an instrument on a placement, for
  example `placement(a).instrument(voice)`. If you cannot evaluate the
  target, check the returned status and the project's playback diagnostics.
- `{"op":"incoming_routes","selector":"bus(room)"}` returns the direct
  sources of a bus or master, including detector inputs. You can also
  select a placement and optionally one of its instruments to inspect
  incoming detector routes. Parallel routes have separate `index` values.
  The result identifies implicit master routes, the send tap and any explicit
  level and pan. Keep the same receiver and lookup fields when paging.

Before changing an instrument, ask `query` for
`{"op":"preset_check","selector":"clip(line).instrument(voice)","preset":"preset(keys)"}`.
It compares a single candidate with the current preset without editing.
For `needs_mapping`, check the missing pads and MIDI note changes against
the destination pads before replacing the instrument. Check truncation flags
before relying on a long list. Use a new query if the project changes.

For OpenSynth, use a batch entry such as
`{"op":"randomize_preset","selector":"preset(keys)","seed":42}` or
`{"op":"macro_learn","selector":"preset(keys)","macro_index":1,"control":"filter.cutoff"}`.
Each preset can be targeted once per batch. The same seed and starting patch
give the same result. Macro slots run from 1 to 8. Check `macro_results`
before repeating a request. Learning an existing binding removes it.
An unsupported destination or full matrix leaves the preset unchanged.

To give an instrument its own sound, use a batch entry such as
`{"op":"make_preset_unique","selector":"clip(line).instrument(voice)","name":"Glass"}`.
This changes every placement of `line`. For just one placement, use
`placement(a).instrument(voice)` and allow the host to isolate it with
`make_unique: true`. The original preset keeps its other users. By default
the new preset gets the definition alone. Check warnings for controls
the instrument would lose. Set `copy_automation: true` to copy and retarget
the preset's automation clips and placements too. You can follow
`make_preset_unique` in the same batch with one `randomize_preset` or
`macro_learn` targeting the new preset by name.

To browse a saved project in your workspace, call `query` with
`{"op":"preset_library","selector":"project","source_project":"library/keys.ocp","limit":20}`.
Read the names, kinds and effect counts in `presets`. Pass `next_offset` as
`offset` until it is null. On later pages pass `source_sha256` along
with `document_start`, `expected_revision` and `expected_content_epoch`
from the first read. This checks both projects.

To copy a preset without assigning it, pass
`{"op":"copy_preset","source_project":"library/keys.ocp","preset":"Borrowed"}`
as the only batch entry. The source path is relative to the active workspace.
Use a saved destination for file dependencies. Supported samples are copied
into project media, so the copy can be used after the source goes offline.
Saved plug-in state can travel with the preset. The tool checks the declared
format and any identity and integrity data in the OpenCompose state envelope
without loading the plug-in. When `copied_preset.plugin_dependencies_unverified`
is true, check that the destination has the plug-in and any libraries it
references internally. Unsafe paths and ambiguous state bindings are refused.
Read `copied_preset.name` for the new name after any naming
conflict and `copied_preset.asset_count` for the file count. Use `dry_run` to
check without creating files.

To copy and assign in one Undo, add `selector` and the returned
`source_sha256` to the same `copy_preset` entry. Select a whole instrument as
above. Include a `pad_map` for drum names that differ. The host keeps the
destination's insert chain unless you request `replace_effects: true`.
If the project changed on disk, browse it again before retrying.

To copy an exact window, use
`{"op":"duplicate_range","selector":"track(Keys).range(1:1,3:1)","at":"5:1","to_track":"track(Echo)"}`.
Omit `to_track` to stay on the same row. Use `project.range(1:1,3:1)` for
all tracks or `project.section(verse)` for a named window. Both
`duplicate_range` and `move_range` take the intersection with the half-open
window, even for placements that started earlier. Group disjoint transfers
in one batch. Keep whole-bar edits and other changes separate. A move keeps the portions
outside the window. Neither shifts unrelated placements. The destination
tempo and meter apply. A seven-quarter slice stays seven quarters even if
it spans a different number of bars.

To open a gap across all tracks, use
`{"op":"insert_bars","selector":"project.range(1:1,3:1)","at":"5:1","make_unique":true}`.
The source supplies the number of empty bars. To close a gap, use
`{"op":"delete_bars","selector":"project.range(5:1,7:1)","make_unique":true}`.
These operations shift following material. Boundaries must fall on bar
starts. Only these two operations accept `carry_clock: true`. With it,
insertion also copies the source tempo and meter changes. Deletion removes
the corresponding clock interval. The old downstream clock resumes at
the join.

Use `dry_run` to inspect a cut. To split an existing placement, authorize
`make_unique: true` on that change. The pieces can still share their clip.
A cut inside a held note may retrigger its attack. If a link or a detector
route cannot be preserved, the host refuses the edit.

To reorder a chain use a batch entry such as
`{"op":"move_effect","selector":"bus(room)","from":1,"to":2}`.
To remove an insert use
`{"op":"remove_effect","selector":"master","index":1}`.
Slots start at 1. For `preset(keys)`, the optional one-based `output` selects
a particular output chain and defaults to main. Apply at most one order
change per chain in a batch. The host follows each receiver when updating
automation, control links and detector routes. Named references keep their
labels. A stale base or an unresolved receiver prevents publication.
In the same batch you can remove or replace an automation clip or a
declaration that sends a sidechain to the deleted insert. The order of these
entries does not matter. A rewritten declaration must drop the old target
or select a different one. Changing only the envelope or the send level
would leave the old slot in use and the host refuses the entire edit.
Detach control links first.

For sample playback use a batch entry such as
`{"op":"sample_settings","selector":"placement(hit).pass(2)","make_unique":true,"changes":{"reverse":true,"gain_db":-6,"source_tempo":null}}`.
This isolates the second pass when necessary and keeps placement durations
and source files intact. Use `clip(name)` without isolation to update every
use of the definition. Ranges and instrument selectors are invalid here.
Omitted fields stay unchanged. Only `source_tempo` accepts `null` to clear
the value. Explicit zero gain in dB and false switches are preserved.
The other controls are `speed`, `stretch`, `invert`, `pitch_st`, `keep_pitch`,
`tempo_follow`, `formant`, `preserve_formants` and `bypass_processing`.

By default a timing change preserves the placement. A length mismatch on
the selected pass produces a warning. To move the end to the processed
sample boundary, put `fit_placement` on the operation itself, for example
`{"op":"sample_settings","selector":"placement(hit).pass(2)","changes":{"speed":2},"make_unique":true,"fit_placement":true}`.
Use `"changes":{}` to fit without a playback change. Fit needs a placement.
Select one specific pass of a repeated placement. Later placements keep
their starts, so shortening can leave a gap and lengthening can overlap.
The source range is cropped before processing. The placement offset uses
the processed clip clock. Fit measures the remaining duration at the
selected position, using cached decoded frames or the container's reported
frame count. Some compressed formats can report an approximate count.
If duration is unavailable the host refuses an explicit fit. Undo reverses
the playback change, isolation and length edit together.

To comp recorded sample passes, query `placements` with
`track(Vox).range(5:1,7:1,overlap)`. Take rows report `take_group`, one-based
`take`, track and placement mute flags, processed offset, trim, boundary
fades and any source crop in seconds. Select the pass in a project batch
using the revision, document start and content epoch from that query.

`{"op":"comp_take","selector":"track(Vox).range(5:1,7:1,overlap)","take_group":"verse","take":2,"crossfade_ms":15}`
uses take 2 from bar 5 up to bar 7. Explicit overlap includes passes starting
before the edit. The chosen pass must cover that interval exactly once.
Other groups and material outside the interval keep their existing state.
Optional `trim_db` replaces the chosen fragment's placement trim.

Omit `crossfade_ms` for a hard cut. A positive value fades both joins inside
the interval. It requires a single alternate fragment and one audible pass
extending beyond both ends. Choose a shorter fade if the two joins would
meet. Linked, looped or detector-sending takes and cuts through existing
fades require separate preparation. Use a fresh query before another edit
to the same placement. The host keeps the source definitions and all passes
in the project. One Undo restores the original placement lines.

To print audio in a saved Clip project, use one change in a project batch
with the current revision, document start and content epoch.

- `{"op":"consolidate","selector":"track(Hits).range(1,4)"}` replaces
  compatible sample placements with a single sample spanning their full
  lengths and any gaps. The range selects onsets. A repeat stays whole.
- `{"op":"bounce","selector":"placement(key)"}` creates a new track and
  mutes the original placement. `placement(key).tap(post_fx)` names the
  same boundary explicitly. Bounce also accepts a track selector. Sources
  can be sample clips, self-contained OpenSynth voices, built-in samplers
  with a direct audio file, or drum kits with sample layers. Each file
  must be readable. A missing layer blocks the print even if playback
  could skip it. The print includes supported built-in main-output inserts.
  Check `print.includes_port_inserts` before adding effects to the new clip.
  Insert sidechains, hosted inserts, external state and SFZ trees can block
  a print.
  Bounce includes the declared release by default. Set `cut_exactly` to true
  to stop at the last selected placement boundary.

For an earlier Bounce, choose one whole placement with a single instrument
on its main output. Use `.tap(source)` to capture the signal after placement
trim and before inserts, or `.tap(fx1)` to include the first insert. Inserts
from the next slot onward run once on a generated bus. The bus carries the
original output balance and sends. Check `print.tap`, `print.insert_bus` and
`print.remaining_inserts` in the receipt. A cut inside the chain requires
an output with no pre-FX send because that send needs the source signal.
The source cut can keep that dry send live with the remaining inserts.

Both print the common pre-fader signal. The new clip keeps the output mix
and routes live. Separate incompatible outputs first. A muted source, take,
group, explicit port or affected clip automation can prevent a safe print.
Choose up to 256 placements and 128 MiB of stereo float32 PCM per operation.
With `dry_run`, inspect `print.selected`, `frames`, `sample_rate` and
`tail_seconds` before rendering. On success `print.file` gives a project-relative
WAV under `media/`. `print.sha256` identifies the complete WAV, including its
header. A dry run returns neither field. Undo restores the previous
arrangement and keeps the file for Redo. A cross-folder Save As also copies
prints held only by the undo or redo history. If a recorded print has gone
missing or changed, restore the original file and retry the save.

Only the user can remove unused renders through a separate review and
confirmation in [Preferences](preferences.md). The agent cannot authorize
disk cleanup through an edit.

Redo and forward jumps in History check the size and SHA-256 of each
generated WAV they cross. A missing, redirected or modified file stops
the move before it changes the arrangement. Restore the original WAV at
`print.file` and retry with a fresh request ID. For a large jump, use
shorter steps if the verification limit is reached.

When you replace a sample clip's source, keep the previous file. **Save As**
to another directory collects project-relative audio needed to undo or redo
those edits. If a historical sample is missing, restore it at its original
path before retrying. An absolute reference still points outside the copy.
History tracks ordinary samples by path. Use a new filename for each take
to preserve the sound of earlier revisions.

For a null test, compare synchronized float WAV stems at
the same rate. A device-rate preview may synthesize at a different rate.

Give a `transform_notes` or `transform_points` entry its own `selector`
and nested `changes`, using the same syntax as a standalone transform.
When a transform needs to isolate a placement or repeat, pass
`make_unique: true` on that entry. Keep both `make_unique` and `event_base`
off the outer request. To preserve unrelated edits, read all targets at the
same revision. Include the matching guard on **every** batch entry.

| Change | Query | Field on the change |
| --- | --- | --- |
| Replace local events, transform notes or points | `events` | `event_base` |
| Replace or remove a declaration | `declaration` | `declaration_base` |
| Insert after a top-level declaration | `declaration` for the `after` selector | Put `insert_base` in `declaration_base` |

For example, query `{"op":"declaration","selector":"track(Keys)"}`.
Inspect `items[0].dsl` before replacing it. If the row is marked
`oversized`, query a smaller target. To insert a sibling, pass
`{"op":"insert","after":"track(Keys)","dsl":"@track Bass","declaration_base":"…"}`
with the returned `insert_base`. A conflicting target or insertion point
rejects the whole batch. If `declaration_base_scope` is `current_revision`
(project header, preset or bus), refresh the read after any intervening
edit before replacing or removing that declaration. Unanchored appends
and changes without a guard also need the current revision.

Except for an operation on a newly isolated preset, the host resolves
selectors against the original document. Use one
entry for a set of changes to the same owner. If a declaration edit and a
transform cover the same source, or declarations overlap,
`clip.overlapping_owners` identifies their one-based change numbers. A batch
accepts up to 16 entries and 1 MiB of arguments. The host validates the final
project and commits the batch as one Undo. Use outer `dry_run: true` to
validate the same batch without publishing. Both receipts report the number
of structural entries in `declaration_count` and transform entries in
`transform_count`.

Track shorthand and isolation can generate clip definitions.
`created_count` reports the number created or planned. A committed receipt
lists each generated clip in `created` with its name, ID, path and affected
placement count. A dry run reports the count. Use generated IDs after
committing. Split batches whose generated clip list would exceed 64 entries
or 64 KiB.

Each event transform takes 1–256 entries in an ordered `changes` array for one
instrument sequence or one automation clip. Use `op: "transform_notes"` with
`set_pitch` to change the written MIDI pitch of one chord member. Supply its
`event_id`, zero-based `member` and `pitch`. Use `scale_velocity` with a positive `factor` to scale
the matched notes and hits. It rounds to the nearest integer, with ties up,
and refuses values outside 1–127 unless you pass `clamp: true` on that change.

For a whole phrase, list changes in the order they should run.

| Change | Effect on selected events |
| --- | --- |
| `{"op":"transpose","semitones":-12}` | Shift all written pitches down one octave. |
| `{"op":"invert_pitch","axis":60}` | Reflect each current key around middle C. A key of 64 becomes 56. |
| `{"op":"velocity_ramp","from":48,"to":96}` | Set absolute velocities from the earliest to latest selected note or hit onset in clip time. Equal onsets share a value. A single onset takes `from`. Use 1–127 for both endpoints. Half steps round up. |
| `{"op":"reset_velocity"}` | Remove the velocity override so written dynamics or the instrument default take effect. |

The pitch operations leave drum hits alone. Written MIDI keys outside 0–127
refuse the edit unless the change requests `clamp: true`. Check
`clamped_events` for the number of affected events, counting a chord once.
Clamped keys must still pass the project checks for overlapping notes.
Rests and controllers stay in place. One edit reads each matched source event
once even if several passes play it. If an event written in seconds lands
on different beats in different passes, select one pass for a timed ramp.
Constant velocity and pitch changes still work across all passes.

For timing edits, use clip-relative musical values even when the selector
uses project bars. Select onsets once, then apply the changes in array order.
For example, use the following changes to tighten a phrase halfway toward the
sixteenth-note grid and leave a small gap between attacks.

```json
[
  {"op":"quantize","grid":"1/4q","strength_percent":50},
  {"op":"legato","gap":"1/32q"}
]
```

| Change | Effect |
| --- | --- |
| `quantize` | Use a positive grid measured from clip zero and an integer strength of 0–100. A tie goes to the later grid line. |
| `legato` | End each gate at the next distinct selected onset minus the gap. Use `0q` to join the notes. The last group keeps its gates. A nonpositive resulting gate fails. |
| `{"op":"shift_time","amount":"-1/6q"}` | Move attacks earlier by one sixth of a quarter note. Keep gate lengths. |
| `{"op":"stretch_time","anchor":"1q","from":"2q","to":"3q"}` | Scale the distance from the anchor and each gate by 3/2. The placement stays fixed. |
| `{"op":"reverse_time","start":"0q","end":"4q"}` | Mirror complete intervals. A note from 1q to 1.5q moves to 2.5q through 3q. The span must include every selected release. |
| `{"op":"humanize","timing":"1/32q","velocity":7,"seed":42}` | Vary each written onset and base velocity together across its chord members. Use an unsigned 32-bit seed. Timing offsets round to the nearest 1/480q. Set either spread to zero to preserve that property. |

Attacks stay inside the selected window. Timing does not move controllers or
rests. A placed event measured in seconds uses that pass's clock. An attack
that moves is written in musical units. To avoid ambiguity when repeats have
different tempo maps, choose a specific pass. Use `clamp: true` on
`humanize` to limit negative starts to zero and velocity to 1–127. The
selector still applies. The receipt lists `variation_seeds` in change order.
The journal retains the actual edited events for Undo and Redo.

Use `replace_event` with `event_id` and a single `dsl` line such as
`@0 [C4 G4] q mf` to rewrite the event at its existing explicit clip position.
Leave comments out of that line. The source keeps the original comment.
Later changes in the array act on the replacement.

Use `op: "transform_points"` to edit automation keys. Both `set_value` and
`delete` require an existing `point_id` in the selected range. For example,
`{"op":"set_value","point_id":42,"value":"35%"}` updates a key. An empty
range never creates keys on its own. To add one explicitly, pass
`{"op":"insert","position":"2q","value":"35%"}` in `changes`. Supply the
position relative to the clip, without the `@` prefix. A time in seconds
requires a placement clock. The new key must lie inside the selected window,
including the start and excluding the end. To insert the right boundary key,
extend the window or select the entire clip. Read again for new point IDs.

To move an existing point, pass `{"op":"move","point_id":42,"position":"3/2q"}`.
The new point stays within the selected window and between its neighbors.
To change the segment leaving the point, pass
`{"op":"set_curve","point_id":42,"shape":{"curve":"smooth","tension":0.5}}`.
Use `shape: {}` to clear point overrides. For an explicit Bézier segment,
pass `shape.bezier` as unit coordinates `[x1,y1,x2,y2]` in left-to-right order.
A move and a curve change on the same point can share a call. Inspect
`transform.point_neighborhoods` for before and after anchors, including the
adjacent points. The receipt shows up to eight neighborhoods. Query the lane
again if `point_neighborhoods_truncated` is true.

An edit to a shared `clip(...)` changes its definition for all uses. A
`placement(...)` selector without a range or a pass targets the whole
placement and transforms each matched source event once across its repeats.
Use `.pass(n)` to target one repeat. A narrower arrangement range must
resolve to a single pass and sequence. When the edit needs a split or an
independent clip, authorize it with `make_unique: true`. When a single
placement transform returns `transform.readback_selector`, pass that value
directly to a fresh events query to get current event or point IDs. For
example, selecting the second pass may yield
`placement(153).instrument("voice").range(5:1,7:1)`. A track can hold many
clips. Only a clip or placement accepts `.instrument(...)`. The range or
section comes last. `dry_run: true` validates the same request and reports predicted changes
without publishing an edit or adding an undo entry.

### Compare alternatives from one parent

Use a saved Clip conversation for an A/B trial. Read the project's exact
`base` from `project_get` or `project_dsl`. Send it to `trial_prepare` with
arrays `a` and `b`. Each array contains declaration changes in the same
format as the `changes` of an `edit` batch. Give each candidate at least one
change and use up to 16 changes across the pair. Both candidates start from
the same live source. Keep the returned `trial_id`.

Use `trial_compare` with the ID and `start` and `end` in project seconds.
Choose up to eight seconds within the first 120 seconds. The default tap
is `master`. `track(Keys)` captures the visible row's output,
`bus(room)` captures the processed return and
`detector(bus(room).fx1.sidechain1)` captures the summed detector input.
Read `comparison` for the aligned native-frame measurements and `listening`
for the two level-matched WAV excerpts. The excerpts use stereo at 24 kHz
by default. `channel` and `clip_sample_rate` change the listening copy.

After listening, send `trial_adopt` with the ID, `candidate: "a"` or
`candidate: "b"`, and the current `expected_revision`. Submit adoption on
its own. The host checks the current base, media and edit permission and
publishes one Undo entry. Use `trial_discard` with the ID to release the
alternatives while leaving the project and its history intact.

Keep one active trial per project installation. It expires after ten minutes.
Each source may contain up to 512 KiB. A trial supports up to 32 authored rows,
32 physical render tracks, and 32 project-relative linked WAV files totaling
up to 32 MiB. Use self-contained built-in instrument state and a native rate
of at most 48 kHz. The host checks the tap, rate, musical clock and render
settings. Changes to the parent or its linked bytes require a fresh trial.
An unverifiable device, dependency or tap causes refusal. The comparison
excerpts are transient. See the
[terminal example](terminal-sessions.md#compare-alternatives-from-one-parent).

## What the panel may call

`ToolId` metadata decides what the panel may call, whatever the transport. The
panel advertises only the enabled tools, plus `edit_subtree`, `plan_update` and
`ask_user`. When it refuses a tool, the refusal gives the reason the tool is
excluded.

The panel excludes these tools:

- Tools that read or write an arbitrary file path or list filesystem paths:
  `project_open`, `project_save`, `midi_import_preview`, `midi_import_apply`,
  `midi_export`, `plugins_save_state` and `sampler_assets`.
- `project_new`, because it replaces the current session.
- Process-level plugin work and native windows: `plugins_scan`, `plugins_load`,
  `plugins_open_gui`, `plugins_close_gui` and `plugins_has_gui`.
- Writes to the app's content catalogue and SoundFont folder:
  `content_library_register`, `content_library_remove`,
  `content_library_rescan`, `soundfont_install` and `soundfonts_remove`, along
  with the network refresh `plugin_index_refresh`.
- Host audio configuration and device-level mute: `audio_devices`,
  `audio_config`, `transport_mute` and `transport_unmute`.
- Unbounded renders: `render_offline` and `render_stems`. Use `render_range`
  instead; with `stems: true` it covers the same ground for a window.
- Whole-subtree replacement through `project_edit`, which must go through the
  `edit_subtree` proposal.
- `sessions_delete`, which removes a saved conversation.
- `system_capabilities` lists the external audio formats this host can render in `plugin_formats`. Use the plug-in inventory to check whether a particular device is installed. A format listing does not guarantee a working license, compatible architecture or editor.

## Toolsets

A conversation can narrow the panel's tools to named sets. A set is a list of
tool names. The conversation offers the union of the sets you select, so
deselecting a set removes its tools from both the advertised list and the
request.

The bundled sets partition the whole panel surface, so every panel tool can be
reached. `~/.opencompose/ai/toolsets.json` adds sets of your own; it may not
redefine a bundled id. If that file is broken, the panel still opens with the
bundled sets and logs the problem. A selection can only narrow the policy: an
excluded tool stays excluded even when a set names it.

In Clip projects the agent starts each turn with the eligible definitions for
`query`, `edit`, `project_extract`, `edit_subtree`, `project_insert` and
`audition_range`. It can page a long result with `read_toolcall`. When more
tools are available, `lookup_tools` lists their names. Calling it with
`{"names":["audio_compare"]}` loads the comparison schema for the next
request. The agent still needs to call the comparison tool.

The starting `edit` schema covers individual pitches, event lines, velocity
scaling and automation points. Call `lookup_tools` with `{"names":["edit"]}`
to see other phrase changes and batch arguments. The full definition
replaces the compact one until four other tools displace it or the turn
ends. For one variant, call `lookup_tools` with
`{"names":["edit"],"op":"transform_points.insert"}` or
`{"names":["query"],"op":"effective_automation"}`. The response includes
an `example`, and the next provider request includes that variant's schema.
The next successful lookup clears the focus. Replace example IDs and guards
with your current query values. Use qualified names when `op` is ambiguous,
for example `batch.insert` and `transform_points.insert`. The same grant
and argument checks apply on each call. In a terminal, use
`session schema edit --op transform_points.insert` for the same projection.
Omit `--op` to retrieve the full tool definition.

To change the starting list, set `clip_resident` in the same file and restart
the host. For example, `{"version":1,"clip_resident":["query","edit"]}`
keeps just those two project operations ready if the selected sets allow
them. An empty array defers all project operations. Omit the field for the
default list. The host reads up to 1 MiB of configuration.

## Skills

A skill is a short reference note the model reads when it needs it. The bundled
skills are compiled in, and `~/.opencompose/ai/skills/<id>.md` adds your own; a
user skill may not redefine a bundled id. The index carries no note bodies.
`list_skills` returns each skill’s ID, title, category, version, source and
guidance on when to read it. `read_skill` returns the note and its referenced
panel tools. In a clip project, this list respects the workspace and the
panel’s selected toolsets. Shared notes flag steps to skip when their tools
are unavailable.

When a refusal is one that a bundled skill explains, the answer carries
`"skill": "<id>"` beside the error, so the caller can read the note on how to do
the task. The error text stays the same.

## Transactions and revisions

Every mutation accepts `expected_revision`. If it does not match, the call fails
and newer work is left in place.

- `transaction_begin` snapshots the project, the DSL text, the dirty flag, the
  file path and the undo mark, and returns the base revision.
- Inside an open batch, mutations do not publish revisions one by one, and
  `expected_revision` accepts the base revision for every call in the batch.
- `transaction_commit` publishes a changed batch as one revision and one undo
  entry. A clip batch that returns to the starting source can still advance
  `content_epoch` with the same revision and no new undo entry.
- `transaction_rollback` restores the starting document and history. Rolling
  back changes can advance the revision so stale guards fail.
- A failed mutation changes nothing and keeps the batch open. `dispatch`
  returns the error as the call's result, and the edits before it stay in the
  batch. A batch that a client owns directly is discarded only by an explicit
  `transaction_rollback`; a failed commit leaves the batch open for its owner.
  A panel or headless turn commits its own batch on every ending, including a
  cancel or a stop.
- Saving, redo and desktop history controls are available after the batch
  closes. The batch owner can use `undo` to rewind a working edit.

For clients attached to the desktop, closing a transaction publishes the
document change to the editor. These events use the
[desktop edit publication contract](components/oc-gui.md#desktop-edit-publications).
The HTTP and MCP tool responses keep their own schemas.

The full contract, including what an agent may assume about a render that
finishes after an edit, is in [Agent feedback loop](agent-loop.md).

## Credentials

The server binds `127.0.0.1` on port 38642, or on the first free port among the
next twenty. `OPENCOMPOSE_AGENT_PORT` changes the base port.
`~/.opencompose/agent.json` holds `{ "port", "token", "pid", "version" }`.
Send the token as `X-OpenCompose-Token: <token>` or
`Authorization: Bearer <token>`.

The credential belongs to one process and is never written into a project or a
log.

## The panel's provider path

`POST /ai/complete` runs one provider turn through the encoder the panel uses.
The body is `{provider, messages, tools?, max_tokens?}`, and a successful
answer is the decoded wire message with `"ok": true` beside it.

A failed turn answers with the HTTP status of its failure class and the body
`{"ok": false, "error": "<message>", "kind", "retryable", "reauth"}`:

| Status | Meaning |
|---|---|
| 400 | The request is malformed. |
| 401 | The provider rejected the credential. |
| 403 | The provider denies the model. |
| 409 | The saved provider or endpoint needs fixing. |
| 429 | Rate limit. |
| 502 | The reply is unusable or truncated. |
| 503 | The provider timed out or is unreachable. |

`error` stays a plain string, so a caller written before the failure classes
keeps working. `retryable` says whether sending the same turn again can
succeed, and `reauth` says whether the operator has to sign in again. The
endpoint never logs the request or the credential. Keys are kept in the OS
credential store and never in the project; provider setup is described in
[AI assistant and agent API](manual/agents.md).

## Adding a tool

1. Add the identity and its metadata in `tool_registry/identity.rs`.
2. Add its `ToolSpec`, with the input schema, in `tool_registry::catalog`.
3. Add the `ToolId` arm in the exhaustive match of `agent_api::dispatch`.
4. Set panel visibility in the identity metadata. An excluded tool needs a
   reason.
5. Add the `ToolId` to the bundled toolset that owns its area.
6. If the tool changes what a user can ask for, describe it in
   [AI assistant and agent API](manual/agents.md). `scripts/check-docs.sh` fails
   when a page names a tool the catalog does not have.
