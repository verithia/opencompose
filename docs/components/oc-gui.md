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

## Attached terminal writes

The desktop answers each edit request once. The backend holds the permit
through publication or rollback. The frontend keeps the editor reserved until
a snapshot covers the released document, revision and content epoch. A late
snapshot cannot overwrite a newer document or clear another request.

If an approval reply is lost, the frontend sends a refusal with the same
request ID. This joins or retires the original decision before recovery reads
the project. A failed recovery keeps the editor reserved for **Retry sync**.
A pending acknowledgement or snapshot read also offers recovery after five
seconds. This timer only exposes the action. It never releases the writer.
Retry joins the original vote or repeats a read after a confirmed release.
A publication can supersede a recovery read. In that case the old request
must leave the new status and editor alone. See [terminal sessions](../terminal-sessions.md).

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
