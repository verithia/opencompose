# oc-gui

The desktop application: a Tauri 2 shell around the engine, with a SolidJS
frontend, a streaming playback path, the editor state and the agent server.

## What it owns

| Area | Modules | What it does |
|---|---|---|
| Transport and audio | `audio`, `render_thread`, `meters`, `live_synth` | Streams the mix through `cpal` with a lock-free ring buffer, keeps the playhead, meters and MIDI preview alive, and re-renders on a seek generation. |
| Editing | `state`, `commands`, `project_extent`, `project_resources` | The project, the undo stack, the patch system and the per-command handlers the frontend calls over IPC. |
| Project data | `project_data`, `project_data::relocate`, `project_data::stale`, `autosave`, `edit_history` | The shared path key, Move Project and Save As relocation, recovery copies and the startup sweep of data whose project or folder is gone. See [On-disk storage](../storage-layout.md). |
| Rendering for the UI | `render_grid`, `audition`, `ab_audition`, `audition_figure` | Range and grid renders, audition windows, and the figures the panels draw. |
| Agent surface | `agent_api`, `tool_registry`, `ai`, `ai_service` | The loopback HTTP server, the shared tool catalog and the AI panel's provider client. See [Agent surface](../agent-surface.md). |
| Plugins | `plugin_store`, `plugin_keepalive`, `plugin_index`, `editor_helper`, `content_library` | Installed plugins, the editor bridge, the remote index and the content library. |
| Support | `diagnostics`, `private_fs`, `startup`, `window_guard`, `midi_bridge`, `midi_commands`, `midi_live`, `beat_grid` | Logs, credential storage, startup order, window placement, MIDI wiring and the beat grid. |

The frontend (`crates/oc-gui/frontend`) is SolidJS + Vite: timeline, piano roll,
mixer, device rack, patch editor, plugin browser, DSL editor and AI panel. It
holds no audio code; every audio decision is a command into this backend.

## Replacing the current project

The desktop captures a document base before it stops playback for Open.
Scoped clip edits and both project readers use the same four fields. The
document start identifies the session, the revision orders edits, the
content epoch catches an inverse edit that restores the revision, and the
save epoch catches a publication without a new edit.

A command without a panel base captures one at admission. After file and
plugin work, the load gate orders competing opens. Under the document lock,
the command compares the admitted base again before installing either type
of project. A mismatch leaves the current document installed. Retry from
its latest snapshot.

## Editing a document

The editor owns the draft value. The admission store keeps a reader for that
field until the editor unmounts. It also tracks writes that outlive a
component. A menu selection, picker reply or failed IPC call can arrive after
a newer edit. The original operation may release only its own reservation.

Open, New and Quit capture the current document and its draft values before
asking for a decision. Check them again after a prompt or picker. Cancelling
a field removes it from the decision. Changing or adding a field requires a
new decision. A save of an existing file can succeed while unapplied input
still needs a choice. The backend separately checks the document start,
revision, content epoch and save epoch under the installation lock.
When a write already owns the document, an in-app Open, New or Quit asks the
operator to try again once it finishes. The OS-open queue waits for the owner
and resumes the same request.

Placement Start, inline names and note fields claim their live input. Only
the submitting field can consume its own claim. Clock changes, history,
source Apply and relocation must leave competing fields intact. A save that
applies source first takes its relocation claim after the source write
settles and rechecks the other fields at that point.

An inline name keeps its draft through a same-path save and submits against
the current save stamp if its content and target still match. If the editor
refuses the edit, you can correct the retained text or cancel. Timeline
selection preserves unpublished clip fields. Escape during text composition
leaves the field or picker open for the input method.

## Timeline and picker reads

Each arrangement row keeps a shell and an index of the placement spans in
its current snapshot. Nearby rows query the index over a staggered time
window. A focused button, held gesture, open dialog or pending reveal keeps
its placement mounted beyond that window. The roll tests pointer hits
against the rendered grid, viewport and sticky label bounds. Note thumbnails
count eligible marks before emitting their shared drawing budget.

Score Playlist items prepare inside a symmetric scroll margin. On-screen
controls and waveform paint take priority over pending prefetch work. An
item stays mounted while scrolling reverses within the margin, or while it
owns focus or a pointer gesture. Passive audio blocks use a flat fill and
tinted header to reduce paint work. Moving a score audio clip at constant
tempo shifts its block and reuses its waveform canvas. With a tempo map,
the waveform updates to follow the clip's position during the drag.

An OS or command-line clip open carries the committed workspace scope in
the project snapshot. The store publishes these together. The native host
checks the selected folder and its identity before restoring it. Directory
listing runs separately and the store ignores replies for an earlier
document or folder. Recent entries never broaden a conversation scope.

