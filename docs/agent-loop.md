# Agent feedback loop

The agent surface is one catalog in
`crates/oc-gui/frontend/src-tauri/src/tool_registry.rs`. The external MCP
server and the built-in AI panel both read it, so every tool below has the same
name, JSON schema and handler on both surfaces (`agent_api::dispatch`). The
panel additionally applies its exclusion policy; the range render, audition,
analysis, compare, transaction and plugin program/state tools are enabled in
the panel.

The panel enables catalog tools according to its policy and adds its local
`edit_subtree`, `plan_update` and `ask_user` tools. Tool sets and the active
workspace narrow the offered list. See the [clip workflow](agent-surface.md#clip-projects)
and [terminal sessions](terminal-sessions.md#clip-mode-session-tools) for the
authored clip operations (`project_insert`, `clip_operation`, `audio_reference_attach`,
and scoped `project_edit`).

The Clip agent loop snapshots the allowed tools at admission. It sends a
[small initial set](agent-surface.md#toolsets) plus a directory grouped by
family. The loop handles `lookup_tools` itself. One lookup accepts one to four
names. A failed lookup leaves the set unchanged. A successful lookup changes
the next request and its context estimate together. The text protocol also
returns the requested definitions in the result. The last four additional
definitions stay available until the turn ends or newer lookups replace them.
For a single `query` or `edit` variant, provide one name and `op`. The host
projects the registry schema and reachable definitions for that variant and
returns a validated example. The next successful lookup clears the variant
focus. The same projection serves named terminal schema queries.

The session records the full allowed set for change notices. Loading a schema
never grants execution rights. The dispatcher checks each call, even when the
model knows a name without a lookup. Score turns retain their full tool list.
Pass the `tool_call_id` from a truncated preview to `read_toolcall`. Previews
and pages use bounded labels, with `sha256:` aliases for long or opaque IDs.
Older raw IDs still work outside that namespace. Signed provider messages
retain their original IDs for pairing. The newest
matching answer in the current conversation owns paging, even when it lacks
a stored result or its tool is deselected. The cache and saved store use the
session and result hash.

Use `effects_set_bypass` for a reversible comparison of an existing insert.
Read its original bypass state and chain index with `project_extract`. Pass
the target, zero-based index, bypass state and current revision. Restore the
original state after the comparison. The effect and its parameters stay in
the chain.

After installing a managed separator through `plugin_pull`, pass its catalog
ID as `runtime_id` to `separate_stems`. The call requires that verified
runtime and reports its ID, version, method and output files. An unavailable
runtime or failed separation returns an error so another provider or the
approximate band split cannot be mistaken for the requested runtime.
External separator processes have a 30-minute deadline. A timeout discards
that run's partial files and leaves previous external runs available.
Stop in the AI panel also cancels its active external separator process.
Each split writes a fresh subfolder in the output directory. Use the returned
stem paths to find its files after a retry or an automatic fallback.

## Continuing a tool round

The agent saves normalized tool calls and keeps their opaque signatures in
the assistant message's provider state. Chat Completions restores them by
call ID only for the same provider entry, resolved endpoint, protocol and
model. Steering follows the complete batch of tool results. Reopening the
conversation preserves both the signed round and its saved audition.

A gateway may accept text and tools while refusing audio attachments. An
explicit refusal stops the round with a message about the endpoint. Choose
an audio-capable route before retrying. The host keeps the audition local
and never reroutes it to a different service on its own.

The session list and retention policy order conversations by the saved
update time, breaking ties by ID. Each application process advances its
session timestamps by at least one millisecond per update, even when the
clock moves back. Independent hosts compare persisted times and IDs.
Journal entries keep their original wall time. A new conversation reserves
its own directory before writing history. A collision retries with a fresh
ID and leaves the existing session intact.

## Headless agent host

Set `OPENCOMPOSE_HEADLESS=1` when starting the native application to run its
loopback agent server without windows or WebViews. Headless hosts do not
participate in desktop single-instance forwarding, focus requests or operating
system document-open events. Opening or closing a desktop window therefore does
not control a headless host's session.

Headless startup serves cached plugin metadata, or built-in metadata on a cold
profile. It does not automatically instantiate every installed plugin to refresh
the browser inventory. Format-qualified plugin requests resolve their selected
module; use `plugins_scan` when you explicitly want a complete native scan.
Creating, opening or saving a project in this mode also leaves hardware output
closed. Offline render tools do not require a playback device; explicit
transport commands can open one.

Give each concurrent host a separate `OPENCOMPOSE_CONFIG_DIR`. This directory
owns its configuration and private `agent.json` endpoint; it does not
automatically inherit another profile's provider settings or credentials.
`OPENCOMPOSE_AGENT_PORT=0` requests an available port, recorded in that endpoint.
For a saved headless conversation, open the project and call `sessions_new`
with a title. If the host has selected a workspace such as `songs` and opened
`songs/set/song.ocp`, omit `project` from `sessions_new` to keep the conversation
in `songs`. Passing the file explicitly creates the conversation in `songs/set`.
To reuse a saved conversation, select its original workspace and open the
exact project file. Send both `session_id` and the absolute `project_path`
on each `POST /ai/complete` request and each `/call` envelope. Tool calls then
use that conversation's ownership, including access to its attached audio
references and saved renders. A `/ai/complete` or `/call`
request's project transaction stays the client's own: an AI panel working in
the same conversation cannot join, commit or recover it, and each committed
edit is published to the window like any other external edit. The file must be
open in that host and the session must belong to its workspace. A conversation
is bound to one project file; the `project_path` on a request must name that
file as well as the open one. A conversation bound to another file refuses the
turn with 409 `kind` `session_binding`, and a headless caller has no way to
rebind it: start a new conversation for another project. Requests save incoming
tool results, audition media and the provider reply through the same
conversation store as the AI panel. Keep saving the same project path; copies
for checkpoints do not change the session's working file. Omitting both fields
keeps the request ephemeral.
Malformed messages are refused before the conversation is changed. If a
provider reply arrives but cannot be saved, the response still contains that
reply and a `session_warning`; do not repeat a paid request merely to recover
from a transcript write failure.
A binding that names a conversation or project this host does not have open,
or a conversation bound to another project file, answers 409 with `kind`
`session_binding`, before any provider call. The refusal carries a typed
`detail` with `kind` `binding_mismatch` and both canonical paths. A `/call`
envelope with the same wrong binding answers that same 409 typed envelope
instead of dispatching the tool. A local conversation-store failure answers 500
with `kind` `session_save`.

A conversation's project binding is durable conversation state, not a field
each request may choose. An unbound conversation binds to the open project on
its first turn. A rebind in the panel (opening another file, or sending from a
conversation bound to another file), and a project move, record a pending
binding; the next admitted turn writes one typed `project_bound` host
notice before the person's message, telling the model which file edits apply
to. A fold or a compaction keeps the newest binding notice, so the model never
interprets later paths against a file the conversation left. A conversation that
is running a turn keeps the binding it started with: a rebind is refused until
the turn ends, and the loop checks that the open project is still the bound file
while holding the same project lock it opens the turn's batch under. A file
opened in that gap therefore receives no batch, and no edits authored as that
conversation.

After its first turn, a conversation also reads what changed in its bound
project since its previous turn started. Preparation saves the conversation's
mark on every turn path (the panel, `ai_chat` and `/ai/complete`), in the same
store write as the notices, so consecutive headless turns do not repeat an old
notice. The next admitted turn compares the project's edit-history cursor with
the saved mark and writes one typed `outside_changes` host notice before the
person's message. The notice names the entries other authors made, newest first
and at most eight, how many more exist, how many steps undo moved back, how many
of the conversation's own edits a person undid or replaced, and whether the
history was rewritten so earlier entries are gone, or only pruned by history
cleanup. It is model context, so a fold may drop it and the transcript does not
show it. The notice is skipped on the first turn and when a
`project_bound` notice already explains a file boundary.

Before each turn, the backend compares the tools the turn offers and the
permission mode it runs under with the surface the conversation last saw. The
first turn records that surface silently. A later turn whose surface differs
writes one typed `tool_surface` host notice before the person's message. The
notice names the tools added and removed, in sorted order, and the permission
mode it moved from and to when that changed. It tells the model not to call a
removed tool again. A fold or a compaction keeps the newest tool-surface notice,
so the model never calls a tool the turn does not offer.

The conversation's goal and plan are typed `session_state` rows rather than
prompt text. `plan_update` is a panel-local tool in the `dsl-edit` set: it takes
an optional `goal` (a string, or `null` to clear it) and optional `items`, each
with `text` and a `status` of `pending`, `in_progress` or `done`. The loop
validates the bounds, writes one row for each changed part as a round delivery,
and answers `{"status": "ok"}`. The newest goal row and the newest plan row are
the current state, so a rewind drops their effect and a fork copies it. Every
request carries one short derived row after its system rows naming the current
goal and plan; the loop rebuilds it after a `plan_update` call and never saves
it. A fold keeps the newest goal and plan rows. A saved summary preserves
state at the prefix boundary and keeps later changes in chronological order.
An external client owns its own goal, including when bound to the same project.

Each plan item can include `evidence` with up to two `references`, with eight
across the plan. A `tool_result` reference takes the tool `call` ID and an
optional `result_sha` from the prior context. Use the hash when it appears in
the historical reference. Tool results expose a bounded `evidence_call` to
use as the call ID. A `native_audio` reference takes the exact
`reference` the host issued. Only results and references visible in a prior
request can support an update, including structured summary evidence. A result
from a sibling call in the same reply becomes visible in the next request.
An unrecognized, ambiguous or unauthorized citation refuses the entire update.
The host binds a saved receipt citation to its result hash. A summary needs
the originating tool identity to authorize a new receipt citation. A native
audio citation uses the originating tool recorded by the session's grant,
including after compaction. The tool must be enabled when adding the citation.

An item can also carry `judgment` and `rejection_reason`. These are agent
notes, bounded to 200 characters each and 800 characters across the plan.
The derived row labels earlier commit receipts, provisional results, unknown
outcomes and historical references. Resolving the plan verifies up to 1 MiB
per audio citation. A larger file is checked for presence and size, with full
verification deferred until access. A missing file leaves a historical
reference. A commit receipt describes the original operation, and its effect
can change through later edits or Undo. Plan status and listening judgments
express the agent's assessment.

`POST /ai/turn` runs one whole agent turn on the same backend loop the panel
uses. Its body carries `provider` (required, non-empty, at most 100
characters), `messages`, `session_id` and the absolute `project_path` (both
required and bound as for `/ai/complete`), and optional `toolsets` (at most 64
names), `label` (at most 200 characters) and `request_id`. `messages` holds up
to eight system messages and at most one message of the person, last; history
comes from the saved conversation, so a tool result, an assistant message or a
host message kind is refused with 400 `request`. The person's message carries at
most four attachments, each a valid descriptor. `request_id` names the turn (up
to 96 letters, digits, `-`, `_` or `.`); without it the host picks one. A named
turn can be steered with `POST /ai/steer` and stopped with `POST /ai/cancel`
(`{request_id, session_id}`; 409 `not_running` when no such turn runs). The
route requires the same token as the other routes. Nobody attends a headless
turn: a `Confirm` call is refused with a readable result and the turn
continues, a validated `edit_subtree` applies in the turn, and the session's
permission reads as `write`. The turn's batch owner is
`turn:<request_id>:<conversation>`, so a `/call` client bound to the same
conversation cannot join, commit or roll it back. The answer is the turn's
outcome JSON with `ok`. The window hears the document once the batch closes, as
for any external edit.

The store belongs to `OPENCOMPOSE_CONFIG_DIR`. A private profile's sessions do
not appear in the default desktop profile. Use the intended profile when you
want to continue the conversation there.

Stop the host before removing its profile. Headless mode still uses the native
application event loop; it is not a standalone core daemon for systems without
a window-system session. Audio playback tools can use hardware output, so
offline workflows must use render and audition tools rather than transport.

## Import aligned WAV stems and MIDI

Save an empty destination project and stage the exports in a real `handoff`
folder beside its project file. Export each WAV from the same start, including
any leading silence. Read the current revision with `project_get`, then call
`import_aligned_stems` with the relative paths and that revision.

```json
{"paths":["handoff/Drums.wav","handoff/Vocal.wav","handoff/Notes.mid"],"expected_revision":3}
```

The tool accepts 1–64 mono or stereo WAVs, up to 2 GiB total, and one optional
MIDI file up to 8 MiB. WAVs are copied into project media and start at 1:1 at
source speed. Imported stereo tracks use `pan_law=balance` to retain the file
level at center, even when its channels are identical. MIDI sets the tempo
and meter, retains key-release note lengths
and separate CC64 per channel, and starts muted. Without MIDI the destination clock is used. The result reports the revision,
stem count, number of timestamped WAVs, MIDI track count, and any MIDI import
warnings. When Broadcast WAV start timestamps disagree, import stops and asks
for common-start exports. Missing timestamps leave the common origin
unverified. Matching timestamps only describe the headers. Use
`audio_clips_list` and audition common landmarks to verify the alignment.

The tool refuses absolute paths and paths that resolve outside `handoff`.
Use the **File → Import Aligned Stems** picker for files elsewhere. A stale
or failed import cleans its partial copies. A committed import is undoable
and retains its project media for redo. Rolling back the owning transaction
removes its copies and leaves the staged files available.

## Hand off MIDI without stems

In a saved project, read the revision with `project_get` and call
`midi_export_handoff`. The export accepts the standard MIDI track selection
and format options. It returns a relative path such as `handoff/project.mid`
and the export loss report. It creates a new file on each call. Commit any
open transaction before exporting. In the AI panel, start an export turn after
the previous edit turn finishes.

To import, stage one `.mid` or `.midi` file in the receiving project's
`handoff/` folder and call `midi_import_handoff` with its relative path and
the receiving revision. The import limit is 8 MiB. Key-release note lengths
and CC64 automation remain separate, with one imported track per source
track and channel. Empty projects take the MIDI tempo,
meter and key maps. Projects with tracks or sections keep their own clock.
An import joins an open transaction owned by the caller and rolls back with it.

## Applying an edit: one write path

`edit_subtree` is the one write path that replaces a whole subtree. It validates
the candidate first, so a replacement that cannot apply never reaches a person.
Then the conversation's permission decides what happens:

* **Require approval.** The card asks before the replacement runs and shows the
  change as a diff row. An approved replacement applies in the turn's batch.
* **Autoreview.** The loop records the diff row and applies the replacement.
  After any reviewed mutation it compares the document just before the call
  with the one after it, and takes the call back as one undo step only when
  the call moved the revision and introduced an error, the project is still at
  the revision it wrote, and the error is not one the project already had.
  Errors are compared without their line positions, so an edit that only moves
  an existing error, such as a missing sample below an added track, is not
  blamed for it.
* **Write.** The replacement applies directly.
* **Nobody to ask.** A headless turn applies a validated replacement in the turn.

Applied replacements are one undo entry within the turn's batch. A replacement
that does not parse or names missing media is refused without touching the
project. An applied edit moves the document the turn is checked against, so a
second replacement in the same turn is validated against what the first one
wrote.

In authored clip documents, replaceable paths use target IDs from
`project_get`: `project`, `clip:<id>`, `placement:<id>`, `instrument:<id>`,
`preset:<id>`, `effect:<id>`, `track:<id>`, `bus:<id>`, `master`, and
`sections`. Use `project_insert` to add new top-level definitions without
rewriting `project`. Anchor the insertion with `before` or `after` and a live
track, clip, preset or bus path, or omit both to append. Use
`clip_operation` for single-placement `move`,
`make_unique`, `mute`, `unmute`, `trim`, `split`, or `duplicate`. Extract and
replace take the same path language, so `project_extract` reads exactly what
`edit_subtree` or `project_edit` replaces.

Every replacement is validated before anything is written: it must parse into
the addressed subtree, the media it declares must exist under the project
directory, and it must not add an error `oc_dsl::validator` would make a render
refuse (a gain point in dB, a bus route that names nothing). The
error text is the validator's own, so a replacement the renderer would reject
never reaches the project or the undo stack.

This document is the contract for the feedback-loop pieces: render a window,
measure it, compare two mixes, edit atomically, and export a full song.

## 1. `render_range` — a window of the full mix

| Argument | Type | Meaning |
|---|---|---|
| `path` | string | Output master WAV (required) |
| `start` / `end` | number | Window in seconds, `[start, end)` |
| `start_bar` / `end_bar` | integer | Window in notated bars, `[start_bar, end_bar)` |
| `tracks` | integer[] | Zero-based track positions in project order. Omit for the full mix |
| `exclude_tracks` | integer[] | Zero-based track positions to exclude from the mix |
| `clip_id` / `placement_id` | integer | Isolate one clip or placement (omitting `start`/`end` auto-windows to the target) |
| `instrument_id` / `output_id` | integer | Narrow rendering to one instrument or output port |
| `dry` | boolean | Bypass track/bus/master inserts while preserving sidechain detectors |
| `stems` | boolean | Write each visible track’s combined source taps as one WAV |
| `bus` | string | Write one bus's processed return instead of the master mix |
| `float_wav` | boolean | Write 32-bit float WAV to a `.wav` path |
| `preRoll` | number | Wall-clock plugin warm-up (0–600 s, default 0) |

Provide exactly one of the seconds pair or the bar pair; mixing or omitting
them is an error. A `bus` tap keeps the whole graph running, so a track that
feeds a sidechain key still ducks the return being observed; it cannot be
combined with `tracks`, and an unknown bus name is refused. A bus tap captures
stems for its one render, so it does not publish the range cache: the next plain
window renders again instead of reusing a cached mix. Bars are one-indexed and resolved through the project clock
(tempo and meter maps). Section `repeat` is not unrolled for bar lookups, so
use seconds when the arrangement repeats a section.

Result:

```json
{
  "path": "/tmp/chorus.wav",
  "start_s": 48.0,
  "end_s": 72.0,
  "sample_rate": 48000,
  "frames": 1152000,
  "duration_s": 24.0,
  "tracks": [0, 1, 2],
  "stems": [{
    "track_index": 0,
    "name": "bass",
    "path": "/tmp/chorus.track-00-bass.wav",
    "pre_encode": {"peak_dbfs": -6.0, "true_peak_dbfs": -5.8, "above_full_scale": false, "clipped": false}
  }],
  "pre_encode": {"peak_dbfs": 1.9, "true_peak_dbfs": 2.1, "above_full_scale": true, "clipped": true},
  "cache_hit": true,
  "window": null
}
```

`sample_rate` is the app's configured output rate (`audio_config.sample_rate`;
44.1 kHz on the default build), not a project setting and not the exporter's
rate. It is the rate the window was rendered at, so the WAV header and
`frames / duration_s` always agree with it. The window is the
pre-normalisation mix: `ocp render` and `render_offline` apply a project
`loudness:` target, `render_range` does not.

The mix and each stem report their sample peak and estimated true peak in
`pre_encode`. Silence has null peak values. `above_full_scale` means a sample
exceeded full scale. `clipped` reports whether the selected encoding clamped
those samples. Set `float_wav: true` to preserve them for inspection without
changing the project export settings. The encoder still refuses any output
whose sample peak exceeds +6 dBFS.

`audition_range` accepts the same override for its saved full-rate file, and
its `pre_encode` report describes that full window. The inline listening WAV
keeps its existing integer format and may be shorter than the saved window.

### Synchronized range capture

In a clip project, set `stems: true` and `float_wav: true` and omit `bus`,
track selectors, targeted selectors and `dry`. One offline graph pass renders
the mix and visible-row taps at the full configured sample rate in stereo
32-bit float WAV. `manifest_path` names the adjacent `<mix.wav>.range.json`,
and `manifest_sha256` binds the response to its exact bytes. Each WAV has an
adjacent `.clock.json` sidecar that binds its samples to the capture, document,
revision and content epoch. Use these WAVs for project-clock comparisons.

Seconds are rounded to the nearest native frame. Requested and realized spans
are half-open, and file frame zero corresponds to the realized start. The
manifest records how much of the timeline ran before the range, the requested
wall-clock plug-in preroll, the graph's reported effect tail and any zero
padding beyond the available audio. The mix removes the shared graph latency
and the master inserts' reported latency. Track taps identify the removed
upstream latency, the applied manual offset and the maximum outgoing route
delay. Captures with external media or processor state qualify their
dependencies within the capture.

Each row has an authored owner ID and a visible index. The listed outputs
retain their authored clip, placement, instrument and port identities where
available. Rows with no captured output carry an absent or muted state. A
captured zero signal carries a silent state. A row tap can precede bus inserts
or combine several source outputs. Its attribution limits flag bus routing,
sidechain feeds and uncaptured additional ports. Row taps have
`mix_sum_member: false`. See [the export format](export-format.md) for the
files that sum to pre-master.

### Semantics

* **Exact slice.** In a standard full-mix render, the output is sample-for-sample
  `full[start_sample..end_sample]` of the full render, including bus/master
  effect tails and notes that started before the window. Tests pin this for a
  project with a stateful master reverb.
* **Cache reuse.** `render_range` keeps a full render keyed by the project's
  content key and sample rate in `AppState::range_cache`. A clean cache is
  copied and sliced without synthesising or decoding anything
  (`cache_hit: true`); the cached mix is not replaced. A stale or missing cache
  is rendered fresh, so the first window after an edit costs one full render;
  later full-mix windows of the same state are pure slices. A subset window
  cuts the cached timeline instead of re-mixing it (see "True slice" below).
* **The cache follows the state it rendered.** The content key moves on every
  edit, including an edit made inside an open transaction, so a window rendered
  there is the transaction's working state and never the pre-batch mix. The
  commit publishes a new key and the rollback restores the pre-transaction one,
  so a window rendered inside the batch is not reused afterwards and the
  pre-transaction render becomes available again. A window inside a transaction
  therefore costs one full render; ordinary renders keep the cache.
* **Determinism.** The same project, sample rate and cache state produce
  byte-identical windows. Samples beyond the rendered length are zero, never a
  re-render.
* **`cache_hit` means what it says.** It is true whenever an already clean
  cached render answered the request: a full-mix slice, a subset window served
  from post-FX snapshots or re-processed from the cached source buffers, or
  silence past the cached horizon. It is false only for a cold cache, where the
  request had to synthesise its sources. `window` names the finer path.
* **No project lock while rendering.** The project, audio settings, CLAP
  instance forks and content key are captured under the state lock, which is
  released before any audio work. A second mutex serialises range renders so
  they cannot interleave cache updates. A render that overlaps an edit is not
  stored (the content key changed).
* **Track selection.** In clip projects, `tracks` refers to the visible rows
  in the order of `project_get`’s `authored.project.tracks` array. Each selected
  row includes all its placements and instruments. Other rows stay out of the
  audible mix while needed detector feeds remain active. A resolved
  selection probes named plug-in outputs only on these paths. When a
  receiver is ambiguous without native output names, the host checks the
  full inventory before it can safely exclude any detector. A selection's
  device facts are local to that render. For score projects,
  use the zero-based score track positions as before. The response’s `tracks`
  lists effective track positions. Notes, effects and automation that started
  before the window are included in the selection’s render history.
  The master and the latest row selection have separate cache slots. A new
  selection replaces the previous selection. Its retained PCM must fit the
  128 MiB window allowance. A rollback restores both slots together.
* **Score subset windows.** On a clean cache the engine keeps the
  selected tracks' post-track-FX buffers as snapshots and runs only the
  routing, bus and master chains, from frame 0 up to the window end plus the
  master chain's latency. The first window for a track re-runs that track's
  chains (its "post-FX snapshot" does not exist yet); every repeat window on the
  same span is served from the snapshot. With no clean cache at all the engine
  renders only the selected tracks, not the whole project. The response's
  `window` field says which path ran: `snapshot`, `recomputed`, `cold` or
  `silent` (a window past the rendered timeline).
* **Shared outputs in score projects.** Tracks that read different output pairs of
  one hosted instrument (`plugin_output_pair`, e.g. a multi-output sampler) are
  a group. Selecting any member expands the selection to the whole group,
  because one process call produces every pair; without that, the slice would
  silently miss the group's other outputs.
* **Stems.** `stems` without `tracks` is captured from the full mix, so stems
  and master are slices of the same render. With `tracks`, the stems come from
  the selected timeline. The result names each visible track and combines its
  source taps. Each placement of a shared sample contributes to its own
  row. Signals used only to drive a sidechain stay out of the dry stem.

### Limits

* The window is limited to 600 s and the arrangement render budget is also
  600 s. A subset window costs the routing/bus/master pass from frame 0 to the
  window end, so a window late in a long song costs more than one at the start;
  a warm repeat window on the same span skips the track chains entirely.
* A cold subset runs a window-bounded render only when it provably equals the
  whole-program one: every selected track is classified stereo in the window, or
  silent there, and the master chain's latency fits the render guard. Otherwise
  (mono content in the window, or a master chain with more than a second of
  latency) it renders the selection over the whole program, which is still
  cheaper than rendering every track but is not window-bounded.
* A track whose effect chain reads another track as its sidechain key cannot use
  a snapshot unless that key track is selected too, because the snapshot was
  taken with the key audible; the window recomputes the chain instead.
* **Snapshot memory.** Post-FX snapshots cost 8 bytes per frame — 384 KB per
  covered track-second at 48 kHz — so a 2-track window at 60 s holds about
  47 MB. `RenderCache::set_post_fx_snapshot_budget` caps the store (default
  64 MiB) and evicts least-recently-used tracks; the buffers are dropped when a
  track is marked dirty, when the cache is marked dirty, and when the content
  key no longer matches. A buffer that does not fit the budget is not stored.
* The cache holds the full master (plus track buffers and stems when
  requested); memory scales with the song length. It is dropped when the
  content key no longer matches. While a transaction is open the pre-transaction
  render is also kept, so a batch holds up to two full renders.

### Listening: `audition_range`

A model cannot open a path, so a render is only audible if the clip comes back
with it. `audition_range` takes the same window arguments (and the same
refusals) as `render_range`, renders through the same code path, writes the
same full-rate WAV, and returns a 16-bit WAV inline. This example uses
a model whose profile calls for 16 kHz mono.

```json
{
  "path": "/tmp/opencompose-audition-1793193642930.wav",
  "start_s": 52.0,
  "end_s": 72.0,
  "duration_s": 20.0,
  "tracks": [0],
  "audio": {"mime": "audio/wav", "sample_rate": 16000, "channels": 1, "base64": "..."}
}
```

* **Clip.** `channel` selects what the clip carries: `mono` (default) is the
  equal-weight downmix (`0.5 * (L + R)`), `left` and `right` isolate one side as
  a mono clip, and `stereo` keeps both when the model accepts two channels.
  `clip_sample_rate` requests a delivery rate from 8,000 to 48,000 Hz.
  The active model profile limits the delivery rate. A terminal client
  without a profile defaults to 48 kHz. The full render stays at
  `path`. The session archive keeps the full render in the format selected in
  Preferences → Storage and preserves the bounded model excerpt as the exact WAV
  delivered to the model. The clip is capped at 30 s and 2 MiB
  of base64; either limit can shorten a window and sets `"truncated": true`,
  while `path` still holds the whole window. `duration_s` and the delivered
  message's audio range describe the returned clip, not the requested window.
  Request the remainder separately when a complete ending matters. For agent
  auditions, `source_render` identifies an immutable full-rate stereo snapshot,
  including when the chosen `path` is later overwritten. If the scratch budget
  cannot retain that snapshot, `source_render_unavailable` reports the loss;
  the exact bounded excerpt remains available for the session archive.
  `full_render_format` describes the original render, `inline_audio_format`
  describes the listening page and `source_render_format` describes the file
  addressed by `source_render`. The terminal session replaces the scratch
  path and its metadata with the retained archive file's path and metadata.
  An authorized session can also receive a `native_reference` for the
  exact scratch WAV of an authored project. Use it for measurements
  when a storage conversion or delivery limit could change the result.
  If `native_reference_unavailable` is true, check the available formats
  before drawing conclusions. Only synchronized renders support
  `project_clock` comparison.
* **What each provider accepts.** Each listening call resolves a profile
  for the active endpoint and model. A text-only model receives no audio.
  A provider-specific model entry takes precedence. When a proxy has no
  entry for the requested model, a known text-only ID on the same protocol
  blocks audio even if the proxy advertises general audio support. A saved
  per-model override can describe a different deployment. The proxy does
  not inherit another provider's delivery format.
  A supported model without a known rate defaults to 48 kHz mono. The
  listening wire requires WAV. More restrictive channel and rate limits
  apply to the listening copy only. The agent can ask for native measurements
  separately. The host never infers an acoustic judgment from delivery.

  The bundled `ai-catalog.json` supplies defaults. Update the optional
  `ai/audio-catalog.json` in the config directory for a provider, model or
  family. A model entry in this file contains the fields directly. For example,
  replace the two identifiers below with the catalog provider and model.

  ```json
  {"providers":{"example":{"models":{"example-audio":{
    "sample_rate":24000,"channels":1,"formats":["wav"]
  }}}}}
  ```

  Saved-provider overrides in `ai/models.json` use
  `provider_audio_input.<provider>` and `providers.<provider>.<model>.audio_input`.
  Fields merge separately. Invalid updates keep the last good profile.
  An update takes effect on the next listening call. An in-flight call
  keeps its resolved settings. Optional `tokens_per_second` describes encoder
  accounting separately from audio sample rate. Admission, compaction and
  folding use this rate, defaulting to 32 positions per second. A final check
  after media resolution includes the actual offered schemas, tool envelopes
  and replayed provider state. The output cap respects both this check and
  the loop's calibrated estimate. Summaries go through the same check. An
  authentication retry reuses the prepared request and its input estimate.
  The usage ledger records provider reports separately.

  | Provider | Audio in | Documented shape | What the clip does |
  |---|---|---|---|
  | Gemini (Argon) | yes | `wav`/`mp3`; multi-channel combined to one channel, resolution downsampled, 32 tokens per second, 9.5 h per prompt | mono, 16 kHz |
  | MiMo (V2.6 Pro) | yes | audio tokenizer config: **24 kHz**, 128 mel bins, 10 ms hop, 300 s per clip; `mp3`, `wav`, `flac`, `m4a`, `ogg` |

  The MiMo shape comes from the model's own audio tokenizer
  (`audio_tokenizer/config.json` in the model repository), not from prose documentation: a clip
  sent at 16 kHz would be resampled up by that encoder, so the catalogue gives the family 24 kHz.
  | OpenAI-compatible | yes | `input_audio` takes `wav`/`mp3`; no rate stated, the service resamples | any rate 8–48 kHz, mono by default |
  | Custom Gemini gateway | depends on the configured route | if its OpenAI chat conversion refuses audio, use a Gemini `generateContent` entry at `/v1beta` with the bare model id | the adapter names the fix and keeps the clip intact |
  | Anthropic | **no** | text, images and PDF only | the loop sends a text note instead of audio |

* **Delivery is not a decision.** The panel's agent loop turns an `audio`
  payload in a tool result into one extra user message carrying an
  `input_audio` part and a one-line text naming the range. It never renders or
  attaches audio on its own; a round whose result carries no `audio` adds no
  message. The tool message keeps the result and its `path`, without a second
  copy of the base64.
* **Model support.** Delivery still passes the existing attachment gate: a
  model whose catalog entry has `audio_in = false` refuses the request instead
  of silently dropping the clip.

### Picture timecode

Use `picture_timecode` to map editorial frame labels to the current project
clock. It uses the saved project clock if both `rate` and `origin` are omitted.
Supply both fields to override the clock for one conversion. For example,
at 24 fps with origin `01:00:00:00`, `01:00:08:00` is eight seconds into the
cue. Each point accepts one of `timecode`, `seconds` or a musical
`position`. The report includes the nearest frame label and the signed
difference from the nearest musical subdivision in milliseconds.

For 29.97 or 59.94 fps, choose `30000/1001` or `60000/1001` and use a
semicolon before the frame field for drop-frame labels. Supported rates are
23.976, 24, 25, 29.97, 30, 47.95, 48, 50, 59.94 and 60 fps. A label may carry
an explicit `D+1 ` or `D-1 ` day prefix (`D+1 01:00:00:00`); labels never wrap
implicitly, and conversions that cross a day boundary return that prefix. A picture label earlier than
the origin returns negative seconds without a musical position.
Use `picture_clock_set` with `clock: {rate, origin}` and the latest
`expected_revision` from `project_get` to save a confirmed setting. Pass
`clock: null` to clear it. The edit is undoable and is saved with the project.
[Timecode reference](https://pub.smpte.org/latest/st12-1/st0012-1-2014.pdf)

For OpenSynth, declare `source: builtin` and `plugin: "builtin.open_synth"`.
New or changed parameters are checked against the supported controls before
GUI or agent edits are published, including inherited values and subtree
preflight. Unsupported names fail without changing the document or undo history.
Unchanged legacy keys do not block unrelated repairs; restoring a saved turn
preserves that historical snapshot.

Use `preset_bundle_export` to share one existing OpenSynth preset into a new,
numbered `.ocppatch` file under the saved project's `handoff/` folder. Pass the
preset `name` and `expected_revision`. Finish the active transaction first;
export in a new panel turn. Earlier files are never overwritten.

Use `preset_bundle_import` with a project-relative `handoff/` path, destination
preset `name`, and `expected_revision` to replace an existing OpenSynth voice
and its inserts as one undoable edit. It preserves project references and also
stores a reusable library copy. Undo restores the project, while the library
copy remains available. A bundle cannot carry an insert's external track or bus
sidechain; remove that dependency before sharing. The GUI offers the same archive
format through the patch menu's Share preset and Load actions.

## 2. `audio_analyze` — numbers instead of guesses

| Argument | Type | Meaning |
|---|---|---|
| `path` | string | WAV to analyse (required) |
| `top_peaks` | integer | Spectral peaks to return, 0–64 (default 8) |

The report contains:

| Field | Definition |
|---|---|
| `level.peak_dbfs`, `level.rms_dbfs`, `level.crest_db` | Sample peak, RMS and crest from `level_metrics` |
| `level.integrated_lufs` | BS.1770-4 integrated loudness (K-weighting, 400 ms/100 ms blocks, absolute and relative gating), or null when undefined |
| `true_peak_dbfs` | 4× polyphase true-peak estimate, the same detector the limiter uses |
| `octave` | Mean STFT power in the ten octave bands 31.5 Hz–16 kHz, in dBFS-relative mean-square units |
| `spectral_peaks` | Mean-power local maxima: `frequency_hz` (parabolic interpolation), `level_db`, `relative_db` to the loudest peak, and the STFT `resolution_hz` |
| `stereo` | L/R correlation and mid/side ratio (null for mono) |
| `silence`, `sections` | 20 ms RMS windows below −60 dBFS / sounding runs |
| `measurement_validity` | Versioned support, exact readings, measurement bounds and band coverage |
| `warnings` | Mono input and other caveats |

Check `measurement_validity.schema` for `oc.audio_measurement_validity.v1`
before you interpret a reading. In `metrics`, use the numeric `value` of a
reading with `valid: true`. A measured zero stays numeric. An unavailable
reading has `value: null` and a `reason`. Treat `upper_bound_db` and
`lower_bound_db` as limits. Without a recognized schema, support is unknown.

Check each band's `nominal_hz`, `observed_hz` and `coverage` alongside its
reading. A full octave measurement needs a complete analysis window and the
whole nominal band. The default octave window needs 16,384 PCM frames, about
341 ms at 48 kHz. A 200 ms passage can still yield peak and RMS readings.
The support data distinguishes too few frames, a disabled peak scan
(`top_peaks: 0`), band limits and a measured value below the reporting floor.

The level numbers are reused, not re-derived: `audio_analyze` calls
`level_metrics`, `measure_stereo_interleaved` and `true_peak_dbfs` from
`crates/oc-engine/src/analysis.rs`, which are the same functions behind the
render loudness/limiter report. A test asserts that the analysis levels equal
the meter levels for the same samples.

For raw levels around a splice, call
`audio_analyze({path, level_window: {start: 1.96, duration: 0.04}})`.
The mode returns sample peak and RMS over the specified file frames without
alignment or spectral analysis. RMS includes both channels independently, so
opposite polarity is preserved. The level window accepts up to 30 seconds.

For mono compatibility, call `audio_analyze({path, mono_fold: {start: 0, duration: 2}})`.
This mode compares each octave band's stereo mean channel power with the power
after averaging left and right, without any gain matching. Each band reports
both levels and the loss in dB. A mono reading at the reported floor makes the
loss a lower bound. A stereo reading at the floor makes loss undefined.
The passage must fit in the file and span 0.5–30 seconds. Use only one of
`mono_fold`, `level_window`, `band_window`, `beat_grid`, `transients` and `stereo_evidence` per call.

Use `measurement_validity.metrics.mono_fold.bands` for coverage across all
requested bands, including those outside the full-band table below. Its
`delta` gives stereo power minus folded mono power. Level windows also report
support for their readings under `measurement_validity.metrics`.

The mono-fold payload contains:

| Field | Definition |
|---|---|
| `resolution_hz` | FFT bin resolution of the band measurement |
| `floor_dbfs` | Measurement floor; a band at this level is a lower bound |
| `bands[].center_hz` | Octave-band center |
| `bands[].stereo_dbfs`, `bands[].mono_dbfs` | Stereo and mono-fold band power |
| `bands[].loss_db` | Stereo minus mono power, or null when stereo is at the floor |
| `bands[].mono_at_floor` | True when the mono reading is at the floor, so the loss is a lower bound |

For a single band, use `audio_analyze({path, band_window: {start: 1, duration: 2, low_hz: 30, high_hz: 60}})`.
The request selects a half-open band in a passage of up to 30 seconds.
The engine averages channel power over full, unpadded Hann windows at the
source rate. The final window ends at the end of the passage. When it falls
off the regular grid, `extra_window_start_frame` gives its absolute position.
Check `window.resolution_hz`, `band.coverage` and each reading's `valid` flag.
A missing channel prevents stereo readings but still permits mono power.
A silent band, incomplete coverage or insufficient resolution has a reason
instead of a numeric zero. Delivery of a listening copy never schedules a
band measurement.

For signed stereo measurements, call
`audio_analyze({path, stereo_evidence: {start: 0.1, duration: 1}})`.
Use a native-rate source file or the full-rate stereo file from `render_range`.
Check the rate and channel count on the retained artifact if you use
`source_render`. The inline audition follows the delivery profile.
The passage must fit in the source and last up to four seconds.

The `stereo_evidence` payload uses `oc.audio_stereo_evidence.v1`. It reports
native source rate, PCM channel count, channel origin and the realized half-open
range in file frames. A native mono file has one source channel. `dual_mono`
means the two supplied PCM channels are identical and nonzero in the excerpt.
`stereo_pair` means the two supplied PCM channels differ. The provenance of any
upstream conversion and its effect on bandwidth may be unknown.

The stereo readings use the same symmetric Hann transform for both channels
and a hop of half an FFT window. The bin spacing is at most 3 Hz. Each row
pools three adjacent FFT windows with equal weight. `group_start_hop_frames`
is the distance between group starts. `center_frame` is halfway between the
first and last sample of the group span, in source frames. `center_s` uses the
source rate. A final group can have fewer complete windows than requested.
Check `context_complete` for smoothing support and `unmeasured_tail_frames`
for source samples beyond the last unpadded transform.

| Reading | Meaning |
|---|---|
| `ild_db` | 10 log₁₀(left power / right power), positive when left dominates |
| `phase` | Sine and cosine of the angle of pooled `L × conj(R)`. A positive angle indicates a left phase lead. |
| `coherence` | Magnitude-squared coherence from pooled auto- and cross-powers across the group's time windows and selected bins |
| `mid_dbfs`, `side_dbfs` | Power in `(L+R)/2` and `(L−R)/2`, in dBFS |
| `mono_fold_loss_db` | Mean channel power in dBFS minus mid power in dBFS. When the mid reaches the floor, the report gives a lower bound. |

Check `valid`, `value`, `reason` and any bounds for each reading. Phase requires
both channels above the power floor and coherence of at least `0.25`.
Coherence and phase require all three windows. The phase of a wide band is a
pooled angle and can vary with the distribution of energy across its bins.

`bands` gives the nominal and observed edges and fractional coverage for each
named band. Compare the common 25–120 Hz and 12–16 kHz bands across 44.1 and
48 kHz. The nominal 16 kHz octave extends to about 22.63 kHz, so the 44.1 kHz
report marks the readings `partial_band` and the 48 kHz report has full
geometric coverage. A full band can still lack enough frames or energy to
measure. Broadband spans the supplied file's Nyquist range. Reported bandwidth
is null when the supplied file does not establish the recorded bandwidth.

For attack timing in a source or processed render, call
`audio_analyze({path, transients: {start: 0, duration: 2, min_gap_ms: 5}})`.
The requested passage must fit inside the file and can span up to 20 seconds.
The start defaults to zero. Minimum spacing accepts 1–250 ms and defaults to
35 ms. The result limit accepts 1–128 and defaults to 24. Use either this
mode or `beat_grid`.

The transient payload contains:

| Field | Definition |
|---|---|
| `start_s`, `end_s` | Analysed file window |
| `resolution_seconds` | Time resolution of one 64-frame measurement bucket |
| `effective_gap_ms` | Minimum spacing rounded up to that resolution |
| `attacks[].file_seconds` | Attack time in file seconds |
| `attacks[].strength` | Relative attack strength used for ranking |

The result ranks attacks by strength. For a range render, add the render's
project start to each file time to locate the attack on the timeline. Inspect
the relevant hits and confirm them by listening before changing timing.

For pulse and meter evidence, call
`audio_analyze({path, beat_grid: {start: 0, duration: 8}})`.
The passage must fit in the file and span 4–30 seconds. The result contains
`beat_grid` evidence, `downbeat_confirmed: false` and `time_signature: null`;
the scores rank pulse evidence, they are not probabilities. Check a later
passage and confirm the pulse, meter and downbeat before applying a project
grid. A half- or double-time interpretation can fit the same attacks. The
grid is evidence for a decision, not an edit.

### `analyze_notes` — beat-grid notes

`analyze_notes` transcribes a WAV window into note events. Pass the WAV path and,
when the file is not a `render_range` output, the tempo and meter the beats
should use:

```json
{"path":"/tmp/lead.wav","tempo":120,"time_signature":"4/4","quantize":true}
```

Use `start` and `end` in file seconds to read just the selected frames. The
reader rounds each endpoint to the nearest frame, clamps the end to the file
and averages all channels. A window entirely past the end returns no notes.
Invalid samples outside a selected passage do not affect it. Omit both bounds
to analyze the whole file. `min_confidence` drops weak detector
readings; `max_notes` caps the result earliest-first. When there is no usable
render sidecar, the opening tempo and meter of the `.ocp` file supplied as
`project` fill missing fields without loading samples or plugins. The grid
stays constant even if the project changes tempo or meter. Set both
`tempo` and `time_signature` to skip reading either fallback. An unreadable
sidecar or one larger than 4 KiB is ignored. If a missing field requires
the supplied project, an unreadable file or invalid clock header returns an error.
The reader accepts both score and clip headers. It skips the musical body
and does not validate placements or resolve media.

Each note carries:

| Field | Definition |
|---|---|
| `start_s`, `end_s` | File seconds, relative to the analysed window |
| `midi`, `name`, `cents`, `confidence` | Pitch and detector confidence |
| `start_beat` | Quarter-note beats from the window's musical start, 0-based |
| `duration_beats` | Measured length in quarter-note beats |
| `bar` | 1-based bar label of the 1/16-snapped start; a label, not a measurement |
| `suggested_duration` | Nearest DSL duration token to the 1/16-rounded length |
| `start_beat_quantised`, `duration_beats_quantised` | Snapped values, present only with `quantize` |
| `octave_ambiguous`, `octave_runner_up` | The pitch has two octave readings, or the next candidate |

The report also returns `beat_seconds`, `beats_per_bar`, the chosen grid and
warnings. A note more than a 64th off the 1/16 grid keeps its measured
`start_beat`; `bar` and `suggested_duration` are the nearest reading, not a
measurement. When no DSL token is close to the length, `suggested_duration` is
a guess; check it by ear or write a tie. Read `octave_ambiguous` before
committing a pitch: the lower octave can be a harmonic, not the sung note.

## 3. `audio_compare` — A/B two renders

| Argument | Type | Meaning |
|---|---|---|
| `revision_pair` | array | Ordered capture IDs for two retained revisions of one project. |
| `musical_range` | string | With `revision_pair` and `alignment: "project_clock"`, resolve a selector such as `project.range(5:1,7:1)` on each revision. |
| `reference` / `candidate` | string | WAV or supported compressed media paths (required) |
| `alignment` | string | `reference` for waveform alignment (default) or `project_clock` for a verified native render span. |
| `duration` | number | Passage length in seconds, greater than zero and at most 30. Omit to request both full files. |
| `reference_start` / `candidate_start` | number | Independent start times in seconds. Both default to zero and require a duration when supplied. |
| `listen` | boolean | Request a matched pair of listening copies for a passage of 0.4 to 8 seconds. |
| `stems` | boolean | Narrow the alignment search to ±300 ms instead of ±1500 ms |
| `allow_mismatch` | boolean | Allow resampling to the reference rate and analysis of the overlap. Defaults to true for passages and false for whole files. |
| `listening_only` | boolean | With `listen: true`, prepare the matched listening pair without alignment or similarity metrics |

For a [blind listening trial](terminal-sessions.md#blind-listening), send
only `blind` in a permission-scoped conversation. The panel and terminal
share one comparison operation. The panel delivers A and B as audio messages
before accepting a judgment. The order stays in process memory. Replay uses
the original waveforms. A judgment consumes the pair and reveals the mapping.
The raw references remain subject to the session's archive policy.

For a long mix, compare the same phrase in each file. For example, set
`reference_start` to 42, `candidate_start` to 36 and `duration` to 8.
Both passages must fit. If the pair exceeds the [comparison limits](components/oc-engine.md#export-and-wav-analysis),
reduce `duration`. The tool never shortens an oversized request silently.

To measure timing on the project clock, call `render_range` with
`stems: true`, `float_wav: true`, and the same full-graph window for both
sources. In `audio_compare`, pass the two original WAV paths and
`alignment: "project_clock"`. Terminal sessions use the retained synchronized
WAV references. Select passage boundaries in `render_range` and omit
comparison offsets, conversion, and listening options.

Choose `musical_range` to compare the same bars across a tempo or meter edit.
Each file must cover the whole interval on its own saved clock. Read each
side's duration, level and measurement validity independently. No time
stretch, alignment search or similarity score applies in this mode.

The `project_clock` result gives each source's `file_span`, requested and
realized project frame ranges, frame origin, native rate, capture identity,
source attribution, compensation, warm-up, and tails. All spans are half-open.
`project_clock.overlap` is the project interval the metrics share. Project-clock
comparison checks both WAVs against their capture metadata. Sources must share
one document revision and render context. Sources with capture-scoped
dependencies also require the same capture. Use the original synchronized WAVs
or their lossless retained copies.

Read `alignment.measured_lag_samples` for the detected timing difference. A
positive lag means the candidate occurs later. `alignment.applied_shift_samples`
reports the signed translation of candidate time and is zero on the project
clock. Weak, ambiguous or silent lag evidence gives `null` for measured lag.
Sample, envelope and spectral comparisons use the original frame pairing, and
dynamic time warping is disabled. Default reference matching retains the legacy
`alignment.lag_samples` convention for the lag used when trimming the overlap.

Result highlights:

* `level.delta` — peak, RMS, crest and integrated-LUFS differences
  (candidate − reference).
* `tilt.octave_delta_db`, `body` — per-octave and low/mid band deltas.
  `tilt.sub_gate_tilt_db` reports the tilt of the bands below the −60 dB gate
  (reported-only, not scored) with `tilt.gated_octaves` and the sub-gate means.
* `third_octave`, `mfcc`, `lsd` — the v1.3.0 spectral-shape terms: a mean band
  table with deltas, MFCC c1–c13 cosine distances, and broadband/level-matched
  LSD. All three are score terms, not just diagnostics.
* `sample` — `max_abs_difference` on the aligned overlap, the time and channel
  where it happens, and the Pearson `correlation` of the mono mix. Maximum
  sample difference covers the channel indices present in both inputs.
* `envelope_correlation`, `log_mel`, `alignment` — the existing similarity
  metrics and the detected lag.
* `dtw` — banded DTW over the aligned overlap: `mean_abs_warp_ms`,
  `max_abs_warp_ms`, `median_signed_warp_ms`, `path_cost`, `band_ms`,
  `hop_ms`, `frames` and a `note`. The band is bounded (400 ms with `stems`,
  1100 ms without) and the note explains that silence can inflate mean warp;
  treat it as a path-shape diagnostic, not a precise timing error.
* `pitch` — YIN-style f0 diagnostic for a monophonic stem: `status`
  (`ok` / `not_applicable`), `reason`, median f0 per side, median signed and
  absolute cents error, p90 absolute cents and `fraction_within_25_cents`.
  A full mix (no `stems`), a near-silent side or weak periodicity reports N/A
  with the numeric fields null instead of a bogus cents number.
* `transient`, `onset` — the legacy global flux ratio
  (`transient.flux_ratio_db`, diagnostic only) and the v1.3.0 split:
  `onset.reference_count`, `candidate_count`, `reference_density_per_s`,
  `candidate_density_per_s`, `density_ratio_db`, `paired_count`,
  `onset_strength_median_db` and the best-lag flux correlation. The onset term
  measures per-attack strength. Density is events/s and its score usually
  requires at least five attacks per side. If both supported detectors find
  zero attacks, the sidecar can count a `zero_event_match` in the score while
  the exact density ratio stays null. Onset lag uses the historical
  `reported_lattice_hz` of 200 Hz. To get the physical duration of a flux step,
  divide the hop in frames by the analysis sample rate in Hz.
* `score` — the historical 0–100 heuristic and its components. `value` is the v1.3.0
  formula, `previous_value` the v1.2.0 formula on the same measurements, and
  `legacy_value` the pre-1.1 three-term formula. Each component in the result reports its weight.

Use `measurement_validity.metrics` for measurement evidence. The report keeps
pre-alignment level readings and records `aligned_pcm_frames` for the aligned
measurements. An exact band delta needs supported readings over comparable
edges on both sides. Resampling cannot recover content beyond the source
rate's Nyquist limit. Check each side's geometry and the band's coverage before
you draw a conclusion from a delta.

Read `measurement_validity.score.value` for a 0–100 score from eligible terms.
The score normalizes by eligible weight. Read `eligible_weight / total_weight`
and `eligible_count` alongside it so you can compare the coverage of two
scores. A score with zero eligible terms is null. Inspect `components` for
each term's eligibility and `silence_rule` for a silence adjustment. Keep a
consistent score definition when comparing with historical results.

The body term needs both supported RMS band deltas. Tilt needs at least one
eligible octave in each frequency group. Third-octave shape needs at least
two comparable bands after the relative level gate.

In the panel, a truncated result can carry a compact
`measurement_validity_preview`. Use `read_toolcall` with `tool_call_id` to
page the full result for individual bands, bounds and score terms.

When no output path is supplied, the WAV goes to bounded audition scratch
storage. Keep a durable explicit output path if another workflow depends on the
full render. Session replay uses the archived excerpt independently of scratch
retention.

To compare the original recording, call `audition_clip_source` with a clip
index from `audio_clips_list` and a window in source seconds. The tool reads
the file before clip processing and mixer effects, and returns a bounded inline
excerpt for the session. Use `audition_range` for the corresponding edited
timeline window.

With `listen: true`, `listening` carries a loudness-matched pair:

| Field | Definition |
|---|---|
| `status` | `matched` within 0.1 LU, otherwise `unmatched`; `unmeasured` when one side has no LUFS |
| `duration_s` | Shared excerpt length after trimming |
| `reference_lufs`, `candidate_lufs`, `delta_lu` | Measured loudness and candidate − reference |
| `reference_gain_db`, `candidate_gain_db` | Applied matching gain, including the peak ceiling trim |
| `reference_audio`, `candidate_audio` | `mime`, `sample_rate`, `channels` and base64 WAV |

`listening_only: true` returns only the pair and window, without alignment or
similarity metrics. It requires `listen: true` and a duration of 0.4–8 seconds.

### Sample rates and lengths

For a bounded passage, both source windows must fit. The comparison uses
the reference sample rate and resamples the candidate when the rates differ.
The report includes `comparison_sample_rate`, `candidate_source_sample_rate`
and a warning when it resamples. Set `allow_mismatch: false` to require equal
sample rates and frame counts. Whole-file comparisons use that strict rule
by default. Set `allow_mismatch: true` to allow conversion and compare the
aligned overlap.

### Private trials on a live Clip project

A `trial_prepare` call stages two scoped batches from the checked parent.
A trial belongs to the saved conversation and the current project
installation. `trial_compare` renders from that parent using the [same
synchronized tap](architecture.md#inspecting-a-signal) on each candidate.
The tool returns the project-clock comparison and two level-matched excerpts.
The model receives transient WAV excerpts in its delivery profile. The
terminal reply carries the inline excerpts directly.

The host checks the live document base, rate and media before adoption.
`trial_adopt` uses the normal scoped publication path with the conversation's
current permission and one Undo entry. `trial_discard` releases both staged
candidates. Trial audio is transient and an expired trial requires fresh
preparation. See [Compare alternatives from one
parent](agent-surface.md#compare-alternatives-from-one-parent) for tool
arguments and limits.

## 4. Transactions — one revision, one undo entry

Each independent edit in a Clip turn gets its own revision and undo entry.
Use `transaction_begin` and `transaction_commit` to group several edits into
one entry. The turn reports the resulting `journal_entries` in commit order.
Steering adds a message to the same turn. A steering message outside an open
transaction records the committed project and its history position. A message
inside an explicit transaction has no provisional rewind point. A rewind
checks both the history position and the exact source captured for the message
before cutting the conversation.

During a clip transaction, `content_epoch` changes for each working edit.
Pass it as `expected_content_epoch` to `clip_operation` along with the base
`expected_revision`. Approval of a local replacement is tied to the captured
source, revision, epoch and transaction. A declined, invalid or stale proposal
does not create an undo step. An empty clip batch leaves a dirty user file
alone. Opening a different project requires closing the current transaction.

Range results from a clip project carry `clip_evidence` with the source digest,
revision, epoch, provisional flag and original file digest when available.
The transcript may also retain a compressed copy. Compare `pre_encode` peaks,
clipping, duration and the actual audio over matching windows. A null peak
indicates silence. An unavailable or truncated audition cannot establish what
the full mix sounded like.

`transaction_begin` captures the project, DSL text, dirty flag, file path and
undo mark, and returns the base revision. `transaction_commit` publishes a
changed batch as one revision and one undo entry. The entry records the typed
changes between the batch base and its final state. `transaction_rollback`
restores the starting document and history. Rolling back changes can advance
the revision so stale `expected_revision` guards fail.

* **Edits do not publish revisions individually.** Inside an open batch the
  first mutation marks the transaction; the revision stays at the base until
  commit. `expected_revision` accepts the base for every call in the batch.
* **A refused mutation leaves an explicit batch open.** `dispatch`
  wraps every mutation; if the handler returns an error, or the revision guard
  refuses the call first, the error is the result and the open transaction keeps
  the edits before it. The caller reads that error the way it reads any other
  tool result and may adapt, so a stale `expected_revision` costs one call
  rather than the batch. A failed commit leaves it open for its owner. A cancel
  from the Clip loop rolls back its unpublished batch. An empty Clip batch
  leaves the revision and undo history at their previous positions.
* **No partial persistence.** `project_save` and `redo` refuse while a batch is
  open, so a crash cannot leave a half-applied edit on disk or replay a redo
  under the batch. When you call `project_save`, you can pass the
  `expected_revision` from `project_get` to refuse a save if the project has
  changed. If an edit lands during the write, `save_copy_only` means the file
  contains the earlier revision and the open project keeps its changes.
  Close the batch before calling `project_open` or `project_new` to replace the
  document. `project_new` creates the file at the absolute
  `.ocp` path it is given, optionally from `starter`, and refuses an existing
  file.
* **`undo` works inside the batch.** It rewinds the newest edit: the batch's own
  last step, or the edit before the batch when the batch has not edited yet. The
  batch keeps recording, its commit still publishes one entry, and a rollback
  puts back the history it found.
* **Undo depth is one per transaction.** After commit, one `undo` restores the
  pre-batch project and one `redo` re-applies the whole batch.
* **The turn reports its committed changes.** A Clip tool result carries the
  published `revision` and `content_epoch` after its independent edit or
  `transaction_commit`. It carries `journal_entry` when the edit creates an
  undo entry. The turn outcome groups those entries and the bounded typed
  changes so the panel can report them together.
* **Renders see the working state.** Every tool reads the project the batch has
  edited so far, and `render_range` renders it: a model can audition its own
  in-turn edit. The pre-batch render is kept while the batch is open, so
  `transaction_rollback` restores it and the next window is the same bytes with
  `cache_hit: true`; a commit drops it.

`transaction_begin` is a mutation tool. Opening the batch does not count as an edit.

* **One owner per batch.** A batch records the caller that opened it: a panel
  turn is `panel:<conversation>`, a headless turn `turn:<request>:<conversation>`,
  a bound client `http:<conversation>` and an unbound HTTP or MCP client `http`.
  A mutation from any other caller is refused before it writes, and only the
  owner may commit or roll it back. An external `/call` therefore cannot join a
  turn's batch, and the turn's commit never includes it.
* **A stranded turn batch commits.** A turn holds the request slot for as long
  as its batch is open, so a `panel:` or `turn:` batch found while the slot is
  free belongs to a turn that is gone: one whose commit failed, or one that
  died. The next turn commits it before it opens its own, in any conversation.
  When the file cannot be written then, the stranded batch still closes and
  the new batch opens; the new turn's own commit writes the whole project and
  reports a file it cannot write. The panel also calls `ai_batch_recover` once on mount; it holds the slot,
  commits such a batch, writes the project file and returns
  `{snapshot, unsaved?}`, so `project_save`, `redo` and preview work
  immediately. `unsaved` says why the file did not take the edits. It answers
  null while a turn is running. A batch a client owns is left alone, and a call
  with no batch open is a no-op.

### Edits and batches in a panel turn

The agent loop runs in the Rust backend and drives the panel and a headless
caller alike. `ai_turn_start` starts a turn and answers with the outcome
`{text, failed, stop?, error?}`. The panel hears `ai_turn` events
`{request_id, session_id, type}` with types `message` (a message the turn just
saved, in saved form), `running` (a call is about to run), `ask` (a call waits
for a person), `ask_user` (the model asks a question), `expired` (a question's
wait ran out), `preview` (an autoreview replacement about to apply),
`wire_folded` (the request was folded to fit;
the numbers before and after, which the view words) and `media`.

The attended panel receives provisional and committed document changes through
`ai_turn_project`. Desktop-attached terminal and headless changes publish
through `agent_project_changed` after the transaction closes, releasing the
interactive editor hold immediately after the committed document publishes and
streaming external tool calls live into the open AI panel as individual
unfolded entries. Both events use the
[desktop edit publication](components/oc-gui.md#desktop-edit-publications)
contract. A batch that restores the same source can still advance the content
epoch, so the desktop takes the new base for its next edit. The tool result
carries the mutation receipt separately from the desktop publication. An
unattached headless process retains its machine tool interface.

The terminal receipt ledger keeps a bounded index for [request recovery](terminal-sessions.md#find-a-lost-request).
Its pending record covers both storage accounting and the latest summary.
When a replacement has the same length as the previous receipt, a digest
distinguishes the published bytes after interruption. Reads of `recent`
use the index without loading the transcript or enumerating receipts.
The host rechecks the attachment, project and tool permissions before
returning summaries. The per-request receipt remains authoritative.

`ai_turn_answer` answers a question by call id with `{approved, target?,
always}`. `ai_turn_questions` lists the open questions of a running turn so a
reloaded or reopened window shows the card again. Closing the panel leaves the
turn running and its question open. A question nobody answers within 30
minutes is refused: the call reads `"expired": true`, nothing changes, and the
turn goes on without it. A question whose wait is dropped unanswered is refused
too. Neither is the nobody-attends answer, so neither lets an `edit_subtree`
apply. `ask_user` carries no project change: it asks the person one question,
with at most six short options or free text, when the decision is theirs. A
headless turn has nobody to ask and answers `{"answered": false, "reason":
"no_user"}` immediately; an expired question answers `"expired"`. An answer is
checked against the question before it is delivered: a choice must name an
offered option, free text is refused when the question offers none and is
bounded to the length the question carries, and a refused answer leaves the
question open with a typed error while the panel keeps the card and its text. `ai_cancel`
stops a turn; the slot a recall or a recovery holds is the
host's own, so `ai_cancel` cannot release it and `ai_active_turn` does not
report it. `ai_tool_result` returns the full text behind a truncated result
while the process keeps it, scoped to the conversation; the newest 64 results
are kept, at most 32 per conversation and 32 MiB in all, and a result over
2,000,000 characters is not. A conversation over its share of that memory
evicts its own oldest results first, so a busy conversation never takes the
pages another one is reading.

A model without native tool calling writes a call as one `{tool, args}` object
in its text. The loop reads such a call only when the system prompt asked for
it: the panel sends `text_protocol` with the prompt it built, and a resumed
turn sends the value its prompt was built with, so a model switched in between
cannot leave the prompt and the parser disagreeing. A headless turn, which
builds no prompt here, reads the provider's `native_tool_calling` capability.
For a native model a text reply is an answer, and a call quoted in it never
runs.

In a Clip project, the loop opens a transaction after approving each
independent mutation, including `edit_subtree`. It reviews the working edit,
publishes it as one undo entry and saves the working file before the next
provider round. A read-only turn opens no transaction. A declined, refused or
unchanged edit adds no undo entry. A score turn keeps its turn-wide transaction.

Use `transaction_begin` in a Clip turn to keep several mutations in one open
batch. `transaction_commit` closes it and publishes one revision and undo
entry. A later mutation can open its own transaction. An approved
`transaction_rollback` discards the open batch. Earlier commits survive it.
The model can continue after a refused mutation or a declined rollback.

A completed Clip edit stays committed on cancellation, provider failure,
timeout, or the round cap. Cancel discards unpublished edits in the active
transaction. Other turn endings close an open explicit batch. A commit
failure leaves the batch open for recovery. The stop reports
`commit_failure: "commit"` for a failed commit and `commit_failure: "save"`
when the file write failed after the edit was added to undo history. Both
include `commit_error`. Continue uses the saved conversation, which retains
the tool results received before the stop.

### A destructive call needs the user

Some calls cannot be made right by reading the transcript. Deleting a track, bus,
section, preset or effect removes an object the user built; replacing the whole
project goes further. A rollback discards the open batch.
One undo restores the bytes, but not the object the user meant to keep, so these
calls ask before they run.

A conversation's permission has three values, and it decides what an automatic
write may do:

| mode | an automatic write |
| --- | --- |
| `require_approval` | asks before it runs |
| `autoreview` | validates the change, records its diff in the transcript, then applies it in the same turn |
| `write` | applies directly, without a prompt or a diff row |

A conversation with no stored mode reads as `write`. The mode governs automatic
writes only: a destructive call is a floor under all three.

* **The policy is data.** `tool_registry::approval_policy` classifies every tool
  as `Automatic` (apply inside the turn's batch, as one undo entry) or `Confirm`
  (ask first). The panel wire carries the answer as `approval`; the loop reads
  that field and never infers the class from a tool name. A test pins the whole
  `Confirm` set, so a new tool has to be classified on purpose.
* **The `Confirm` set.** `tracks_remove`, `buses_remove`, `sections_remove`,
  `presets_remove`, `effects_remove`, `transaction_rollback`, plus `project_new`
  and `project_open`, which the panel already excludes. Everything else that
  changes the project — adding, renaming, mixing, moving, applying a preset or a
  plugin state, undo and redo — stays `Automatic`.
* **A `Confirm` call asks in every mode.** The three modes decide whether an
  automatic write is announced; none of them is a reviewer that has seen this
  deletion, so the card is shown under `write` as it is under
  `require_approval`. Only an answer on the card lifts it, and only for the
  conversation that gave it.
* **The card.** The panel shows one card naming the tool, the target resolved
  against the open project (track name, bus, section, preset, device, file) and
  the consequence. The turn is paused, not cancelled: no other call runs while
  the card is open. Approve applies the call through the turn's batch and
  continues; Always allow records the tool for this conversation and continues
  the same way; Reject answers the call with `declined: true`, names the object,
  and says nothing changed, so the turn continues and the model can propose
  something else.
* **Always allow belongs to one conversation.** The panel keeps the tools a
  conversation allowed as its own preference, beside the theme and the locale,
  not in the project or the saved session. A later turn of that conversation
  runs the tool without a card and still commits one undo entry, unless the
  conversation asks for every change (`require_approval`), which keeps asking.
  A fresh conversation starts from the default and asks again, and a choice
  made in the panel never widens a headless session.
* **A declined call opens no batch.** The approval comes before
  `transaction_begin`, so a turn whose only call was rejected leaves the project
  byte-identical and no undo entry behind.
* **Nobody to ask means no.** In a headless turn on `POST /ai/turn`, or any
  caller that supplies no approver, the call is refused with a readable result
  naming the tool and its arguments, and the turn continues. Silence is never an
  approval.
* **Cancel while the card is open** settles the card as a decline and stops the
  turn. The transcript reports the Clip edits that committed before the stop.

### A cancelled turn

Cancel stops the loop at the next call boundary. A dispatched call returns
first. Calls the loop has yet to dispatch do not run. In a Clip project,
committed edits stay and the loop rolls back its open unpublished transaction.
In a score project, the loop commits the turn's open batch.

A completed call keeps its saved result; a call that was dispatched but whose
result was lost reads `outcome unknown` when the conversation is next prepared;
a call that never started reads `not run`. The stop facts include `not_run`.
This holds for both call protocols. A native call is paired by its call id. A
text-protocol call (a `{tool, args}` object in a text reply) gets an id that is
unique within the conversation; the assistant round and its application result
both carry it in `message_meta.text_call`, which is local and never sent to a
provider. A call id is scoped to its round: a provider that numbers calls per
reply or per process may use the same id again in a later round, and within
one round an id names one call, answered once.

The started markers fail toward caution: a marker file that cannot be read
counts every open call as dispatched, so a lost result never reads as "not
run". Markers are spent when their round is answered, when a new round opens
and when a rollback closes the round.

What a caller sends is checked against the saved conversation before anything
is written or archived: a request that would leave a result without its call,
a second result for one call, or a message inside an open round is refused,
and nothing changes. Only the results a request appends answer the open
round: a client that resends an earlier round's result with a reused id does
not answer the open one. A conversation trimmed to its size cap starts at a
message every later append accepts. A conversation saved before these rules
reads well-formed: an orphan or repeated result is dropped, a round with a
repeated call id goes with its results, and a round left open before a later
message reads `outcome unknown`. The round open at the end is left to the loop.

The transcript line is built from the loop's counts: the calls the model had
requested, the calls that returned, and the applied edits that were kept. A
cancel before any edit ran says the project is unchanged. The line points at the
user message's context menu for a deliberate recall; the project keeps the edits
until that action runs.

The line is transcript-only: the saved conversation keeps the turn's user
message (see `docs/ai-sessions.md`).

### Retry and continue after a stop

A stopped turn leaves one actionable row. The backend replays the saved
conversation, so a resumed turn sends only its system prompt: the store already
holds the turn's question and what followed it. **Continue** is offered for a
stop where a call ran or was left unstarted. A cancel and a committed stop offer
no **Retry**. A kept failure or timeout offers **Retry**, which sends the saved
conversation again and replays no call. A failure before the turn starts saves
nothing and gives the message back to the composer with no Retry. A refused
mutation ends no turn, so it leaves no row. A configuration or authentication
failure offers no Retry either, because the same request cannot start working;
the panel's provider layer decides that and the error carries `retryable`.

* **The saved conversation is the wire.** Retry and Continue start a turn from
  the saved conversation and its system prompt, so the model reads every stored
  call and result and nothing is retyped. A kept edit is already part of that
  conversation, and a resumed request replays no call.
* **A typed budget row bounds the turn.** When four or fewer rounds remain, or
  the measured context share first reaches 60 % and then 75 % within a turn,
  the loop writes one `round_budget` row whose `notice` carries
  `{rounds_left?, context_share?}`; each threshold is reported once. Its English
  text is derived from that payload, so the transcript hides it and an older
  saved English row still loads.
* **The wire stays inside the request budget.** Before every provider request
  the loop counts its messages and prompt-text bytes against the bounds `ai_chat`
  enforces: 100 messages and 2 MiB, with a margin so one round of results cannot
  reach them. It also measures the wire in tokens against the model's window,
  with the estimator the store's compaction uses plus the tool list, and takes
  the larger of that estimate and what the provider reported for the previous
  round. When the tokens reach the same threshold the store uses for
  admission, the loop first asks the host to compact the saved conversation:
  the store plans under its lock, the model writes the summary with no lock
  held, and the commit appends one compaction record when the view still
  matches. The loop rebuilds its wire from the leading system rows, the new
  saved view and everything already saved for the open round, so the open round
  is never lost. Automatic summaries and request folds must preserve active
  [listening deliveries](ai-sessions.md#listening-context). A fold keeps the
  complete delivery round together and counts repeated excerpts separately.
  If saved compaction fails, the loop tries to fold older text. The
  turn's ask, the steering delivered after it, the latest compaction summary
  and the newest six call/result pairs stay whole. A cut lands only where the
  pairing rules allow a new message, never on a tool or text-protocol result
  or a delivery, so a call is never separated from its result. The loop
  resolves plan citations again before measuring and sending the folded
  request. A receipt no longer visible at the plan's cut is historical. For
  a known window, the loop caps generation at the smaller of the model output
  limit and the space left after the final input estimate, including offered tools.
  If no reply fits, the turn fails with `context_overflow` before sending. The fold is reported as its own transcript line, the
  summary row is marked `summary` without a checkpoint caption, and a Retry
  refolds the replayed conversation rather than sending the oversized one.
* **No second question.** The store already holds the turn's user message; a
  request whose tail the conversation has appends nothing (`absorb` in
  `ai/sessions.rs`), so `sessions_load` keeps one user row for the turn.
* **Retry and Continue start a new turn.** Independent Clip edits commit when
  their calls finish. Calls in an explicit batch share that batch's commit.
* **The stopped row reports kept edits.** It reports how many edits were kept
  and points at the message menu for a deliberate recall. Retry for a kept
  failure or timeout sends the saved conversation with its recorded results.
* **A stop can land mid-round.** The model may have asked for more calls than
  returned. Before resuming, the backend closes that round with one result per
  missing call: a call that was dispatched but whose result was lost reads
  `outcome unknown`, and a call that never started reads `not run`. The request
  never carries an unanswered call, and the model is not told a call landed.
* **An empty reply is a failure.** A provider that answers with no text and no
  tool call still ends the turn's batch like any answer, but the loop reports the
  turn as failed with `Provider returned no text.` instead of passing the
  fallback on as prose. The panel then paints a failed row with Retry, not an
  answer bubble that reads like finished work.
* **The loop names the call it dispatches.** The `running` event reports each
  call before it runs, so the panel's status strip can say which tool is in
  flight instead of showing the previous round's text. It is a progress hint
  only: it changes no dispatch, no approval and no transaction.
* **Where it resumed.** Continue names what it continues from, both on its row
  (`Continue resumes after 2 of 5 requested calls`) and in the transcript line
  the click writes.
* **A failure does not eat the composer.** A request refused before the turn
  starts saved nothing, so its message and attachment chips go back to the
  composer, or a queued row goes back to the head of the queue. A turn that
  started has saved the message: Retry and Continue resend it, and **Recall
  message** puts it back in the composer.

### Project context and rewind points

When the panel offers a project reader, a fresh turn includes the selected
path and inspection instructions. The agent reads the relevant subtree.
Without a reader the panel includes up to 8,000 UTF-16 code units of source
and identifies a partial excerpt. A resumed turn keeps its saved prompt.

For an existing conversation the panel requests a rewind point by session ID
and document stamp. The host checks the session and captures committed text
under the same lock. An outdated reference leaves the draft or queue entry
intact. Only the digest and byte count return to the panel. A fresh turn
uses one tool selection for discovery and dispatch. The host checks the
same document stamp again when it captures the saved history position.

### Recalling a message

Recall is offered only from a right-click on a person's own message, as
**Recall message** and **Recall message and undo edits**. Both are the one
backend operation `ai_recall` `{session_id, index, undo_edits, confirmed,
token?}`. It cuts the conversation just before that message and returns the message's
content and media for the composer. The cut checks that the saved message is
still the one that was chosen, so a compaction from another window refuses it
with `conversation_changed` instead of cutting elsewhere. It also forgets that
conversation's stored full results.

Each admitted person message records `history_at` beside its snapshot with the
canonical project file, applied history level and entry ID. **Recall message**
leaves the project and its history untouched. **Recall message and undo edits**
uses that position to rewind a Clip turn when it carries a turn identity. The
host reverses the turn's still-applied entries after the message or steering
checkpoint, newest first, and leaves independent edits in other owners intact.
Changed source owners, identities or dependent clip uses can cause
`edits_changed`. On refusal the conversation and project stay intact. A
successful rewind adds one undo entry, so Undo restores the pre-rewind project.

A score or an older conversation entry without turn identity uses a history
cursor jump. A redo brings those edits back. The host asks before moving the
cursor over other authors' edits. The confirmation lists up to eight author
groups, a count of additional edits and a token for that history position.
Echo the token with `confirmed: true`. An intervening edit causes
`edits_changed`. If the conversation cut fails after a project change, the host
restores the previous document and history. The answer is a tagged
result: `{status: "recalled", kept, message: {content, media?}, snapshot?,
unsaved?}`, `{status: "needs_confirmation", others: [{author, count}], more_edits?, token}` or
`{status: "refused", reason}`. The reasons are `turn_running`, `batch_open`,
`other_project`, `no_recorded_position`, `position_cleared`,
`not_a_person_message`, `conversation_changed`, `edits_changed` and
`preview_open`; the panel localizes them. Undo edits are refused while an edit
preview holds the document, before a confirmation can offer them.
`snapshot` is present when the project changed, and `unsaved` says why the
project file was not written.

A message saved before positions were recorded has no `history_at`, so it can
be recalled but not with undo edits (`no_recorded_position`). A position names
one project file, so undo edits from a message sent against another file of the
workspace are refused (`other_project`) rather than applied to the open one.
Both actions are refused while any turn runs (`turn_running`) or a batch is
open (`batch_open`).

Recall is available on the person's message. The host registers an active turn
before it writes to the conversation and checks that registration under the
store lock when another caller requests compaction, history removal or deletion.

## 5. `render_offline` — full-song export

| Argument | Type | Meaning |
|---|---|---|
| `path` | string | Output master WAV (required) |
| `preRoll` | number | Wall-clock plugin warm-up (0–600 s, default 0) |
| `sample_format` | string | `i16`, `i24` or `f32`; defaults to the project's export setting |
| `dither` | boolean | TPDF at one LSB; integer formats only, refused for `f32` |

Result: `{"path": "/tmp/song.wav"}`. The tool is excluded from the built-in
panel for cost reasons but remains in the HTTP/MCP catalog. The schema declares
all four arguments, so a model can discover the format and dither overrides the
dispatcher already accepts.

### Lock policy

A render never holds the project lock while it computes.

* **Snapshot under the lock.** The project, sample rate, SoundFont path,
  project resource root, forked CLAP instances, pre-roll, the content key and
  a render generation are captured, then the lock is released.
* **Render off-lock.** The full mix is rendered from the snapshot, and the WAV
  is staged in a hidden file beside the target. Neither step touches `AppState`.
* **Publish under the lock.** The staged WAV is renamed into place and the
  clean per-track cache is stored in `AppState::range_cache` only after two
  checks: the content key still equals the snapshot's, and this render is
  still the newest one started. The WAV write happens off-lock; the rename and
  the cache store are the only work under the lock.

A second tool call therefore runs while a render is in flight; only the short
publish step is serialised. A render started later supersedes this one, and a
committed edit makes it stale.

### UI thread

Both exports are `async` Tauri commands — the full mix (`render_offline`) and
the toolbar's stems export (`render_stems`) — so the webview thread never runs
either render. Each takes the same shape: the snapshot is taken on the command's
own task (it copies the project and forks the CLAP instances), the render and
the staged writes run on Tauri's blocking pool, and the invoke resolves only
once the result is published — `{"path": ...}` for the mix, the stems summary
(`directory`, `manifest`, `stems`, `frames`, `loudness`) for the stems.

The stems export writes several files, so it stages the whole set — mix WAV,
every stem WAV and `stems.json` — in a hidden `.stems.oc-render-<generation>.tmp`
directory inside the target and moves the files into place only at publish, the
manifest last. A superseded or failed export removes the staging directory, so
it leaves no half-written set of stems behind; a publish that fails part-way
removes the files it already moved. The stems export does not seed `range_cache`.

The window stays responsive while it renders: the status bar shows the existing
`rendering...` chip. Both toolbar buttons are disabled for the duration of the
invoke (`exportBusy`), because a second export would supersede the first; the
command itself runs off the IPC thread, which is what keeps the window
responsive, not the buttons. There is no per-frame progress channel. A second
export started by an agent meanwhile follows the generation rule below — it
wins, and the older export returns the superseded error without publishing.

### Staleness and cancellation

* **Content key, not a content hash.** `AppStateInner::content_epoch` is the
  key the shared range cache uses (`take_range_cache` / `store_range_cache`
  compare it), so a content hash would accept a render the cache would then
  discard. Every edit bumps it, including an edit inside an open transaction,
  and a rollback restores the pre-transaction value. A render whose snapshot key
  no longer matches is dropped with
  `project changed during render (content key A -> B); result not published`.
* **Generation.** `AppStateInner::render_generation` is bumped when a prepared
  render is admitted. Publishing requires the current value to equal the render's ticket;
  an older render that finishes later returns
  `render superseded by a newer render; result not published` and cannot
  overwrite the newer render's output or cache.
* **No stale cache entry.** A stale or superseded render publishes nothing: its
  staged WAV — or, for the stems export, its whole staged set — is removed. An
  edit that lands mid-render therefore cannot become the cached render for the
  new state, and a superseded render cannot replace a newer file on the same
  path.

The arguments and the `{"path": ...}` result are unchanged, and a clean full
export seeds `range_cache` under the same content key that `render_range` reads,
so a following window of the same state is a cache hit.

### Desktop export ownership

The export dialog reserves a request identity before starting the render.
Progress and Cancel refer to that identity through preparation, rendering and
staged encoding. Reserving an identity leaves an active export in place.
A newer request supersedes it after successful preparation. Cancel and
publication claim the same authority, so a late Cancel returns false once
publication has started. A native-job receipt remains live through staging
cleanup or publication, allowing shutdown to track work after synthesis ends.

## 6. Plugin programs and state

`plugins_program_capabilities` is data, not a promise: `enumerate` is `native`
(VST3 reads the plugin's own program list) or `none`, and `select` lists the
mechanisms the format supports. An empty program list therefore means "this
format exposes no list", never "this plugin has no patches".

* `plugins_programs {preset}` lists the native programs and the format's
  capability. It builds a temporary instance when the preset is not loaded.
* `plugins_select_program {preset, index | name}` writes the chosen program's
  state into the project (embedded by default, or a sidecar with `mode=file`).
  An unknown index or name is refused with the programs that were offered.
  `state_file` is the state-injection fallback for formats with no native list.
* `plugins_read_state {preset, max_bytes?}` captures the live state as a value:
  `state_hex`, `bytes`, `sha256` and `truncated`. The default cap is 256 KiB
  and `max_bytes` may rise to 3 MiB (the hex of a larger blob does not fit one
  agent call); over the cap `state_hex` is null and `truncated` is true, never
  a fragment.
* `plugins_apply_state {preset, state_hex}` verifies the envelope's format,
  plugin identity, version and SHA-256, then writes the value into the preset's
  project parameter and clears any `state_file`. Both apply and select are
  `PluginState` mutations: revision guard, one undo entry.

`plugins_save_state` (embedded/file) stays the live-save path and is excluded
from the panel because of the sidecar path; `plugins_read_state` /
`plugins_apply_state` are the value round-trip the panel offers. A state larger
than the inline ceiling goes through `plugins_save_state mode=file` and
`plugins_select_program state_file`.

## 7. Producer operations — tempo, meter, copies, history, stems

A producer asks for these directly, and before this section each one meant
either a whole-subtree `project_edit` or a refusal. They are ordinary tools on
the same surface, so the revision guard, undo and transaction machinery apply
unchanged; six of the seven are panel-enabled.

| Tool | Mutation | Panel | Set | Returns |
|---|---|---|---|---|
| `tempo_map_set` | yes (Transport) | enabled | `project-edit` | the written points, the project tempo, revision |
| `time_signature_set` | yes (Transport) | enabled | `project-edit` | the written points, the base meter, revision |
| `tracks_duplicate` | yes (Project + Preset) | enabled | `project-edit` | new index, name, preset, revision |
| `presets_rename` | yes (Preset) | enabled | `project-edit` | new name, the tracks and patterns that moved |
| `presets_duplicate` | yes (Preset) | enabled | `project-edit` | new name, whether references moved |
| `undo_history` | no | enabled | `project-edit` | each entry's typed `changes`, `cause`, author, scopes and timestamp, plus applied/redo counts |
| `render_stems` | no (writes files) | excluded | — | the manifest path and every file with its levels |

* **Tempo and meter maps.** Both carry the map, not one point, and hand back
  what the project now holds, so a call either lands the change or explains it.
  An empty list clears the map (back to the project tempo / base meter). The
  engine's clock validates the map — ascending unique positions, tempo
  1–999 BPM, meter numerator 1–32 over 1/2/4/8/16/32/64 — and the tool appends
  the points that were sent to the refusal, e.g.
  `Invalid tempo map: tempo map must have unique ascending positions and valid tempos (points: 13:1 = 140 BPM, 9:1 = 90 BPM)`.
  A refused map leaves the project, the undo stack and the revision untouched.
  Meter edits remap arranged content to the same absolute musical time, as the
  GUI's meter lane does.
* **Track copy.** `tracks_duplicate` is the toolbar's duplicate: the copy lands
  after the last track, keeps the instrument, engine and output routing, and
  owns a preset copy (`<preset> copy`). Mix, clips, effects and automation are
  not copied — the copy is a sound, not a part — and the description says so,
  so a model asked to duplicate a *part* follows up with `project_edit`.
* **Preset rename.** One `Preset` undo entry renames the preset and rewrites
  every reference (track presets, top-level and inline pattern presets, and
  `extends`), then reports which tracks and patterns moved. A taken name, an
  unknown preset or an empty name is refused before anything changes.
* **Preset copy.** `reassign` (default true) is what the patch editor's
  Duplicate does: the references move to the copy, so the original stays free
  to edit or delete.
* **History read.** `undo_history` is read-only and never moves the cursor; it
  exists so a model can describe what happened. Each entry carries the typed
  facts its patches describe and a `cause` (`edit`), never caller-written
  English. `undo`/`redo` are the only cursor movers, and
  neither is hidden behind the history tool.
* **Stems.** `render_stems` is the toolbar's Export stems: mix + every track
  and bus + `stems.json` into an existing directory. The reply includes the set's
  format, sample rate and channel count, plus each file's frame count, peak,
  RMS and integrated LUFS. It refuses a directory that does not exist
  rather than creating a tree from an agent-supplied path, and the panel keeps
  it out for the same unbounded full-song cost that excludes `render_offline`;
  the panel's windowed alternative is `render_range` with `stems: true`.

`meter_snapshot {}` reads the same published live snapshot as the mixer. It is
read-only, available over HTTP/MCP and in the panel's **Ears** toolset, and never
starts playback, opens an audio device, enables an analyser or renders a project.
Check `available`, optional `reason`, and `playing` before interpreting readings:
no streaming graph means unavailable, and a paused snapshot may retain the last
published chunk. It does not measure edits that have not reached playback.

The result preserves master channels, requested/applied mono state, track/bus
identities, peak/RMS levels in dBFS, gain reduction and effect-band values in dB,
clipping latches and optional ceiling margins. Master readings also include
optional short-term LUFS over `short_term_window_seconds` (3 seconds), stereo
correlation before the mono fold, and interleaved left/right goniometer points.
Spectrum bands appear only while an analyser is already enabled. Optional fields
are omitted when their owner has no measurement; absence is not a numeric zero.
An unavailable snapshot may still contain retained values: use its availability
state rather than treating those as current measurements. LUFS is not an
integrated full-song loudness result. This live snapshot
is not an atomic measurement of every graph node at one instant. For a
reproducible headless measurement use `render_range` + `audio_analyze`.

## 8. Device presets

The device preset library exposes the two operations the device panel offers:
read the bank, and apply one entry to an effect insert.

| Tool | Mutation | Panel | Set | Returns |
|---|---|---|---|---|
| `device_presets_list` | no | enabled | `project-edit` | every preset row with `source`, `shadows` and `deletable`, plus `warnings` |
| `device_preset_apply` | yes (Preset) | enabled | `project-edit` | the project snapshot after the one undo entry |

* **Listing.** `device_presets_list {device?, id?, query?, tag?, source?, offset?, limit?}`
  merges the shipped factory bank (69 presets, including 24 mixer reverbs plus
  starter banks for delay, chorus, flanger, phaser, doubler, distortion,
  saturator and exciter) with the user file under `~/.opencompose`. Omitting
  `id` returns compact paged summaries (`id`, `device`, `name`, `category`,
  `tags`, `intent`, `source`, `shadows`, `deletable`, `param_count`) so
  listings stay bounded; passing an exact `id` returns the preset's full
  `params`. `device` narrows to one catalog device (or `builtin.open_synth`
  for OpenSynth patch discovery); an unknown id is refused. A broken user file
  lands in `warnings` while the factory rows still list, exactly as the panel
  sees it.
* **Applying.** `device_preset_apply {id, target, effect_index, device, lock_mix?}`
  applies one preset to the effect insert at `effect_index` on `target`
  (`track:N`, `bus:name`, `master`, `preset:name`) as one `Preset` undo entry.
  The insert must already hold the preset's device: a cross-device apply is
  refused with the same sentence `apply_device_preset` returns, and an unknown
  id is refused by name. Setting `lock_mix: true` preserves the insert's
  existing wet/dry balance (`mix`, `dry_gain`, `wet_gain`) for 100% wet send
  returns. `expected_revision` is added to every mutation tool.
* **`intent` is authored data.** A preset may carry `intent`, one short
  sentence saying what it is for; all 69 factory presets do. The panel shows it
  as a quiet line under the picker (and previews it before apply). It is stored
  as written and never translated, like a preset name: it is authored text, not
  UI copy, so it does not go through `i18n`. An empty or whitespace-only
  `intent` is absent.
* **Saving and deleting are deliberately not exposed.** A device preset save or
  delete mutates the operator's own library, outside the project and outside
  undo. That needs an approval model of its own, so the agent surface stops at
  listing and applying; `save_device_preset` and `delete_device_preset` stay
  Tauri commands the panel calls.

## Tests

* `crates/oc-engine/src/render_cache/tests/range.rs` — full-slice equality
  (including a stateful master reverb), cache reuse without re-rendering,
  deterministic windows, stem slices, zero padding, subset-as-slice equality
  (including a note that rings in from before the window), the cached full mix
  staying valid after a subset request, and the window-only preview renderer.
  `tests/plugins.rs` pins shared-output group expansion.
* `crates/oc-engine/src/analysis.rs` (tests module) — analysis levels equal the
  meter, true peak, spectral peaks, known gain change detection, max sample
  difference, refusal of unequal lengths/rates.
* `crates/oc-gui/frontend/src-tauri/src/state.rs` — byte-identical rollback,
  one undo entry per transaction, one revision per commit, no-edit rollback.
* `crates/oc-gui/frontend/src-tauri/src/ai/agent_loop/tests.rs` -- fake-host tests
  for the loop: an answered turn saves every round and commits once, cancel
  keeps completed results and marks the rest not run, the round cap commits and
  closes with real results, a provider failure after edits keeps them, a failure
  before any edit is a plain error, a store failure stops before the unsaved
  call runs, a repeated mutation stops, a declined confirm call opens no batch,
  nobody-to-ask refuses a confirm and applies a valid replacement, an invalid
  replacement never reaches the person, autoreview previews before it applies,
  a model commit inside the turn is answered by the loop, a model rollback is
  saved as a host notice, a large result is paged only inside its conversation,
  a text-protocol call runs as a user message, a reply after cancel is saved
  with none of its calls run, and an unoffered replacement is refused by its
  toolset. `wire.rs`, `gate.rs` and `results.rs` pin wire folding, text call
  parsing, result paging and result scoping.
* `crates/oc-gui/frontend/src-tauri/src/agent_api.rs` — panel round trip
  (seconds + bars + cache hit + analysis + compare), failed-batch rollback,
  transaction guards; and the producer tools: a tempo map written and read back
  (plus clear), an out-of-order/duplicate/out-of-range tempo map refused with
  the points that were sent, a meter map written and read back, four invalid
  meters refused, a duplicated track with its own preset, an unknown track or
  empty name refused, a preset rename that rewrites its track, a taken name
  refused with the project unchanged, a preset copy that moves references by
  default, a taken copy name refused, the undo history listing labels and
  scopes without moving the cursor, and a stem export whose every returned path
  exists (plus a missing directory refused without creating it).
* `crates/oc-gui/frontend/src-tauri/src/tool_registry.rs` — pinned counts,
  surface partition, schema validation, one dispatch arm per enabled tool, and
  one schema property for every argument a dispatch arm reads.
* `crates/oc-gui/frontend/src-tauri/src/device_presets.rs` — every factory
  preset carries a one-line intent, an intent round-trips through the document,
  a blank intent is absent, and a user save without one writes no intent key.
* `crates/oc-gui/frontend/src-tauri/src/commands/tests/device_presets.rs` —
  applying writes every parameter as one undo entry, the cross-device refusal
  equals the command's sentence, an unknown id is refused by name, and the
  listing answers factory plus user rows with `source`, `shadows` and
  `deletable`, filtered by device.
* `crates/oc-gui/frontend/src/__tests__/components/DevicePresets.test.tsx` —
  the picker shows the intent of a factory preset and nothing for a preset
  without one.
* `crates/oc-gui/frontend/src-tauri/src/commands/tests/render.rs` —
  `audition_range` returns a 16 kHz mono clip whose full-rate file is byte-equal
  to `render_range`'s, truncates a long window, repeats byte-identically and
  refuses the same windows as `render_range`; a second
  tool call completes during an in-flight render, an edit and a newer render
  are not published (no WAV, no cache entry); the export renders on the blocking
  pool rather than the command thread while the app lock stays free; a second
  export supersedes one in flight instead of corrupting either output. The same
  holds for the stems export, whose staged set is removed as a whole when a
  render fails, a publish fails part-way, or a newer export supersedes it.
* `crates/oc-gui/frontend/src-tauri/src/ai/sessions.rs` — `prepare` closes a
  round whose calls never got a result (a process stopped mid-turn) with one
  result per call -- `outcome unknown` for a dispatched call, `not run` for a
  call that never started -- saves it once, and leaves a round that got its
  results alone.
* `crates/oc-gui/frontend/src-tauri/src/ai_service.rs` — `ai_active_turn`
  reports the one request in flight, names its conversation only once that is
  resolved, refuses a second claim, and reaches the request it names on cancel.
* `crates/oc-gui/frontend/src/__tests__/ai-panel-reload.test.tsx` — a reloaded
  window keeps the draft, the chips and the queue per conversation, sends from
  the restored queue in order, keeps the turn marker only while the backend
  reports that turn, clears it (painting nothing as running) when the backend
  reports none or another conversation's, and paints an answer that arrives
  after the reload into the conversation the marker named.

### Steering a running turn

`ai_turn_steer` (desktop) and authenticated `POST /ai/steer` (headless) accept
`request_id`, `session_id` and a `message` with `content`, optional `media`
(at most four valid attachment descriptors) and an optional `id` (up to 64
letters, digits, `-`, `_` or `.`). They deliver into that existing turn,
without cancelling its provider request, tools or transaction. The loop saves
the message with a project snapshot after all results and audio deliveries of
the current round, before its next request; the snapshot and the message are
written under one store lock. The saved message keeps `id` as
`message_meta.steer_id`, so a caller that lost the response can find out from
the saved conversation whether the message arrived. A message arriving during
a final answer causes another round in the same turn, unless that answer came
in the last round: then the message is refused, and the caller still holds it.

A successful response confirms the message was saved. Callers retain their
queued message until then. A malformed body, an empty or oversized message or
a bad attachment answers 400 `request`. A closed, foreign or cancelled turn
answers 409 `steer_closed`, and a full inbox 429 `steer_full`. When the store
cannot save the message the turn fails on it, and the steer answers 500
`session_save`. A stopped or failed turn rejects pending receipts instead of
discarding them silently. Stop remains a separate cancellation action.
