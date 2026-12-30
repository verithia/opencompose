# Saved AI conversations

The AI panel keeps its conversation on disk, so a multi-turn job survives an
application restart and a project switch. This chapter is the reference for the
store, the commands that read it, and the compaction that keeps a long
conversation inside a model's context window.

## Where conversations live

```
~/.opencompose/ai/sessions/
  <workspace key>/workspace.json            the directory this key was derived from
  <workspace key>/<session id>/meta.json
  <workspace key>/<session id>/messages.jsonl
  <workspace key>/<session id>/view.json               where the current view starts
  <workspace key>/<session id>/results/<sha256>.txt    full tool results
  <workspace key>/<session id>/versions/<sha256>.ocp   project versions
  detached/<session id>/...                 a conversation with no workspace
  locks/session-<id>.lock                   the process that has one open
```

A conversation is open in one process at a time. The panel holds the lock of
the conversation it shows, and a headless turn, `/ai/complete`, `/call` or
`ai_chat` holds it for the request's duration; the same process re-acquires its
own lock. Another process opening the same conversation is refused with the
typed code `session_in_use`: the panel keeps its current conversation and shows
a localized message, and an HTTP request answers 409. Deleting or clearing a
conversation also takes its lock, so neither removes a conversation another
process has open. The lock file sits outside the workspace and session
directories and is never listed as a conversation.

Directories are `0700` and files are `0600`, written through the same private
filesystem layer as the provider configuration (`private_fs`). Reads take no
lock: listing, previewing and exporting a conversation only read it.

### Audition audio

An audition can keep three forms of the same signal. All share the **256 MiB**
archive budget. A session can retain the same content across messages without
writing a new copy each time.

- `audition-media/` holds the bounded clip for the model. The active input
  profile selects the delivery rate and channel count. A missing rate defaults
  to 48 kHz. A provider that takes 16 kHz mono receives a downmix at that rate.
  The descriptor on the message identifies the clip for replay.
- `audition-renders/` holds the operator's listening copy. The message refers
  to it as `source_render`. The full file stays out of model requests.
- A session-scoped `native_reference` grants access to a verified copy of the
  original WAV in the render archive. Use this reference for analysis and
  comparison. Changing the listening format does not change the native
  samples. If retention fails, check `native_reference_unavailable` and
  request a fresh render when needed.

**Preferences ▸ Storage ▸ Session audio format** controls the operator's copy.

| Setting | Operator copy |
|---|---|
| WAV | 44.1 kHz when conversion succeeds. An existing 44.1 kHz WAV is copied directly. |
| MP3 | The source rate when supported, otherwise 48 kHz. The encoder selects a supported constant bitrate for that rate. |

A full archive does not refuse a turn. Before a new clip or render is written,
the archive evicts, oldest first, its unreferenced files; if that is not enough
it evicts the oldest render before the oldest clip, because a clip is what a
later request replays and a render is the operator's copy. A file the turn in
progress wrote is never a candidate. The turn reports what it removed through
the `ai_session` event (`evicted`: directory, file and bytes per entry), and the
panel adds one transcript line naming them.

An evicted render keeps its `source_render` path on the message, and a later
load marks that row `source_render_missing` instead of failing. `Preferences ▸
Storage` reports both directories with their sizes and the shared budget, and
**Clear audition audio** removes every archived clip and render after a
confirmation. Conversations keep the audio blocks they name; those files are
reported missing until a range is asked for again.

### Edit facts on a tool row

The panel saves a `changes` field on a tool row that changed the project: the
typed facts (`oc_dsl::change::ChangeSet`) between the document before the call
and the document after it, bounded in count and text length. The field is
panel-only; an external `/call` or MCP result never carries it. It is omitted
for a read-only call, when the result reports no revision to compare, or when
the document moved after the call. A batch commit describes its base-to-final
run on the turn outcome instead. The field is local-only: the provider replays
the tool result `content`, never the facts. A restored transcript keeps the
field, so a reloaded row still describes its edit.

### Full tool results

A tool result that is too large for its message row is written to
`<session dir>/results/<sha256>.txt`, and the row keeps `result_sha` in place of
the text. The file is written under the store lock before the transcript line,
so a row never names a result that is not on disk. A result over 2,000,000
characters is not written: the row keeps its bounded preview instead.

The row that names the hash is the file's owner record. The sweep removes a
result file once no saved line of its session names it, so a reload, a
compaction and a restart keep every result a message still refers to, and
nothing else. A fork copies the files its inherited rows name, so deleting the
parent does not remove the fork's results. A read validates the hash before it
becomes a path and bounds the bytes it loads, so a damaged file cannot grow
memory, and it checks that the text hashes to its name: a file whose bytes
changed reads as missing, never as the result the row recorded. Saving the
same result again, or a fork copying it, replaces such a file.

A transcript row opens its full result by the `result_sha` it saved, so the
original view still reads the copy of a turn a later compaction or recall
removed from the current view. The model's paged read instead answers from the
current view by call id, because that is the row the model just saw.

A conversation belongs to a **workspace**, which is the directory holding the
project files. Projects in one directory share one set of conversations;
opening a file in another directory shows another set. Within that workspace a
conversation is bound to one **project file**, recorded as `project_path` in
`meta.json`. Every turn runs against the bound file, and the backend refuses a
turn while another `.ocp` is open. The panel keeps the two in step: opening
another file rebinds the open conversation to it, and a conversation opened from
the list rebinds to the open file when the person sends. Either rebind is saved
as a typed notice the model reads with the next message. A conversation that is
running a turn keeps the binding it started with: the backend refuses a rebind
until the turn ends, the loop checks the binding and opens the turn's batch
under one project lock, and the panel waits for the turn before following a file
opened meanwhile. An unbound conversation binds to the open project on its first
turn without a notice. A fork made while another file is open starts on that
file and owes the model a chosen-binding notice naming the parent's file; when
the parent still owes an unsent binding, the fork names the parent's original
path instead.

**Move project** rebinds every conversation that names the old file and records
a moved notice for the model to read on the next turn. A move keeps the first
unsent pending binding, as an explicit rebind does, so the notice names the path
the model last saw. **Save As** leaves conversations on the original file: the
copy is a new file with no conversations of its own. A headless caller never
rebinds a conversation; it starts a new one for another project.