The clip editor keeps the selection by clip, optional placement, instrument
and output.
The note roll selects notes only on request and names a group by event and
chord member. Each gesture or key becomes one note request for the
chosen instrument, so one revision and one undo step. A batch can update,
delete and insert members; its inserts follow the edited events in request
order. The roll previews a gesture while an earlier request is in flight and
queues the result. The queued request is built from the published notes when
its turn comes, and a refusal drops the requests queued behind it.
History and attached edits use the reconciled IDs in the published document.
The project store indexes the timeline rows by placement and clip. Explicit
selections in the timeline and editor record the most recent use of each clip
for the open document. Resources uses that order for search. The editor stores
one tab per opened clip in opening order, with a separate focus order for
choosing the next tab on close. It mounts only rows near its viewport, its
focused row and its tab target. Closing changes selection only. Reconciliation
follows the placement through an edit, falls back to another placement of
the same clip and keeps the shared definition open for editing if no placement
survives. Closing the last tab clears the selection. A click highlights a row
in Resources. Double-click or **Enter** opens a named clip's shared definition
regardless of placement. A drop or explicit add action requests placement.
The panel opts in to bounded empty-query browsing of the local sample
catalogue. A visited category stays mounted while hidden, so its folder and
provider queries run once; a credential change refreshes providers. Every
surface that places a local file records it in one recency list. A provider row
hands its ID to Browse, which opens the market search restricted to it. Sample
add replies carry `placement_id`, so the editor opens the exact placement
instead of matching a track name. Changing a preset
uses the scoped edit owner to validate the base, isolate an occurrence when
requested and publish one history entry. The command checks the old preset
identity, pad mapping, output compatibility and control targets. The shared
publication check rejects a new playback gap.

## Desktop edit publications

A piano roll erase can remove an event, keep a rest to advance the cursor or
preserve a chord with fewer members. For an inferred clip, the editor uses
`InstrumentClip::visit_event_ends` to check whether a generated rest sets the
clip length. A successful note edit reports the sorted pre-edit indices of
removed events as `retired_event_slots`. This lets the roll follow a surviving
note across placement isolation when its ID changes. Selection and queued
gestures share this mapping. A missing or ambiguous target stops the gesture.

Clip renaming can affect several owners. The editor reuses the original
syntax tree only when the installed reader matches the source and the
session covers the project. Cold edits parse that source. Both paths check
the rewritten source against the edited project and refresh playback because
clip names can appear in generated track keys.

`commands::clip_reply` builds `EditReply` for desktop mutations, history steps
and attached agent updates.
An edit can carry changed subtrees of the authored document and its playback
score, together with source text splices. Its base identifies the document,
workspace, revision, content epoch and save epoch. Splices count UTF-16 code
units and retain unchanged text, including comments. Project audio follows its
own document order when a track moves. Eligible large replies use bounded gzip
with the publication metadata outside the compressed body.

When you edit a clip, move through history or rewind an agent turn, the
desktop retains the displaced document until it has built the reply. It
compares that base with the installed document, so a comment edit that keeps
existing identities never advertises the parser's temporary IDs. A source-only
edit can leave the score in place. Its reply can borrow that score while the
publication stamps match and no mixer touch is active. A detached reply
uses its captured baseline or sends a complete snapshot. External edits use
the last publication visible to the desktop. A source-only install cancels a
pending legacy mixer touch by restoring its last published score. Sparse
replies copy selected rows and header fields. History still validates the
restored text before publishing it and prepares a playback score when needed.

A scoped note edit can retain the installed playback score when no placement
uses the clip and the edit preserves its instrument headers, outputs and
routes. The editor still validates the changed events and extent, and records
the authored edit. Adjacent undo and redo use the same proof.

Panel and local `/call` notifications capture publication metadata and the
document views under the state lock, then calculate their sparse replies
after releasing it. When a source-only edit receipt ties the retained
baseline to the installed publication, both views share the retained score.
An exact clip batch close updates the retained publication stamps and
reuses its document views.
When the desktop only sees the final batch result, the commit transfers its
pre-batch document, published score and shared source to the reply builder.
Standalone commits release that base when they close. Standalone request
admission can wait briefly for the document mutex, releasing session control
between checks so a running writer can reach its checkpoints. A batch that
makes no edits leaves an in-progress mixer gesture open.
Rollback selects the base under the same lock that checks ownership and
restores the document. Both replies use the stamp captured when the batch
opened, so a workspace change calls for a complete snapshot.

When an audio refresh checks the cursor against the written arrangement, its
publication receipt carries the duration along with any source ranges. A
desktop reply reuses the duration when the document stamps and published
score match that edit. A reply without matching evidence calculates the
duration from the score it publishes.

A score automation drag publishes its changes with the point updates. Closing
the gesture confirms the latest revision with an empty edit. A client missing
a point cannot apply that confirmation to an older revision.

For OpenSynth recording, the gesture owns one track and parameter. Prepare
the changed lane and optional preset, encode their inverse, and stage the
editor reply before committing either owner. The score reader supplies the
source map. A sparse UTF-16 index and the sizes of already replaced fragments
locate each subsequent edit. The source buffer remains contiguous, so a
publication still copies its bytes. It does not reparse unrelated tracks or
send their contents to the editor. A replaced source invalidates the index.

