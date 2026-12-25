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

With `alignment: "project_clock"`, `audio_compare` requires synchronized render
artifacts and compares their complete native frame spans. Read `project_clock`
for clock and source metadata. `alignment.measured_lag_samples` is positive
when the candidate is late. The applied shift is zero. When the lag evidence
is unavailable, the measured lag is null.

When the panel abbreviates a large report for the provider, the bounded
`measurement_validity_preview` carries selected measurement statuses and
the score summary. To inspect the full band rows and score components,
read the raw tool result or page it with `read_toolcall`.

Call `audio_analyze` with `stereo_evidence: {start: 0, duration: 1}` for signed
stereo measurements on a passage up to four seconds. Read the
`oc.audio_stereo_evidence.v1` report in `stereo_evidence`. It provides the
native channel provenance, source-frame spans, band coverage and per-window
readings for level difference, phase, coherence, mid/side power and mono-fold
loss. The panel's `stereo_evidence_preview` includes band coverage and one
example frame when the report requires paging. [Stereo measurement definitions](agent-loop.md#2-audio_analyze--numbers-instead-of-guesses)

## The catalog

<!-- tool-registry: mcp=131 panel=103 -->

The catalog has one entry per MCP tool. The built-in panel adds three
panel-local tools whose handlers live in the agent loop and not in `dispatch`:

- `edit_subtree` proposes a subtree replacement for you to accept. In a turn
  with nobody to ask, it applies the replacement in that turn.
- `plan_update` records the conversation's goal and plan.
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

## Edit receipts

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
   ID is 2. Use `project_insert` to append or insert new top-level definitions
   without rewriting `project`; it returns the newly allocated target IDs. Use
   `project` only for a complete replacement.
3. Editing a shared definition updates every use. To change one placement,
   call `clip_operation` with `action: "make_unique"`, `name`, `placement_id`,
   `expected_revision` and `expected_content_epoch`. Read the copied
   definition's ID before editing it. To move a placement, use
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

A complete replacement for `project` follows. The track plays two passes.

```ocp
@ocp "0.1.0"
@project "First pass"
  tempo: 110
@preset keys | source: builtin, plugin: "builtin.open_synth"
@clip line
  - voice | preset: keys
    C4 q
    @2 [E4 G4] h mf
@track Keys
  clip: line [1:1 - 2:1], x2
```

The desktop provides visual editing (Clip Editor, Presets, Drum Pads, Mixer
with 34 built-in devices, Tempo/Meter lane, and Markers) alongside DSL source
editing. The panel groups clip edits in a batch and offers `undo`.
External clients can also call `redo` outside a batch. A read in the same
model reply as an edit cannot refresh a stale proposal. Read the current
project and use that result in the next reply. `GET /ai/tools` applies the same workspace and tool set filters
as the panel. The full MCP catalog remains discoverable, and legacy score-only
tool requests return a refusal.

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