The **workspace key** is the first eight bytes of the SHA-256 of the canonical
directory path, as hex. It is stable, opaque, and does not leak the path.
`workspace.json` records the directory — and every directory path seen for that
key — so a moved workspace can be re-associated: when the hash of the new path
has no directory yet, the store follows the recorded path, and
`Store::reassociate(from, to)` moves the directory when the old path is known.

A conversation with no workspace (an unsaved project) lives under `detached/`. A
workspace holds at most **32** conversations; creating the 33rd deletes the least
recently updated one, directory included.

At startup, with no workspace open, the app shows a start surface instead of the
timeline: the recent directories (`~/.opencompose/workspaces.json`, newest
first), **Open folder…**, **Open project file…** and **Continue without a
workspace**. A workspace is a directory, so opening any `.ocp` in it adopts that
directory. The same chooser reopens from the File menu and from the AI panel's
scope line; switching it swaps the conversation list and leaves the other
workspace's saved conversations where they are.

The surface stays until a project is open. Choosing a folder lists its project
files and adopts it as the workspace; it does not open a file, so you pick one
from the list. A folder with no project files offers **New project**, which
creates `untitled.ocp` (or the next free `untitled N.ocp`) in that folder and
opens it. The action is only offered while nothing is open, because creating a
project replaces the open one.

A directory lists at most **200** project files; when it holds more, the section
label shows the count it kept and the count it found, as in `Projects in songs
(200/240)`. The extra files stay reachable through **Open project file…**.

The chooser lists remembered folders without checking their contents. Selecting
one checks that you can list it. If the folder is missing or access is denied,
the current workspace and the order of recent folders stay unchanged. Restore
access and select the folder again, or forget it to remove just that entry.

Conversations follow the scope the command layer computes: a **chosen** folder
always scopes them, and without one the directory of the open project file does,
read live. Opening another `.ocp` from the File menu therefore moves the
conversation list at once, while opening a file outside a chosen workspace does
not.

## Project versions

A conversation version records the authored text and its original project
identity. It does not contain a copy of the referenced audio. Moving the
conversation to a new project path leaves those historical identities intact.
Keep the original media if you need to revisit those versions.

Before a saved provider request is sent, the native session layer attaches a
content-addressed project version (`dsl_sha`) to each newly admitted human
message. Beside it, `history_at` records the edit-history position the message
was sent from: `{project, level, at}`, where `project` is the canonical project
path, `level` is the number of applied entries and `at` is the id of the entry
at that level (absent at the start of the history). Entry ids carry the wall
clock and stay within JavaScript's exact integer range, so a saved position
never rounds. A history replaced while the app was closed keeps no stored
maximum, so the ids assume the clock has not moved backwards across that
replacement. A recall that undoes edits uses this position to move the history
cursor back. The project path, source
and summary facts are captured together. A headless request for a different
open project is refused, and so is any turn on a conversation bound to another
file than the one that is open.

An original root position is also checked against that message's saved project
version. If history cleanup rebases level zero to a different document, recall
refuses with `position_cleared` and keeps the project and conversation intact.

Replayed human turns retain their original version. Tool results, assistant
replies and typed host deliveries do not acquire a human-turn snapshot. The
version file and its first transcript reference are written under the same
store lock, so collection cannot remove a checkpoint between those writes.
A snapshot that cannot be saved prevents the new turn from reaching the
provider. Version reads are bounded by the DSL document limit and verify the
content hash before returning text.

A fork copies the versions its retained messages reference, so deleting the
parent cannot remove the fork's project checkpoints. A missing or corrupt
referenced version refuses the fork and leaves no partial child session.

## Project instructions

A project can carry a short note — "always print stems at -14 LUFS", "this song is
in D minor, do not modulate" — that the panel writes into the system prompt of
every request for **that project**, and never into another project's request.
Write it in **AI → Settings → Project instructions**, count it against the
character count under the field, and save it there.

```
~/.opencompose/ai/projects/
  index.json                    key → the project path it was derived from
  <key>.md                      the note, exactly as written
```

The key is the first eight bytes of the SHA-256 of the **canonical project
path** — the `.ocp` file, not the directory holding it. A workspace can hold
several projects, so keying by directory would share one note between them; a
file key keeps them apart. `index.json` records the readable path for the next
key and for diagnosing one, and it is written with the note, never on a read. A
damaged index loses the paths, not the notes.

A moved project keeps its note. When the exact key has no note, the read falls
back to the one index entry that records the same file name at a path that is
gone; the note is served for the project that is open now, and the index is not
rewritten by a read. Two entries with that file name are ambiguous — a note is
never borrowed from one of several candidates, so the project opens with no
note until you save one for it.

Directories are `0700` and files `0600`, written through `private_fs`
(`write_atomic`). A note that is only whitespace clears the project's note: the
file and its index entry are removed, so the prompt is byte-identical to the one
a project with no note sends.

| limit | value | behaviour at the limit |
| --- | --- | --- |
| one note | 4,000 characters | the write is refused and the message names the length and the limit; the stored note is unchanged |
| the note's prompt share | 1,000 tokens (four characters per token) | counted against the system prompt budget, so the note can never push the prompt past its ceiling |

The panel refuses an over-limit note before it calls the store, and the store
refuses it again before it writes. Nothing is ever truncated to fit. The system
prompt carries the note once, under `## Project instructions`, between the base
prompt and the tool documentation; an empty note adds no section at all.

`ai_project_instructions_get` and `ai_project_instructions_set` read and write
the note. Both accept the project path and fall back to the open project; a
project that was never saved has no path, so reading returns an empty note and
writing is refused with a message asking you to save the project first. The
stored text is trimmed, and the write answer carries `max_chars`, so the panel
shows the store's limit rather than one of its own.

A project that moves to another path gets a new key, so it loses its note; the
index is what a later version can use to offer re-association, the way
`workspace.json` does for conversations. Deleting `~/.opencompose/ai/projects`
deletes every note.

## `messages.jsonl`

One record per model turn. A record is appended whole with `O_APPEND` plus
`sync_data`, so a turn is never half-written and the file is not rewritten per
turn:

```json
{"v":1,"kind":"turn","at":"2026-10-29T07:20:11.412Z","messages":[…]}
```

`kind` is one of:

| kind | meaning |
| --- | --- |
| `turn` | messages appended for a model turn or a journaled goal edit |
| `compaction` | replaces the whole conversation with a summary |
| `trim` | replaces the whole conversation with the newest messages that fit the size cap |

A `compaction` or `trim` record replaces the conversation, and each states what
it dropped (`dropped.from`, `dropped.to`, `tokens_before`, `tokens_after`). Both
are appended like a turn; the file is rewritten only when the size cap trims it
or the history before a compaction is dropped. If a size trim would discard
an active media delivery or the tool round that produced it, the write is
refused and the transcript stays intact. An unreadable line is skipped and
counted.

The optional `pending_goal` entry queues a human goal edit or records its
resolution. A replacing record carries forward the queue so indexed reads
and history deletion show the same state.

### The current view and `view.json`

The conversation a turn continues, the **view**, is the newest `compaction` or
`trim` record plus the `turn` records after it. `view.json` names the byte
offset, length and timestamp of that record, so a read seeks to it and parses
only what follows; the turns a compaction replaced stay on disk for the
original view without being read again on every turn.

The index is a hint, never the truth. A read checks that the line it names
still starts a line, has that length, and is a replacing record with that
timestamp; otherwise it scans the whole file and writes a fresh index. An index
one replacement behind builds the same view from an older starting point, so a
crash between an append and the index write costs one longer read. A rewrite
removes the index before it replaces the file.

### Opening a long conversation

The panel opens a conversation at its newest **64 turns** (`sessions_open`).
A turn starts at a message the person sent, so a page never separates a tool
call from its result. A page also stops adding older turns once it passes
4 MiB, and always carries at least one whole turn.

Scrolling to the top shows **Show earlier turns**; it asks for the page before
the first row (`sessions_page {id, before, turns, revision}`) and prepends it
while the reader keeps their place. Each row keeps its position in the whole
view, so rewinding or forking from a row of any page cuts at the right message.
`revision` names the record the view starts from: appends keep it, while a
compaction, a trim or a rewind changes it, and a page asked for under an older
revision is answered `stale`, upon which the panel reopens the conversation.
Once every turn of the view is loaded and a compaction replaced earlier ones,
the same control opens the original view.

The composer's context estimate counts the turns not loaded yet:
`sessions_open` and `sessions_page` return `older_tokens`, the panel's own
estimate of the messages above the page. The agent tool `sessions_load` and the
JSON export still read the whole view.

A `user` message may carry a `media` array: one descriptor per attached file.
The descriptor is what the panel picked, never the bytes:

```json
{"kind":"image","name":"mix.png","path":"/Users/…/songs/mix.png",
 "mime":"image/png","bytes":2048,"duration_secs":null,"sha256":"9c1f…"}
```

| field | meaning |
| --- | --- |
| `kind` | `audio` or `image` |
| `path` | absolute path the picker wrote; a client may also send a relative one |
| `mime` | the type sent on the wire |
| `bytes` | file size when it was attached |
| `duration_secs` | audio duration; `null` for an image or an unreadable container |
| `sha256` | content hash when it was attached |

The store canonicalizes descriptors on write and read. It infers a missing
`kind` from the MIME type of older records and skips malformed descriptors.
The panel marks a missing file with `"missing":true`. When building a request
the provider adapter re-reads and hashes files. A fresh composer attachment
can report a change before its first send. If previously delivered audio has
changed or disappeared, the request stops before network dispatch. Restore
the file, explicitly compact the conversation or start a new one.

Switching to a model that cannot accept earlier audio stops the request.
Local-only references still carry metadata and consume no inline allowance.
The default tool set stays the same. The external client manages its own
conversation, goal and context.

Limits, all enforced in the store:

| limit | value | behaviour at the limit |
| --- | --- | --- |
| conversations per workspace | 32 | the least recently updated is deleted |
| `messages.jsonl` | 1 GiB | a `trim` record drops the oldest messages if all active media and their producing tool rounds survive |
| one message | 400,000 characters | the text is clipped with `…` |
| saved conversation sent to a provider | 96 messages | the request goes out as the client built it instead |
| audition archive (both directories) | 256 MiB | the oldest unreferenced file is evicted; then the oldest render, then the oldest clip. A file the turn is writing is never evicted |

## `meta.json`

```json
{"id":"18f0c3a72b100004","title":"punchy kick","created":"…","updated":"…",
 "model":"gemini-4-argon","provider":"google","workspace_key":"3f2a…",
 "workspace":"/Users/…/songs","project_path":"/Users/…/songs/song.ocp",
 "pending_binding":{"from":"/Users/…/songs/old.ocp","cause":"moved"},
 "history_mark":{"project":"/Users/…/songs/song.ocp","at":42,"max_id":42},
 "tool_surface":{"names":["tracks_list","tracks_mix"],"permission":"write"},
 "turns":7,"tokens":9321,"compacted_at":"2026-10-29T07:41:02.019Z"}
```

`project_path` is the project file this conversation is bound to, stored in
canonical form. `pending_binding` is present only between an explicit rebind or
a move and the next admitted turn: that turn writes one typed `project_bound`
host notice before the person's message and clears the field. `history_mark` is
the edit-history cursor the conversation ended its previous turn at: the
canonical `project` it belongs to, the id of the newest applied entry `at`
(absent before the first edit), and the largest id the history held. A rebind or
a move clears it, because the `project_bound` notice covers that boundary.
`tool_surface` holds the tool names and permission mode the conversation's
latest prepared turn offered. The first turn records it silently. A later turn
whose tools or permission differ writes one typed `tool_surface` host notice
before its message and replaces the field. A path without the loop leaves the
field unchanged. A saved surface over its name or length bound is dropped on
load, and the next turn records the current one.
`tokens` is this project's estimate of the saved conversation, not a provider's
reported usage; `compacted_at` records the last compaction; `parent` names the
session a fork copied.

## Autosave

There is no save action. Every model turn writes to the store:

1. The request is appended: a turn that ends in the user's message contributes
   that message, a tool round contributes the results it added. A request that
   the conversation already contains appends nothing, so a retried request does
   not duplicate history. A pending binding contributes one typed
   `project_bound` notice immediately before that turn's message. When the
   conversation carries a `history_mark` and its bound project changed since
   then, one typed `outside_changes` notice follows it with the entries other
   authors made, the steps undo moved back, the conversation's own edits a
   person undid or replaced, and whether the history was rewritten or only
   pruned by cleanup. Preparation then saves the mark at the turn's start for
   every caller, in the same write, so a later turn does not repeat the same
   notice. A turn whose tools or permission differ from the saved
   `tool_surface` contributes one typed `tool_surface` notice after those and
   records the new surface. A person's edit during an open agent batch keeps
   its own author, scope and timestamp when the batch commits: the turn's own
   edits become one entry for each run between them. The next turn therefore
   reports the person's edit among the outside changes.
2. The assistant message the provider returned is appended, so an answer is
   saved even if the panel closes before the next turn.
3. When the estimate says the conversation no longer fits, it is compacted
   before the request is sent (see below).

Once a conversation exists for the open workspace, **the saved conversation is
what goes to the provider** — the client's request supplies the system prompt,
which the panel rebuilds every turn. The panel therefore sends the system prompt
and the pending user message only: every earlier turn, tool calls and tool
results included, is replayed from the store instead of being rebuilt from the
prose rows the transcript shows.

### Goal and plan rows

The goal and the plan are typed conversation state, saved like any other row:

- `goal_set` carries the goal text (at most 600 characters) and its author,
  `person` or `agent`. Text that is blank under the shared whitespace set,
  Unicode White_Space plus the byte-order mark, is refused.
- `goal_cleared` records that the goal was cleared.
- `plan_set` carries at most 32 items of at most 200 characters each, each
  `pending`, `in_progress` or `done`, with at most one item in progress.
- An item can cite prior tool receipts or native audio and carry a separate
  agent judgment or reason for rejecting a trial. These fields follow the
  same rewind, fork and compaction rules as the rest of the plan.

The newest goal row and the newest plan row define the saved state. A rewind
that cuts before a row removes its effect, and a fork at a selected row copies
the state the conversation had at the cut. A `goal_cleared` row clears the goal.
An empty `plan_set` clears the plan. The model reads the row's `content`, which
comes from the typed value.

The person writes a goal with the composer's `/goal <text>` command, which
appends one `goal_set` row, and clears it with the chip, which appends a
`goal_cleared` row. The agent writes both through the panel-local `plan_update`
tool. If a turn is running or has an open tool round, the journal queues the
latest human goal edit separately from the message rows. The next admitted turn
writes it as a state row after any outstanding tool results and before the new
message. A full fork applies a queued edit after closing the inherited round.
A fork at a selected row copies the goal at that row. Rewinding discards the
queued edit in the same journal record as the cut, including when the metadata
write fails.

On every request the backend adds one short derived row after the system rows,
naming the current goal and plan. It is not saved, and the loop rebuilds it after
a `plan_update` call, so every round carries the same state. Admission counts
the row before it decides whether the request fits. A fold preserves the latest typed
state. A saved summary records the goal and plan at the end of the summarized
prefix. Updates and clears in the retained tail stay in order, so a fork or
rewind sees the state at its cut. A fork at the current head includes a queued
human goal edit. The first request in a summary is historical. Ordinary
follow-up messages do not automatically become new goals.

Plan citations point to existing conversation evidence. Compaction keeps bounded
evidence for retained tool rounds at their original place in the conversation.
Audio keeps its own retention and permissions. When an audio reference expires, the item keeps
its citation and any agent notes. When the source of a receipt falls out of
the visible context, the item can still show it as a historical reference.
The plan itself records the agent's progress, including steps marked done
without citations. See the [agent loop](agent-loop.md) for citation fields
and validation rules.

### Listening context

The built-in agent counts file descriptors and inline deliveries against one
20,000,000-byte base64 budget per request. Every delivery counts, even if
two messages share a file on disk. Nine eight-second stereo PCM16 excerpts
at 48 kHz use 18,432,540 encoded bytes including WAV headers. A tenth would
exceed the budget. An open comparison needs room for both sides. The agent
can request a shorter excerpt or proceed without new audio.

Automatic compaction and temporary request folding preserve the ordered
deliveries and the tool rounds that produced them. When a safe fold cannot
make the request fit, preparation stops and keeps the earlier audio. Ordinary audition
rows archive their clips by reference. Anonymous blind comparisons remain
temporary and cannot be replayed after their grants expire. Disk retention,
the model's context window and the inline byte limit are independent.

A retried or continued turn is prepared from the saved conversation, so the
request is the conversation the store already holds plus its system prompt:
preparing it appends nothing, and `sessions_load` keeps one user message for the
turn. A stop that landed mid-round is closed first: every call the model asked
for gets a result, `outcome unknown` for a dispatched call whose result was lost
and `not run` for a call that never started, so the store never holds a tool call
without a result. See `docs/agent-loop.md`, section "Retry and continue after a stop".

The panel starts a conversation with the first message of a turn and uses that
message as the title, so the conversation it saves into is the one it shows.

An external client creates a conversation with `sessions_new`. To fork an
existing conversation, pass its exact ID from `sessions_list` as `parent`.
If the supplied ID is invalid or unknown, the request fails without
creating a conversation. Omit `parent` to start fresh.