A move publishes a path and save epoch using the same edit protocol. Save As
usually needs only a save acknowledgement. When it collects a library patch
and rewrites its path, the editor expands the changed fields and source text
against the previous save epoch before adopting the new one. The backend
captures that reply before unlocking for history relocation. Concurrent edits
retain their own source and dirty state.

The collector visits each declared OpenSynth state, including presets
that no placed clip plays. Only managed voice files in the active library
are eligible for relocation. The collector checks their sibling samples
and stages all files before replacing the project. In a clip document
the source edit touches only the matching preset value tokens. The save
prepares the typed document, playback projection and a single reversible
preset edit before publication. A collision or a stale document leaves
the original references and history in place.

The first explicit save of a headerless project stages the
[resolved header](../versioning.md) with its typed document. The receipt
updates the editor's source, saved identity and history position together
without a musical edit. The same rule applies to a session server write.
When replay crosses that save, the generated spelling may be removed only
to verify an exact pre-save endpoint. The live result retains the header.

Deleting several groups of events in one gesture can leave long stretches
untouched. For a pure deletion or insertion, the desktop can describe up to
4,096 disjoint ranges in the original array. Undo uses the same coordinates
relative to its own base. The editor checks lengths, order and bounds before
publishing the result. Mixed changes, permutations and longer lists of
ranges reuse the same slot protocol as the outer columns. An edit can name
its original slot when an instrument moves and its gain changes together.
The projector verifies the complete wire value before reusing a candidate.
For a moved track, both ends resolve its placements by the track ID.

On a scoped edit, history and the reply reuse the staged ranges in both
source versions. `PublishedEdits::bind` checks the exact source buffers and
direct reader lineage once for the authored columns and UTF-16 splices. An
inverse can reuse the owner when its ranges match in reverse. New publication
paths pass the same receipt to `commands::clip_reply`. If lineage is missing,
the reply compares the full owner tables. Both paths use the same nested slot
encoder. The reply uses the published text ranges when they still match the
buffers, or computes a text diff otherwise.
A local authored change can affect several playback tracks through automation
and routing. The reply compares the lowered score separately. For fixed-slot
authored automation and score master gain lists, the nested encoder compares
typed points before converting changed values to JSON. A typed pass converts
at most 64 candidate point pairs per owner and includes edits to sibling
metadata. Other layouts or a budget miss use the general nested diff. The
client applies both through the same stamped edit format, keeping the
position object when only a point's value changes.

The reader and the installed source share a `Shared<String>` handle.
Capture the handle for a save, an agent turn or a transaction. A journal
head, undo to the batch base and rollback must restore the source paired
with the selected reader. Equal length does not establish that pairing.
The desktop checks allocation identity before using the index.

The same reverse index that records which tracks use a clip records the
original row and slot of each placement ID. A transfer changes only its
destination entry. The lookup verifies the requested ID at the saved slot
and, if a neighbour shifted it, searches that row alone. Resolve live IDs
from the checked document, even when parser IDs differ after a move.
A new placement identity requires rebuilding the layout.

Agent extraction and external commit evidence share a lazy SHA-256 of the
exact source for one indexed publication. A formatting-only edit creates a
new cache. Capture the immutable reader under the state lock and compute
the digest after releasing it. The history tree digest has a different
contract and cannot serve as a file fingerprint.

For source changes without that evidence, use the following fallback.
A relative draft that changes no bytes still has to match the current
publication, source length and every character boundary. A verified no-op
returns an empty edit using the installed UTF-16 index, without preparing
another project or recording a history step.

The source editor and the desktop projector first look for nearby matching
lines. For longer moves, each uses overlapping windows of up to 65,536
lines per side. Equal-width edits within a long line can reuse the text
between them at character boundaries. Both sides cap the offset table at
32,768 edits. Once full, it groups nearby edits by position in the changed
span. The resulting groups can include unchanged text within each group. A distant
history jump starts at the nearest eligible checkpoint before copying
any live project data.
If the next redo row is pending and supplies a new checkpoint, the journal
head can reuse its compressed snapshot when no earlier checkpoint is
available and its scoped inverse verifies against the live cursor. Recovery
checks that inverse and preserves the current ID watermark. Branching writes
a recoverable head before discarding the redo row.

Desktop Undo, Redo, Jump and history clearing run on the blocking pool. Their
document checks, cursor changes and journal sync share the document lock.
The desktop awaits the result before applying its reply. History status
reads also wait off the native event loop. A first Undo can still prepare
and sync the first pending checkpoint. Its request time includes this work
along with restoring the document and building the reply.

A save job holds either the authored document or the standalone playback
score, according to which representation the writer uses.

A terminal edit can deliver its acknowledgement before the window processes
the change event. The editor keeps the write reservation until it sees the
acknowledged version. After 100 ms without that version it requests recovery.
A missing release stamp requires immediate reconciliation. An AI panel
reattaching to a background turn sends its complete document base. A match
outside a transaction returns no document. A missed edit, a different
workspace or a new save can require the current publication.

Placement moves and trims locate the original header by its track and placement
order. They reuse the checked preview for the replacement ranges and validate
the final text against the typed edit. When the writer has already produced
canonical text, the document retains its digest locally. Different digests
rule out a formatting-only change. Matching or missing digests require an
exact comparison before reusing identities.
Structural source edits reuse the reconciled identity walk to prepare
playback and the verified canonical text to compute the digest and size.

The store expands a reply against the exact base and retains the identities of
unchanged rows and placements. The timeline reuses those rows and updates the
affected projections. For a stale or unusable reply, recovery reads the current
document under the same document guard.
Opening, replacing or recovering a document can supply a complete snapshot.
During a drag, the editor moves a local preview. Release submits one operation
for all selected notes in the gesture.

The automation editor reuses the drawn curve during a drag. While the
edited anchor keeps its time order, it recomputes the bounded chunk that
contains the anchor and the preceding chunk if they share that endpoint.
A change in time order uses the full curve projector. Release submits
one anchor edit. When the accepted reply supplies exact fixed slots against
the current point array, the editor reuses timing if the clock, placement
origin, step advance, and the touched points' IDs and positions are unchanged.
It keeps the axis domain if the same finite target bounds contain both the old
and new values at the changed slots. With unchanged domain, scale, and numeric
point membership, it redraws only the touched curve chunks and shared seams.
Without the necessary proof, each stage recalculates from the current lane.

The DSL editor indexes highlighted lines in groups of 128. An accepted
reply on the exact base identifies the affected ranges in UTF-16 units.
Repaint their complete lines and keep the DOM nodes between disjoint edits.
An unrelated load, a missed reply or a raw textarea draft has no such proof.
Use a text comparison in that case. The placement menu tracks entries by
row and refreshes labels only for rows whose names or placements changed.

The DSL editor can submit a `SourcePatch` with the draft's exact document base,
the base source length and ordered text splices. Each splice gives the number of
UTF-16 code units to keep and remove from the preceding position, then the text
to insert. Large splice lists in either direction can travel as one gzip
member if the encoded result saves space. The document stamp stays outside.
The encoder and receiver bound the compressed bytes to 8 MiB and decoded
bytes to 32 MiB. The reader rejects a second member, a length mismatch or
a nested envelope before applying any changes. Explicit document replacements
and small edits use plain input.
The backend checks the base, source length and character boundaries
before reconstructing the text. It validates the resulting document before
recording the change as one undo step. The same commands accept complete source
text for explicit replacement.

## Agent clip inspection

Snapshots of an authored document share a lazy target index. Preset and
effect extraction uses the edit path's exact source range and reads the
owning preset's placement count from that index. Multiple parts using the
same preset count once per placement. Clip and instrument extraction uses
the installed reader's placement proof to count references in the rows
that use the clip. Search can also report an effect's
selected-port usage. Publishing changed authored content gives it a fresh
index.

The installed reader shares ordered declaration slots across revisions.
Selectors look up tracks, presets and buses by name or live ID. Sections
and markers use names. A local rename moves one slot in the name order.
Duplicate names still produce candidates in document order. A miss on an
indexed document is final. A detached document without an index uses
direct lookup. This does not change the cost of listing an entire project.

The clip timeline keeps explicit picks separate from the highlighted group.
The command registry owns shortcut bindings. Group membership drives the
highlight and the drag preview. The desktop command sends the explicit IDs,
single-member override, operation and document base to the placement planner.
It resolves links for that operation against the installed document. A move
preserves row offsets and musical distances. A section takes focus away from
the placement selection so its keystrokes cannot edit hidden targets.

The placement clipboard is local to the open document. It stores shared
references, relative rows, source windows and complete groups. Copy adds no
undo entry. Cut replaces the clipboard only after publication succeeds. Paste
resolves clip identities again and allocates fresh placement and group IDs.
Selection edits and agent arrangement batches share the source splice and
validated readback path. One successful operation produces one undo entry.

The installed reader also indexes the project header, sections and markers
by declaration slot. The form query, declaration batch and desktop marker
and section commands use these source ranges. A name-based edit requires a
unique match. The section lane sends the slot with the document revision.
A rename or boundary drag changes one token in that declaration, preserving
the label, comments and the spelling of the other endpoint. A drag produces
one history entry on release. The lane shares the placement clock and span
index implementation. Both timelines use the same marker gestures, loop
strip and punch overlay in `TimelineRuler`.

A clock map change rewrites the header and keeps surrounding text. A
marker edit replaces just its declaration. The resulting structural edit
still needs document validation because a clock change can affect every
placement. A section selector names a declaration when used alone and
restricts time when appended to a placement query.

A split and a single-placement duplicate use the same placement header
writer as repeat isolation. The editor resolves the slot against the installed
reader, retains the existing reference and allocates one new placement ID.
A split inserts the right piece beside the left. A duplicate appends to the
track in source order and uses the full playback window for its default
musical offset. Detached edits verify the same splice against the complete
document. The canonical preview is a check, never a replacement for the
user's annotated source.

## Clip routes