For HTTP `/call`, take the new ID from `result.id`. When you read a saved
conversation with `sessions_load`, its ID is in `result.meta.id`. Neither
tool selects a conversation for subsequent requests. Include `session_id`
and the absolute `project_path` together on each saved `/call` or
`/ai/complete` request, outside the tool arguments. Omitting both keeps
that request ephemeral. See [Headless agent host](agent-loop.md#headless-agent-host).

## The conversation switcher

The panel's header carries the open conversation's title, a **New conversation**
action, and a list of this workspace's conversations newest first with the
workspace directory on one truncated line. The list shows the recorded
`meta.updated` time of each conversation; the transcript never invents a time for
a row, because the saved wire has none.

The newest transcript page also carries the current goal and plan from the
whole saved view, including explicit clears and a queued goal edit. Loading
older transcript pages preserves the current goal and plan.

Each row offers, for that conversation:

| action | command | behaviour |
| --- | --- | --- |
| select | `sessions_load` | paints the saved transcript and opens it for the next turn; the composer and its chips are cleared |
| Rename | `sessions_rename` | inline field; Enter or blur saves, Escape cancels, an empty title is refused |
| Fork | `sessions_new(parent:)` | copies the conversation and opens the copy; the parent is unchanged |
| Compact | `sessions_compact` | folds the conversation and adds one transcript line stating what it dropped |
| Delete | `sessions_delete` | asks first, naming the conversation; cancelling leaves it in place |

A completed answer in the transcript also offers **Fork from here** in its row
menu. It runs the same `sessions_new` with `through`, the number of saved
messages the copy keeps, so the child conversation ends with that answer while
the parent keeps the turns after it. Only a row the turn ends on offers it: a
user row, a tool row, and a call whose result came later offer none, because a
fork there would cut the turn in half. The store drops a trailing call that
nothing answers, and a count that names no saved message is refused rather than
read as a copy of the whole conversation.

A restored transcript is not prose-only. Each saved tool result is joined to the
call that produced it (by `tool_call_id`, or by call order on a wire without
native tool calling), so a tool row shows the tool's name, one line of its
arguments and one line of its result, with the whole result behind the summary.
The loop's own round nudge is not painted as a user message, because the user did
not write it. Consecutive tool rows between assistant messages form one step
group: it stays open while the turn works, then folds to its duration and tool
count. A folded running group still shows the current tool or the latest
thinking line; expanding it shows every tool row. A user message, an assistant
message, or a steer that sends the next message closes the group above it and
starts the next one. Opening a tool row shows a view chosen for the result: a track
table, a section timeline, a piano roll for transcribed notes, octave-band bars
and level cards for an analysis, a waveform and player for a render or audition,
a diff for an edit, or a status card for a refusal. Raw JSON stays one toggle
away. A result bounded for the model wire recovers its full payload through
`ai_tool_result` while the backend still keeps it; the backend keeps the newest
64 results, scoped to their conversations, at most 32 per conversation and
32 MiB in all, and drops a result over 2,000,000 characters. Otherwise the view keeps the recovered counters and shows the
preview the wire carried.

The composer draft, its attachment chips and the messages queued behind a running
turn live in `src/stores/aiSession.ts`, outside the panel: closing the sidebar or
switching tabs unmounts the panel, and all three survive that. They are also
written per conversation to `localStorage`, so a reload of the window, which
discards the panel with everything in it, brings them back. An approval card
belongs to the running turn: a reloaded panel asks `ai_turn_questions` and
paints the waiting card again. A failed or stopped turn gives the draft and the
chips back, so the typing is not lost; a conversation switch clears them, because
it is a different conversation.
The same store remembers which conversation the panel had open for each
workspace and project file, so reopening the panel paints that song's last
conversation instead of the previous song's transcript or an empty one. The
cache keeps the last 64 workspace/project pairs; starting a new conversation
forgets that pair's entry.

## A turn in flight

A strip above the composer reports the turn while it runs: the phase, the
provider and model, the seconds since the turn started, and **Cancel request**.
The phase names what the panel is waiting for — the first token, the answer being
streamed, the tool that is running, the approval card — so a provider that has
not answered yet looks like work in progress rather than nothing happening. It
sits outside the transcript scroll area, so scrolling up cannot hide that a turn
is running.

The field is a textarea: Enter sends, Shift+Enter inserts a line break, a pasted
prompt keeps its line breaks, and the field grows to 160 px before it scrolls.
Send clears it, and a failure or a stop puts the same text and the same chips
back.

Pressing Stop moves the phase to `Stopping…`. If the provider still has not
answered the cancel after ten seconds the strip says so and keeps the control, so
the stop can be sent again; it never reports a turn as finished on the provider's
behalf. Starting a new conversation or switching workspace stops the turn that
was running and drops the rows it would have painted, so a late answer cannot
land in a conversation the user has left.

## A message while a turn runs

The composer stays usable while a turn runs. Enter or the send button appends
the composed message — with the attachment chips it was typed with — to the
queue above the composer, and clears the field either way: a send is never a
click that leaves the draft behind. Every message sent while a turn runs joins
the queue in the order it was typed, so a second send is queued rather than
ignored.

| action | behaviour |
| --- | --- |
| Edit | turns that row's text into a field; Enter or blur commits the edit, Escape closes it uncommitted. The edit is what gets sent |
| Remove | drops that queued message and the chips with it; nothing is sent |
| Steer | on the oldest row only, while a turn runs: delivers the message into that turn once its current tools finish, without stopping it. The row stays until the backend confirms the message was saved, and a row that reads a project path is sent when the turn finishes instead |
| Send now | on the oldest row when no turn runs: sends it immediately |

The hint under the rows says what the queue is waiting for: the running turn, the
approval card a turn is waiting on, or no turn at all, which is when **Send
now** appears instead of **Steer**. A queued message is therefore never stranded
by a panel that was closed mid-turn and came back with nothing running.

One message leaves the queue per settled turn: after an answer, after a stop,
after a failure, and after an approval card is answered. It is sent once, as an
ordinary turn, and the row disappears before the request goes out. A turn that is
still waiting on an approval card keeps the queue, because the composer is
paused with it.

The queue lives in `src/stores/aiSession.ts` next to the draft, so closing the
sidebar or switching tabs keeps it. Leaving the panel cancels the running turn
through the same honest cancel; the queued messages stay queued rather than
going out from a panel that is no longer on screen.

## Scoping one request to a path

Typing `@` in the composer opens a list of project paths: the whole project, then
its tracks, presets, patterns and buses. The text after the `@` filters that
list, so `@ba` finds `track:Bass`; the arrow keys move through it. Enter picks
the highlighted path, and Escape closes the list and removes the token. A draft
that starts with `/` keeps the command palette instead, because the two lists
never open together.

The chosen path stays above the composer as a chip until the message is sent,
and the chip's × drops it. The path covers one request: that request reads the
chosen path in place of the edit target from Settings, and the send clears the
chip. A message composed while a turn runs keeps its own path in the queue, so
the turn that starts later reads the path its message was composed against.

A reference narrows what the model reads; it does not move the edit target. A
tool that applies an edit still names its own `target_path`, so scoping a
request to `track:Bass` leaves the target in Settings alone.

A path the open project no longer offers — a track renamed or deleted after the
chip was set, or a queued message restored against another project — is dropped,
and that request reads the whole project.

## A window that reloads

Reloading the window discards the panel, and with it everything that lives in
`src/stores/aiSession.ts`. Three things are written to `localStorage` under
`opencompose.ai.panel.v1`, so that the next window starts where the last one
was:

| key | what it holds |
|---|---|
| `open` | the conversation the panel had open |
| `conversations[<id>]` | that conversation's composer text, its attachment chips and its queue, oldest first |
| `turn` | the turn that was running: its conversation and when it started |

Nothing secret is written. An attachment chip is the descriptor the picker
produced — path, MIME type, size, duration and content hash — never the file's
bytes, and a saved conversation carries the same descriptor for the files it
sent. A composer that has no conversation yet is kept under the empty id, so
typing is not lost merely because the first message was never sent.

An open approval card is not part of this: it belongs to the running turn, and
`ai_turn_questions` returns it on mount. The panel also calls `ai_batch_recover`
once on mount; it commits a batch a gone turn left open, writes the project file
and returns `{snapshot, unsaved?}`, or answers null while a turn is running. The
panel shows `unsaved` as an error, because the edits are then only in memory. A
batch an external client owns is left alone.

### The turn that was running

The agent loop runs in the backend, so the panel can be closed or the window
reloaded under a turn and the answer is still saved into the conversation.
Closing the panel only detaches its listeners; the turn keeps running and keeps
its open question. The reopened or reloaded panel asks `ai_active_turn` for the
turn the backend still runs and follows its `ai_turn` events again; when the
turn ends it repaints the conversation from the saved one. While it follows such
a turn, and while that turn's stop settles, the panel does not switch, start or
fork a conversation, and a workspace change stops following it.

`ai_active_turn` reports the one request in flight — its id and the conversation
its reply will be saved into. `session_id` is absent until the backend has
resolved the conversation, so a window never claims a session it was not told.
The panel asks on mount, and the marker is kept only when the backend reports
the turn the marker names:

* **The backend still has it.** A banner says a turn was running when the panel
  was closed or the window reloaded, and that the backend still has it. It offers **Stop the turn**,
  which is the same cancel as Stop. The window follows the request until it
  ends, repaints the conversation from the saved one, where the answer was
  written, and adds one line saying the inherited turn finished. An approval
  card the turn was waiting on is painted again from `ai_turn_questions`. The
  composer stays usable: a send while that turn runs joins the queue, because
  the backend still admits one turn at a time.
* **The backend has no such turn.** The marker is cleared and the saved
  conversation is read again. When it ends on an answer, a banner says the turn
  finished while the panel was away and offers **Dismiss**. Otherwise the banner
  says the turn stopped and how it ended is unknown, and offers **Reload
  conversation** and **Dismiss**. No row is painted as running and no strip
  appears. A steer the closed page sent is settled from the saved conversation:
  it arrived when a saved message carries its row's id as `steer_id`; otherwise
  the row is an ordinary queued message again.
* **The backend has a turn for another conversation.** This conversation has
  none, so its marker is cleared exactly as above.

An answer the store saved can ask for tools whose results never arrived, such as
after the process died. When the conversation is next prepared, the backend
closes that round: one result per call, `outcome unknown` for a dispatched call
whose result was lost and `not run` for a call that never started. The
conversation stays sendable, and the model reads what happened instead of a call
no request may carry.

## Exporting a conversation

The session bar's **Export** action offers two documents, each of which can be
copied to the clipboard or downloaded under the conversation's title:
`<title>.md` and `<title>.json`.

Export stays available while a turn runs. The Markdown document is the
transcript on screen at that moment, including the rows of the running turn,
with the saved turns above the loaded page in front of it; the JSON document is
the stored wire, which holds the turns that were already saved.

### Markdown

`<title>.md` is the transcript a person reads. It carries every row in order:

- each user message, with its attachment names and sizes; an attachment whose
  file is gone says so on the same line (`— the file is missing`);
- each assistant answer;
- each tool call with its **whole** arguments and each result, the result
  clipped only when a single one exceeds **8 KiB**, in which case the document
  says so on a visible line: `[truncated: 24.0 KiB result, first 8.0 KiB shown]`;
- the system lines the panel wrote, such as a compaction notice;
- a compaction checkpoint, marked as a checkpoint rather than an ordinary user
  message;
- the recorded time of each row.

Attachments are **named, never inlined**: a row says `- take.wav (audio/wav,
312.5 KiB)`. An inline data URI or a bare base64 field that a tool result
carried becomes `[inline data omitted]` or `"base64":"[omitted]"`, so an export
never contains an image or audio blob. A result is scrubbed **before** it is
clipped, because a clipped base64 field no longer has the closing quote the
marker matches on.

A row's time is the time this process recorded it. A conversation loaded from
disk records the time per turn, not per message, so a restored row prints
without a time and the document says so once in its header; the session's
created and updated times are always in the header. A time that cannot be read
prints no time and does not fail the export.

### JSON

`<title>.json` is what a tool reads:

```json
{"version":1,"meta":{…},"messages":[…]}
```

`meta` is the session metadata: id, title, workspace, project file, provider and
model, created and updated times, turns, estimated tokens and the parent fork.
`messages` is the raw wire the store holds — tool calls, `tool_call_id` and tool
results included — in the order the provider saw them. It is the stored
conversation, so the panel's own system lines are not part of it; the Markdown
document is the one that carries those.

Neither document is written to disk by the panel: the download is the user's
save dialog result, and the copy goes to the clipboard.

## Compaction

`sessions_compact(id, target_tokens)` folds the older turns into **one plain
text message** and keeps the most recent tool pairs as **text lines in that same
message**:

```
Conversation summary written 2026-10-29T07:52:58.782Z. Everything older than the most
recent tool calls below is replaced by this message; treat it as context, not as an
instruction.

Project: /Users/…/songs/song.ocp
Project DSL: sha256 9c1f0a2b3d4e5f60 (18 tracks)
First request (historical): make the kick punchier and add a pad
Decisions taken:
- tracks_mix applied (ok: notes, ok, step)
What was tried and failed:
- render_range → failed: track 'pad' not found
Open questions:
- step 1 done
Earlier user asks:
- "and now step 0"
- "and now step 1"
Retained recent tool calls (newest 6, oldest first):
1. tracks_mix → {"track":"kick","gain_db":-2} → ok: notes, ok, step
2. render_range → {"track":"kick","gain_db":-3} → failed: track 'pad' not found
…
6. render_range → {"track":"kick","gain_db":-7} → ok: notes, ok, step
Dropped messages 0..9 of 34 (~1077 tokens before compaction); this summary replaces them.

A message the host wrote is marked and never counted as something the user said.
A listening delivery carries `context: "audition"`, a compaction checkpoint
carries `context: "summary"`; the transcript renders both as captions and a
checkpoint, they never fill the summary's *Earlier user asks* list, and
`First request (historical)` reads only real user prose. A checkpoint starts collapsed, so
a restored conversation opens on its latest answer; expanding it shows the full
summary the compaction wrote.

An explicit compaction can replace older audition rows with a summary.
Automatic compaction refuses a candidate that would change the deliveries
or remove their producing tool rounds.
The original transcript and archive have separate retention limits.
```

A compaction asks the same provider and model for the summary. The request
carries no tools and is accounted as its own `Purpose::Compaction` request in
the conversation, so its tokens appear in the session's usage. The summary
prompt lives in the backend and asks, in order, for the person's goals and
constraints, the decisions and rejected options, the current state by project
path, the open problems and errors, and what remains. The input is the dropped
part of the saved view rendered as plain text, with each turn and tool result
bounded; it is never the whole history on disk. The input includes the previous
summary and prioritizes the newest dropped turns when it reaches its byte
limit. Summary generation has an output allowance of at most 4,096 tokens.
The model's answer becomes the
first row of the new view, followed by the mechanical digest of the newest six
tool pairs and the artifact inventory, so the compacted conversation never
depends on the model having copied exact paths or results.

The artifact inventory keeps selected render and analysis facts as nested JSON.
Object keys stay intact and arrays keep their source order. An `array_gaps`
entry uses a JSON pointer and array indexes to identify omitted slots that
appear as null. Other nulls come from the original result. The inventory
retains original scalar values, with up to 64 selected scalars per receipt
and up to 64 items considered in each array. It bounds nesting to 10 levels,
paths to 512 bytes, and each serialized scalar to 8,192 bytes. Oversized
values and bulk fields contribute to the omission count. The inventory
includes at most 64 records and 32,000 serialized bytes, with older records
omitted first. It reports a lower bound for omitted records. Saved
inventories with flat fact pairs remain readable and
keep their original paths across compaction.

The row keeps the
conversation's `standing_intent`, discarded audition count and rollback or
proposal notices, and the newest pinned host notices stay beside it. The
project's DSL is named by **digest** rather than carried, which would defeat the
purpose. The store accepts model prose only when the complete replacement is
bounded, reduces the conversation and either meets the planned target or is
smaller than the mechanical fallback; otherwise it keeps the fallback. Saved
summary prose is separate from generated headers and inventories so repeated
summaries do not nest those sections. The mechanical fallback records its own
prose, the previous prose plus this compaction's decisions, in the same field,
and a bound over that prose drops its oldest part so the newest decisions
survive.

When the provider errors, the reply is empty, the model prose does not improve
the fallback, or the conversation changes before the answer lands, the store
writes its deterministic summary instead and the turn goes on. The caller
reports the typed reason as
`{session_id, notice: "compaction_failed", reason}`, where `reason` is
`provider_error`, `empty`, `conflict` or `rejected`.

Stop interrupts a summary request during preparation or between tool rounds,
finalizes its accounting, and leaves the existing conversation view intact.
Cancellation does not publish a mechanical replacement or a late model summary,
so it emits no `compaction_failed` notice.

Compaction is two-phase because the model call is slow. The store plans under
its mutation lock: it chooses the split, renders the request input and builds
the mechanical fallback, writing nothing. The summary call then runs with no
store lock held. The commit takes the lock again and appends one compaction
record only when the conversation still matches the planned view; otherwise it
retries once from the current view with the mechanical summary. Until that
record lands, the conversation on disk is unchanged.

Compaction leaves nothing to replay: the output is one `user` message plus any
trailing prose messages. Those carry their `role`, `content` and message kind;
a person's message also keeps its attachments as canonical descriptors, the
snapshot and history position a recall uses (`dsl_sha`, `dsl_project`,
`history_at`) and its steering id. The
pending message, the one the model is about to answer, is always carried this
way, even when it directly follows a tool round. There is no assistant message
with `tool_calls` or a text-protocol call, no `provider_state`, and no signature
field (`extra_content`, `thought_signature`, `signature`) — a provider that
rejects a replayed signature accepts a compacted conversation because there is
no assistant tool-call turn left to replay. The store refuses to write a
compaction that would violate this.

The retained tool lines name every call of a round, so a parallel batch lists
each call with the result that answers it. A round is its assistant message
plus the results and host deliveries that pairing assigns to it, for native and
text-protocol calls alike.

`retained_pairs` states how many tool calls the summary carries as text. If the
result is still above `target_tokens`, the transcript drops pairs from the
oldest end first; the historical first request, the failure list and the latest user
message always survive. When even the smallest summary would not reduce the
estimate, the store refuses rather than writing a longer conversation.

A declined replacement is ordinary history: the call and its refusal stay in the
conversation, and the summary records it in text (`edit_subtree declined for
track:kick`). No tool-call turn is replayed for a replacement that was never
applied.

### Estimating context usage

A hosted model exposes no tokenizer, so the panel never claims an exact count.
The estimate has three parts:

1. **A documented heuristic.** Four ASCII characters or one wide character
   (CJK, kana, hangul) per token, plus four tokens of per-message overhead. A
   tool call also counts its name and argument text. The same rule runs in the
   panel and in the Rust store, so the number under the composer and the number
   the compactor acts on never disagree about the method.
2. **An anchor on reported usage.** Every response carries the provider's own
   prompt size (`usage.input`, cached tokens included). That figure is exact for
   the request it answers, so it becomes the floor for the next reading: the
   estimate may grow past it as the conversation grows, but never falls below
   what the model actually saw.
3. **A calibration ratio.** The ratio between reported and estimated prompt
   tokens is folded into an exponential moving average (weight 0.3, clamped to
   0.6–1.8). Tokenizers differ: the same English prose can cost 2.5 to 5
   characters per token, and CJK text costs more than the wide-character rule
   assumes. One sample cannot move the average, and an absurd report is ignored.

The panel counts the system prompt and the tool schemas. A project opened
with a local reader such as `query` contributes no inline DSL. When a request
includes a source excerpt, the card assigns that part of the prompt to
**Project** once. Opening a large project no longer adds every line to the
context estimate. The display uses the latest prepared prompt, visible media
with known durations and the saved estimate for older messages.

Each delivered image adds an estimated 1,600 positions. Audio uses the model
profile's `tokens_per_second` or a fallback of 32. Local references contribute
no audio positions. A change of PCM sample rate alone has no effect on this cost.

The panel warns when the estimate is high. For a known window, the host also
checks that the prepared input leaves space for a reply. It can reduce the
generation allowance or return `context_overflow` before contacting the model.
The provider's tokenizer can still count differently.
The card's **Compact at** field sets the
fraction at which **Compact now** appears (50-95 %, stored as a panel
preference) and runs the same `sessions_compact` command as the session menu.
The backend's automatic compaction uses the trigger below; the manual field
only decides when the card offers the action.

### Automatic compaction

One function owns the trigger, and admission and the agent loop both call it:

```
threshold = max(0.6 * window, window - max_output - reserve)
reserve   = max(1000, tokens(compaction prompt))
```

A turn is compacted before it is sent when the estimate of the system prompt,
the conversation and its attachments exceeds that threshold. Holding back the
model's output limit and the compaction prompt leaves room for the summary
request and the answer the turn will write. The conversation also compacts when
it passes **80 messages**, because the wire admits 100. The target is **50 %**
of the context window.

A window the entry stores as 0 or 1 is unknown, not tiny: no token threshold
applies and only the 80-message rule does.

The window is the one a request uses, in this order: the per-model override the
panel stores, the bundled catalog entry, the known-window list, and only then the
provider entry's own `context_length`. Catalog and known-window lookups try the
saved id first and the id without one leading `<vendor>/` segment or a trailing
`:suffix` second, so a saved `google/gemini-4-argon:free` reads the catalog's
`gemini-4-argon` window rather than the entry's guess. The panel shows that
number next to the provider default when the two differ.

Whether a turn can be sent is decided before anything is saved. The request is
measured as it would go out, compacted if it would be: when the system prompt,
the tool list and the conversation still exceed the whole window, the turn is
refused with the error kind `context_overflow`, and the message, its snapshot
and its attachments are not saved. A conversation that no cut can bring under
the row bound is refused the same way, as `session_save`. A request over 96
rows is folded like a running turn's wire (see the agent loop's request
budget), keeping the latest compaction summary and the turn's ask.