The authored mixer reuses its topology for exact event-only edits to
clip definitions. The editor checks the retained slots and unchanged
siblings from the project down to the event arrays. Native output facts
still expire with their document stamp.

The clip route picker binds its choices to the document base, placement,
instrument output, edit scope and send being replaced. Native validation
resolves the existing buses and Master against the same audio, sidechain and
control dependencies as publication. Occurrence choices use the staged
isolation. The picker and submitted route edits use native output facts from
explicit playback or export preparation for the current document base and
device rate. A sidechain receiver named in a route needs those facts even if
its clip output is configured by number. A change to the device rate or the
prepared facts invalidates an in-flight read or edit. A gain or send-level
edit on an existing instrument mix can reuse the native validation from
that same preparation when the output and send dependencies remain
unchanged. Creating a mix, materializing an implicit send, or isolating a
clip still follows ordinary route validation. The query leaves the
document and undo history intact.

Detector options retain the graph node, declared output and insert ID from
that same traversal. The picker indexes preset insert groups by canonical
port once per request and charges repeated receiver expansion to the report
budget. Validation without the picker skips this index. The UI requests
input labels only for the selected detector and confirms them against the
current proof on submission. An ordinary send stays connected when adding
a detector path.

The clip output effects editor uses the preset's chain for the selected port.
Its scope is independent of the output gain and route scope. Linked and
definition edits change the shared preset. An occurrence edit isolates a
repeated placement and copies a reused preset when needed. The edit
retargets the selected instrument and publishes any copies and the insert
change in one undo step. Isolation preserves sidechain and control targets
through the scoped edit operations and refuses unsupported automation
dependencies. A stale, refused or unchanged edit publishes no copies or
history entry.

The command checks the document base, instrument, output and preset before
resolving an existing insert by ID. It updates built-in bypass or the
schema-validated Gain factor, or appends Gain or bypassed Compression at
the end of the selected chain. Main and output 1 share a group. Appending
requires a main or numbered output and a preset with no named effect groups.
An edit to an existing slot retains its ID, and appending retains earlier
IDs and positions so automation and detector addresses stay valid. Copied
inserts receive fresh IDs. Direct edits splice the affected source entry or
insert group and validate the result before publication.

The clip editor and mixer use the authored output selectors for display.
When different spellings may address the same port, the views request only
the relevant selectors. The read uses the DSL port catalog and facts already
prepared for the current document and device rate. It never opens a plug-in.
A note edit invalidates the old proof without requesting another lookup for
unchanged selectors. Opening the view or preparing playback can refresh it.
An unmatched sidechain on a placed clip stays visible at a selectable
unverified endpoint, with its authored level, tap and placement scope. Its
fader becomes editable on the verified receiving channel.

The authored instrument picker reads the selected placement's live instance.
It publishes a definition-scoped automation clip with the lane and placement
in one undo operation. Bus, master and instrument inserts share a capture
session. Revision, owner and editor-session checks reject stale touches.
The UI labels dormant bindings without deleting their automation points.

The desktop command filter admits detector inspection and the complete
instrument and insert capture lifecycle for clip documents. Opening an
instrument editor requires the current document base. Shared insert
commands reject positional score requests in clip documents. In the mixer,
a selected detector cable expires on an unrelated revision so that moving
an insert cannot redirect Delete. Editing its own input keeps the selection
only for the revision that acknowledged the edit.

## Conversation selection

The session store remembers a successful New conversation for its workspace
and project, including when the panel closes before the native reply. An
active panel adopts that selection. Automatic restoration waits for pending
New because opening the cached conversation also changes the native lock.
A later explicit selection or document change supersedes the pending reply.

## Attached terminal writes

The desktop answers each edit request once. The backend holds the permit
through publication or rollback. The frontend keeps the editor reserved until
its published state covers the released document, revision and content epoch.
Late replies are checked against the current document and the request that
owns the reservation.

If an approval reply is lost, the frontend sends a refusal with the same
request ID. This joins or retires the original decision before recovery reads
the project. A failed recovery keeps the editor reserved for **Retry sync**.
A pending acknowledgement or snapshot read also offers recovery after five
seconds. This timer only exposes the action. It never releases the writer.
Retry joins the original vote or repeats a read after a confirmed release.
A publication can supersede a recovery read. In that case the old request
must leave the new status and editor alone. See [terminal sessions](../terminal-sessions.md).

## Terminal audition receipts

A hit in the audio cache skips synthesis. A fresh request ID still reserves
space, records a recoverable result before archiving audio, and publishes the
acknowledgement. Under the conversation lock the receipt ledger records the
previous count and byte total before a new request. Compact receipts up to
64 KiB share this reservation. Each atomic receipt replacement includes the
current discovery state, even for transient results. Recent request lookup
and handoff read only the pending record to settle its actual size and state.
Larger receipts use an exact-size intent, with a digest when replacement
lengths match. A failed audition marker cannot publish session activity.
Document mutations still persist their started marker before applying an edit.

## Track preview and playback preparation

A track preview submits one transport position for the new mix. It retains
pre-mute detector sources and their delay compensation. A prepared mix at
the origin can switch to an audition without reopening its instruments.
Dormant sources and clips keep their prepared state. The clip worker
prioritizes contributing tracks, and muted media failures surface when a
mix needs those clips again.

The render worker borrows the resolved project when its presets need no
projection. The streaming mixer view keeps track, bus and master inserts in
the graph. Source lanes own preset inserts and contribute their latency to
that graph. The score interpreter borrows the project for MIDI-only
arrangements. When native performance is present, it interprets a score
projection while the worker schedules the performance commands separately.

Only a hosted lane eligible for progressive loading needs its note spans
before playback. The worker creates detached build snapshots only when it
defers a lane. An edit that retains pending lanes refreshes those snapshots
and their note spans while keeping the generation and latency reservations.

An arrangement rebuild reuses lanes with matching resolved source inputs.
After the new graph is ready, the render worker installs the score it
received with the load request.
When playback changed native state, an instrument that cannot safely restart
gets a fresh owner. Failed preparation returns borrowed lanes to the previous
mix. At an untouched origin, a clip-gain edit refreshes clip media while
keeping the mixer and instruments. An instrument's declared release extends
playback from that lane's last event.

## Playthrough video

The export command renders the stereo mix once through the offline export
path. A hidden desktop webview mounts the same `ArrangementHeader` and
`Arrangement` as the editor. It reads the project once, checks the content
epoch against the audio snapshot, fits the rows to the viewport and drives
its own transport without polling or opening an audio device. No editor
selection, scroll position or playback state is changed.

The audio frame count, including tails, sets the duration and frame count.
For each frame, the project clock maps seconds to quarters. Up to a minute
fits in one view. Longer projects use a musical span that averages 30 seconds.
The viewport origin is the cursor position minus two thirds of that span,
clamped to the first and last windows. Interactive follow and manual
scrolling stay independent of the export. The last frame holds the end
position even when the audio ends between video frames.

The recording view commits layout and waits for fonts and requested sample
peaks. Dense projects keep enough layout width for track controls. The
recording window scales that layout to the output width before WebKit
paints it, with a lower bound on zoom to keep small captions readable.
The host captures only this webview, with one frame in flight.
WebKit on macOS and Linux supplies pixels for a BGRA pipe. WebView2 supplies
PNG frames that FFmpeg scales. The existing export reservation, cancellation
token and publication checks protect the destination. A closed view, stale
project or failed encoder discards the staged output.

## Key types

| Type | Role |
|---|---|
| `PlaybackState` | `Playing`, `Paused`, `Stopped`; the transport's single source of truth. |
| `StreamingPlayback` | The render thread: block production, ring buffer and seek generation. |
| `UndoStack` | Project history, with patch coalescing: a window of entries around the cursor. |
| `edit_history::journal::Journal` | The whole history under the app data folder (`<config>/history/<path key>/`); the stack syncs its window to it at settle points and pages entries from it. |
| `edit_history::Author` | Who made an entry: the person, a conversation's agent, an external client, or a change outside the app. |
| `ToolDef`, `Panel` | One agent tool and its panel policy; the registry both surfaces read. |
| `SilenceReport`, `RenderGrid` (see `render_grid`) | What the grid draws for a range. |

## Depends on

`oc-dsl`, `oc-engine` (with `plugin-host`), `oc-host`, `oc-synth`, `oc-diag` and
`oc-build-parity`, plus Tauri, `cpal`, `rtrb` and `tokio`.

## Rules

- The GUI composes; it does not process audio. A DSP decision belongs in
  `oc-engine` or `oc-dsp`, and the command calls that.
- Every mutation goes through the undo stack, and every command that changes the
  project reports the new revision; the agent surface and the frontend both rely
  on it.
- The audio callback never allocates, locks or blocks; see
  [Playback latency](../playback-latency.md).
- A new command needs a `#[tauri::command]` handler, an entry in the frontend
  API layer and a test at the layer that owns the behaviour.
- Do not start a second HTTP server or a second render path. One agent server,
  one `RenderCache`.

## API

[`api/oc_gui_lib/`](../api/oc_gui_lib/index.html).

## File publication and media reservations

`project_ownership.rs` owns the project lease and the no-overwrite operation
shared by new files and same-folder moves. The relocation guard stays active
through history relocation and cross-folder cleanup. Save and import use
`project_resources::reservations` for media. A save checks up to 32 distinct
parent paths and probes at most eight ancestors per path. A larger set or an
unresolved alias uses a conservative shared reservation, so even an unrelated
import can require a retry. Search holds a read reservation while inspecting
a candidate. These reservations coordinate participating processes only.

`file_rename` publishes both rendered files and project files. Only an
explicit replacement may overwrite a destination. A move must preserve the
original Windows attributes even on refusal. During history relocation,
`project_persist.rs` refuses agent publication before capturing a new write,
so the journal marker and backup still describe the relocated file.