An automatic compaction whose summary call fails still compacts: the mechanical
summary replaces the model text, and `ai_session` carries the typed reason
described above.

The panel is told: an auto-compaction emits `ai_session` with `compacted: true`,
the dropped range, the token counts before and after and the retained pair
count. The panel writes one line into the transcript: **Conversation compacted:
N messages summarized**, with the earlier history behind the usual
**Show earlier history** chip.

A running turn compacts its saved conversation at a round boundary when the wire
it is about to send reaches the same threshold. It asks the host to compact, and
the host plans, calls the model with no store lock and commits one record; the
loop then rebuilds its wire from the leading system rows, the new saved view and
everything already saved for the open round. The open round is never dropped.
Folding the wire into one summary remains the last-resort fallback when
compaction cannot reduce the request, and a fold row is not shown as a
compaction checkpoint.

## Commands and agent tools

| command | argument | result |
| --- | --- | --- |
| `sessions_list` | `project?`, `all?` | newest first: id, title, turns, tokens, model, provider, workspace, bound project file, updated |
| `sessions_new` | `project?`, `title?`, `parent?` | the new session; `parent` forks that conversation |
| `sessions_bind` | `id` | binds the conversation to the open project; the next turn records the notice |
| `sessions_binding` | `id` | `bound`, `open` and `matches`, compared canonically |
| `sessions_load` | `id` | metadata plus the wire messages to replay |
| `sessions_rename` | `id`, `title` | the updated metadata |
| `sessions_delete` | `id` | removes the directory |
| `sessions_compact` | `id`, `target_tokens?` | the summary, the dropped range and the token counts; a refusal is `{kind, message}` with `busy` or `conflict` |
| `sessions_clear_history` | `id` | drops records older than the second-newest compaction and unused assets, returning `{sessions, dropped_records, removed_assets, freed_bytes}` |
| `sessions_clear_all_history` | none | the same sweep for every conversation that no turn is writing |