Save As fingerprints the resource targets while preparing the write and checks
their file identity and change stamps under the publication gate. It checks
both new and reused files. Sample credit files must use the managed schema
and match the digest of the copied audio. Rollback preserves reused resources and files
updated by another writer.

The Samples panel captures the document base, media directory, track and
playhead before resolving a sample. The desktop document decision checks for
unapplied input again after the provider, copy, duration check and placement
validation finish. This work runs outside the document lock. A reversible
copy reserves the destination until the panel answers. A lost reply expires
after 30 seconds. A one-use ticket links that decision to the prepared placement, and the backend checks document, content,
save and workspace epochs at publication. Sample Add adopts the copy and any
credit file with one placement and undo entry. The market pull index records
standalone pulls.

### Playback after a clip edit

A score delta invalidates the affected rendered tracks and their mix. A loaded
arrangement can accept the existing mixer or chain update when that update
covers every changed field. A route change, a combined mixer and chain edit,
a topology change or a live CLAP instrument requires a reload. A pending
chain edit must land before the mixer can advance the worker's baseline.
Preview and solo retain their own playback scopes.

Undo, redo and history rewind use the same score delta when replay verifies a
local source change against the installed document. An adjacent step can
keep the proof verified by the journal after the refreshed reader matches
the same base and replacement bytes. Detached history restores and returns
to a transaction's saved base take the full refresh path. Playback gaps
keep the graph cleared until a playable document returns.

### Preparing a listening window

The desktop and agent tools share one idle audition worker per open document.
The desktop submits an intent after opening a project, seeking or committing a
time range in the ruler. A server or headless session submits an intent after a
committed edit or a request to hear the master. Opening a headless project leaves
the worker idle. Pointer moves and provisional batch edits do not start renders.

The worker waits for the document to settle. A seek prepares up to 250 ms before
the playhead and 750 ms after it. A committed ruler range or a listening miss
can prepare the whole requested interval when it fits within four seconds. The
worker resolves both ruler boundaries using the current tempo map, including
after an edit.
The listening command uses prepared audio only when it covers the full request
and still matches the project. Longer requests and arrangements outside the
worker's admitted built-in subset use the ordinary render path. Playback and
export take priority. Exact named renders, bus taps, stems and targeted listening
keep their existing rendering paths. Preparation creates no audio device stream,
exported file or history entry.

The Clip Editor and Resources audition definitions by clip ID. The preview lowers one pass at quarter zero
with the project clock, the clip's own inserts and routes, and the reachable
bus and master processing. Its detector inputs come from routes within that
projection. Placement masks, trims and loops, arrangement automation and
placement-scoped sends apply to timeline playback. Explicit placement and track
previews retain their arrangement projection, including required detector feeds.

While idle, the desktop can prepare the focused editor clip's first output
block in a bounded built-in graph. The clip ID, document revision and output
settings must still match when you start the preview. A sample clip can
bring its prepared audio lanes from an already authorized project folder.
The worker checks the source version before publishing. The preview command
checks it outside the app lock before and after opening the device. The
stream stays suspended until both checks pass. Hosted
plugins, unavailable media and preparation misses use the foreground path.
The background worker opens neither an audio output stream nor a plugin instance.

### Reusing timeline rows

The store expands a sparse edit against the matching base and records
which slots changed. Timeline rows index shared definitions by both name
and ID, including unresolved names. A definition change refreshes its
users. Changing a binding invalidates the reverse index. With the same
clock and shared bindings, a row can reproject just the changed placement
slots when each authored slot still maps to the same visible placement.
Insertions, removals and unresolved bindings can require reprojecting
the whole row. A move removes both old rows from the placement index
before adding either new row. An unrelated snapshot or a different clock
requires a fresh projection. Transport requests reuse the current
project clock until the revision changes or a rollback replaces the
document.

Project replies carry the Rust clock’s resolved meter and tempo segment
origins for the ruler, transport readouts and editors. You can write a
tempo change as an absolute quarter or a bar and beat and see it at the
same place. Tempo map edits preserve the position expression on retained
points. The desktop checks the incoming clock before switching documents.
A refused open leaves the current document and its clock available.

The clip-use index keeps placement bindings and group order when the
changed slots retain their placement and clip IDs. Lookups materialize
immutable views of the current rows. Placement views use weak row keys,
and each publication drops cached group views so the index releases old
row arrays.

Piano roll and arrangement thumbnails share the authored event timing
step. The roll keeps exact cursor positions for edits and reuses timing
for retained event slots. Thumbnails use display coordinates at each
placement's origin and crop to its pass and offset. Their sampler reuses
bounded scratch from counting visible events and can replay timing for
larger parts.

Automation thumbnails place their dots in screen coordinates after mapping
the authored timing into the placement's pass. Dense passages and repeated
passes share a bounded marker budget. Only mounted thumbnails keep prepared
curve geometry, with one pixel-resolution tier of the rendered path per
thumbnail. Zoom within that tier reuses the path. Other tiers reuse normalized
samples while they fit the bounded buffer. On overflow the thumbnail retains
the normalized vertices and streams their samples through the pixel compressor
as needed. The editor's curve and playback retain the authored points and timing.

The piano roll retains note buttons within a document by event ID, member ordinal and
chord size. Unchanged display values keep their DOM attributes, while
keyboard and pointer handlers read each note's current timing and address.
Bulk edits use the authored event slots from that timing pass to resolve
selection after placement isolation changes event IDs. Pointer selection
and pointer edits preserve the roll's scroll position. Entering an
instrument or using keyboard navigation can reveal the selected note.
A keyboard move follows the note after publication if the same selection
is still active and its pitch or start changed. That reveal requires the
original scroll position and no newer pointer gesture. A hidden roll
waits for its first usable viewport before revealing the selection.
Later resizes respect manual scroll.

The AI context meter measures the source when it is first needed.
Verified text edits subtract the removed spans and add their replacements.
The count belongs to the reply until the store accepts it. The transcript,
source and draft have separate dependencies, so typing in the composer
does not walk the project. A full replacement resets the cached count.

### Source checks and history

Put new clip edit rules in `oc_dsl::authored`. `authored::ops::Editor` stages
typed changes against the checked session. Desktop and agent placement
commands share `state::clip_document::placement` and the bounded source
writers in `state::clip_document::splice`. Source edits refresh the installed
reader and reconcile parser IDs with the live document. Each path verifies
through `state::clip_document::Candidate`, which ties the typed edit and the
reader refresh to the same owner on the exact installed base. It checks
canonical text, the size limit and diagnostics before preparing playback.
An indexed point replacement can refresh only the owner. When the canonical
headers, point count and spelling table agree, the check writes the
previous owner once and compares the canonical lines of up to 64 differing
point slots. The scoped check preserves the typed session IDs independently
of the reader's parser IDs. Scoped validation can reuse findings whose
spans survive the replacement. A mismatch in the sparse prerequisites
uses complete canonical comparison of the owner. Detached text,
unsupported owners and edits outside the retained scope use complete
verification. A formatting edit can reuse playback when both the
typed owner and identity watermark fit the installed predecessor.

Structured instrument commands splice only the selected definition when
its clip header and external declarations are retained.
The shared candidate verifies that owner against the installed reader before
publication. Adding a preset or bus and isolating a shared occurrence use
the structural path.

`state::clip_document::publication` rechecks the live document and applies
the caller's policy.
Structured desktop and agent edits check for a new playback gap and enforce
transposition limits. Source replacement and recovery can retain text with a
playback gap so you can edit it. The same installation path updates the
authored document, source and score together.

The agent holds the checked candidate and the original source region while
an edit waits for approval. Publication rechecks the source handle, revision,
content epoch and batch ownership. Automatic review reuses diagnostics from
the matching installed reader and validates detached source separately.
Provisional writes enter review when they advance the content epoch. Taking
back a failed review requires that tool's source, revision, content epoch
and owned batch to match under the project lock.
`oc_dsl::change::describe_authored_edit` classifies scoped changes using
verified owners and indexed clip users. `describe_authored` applies the same
rules after comparing the authored trees. Both return a `ChangeSet`. Score
history uses `oc_dsl::diff::ProjectPatch` over `ast::Project`.
`agent_api::edit_publication` attaches summaries only while the tool's
publication revision and content epoch match.

`state::clip_document::inspection` owns declaration discovery, placement use
counts and the index built on the first indexed read. Agent tools use these
facts to build operation paths, paginate results and write JSON replies.

`state::clip_document::delta` records authored values, source ranges and
identity evidence. `state::clip_document::history` verifies both ends of a
local step before installation and restores the target identities even when
canonical text matches. Its `checkpoints` module selects replay bases and
verifies the [adjacent checkpoint fallback](#desktop-edit-publications)
before the journal head can use it. Scoped replay composes the replacement
fragments directly from checked UTF-8 spans of the original source.
Detached and legacy entries keep their existing replay checks
and fallback. The scoped delta tests cover corrupt endpoints, signed-zero
values and a move across untouched declarations.

The first provisional edit prepares one typed reverse change for the
journal entry and the description-free rollback entry. The batch tracks the
encoded size of its retained rollback entries when adding or removing a step.
Bound terminal clip edits keep those entries in the transaction until
commit. On failure or cancellation, rollback restores the document and
leaves the published undo and redo entries in place.

Repeating a mute on an already muted placement returns the current warnings
without preparing a score, adding a history entry or publishing a revision.
The server still checks the transaction owner, revision and content epoch.

The same mechanism handles a bus gain or a level on an existing send.
The editor keeps the original route destination and tap. Changing either
requires a new routing check. The shared reader is bound to a publication,
so a replacement with the same byte length still invalidates old edits.

A row transfer stages both declarations together and keeps the two splices
separate. Inside a transaction, the journal entry spans the whole batch. The
step's inverse and `EditReply` describe that step. Agent moves, undo, redo
and review rewind carry the same receipt as desktop edits. If a reply misses
its base, the desktop can recover a current committed snapshot of the same
document. It applies the command's selection only when the recovered
revision and content epoch match the reply.