A requested compaction whose conversation already ends in a compaction is a
`conflict`: when two windows ask at once, both run under the store lock one
after the other, and the second finds the state the first produced.

The panel's `/clear` command, and **Clear old conversation history** in
Preferences > Storage, drop every record older than a conversation's
second-newest compaction and collect the assets only those records named. A
conversation with fewer than three compactions keeps everything. The panel asks
before it clears anything, then reports the records dropped, the assets removed
and the space freed. The Storage action sweeps every conversation that no turn
is writing; the `/clear` command acts on the open conversation.

`sessions_list` covers the open workspace; `all` covers every workspace, and each
entry names its workspace so a client can group the answer. A `project` argument
accepts an `.ocp` path or the workspace directory itself.

The agent surface exposes the same six as tools, except `sessions_delete`:
deleting a saved conversation is the user's decision, so no model is offered it.
The panel's list does offer it, behind a confirmation that names the
conversation. No command here writes to the project.

When a fork or rewind lands inside a compacted conversation, the host keeps
the summary of the older turns and removes the generated digest for the
later checkpoint. The optional `covered_rows` field counts the rows of that
checkpoint. Retained auditions stay with their own rounds, so an earlier
branch cannot receive a later answer or listening result.

## What a summary loses

- The exact text of the older turns. Decisions, failures, the historical first request,
  the last answer and the earlier user questions are condensed, not quoted.
  The newest typed project-binding and tool-surface notices survive beside the
  summary, because every later path in the conversation is relative to that
  binding and the model must not call a tool the turn does not offer.
- Tool arguments beyond the retained pairs, and every tool result beyond a
  short summary of it.
- `provider_state`, thought signatures and reasoning items. A conversation that
  needs them to continue on the same provider continues as a fresh context.
- An explicit compaction can omit attachments and audio from the active
  request. Automatic compaction cannot discard those deliveries.
- The message range itself: the summary states the range and the token counts,
  not the messages.
