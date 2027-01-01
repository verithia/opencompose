# Run session tools from a terminal

Use `ocp session` to give a script or external model one workspace, project
and conversation. You control the reasoning loop. Tool calls need no model,
provider key, microphone or playback device.

## First contact

Read the `workflow` array in the successful `start`, `discover` or `attach`
reply before requesting tools. Pass it to the model in order if a harness
consumes the JSON. The guide reflects the current host, project kind and edit
policy. Regular status polls omit it. Run discovery again if you need it.
Use the directory in the guide to find available operations by family.
Read `session schema NAME` for the arguments of an unfamiliar tool.
For one `query` or `edit` operation, use `session schema NAME --op OP`.
For the full inventory, run `session tools` and use entries with
`available: true`. The terminal client chooses which schemas to load.

For local changes, extract and replace one owner. Keep the server as the
source of truth. Avoid generating a parallel copy of the song in a script.
Use the root for initial creation or an intentional whole-project replacement.

## Get a matching CLI

Download `OpenCompose-CLI-<version>-<platform>.zip` from the same release as
your installed desktop app. Choose `macOS-universal`, `Linux-x86_64` or
`Windows-x86_64`. Verify the ZIP against the release's `SHA256SUMS.txt`.
Extract it and run `ocp` (or `ocp.exe` on Windows) from that folder or by its
full path. The ZIP contains the CLI, `LICENSE` and
`THIRD_PARTY_LICENSES.txt` at its root. Install the desktop app separately.
To run `ocp` by name from any directory, add the extracted folder to `PATH`
yourself.

On Linux, `ocp` needs the ALSA and X11 runtime libraries (`libasound.so.2`
and `libX11.so.6`). Installing the desktop `.deb` through your package
manager pulls them in. If you use the CLI on its own on Ubuntu, install
`libx11-6` and the ALSA runtime (`libasound2t64` on 24.04 or `libasound2` on
22.04).

For a standalone session, add `--host-bin PATH` to `ocp session start` and
give it the path to the native desktop executable.

- **macOS.** Use the executable inside `OpenCompose.app/Contents/MacOS/`.
  Look up its filename in the `CFBundleExecutable` entry of
  `OpenCompose.app/Contents/Info.plist`.
- **Linux.** Use the executable installed by the `.deb` package. The AppImage
  launcher may run the host as a different process, which prevents the CLI
  from confirming that it started the host.
- **Windows.** Use the installed desktop app's native `.exe`.

The host uses the desktop runtime without creating a webview. On Linux it
still needs a graphical session.

## Try the installed app and CLI on macOS

Save a clip project and quit OpenCompose to release the project lock.
In Terminal, run this example in Bash.
Set `project` to the saved `.ocp` file and `cli` to the extracted
executable. The example assumes you installed the app in `/Applications`.
It starts a read-only session with a separate profile and an automatically
assigned loopback port. The subshell shuts the host down on exit. Your
session data stays in the demo profile under Application Support. Let
OpenCompose create the profile folder. It refuses to use an existing
folder without its private profile marker.

```sh
(
    set -e
    project="$HOME/Documents/OpenCompose/Sketch.ocp"
    cli="$HOME/Downloads/OpenCompose-CLI/ocp"
    app="/Applications/OpenCompose.app"

    executable=$(plutil -extract CFBundleExecutable raw "$app/Contents/Info.plist")
    export OPENCOMPOSE_CONFIG_DIR="$HOME/Library/Application Support/OpenCompose-CLI-Demo"
    mkdir -p "$HOME/Library/Application Support"
    export OPENCOMPOSE_AGENT_PORT=0

    scope=(--workspace "$(dirname "$project")" --project "$project")
    ready=$("$cli" session "${scope[@]}" start \
        --host-bin "$app/Contents/MacOS/$executable" --title Sketch) || {
        printf '%s\n' "$ready" >&2
        exit 1
    }
    host=$(plutil -extract host raw - <<<"$ready")
    conversation=$(plutil -extract session raw - <<<"$ready")
    session() {
        "$cli" session "${scope[@]}" --host "$host" --session "$conversation" "$@"
    }
    trap 'session shutdown' EXIT
    session status
)
```

## Start and inspect a clip project

Build both binaries with `cargo build -p oc-cli -p oc-gui` and put the build
directory on `PATH`. By default `ocp` looks for `oc-gui` beside itself.

Run this example from a checkout with Bash, Python 3 and jq. Use a new
profile directory so your regular settings and conversations stay separate.
On Windows choose a new profile under `LOCALAPPDATA`. See
[Headless agent host](agent-loop.md#headless-agent-host) for profile rules.

```sh
work=$(mktemp -d)
export OPENCOMPOSE_CONFIG_DIR="$work/profile"
cp crates/oc-gui/frontend/src/ai/clip-example.ocp "$work/song.ocp"
ready=$(ocp session start --workspace "$work" --project "$work/song.ocp" \
    --title Sketch --allow-edits) || exit 1
printf '%s\n' "$ready" | jq '{version,protocol,mode,session,revision,clips,workflow}'
ocp session discover

# Pin all later requests to the selection you made.
host=$(jq -r .host <<<"$ready")
conversation=$(jq -r .session <<<"$ready")
session() {
    ocp session --host "$host" --session "$conversation" \
        --workspace "$work" --project "$work/song.ocp" "$@"
}
session status
session tools | jq '.tools[] | select(.available) | .name'
session schema clip_operation | jq .tool.inputSchema
echo '{}' | session call list_skills --id skills
echo '{"id":"dsl-subtree-paths"}' | session call read_skill --id paths
summary=$(echo '{"view":"summary"}' | session call project_get --id inspect)
jq '.result | {view:"targets",expected_revision:.revision,expected_content_epoch:.content_epoch}' \
    <<<"$summary" | session call project_get --id first-page
```

For clip projects, repeat the page request with the returned `next_offset`
as `offset` and a new request ID until `next_offset` is null. Keep the original
revision and epoch throughout. On a stale read, restart with a new summary.
Use fresh request IDs for that summary and the first page too. Reusing an ID
replays its receipt. For large projects, search or narrow by owner first.
Each page uses one of the conversation's 4,096 request IDs.
Use `placements`, `instruments`, `outputs`, `routes`, `events`, `automation` and
`points` for detail. For example, give `events` the instrument's `owner_id`.
Match extra instrument outputs to their routes by `output_id`.
Extract `clip:<clip_id>` for the exact output declaration, since
the instrument's own subtree excludes its sibling declarations.
Each page returns at most 50 items and fits in 8,000 encoded bytes. Labels
may be abbreviated. Use `project_extract` on the owner for an `oversized`
item. An empty `project_get` request still returns a full snapshot. Send an
object with documented fields only. Unknown fields are refused to prevent a
misspelled page request from unexpectedly returning the entire project.
For a clip project, `project_search` matches full names but can abbreviate labels.
If `truncated` is true, narrow the query or page through `targets`.
Search and target pages use `null` for the placement count of buses and their effects,
including master effects. Inspect the routes to see which placements feed each bus.
For an effect on a preset output, these views count each placement selecting
that output once. A named port that needs a device lookup can make the count
unknown. Full snapshots retain the preset owner's count.

Supply an existing project inside the workspace. `session start` opens the
project with the authored clip reader and stops if parsing fails. Existing
scripts that still pass `--clips` continue to work. Check the returned `clips`
field before editing.

Use `--title NAME` to create a conversation. To reopen one, replace
`--title Sketch` with `--session "$conversation"` in the same profile and
capture the new host ID. Omit `--allow-edits` for read-only project access.

Startup returns after the host opens the project, holds the conversation
lock and answers an authenticated request. `discover` inspects the current
profile without attaching. One listener owns discovery in each profile.
Profiles in one account use a shared project lock in the account data
directory, even when they have different temporary folders.

If `session start` cannot access the selected workspace or project, check
the JSON `code` and the recovery hint on stderr. The terminal and the host
can have different access to the same folder.

- For `project_not_found`, verify both paths and reconnect a missing volume.
- For `project_access_denied`, check file and folder permissions for the app
  running the command. On macOS, check the affected location in **System
  Settings → Privacy & Security → Files & Folders** for the responsible app.
- For `project_access_timeout` or `project_unavailable`, check that the
  storage location is responding and readable. A timeout alone does not
  establish a permission problem.
- For `project_in_use`, another OpenCompose process owns the project lock.
  For `session_in_use`, another process already holds that conversation lock.
  For `busy`, another host owns the local agent endpoint lock.

After restoring access, retry the same start command. A `project` error
can mean the file is invalid or too large. Check the selected reader and
the file contents before trying again.

Discovery reads a private local endpoint file, verifies a fresh challenge
at the literal loopback address and sends the request on that connection.
It refuses proxies, redirects and automatic reconnects. Keep the profile,
including the separate shutdown proof, private. The host saves that proof
before it advertises the endpoint. If the launching terminal closes before
you receive the result, run `ocp session discover` in the same profile and
verify the project, conversation and host before resuming or shutting down.

### Preview a local edit

Continue with the example project from the previous section. `query` returns
the matching event lines and the document version for `edit`. Use one edit
call for an ordered list of changes to the same selection. This example
previews a velocity change to the shared definition.

```sh
selector='clip(line).instrument(voice).range(0q,4q)'
page=$(jq -n --arg selector "$selector" '{op:"events", $selector}' |
    session call query --id local-read)
jq --arg selector "$selector" '.result | {
    op:"transform_notes", $selector, document_start, event_base,
    expected_revision:.revision, expected_content_epoch:.content_epoch,
    dry_run:true, changes:[{op:"scale_velocity", factor:0.85}]
}' <<<"$page" | session call edit --id local-preview
```

To shift the phrase up two semitones and build a crescendo in one Undo,
replace the example's `changes` array with
`[{op:"transpose",semitones:2},{op:"velocity_ramp",from:52,to:94}]`.
The host applies both changes to every match, including later pages.

For timing changes and seeded variation see [the edit operations](agent-surface.md).
Use `session schema edit --op transform_points.insert` for the schema and
example for inserting one automation point. `session schema query --op
incoming_routes` returns the arguments for inspecting one receiver. Read the
example from `.tool.example` and the schema from `.tool.inputSchema`. Omit
`--op` for the full definition. If an authored project has an unsupported
playback feature, check `playback_gap` for its owner,
form and explanation, alongside `playback_gap_code`. A successful edit
can preserve an existing playback limitation. Verify the sound separately.

Read `result.transform` for the predicted changes. To commit, use a fresh
request ID and set `dry_run: false`. When the query returns `event_base`, echo it with the
original version. The host checks the full matched set, including events past
the last item displayed. An unrelated edit can survive. A changed match or
a different installation requires a new query. Without that field, use a
fresh revision. For another page, send `next_cursor` as `cursor` and
`next_offset` as `offset` with the original version, selector, operation
and `resolved` setting. To edit one repeat, read the placement ID with
`query` and use `placement(id).pass(n)` as the selector. Set
`make_unique: true` when the edit may split or copy the placement. See
[Local queries and edits](agent-surface.md#local-queries-and-edits).

To verify a single committed placement transform, use the selector in
`result.transform.readback_selector` with a fresh `query` and `op: "events"`.
It follows the new placement and preserves the time filter. A split can
change both the placement ID and the pass number. If the field is absent,
resolve the placement and its instruments again before editing.

For a change with forward references, use a single `edit` with `op: "batch"`.
For example, replace a voice and append the new preset it needs. The caller
supplies a current query result in `page`. The following request only previews
the change.

```sh
jq '.result | {
  op:"batch", selector:"project", document_start,
  expected_revision:.revision, expected_content_epoch:.content_epoch,
  dry_run:true, changes:[
    {op:"replace", selector:"clip(line).instrument(voice)",
     dsl:"- voice | preset: glass\n    @0q D5 q mf"},
    {op:"insert", dsl:"@preset glass | source: builtin, plugin: \"builtin.open_synth\""}
  ]
}' <<<"$page" | session call edit --id preview-voice
```

Check `result.declaration_count` and the warnings before committing with a
fresh request ID. Each selector binds to the original project. Use disjoint
owners. When renaming a declaration, replace its references in the same
edit. A replacement keeps the selected owner's identity in this session,
even when another change moves its source position. Unedited references
still resolve by name. After reopening the project, query fresh IDs.

For an insertion that can survive an unrelated edit, read the anchor and
pass its insertion guard back on the change.

```sh
echo '{"op":"declaration","selector":"track(Keys)"}' |
  session call query --id read-keys |
  jq '.result | {
    op:"batch", selector:"project", document_start,
    expected_revision:.revision, expected_content_epoch:.content_epoch,
    changes:[{op:"insert", after:"track(Keys)", declaration_base:.insert_base,
              dsl:"@track Bass"}]
  }' | session call edit --id add-bass
```

Use `declaration_base` from the same query for a replacement or removal.
See the [agent tools](agent-surface.md) for exact range edits, whole bars
and copying a preset into an instrument.

The outer terminal `batch` groups multiple calls and can still require valid
intermediate results.

### Read tempo, meter, sections and markers

Call `query` with `{"op":"form","selector":"project"}`. The page lists the
`@project` header when present, then sections and markers. Each ordinary row
has its local `dsl` and a reusable `selector`. Ask for `header`,
`section(verse)` or `marker("A, B")` directly to inspect one declaration.
`section(verse)` refers to the declaration itself. Use
`project.section(verse)` to inspect placements in that time span.

Pass the returned selector to a `replace` change in the declaration batch
above. Supply the complete declaration of the same kind. For example, move
the marker with `{"op":"replace","selector":"marker(intro)","dsl":"@marker intro @3:1"}`.
Keep any unrelated header settings in the replacement. When a map point
sets the starting tempo or meter, change that point. A change to the hidden
base value alone is refused. Use `insert` to add declarations or `remove`
to delete a section or marker. Names must stay unique within each kind at
the end of the batch. Refresh the query after a rename.

## Edit, undo and retrieve an audition

Continue in the same shell. This program uses the command's JSON output
and submits the registry argument object on standard input. For a file use
`call NAME --id ID --file args.json`. Use `batch --id ID` to apply edits in
one revision with one undo entry. A batch accepts up to 16 operations and
1 MiB of combined mutation arguments. Use `call` for reads, undo, and redo. Use a fresh ID for each new operation.

Use `--description` on a single call to title its row in the conversation.
For a terminal batch, give each entry its own optional `description` beside
`tool` and `args`. The following example uses the connected shell function above.

```sh
echo '{"view":"summary"}' | session call project_get --id inspect-summary \
  --description 'Inspect the project before editing'
```

Use one line of plain text with at most 160 Unicode characters. Keep paths,
source, credentials, and other private details out of the title, which can
be saved in the conversation. A description that fails validation returns
`invalid_description`. Omit the field or supply `null` in JSON to use the tool
summary. Replaying a request ID requires the same arguments and descriptions.

```sh
export ready
python3 - <<'PY'
import base64, json, os, pathlib, subprocess, uuid

bound = json.loads(os.environ["ready"])
command = ["ocp", "session"]
for key in ("host", "workspace", "project", "session"):
    command.extend(["--" + key, bound[key]])

def run(*args, body=None):
    p = subprocess.run(command + list(args), input=json.dumps(body),
                       capture_output=True, text=True)
    reply = json.loads(p.stdout)
    if not reply["ok"]:
        raise RuntimeError(reply)
    return reply

def call(name, **args):
    return run("call", name, "--id", uuid.uuid4().hex, body=args)

summary = call("project_get", view="summary")["result"]
page = call("project_get", view="targets", expected_revision=summary["revision"],
            expected_content_epoch=summary["content_epoch"])["result"]
# The small example has one page and one instrument.
path = next(row["path"] for row in page["items"] if row["kind"] == "instrument")
current = call("project_extract", path=path)["result"]
source = current["dsl_text"]
replacement = source.replace("C4 q", "F4 q", 1)
if replacement == source:
    raise RuntimeError("Expected the original example")
check = call("project_validate", path=path, dsl=replacement)["result"]
if not check["valid"] or check.get("playback_gap"):
    raise RuntimeError(check)
edits = [{"tool": "project_edit", "description": "Raise the opening note", "args": {
    "path": path,
    "expected_revision": summary["revision"],
    "base": current["base"],
    "dsl": replacement,
}}]
edit = run("batch", "--id", uuid.uuid4().hex, body=edits)
print(edit["revision"], edit["changed"])
audition_id = uuid.uuid4().hex
run("call", "audition_range", "--id", audition_id, body={"start": 0, "end": 2})
audio = run("artifact", audition_id)
with (pathlib.Path(bound["workspace"]) / "excerpt.wav").open("xb") as out:
    out.write(base64.b64decode(audio["audio"]["base64"]))
print(audition_id, audio["source_render"])
if audio["source_render"]:
    print(call("audio_analyze", path=audio["source_render"])["result"])
call("undo", expected_revision=edit["revision"])
PY
session shutdown
```

Pass `expected_revision` from a current read on every edit, undo or redo.
For a clip replacement, pass the `base` from `project_get`, `project_extract`,
`project_context`, or `project_dsl` and the current `expected_revision`.
You can also pass the exact old source as `expected_dsl`. Choose one form
per call. The combined JSON arguments of all mutations in one invoke have
a 1 MiB limit. Use a base and a small subtree replacement for large
documents. Mutation acknowledgements are compact. To refresh clip targets,
call `project_get` explicitly. If the full inspection exceeds the result
limit, use `project_search` to find a target and `project_extract` to read
its declaration.

When the edit result includes `next_warning_offset`, request more diagnostics
with `project_validate` on that replacement. Pass the offset as
`warning_offset`. This read never repeats the edit. See
[warning pages](agent-surface.md) for the bounds.

For placement edits pass the current `expected_content_epoch` and IDs from `project_get`.
To group several edits, append more `project_edit` objects to `edits` in the
example. Supply the path, base and replacement for each target, and use the
same `expected_revision` throughout. Send reads, auditions, undo and redo
as separate calls. A rejected member rolls back the batch.

A committed edit reports its document version and stage results in
`outcome`. `applied` describes the in-memory commit. `journaled` describes
undo history. `persisted` describes standalone file publication and is
skipped for an attached desktop. `archived` describes the activity entry
or audition. `acknowledged` describes whether the server saved the reply.

### Find a lost request

After attaching or reopening the saved session, run `session recent` if the
client lost its request IDs. The reply lists up to eight document-edit
requests and eight other requests, most recently updated first. Each item
contains `id`, `tools` and `state`. Only requests for the current binding whose
tools are still permitted appear. A batch has one ID. Use opaque IDs without
secrets or project content.

| State | Next action |
|---|---|
| `succeeded`, `cancelled`, `failed` | Read `session progress ID` for the saved result. A large result may have expired. |
| `committed` | Check the receipt for unfinished publication, archive or acknowledgement work. |
| `reserved` | Only the ID was reserved. Retry the identical request with that ID. |
| `started`, `inspect` | Check progress and inspect the live project or requested output. The operation may already have edited the project, written a file, or retained a reference. |

Listing recent calls never executes them. It omits arguments, results and
audio. A request leaving this list keeps its original ID and receipt.
The list describes past operations. Read the live revision and local source
again before preparing another edit.

After an interrupted response, run `progress ID` or invoke the same request
with the same ID. A completed request returns its saved reply. A request
with `retry: "resume"` retries pending completion stages. An interrupted
request that had only reserved its ID can run on retry. If execution
started and the server could not save its commit record, the reply is
`indeterminate` or reports `retry: "inspect"`. Check the requested result
before submitting a new request. After reopening, the server verifies the expected
bytes at the original path and the journal cursor it loaded with them.
Completion it cannot verify is reported as `unconfirmed`. If another edit
superseded the pending commit, its remaining work is reported as
`superseded`. Both outcomes use `retry: "inspect"` and leave the live
document unchanged.

Both `render_range` and `audition_range` accept zero-based `tracks` positions
in project order. In clip projects, count the visible rows in
`project_get`’s `authored.project.tracks` array. A selected row includes all
its placements and instruments. Other rows stay out of the mix while needed
sidechain detector feeds remain active. `render_range` combines source taps
into one stem per visible track and refuses ambiguous shared-sample stems.

For short stem exports, request the interval you need. Eligible native
projects retain just that interval for the master and track outputs.
Processing can start earlier to preserve effect history. A long interval
with many tracks can still exceed the offline memory budget.

Omit the output path for `audition_range`. It uses the offline render
service. The session stores the listening clip and an optional full render
under its audio settings and archive budget. `artifact ID` returns the
bounded WAV clip as base64, the original time range, the truncation flag
and the full render path when available. `full_render_format` describes the
engine render before archiving, `source_render_format` describes the retained
file, and `inline_audio_format` describes the listening page. Each reports
sample rate, channels, frame count and time span in project seconds. Ordinary
WAV archive copies use 44.1 kHz. Retained synchronized renders keep the native
float WAV and project clock. Frame count and duration can be unavailable for
compressed media without a reported extent. `full_render_frames` counts
engine frames at `full_render_format.sample_rate`. You can retrieve an artifact
again after reopening the conversation. A cache hit describes the audio
render only. Each new audition still records its own result and history.
Copy material you need to keep outside the archive.
Clearing the archive or exhausting its budget can make a file unavailable.
If archiving stopped before it retained an audition, recovery reports
`result_expired`. Use a new ID for another render. If older activity was
pruned or recovery encounters a transcript record over 16 MiB before it
can verify the activity, the archive stage reports `unconfirmed` and
`retry: "inspect"`.

Use `audio_analyze`, `analyze_notes` or `audio_compare` on retained
`source_render` files from that conversation. Analysis refuses arbitrary
paths and external project overrides. For a reference
comparison, pass both retained paths, `duration` (up to 30 seconds), and
`reference_start` and `candidate_start` in each file's own seconds. For
example, use `reference_start: 136` and `candidate_start: 0` when the retained
audition starts at project second 136. The comparator uses the reference
rate for both passages and reports `comparison_sample_rate`. Set
`allow_mismatch: false` to require equal rates and frame counts. Whole-file
comparisons are strict by default. Retrieve listening clips separately with
`artifact` or `audition_clip_source`. Use WAV archive settings for note analysis.

### Blind listening

Use `audio_compare` with a single `blind` object. Choose two authorized
`native_reference` values or the retained paths from `audio_reference_attach`.
For example, send the following arguments after replacing the references.

```json
{
  "blind": {
    "op": "prepare",
    "reference": "native:<first>",
    "candidate": "native:<second>",
    "duration": 2,
    "channel": "stereo",
    "clip_sample_rate": 48000
  }
}
```

The two excerpts must fit their sources and last from 0.4 to 8 seconds.
Use `reference_start` and `candidate_start` for different file origins.
The host matches the delivered levels with static gain, preserves timing
and refuses silence or an unverifiable match. Listen to `blind.a_audio` and
`blind.b_audio` in the result. Save `blind.pair_id`. Keep the same session and
client binding. A second preparation replaces the previous pair.

- Repeat playback with `{"blind":{"op":"replay","pair_id":"<id>"}}`.
- Submit `{"blind":{"op":"judge","pair_id":"<id>","preference":"a"}}`.
  The choices are `a`, `b` and `tie`. This consumes the pair and reveals
  the mapping, source support, measured loudness and gain for each excerpt.

The host holds the raw references for up to five minutes within the archive
budget. A restart or expiry ends the trial. Use the originals separately to
measure dynamics.

### Synchronized measurement

For project-clock comparison, request one full-graph window. For example,
this terminal `render_range` call prioritizes row 17, the processed return
of the `room` bus and the signal driving its first effect's sidechain.

```json
{
  "path": "capture.wav",
  "selector": "project.range(5:1,5:3)",
  "stems": true,
  "float_wav": true,
  "retain_audio": true,
  "retain_tracks": [17],
  "capture_buses": ["room"],
  "capture_detectors": ["bus(room).fx1.sidechain1"]
}
```

Rows use zero-based indices. A row captures its contribution before routing.
A bus output follows its processing and fader, before outgoing sends. A
detector includes the sum of all routed feeds at their send levels. The
address must resolve to one active receiver. Two aliases of the same input
count as a duplicate. The graph still processes all dependencies. In contrast,
a separate track audition can change the mix feeding a shared processor.

Use the mix's `native_reference` or those in `retained_sources`. Pass two
references to `audio_compare` with `alignment: "project_clock"`. The result
reports each artifact's native frame span, revision and capture context,
along with a measured lag and zero applied shift.

The master is separate. Explicit bus outputs, detector inputs and priority
rows share 16 retention slots. Other rows can fill the remaining slots.
Inspect `retention_manifest` when `retention_limited` is true. Shorten the
window for a byte limit. Muted and absent rows have no file to retain and
count as omissions only when requested. A partial capture grants no native
references. The WAV and clock metadata share the session archive budget.
The workspace export remains available independently. `signal_stems` maps
the named taps to their exported files.

To compare stages within a single pass, include
`capture_stages: ["bus(room).tap(source)", "bus(room).tap(fx1)"]` in the
render request. The first tap measures the input sum. The second follows
the first insert. For a single placement output use a selector such as
`placement(lead).instrument(voice).out(main).tap(source)`. The full mix
supplies the time range. A stage cannot select its own pass or time range.
These taps share 16 explicit slots with buses, detectors and priority rows.

By default, compare sources from the same open document revision. To compare
two committed states of the same signal, use the ordered capture IDs in
`revision_pair`. The host still checks project identity, tap, owner, native
frame span, musical clock, alignment and dependencies. A new document
installation cannot be substituted for either capture. Keep both references
before reopening. If the clock changes, add
`musical_range: "project.range(5:1,7:1)"` to the same ordered request.
Each capture must cover its own complete passage, at most 30 seconds.
Read `musical_range.reference` and `musical_range.candidate` for independent
project spans, file offsets, durations and levels. The host does not
stretch either take, shift samples, estimate lag or score waveform similarity.

For an explicit pair, the signal includes upstream sends, detector inputs
and control feeds. Both captures must use the same renderer build when
comparing dependency evidence. The host fingerprints direct audio clips and files
loaded by the built-in sampler. It also checks kit timing and decoded layers.
A self-contained OpenSynth state file can qualify with an explicit loudness
trim. Automatic calibration of external state and indirect, unverified media
cannot establish repeatability. The report lists added and removed media
in `project_clock.dependency_changes`.
Keep existing files intact. Overwriting the same reference or location
produces `project_clock_media_changed`, even if the file size is unchanged.
Use a new filename to compare an intentional change of sample.

A signal that depends on opaque plug-in state, unverified instrument or
insert media, unverified kit timing, or an incomplete dependency record
cannot establish a match. Capture both sides again if earlier artifacts
lack the required evidence.
Check `project_clock_dependencies_unverified` for the affected side and
reason. To compare simultaneous taps of such a signal, capture them
together and omit `revision_pair`.

`render_range` and `audition_range` accept a musical `selector` instead of
explicit time and target fields. For example, `project.range(5:1,7:1)` keeps
the full graph. `bus(room).range(8s,10s)` taps the processed return.
Single-return windows include all sidechain feeds and compensate the
return's own processing latency. With a declared export rate, this tap uses
that rate even if the listening copy is downsampled.
`track(Keys).section(verse)` isolates the row with its detectors.
`placement(a).pass(2)` isolates the second iteration. Supply a placement
when a definition has multiple possible positions.

To inspect one stage, put `.tap(...)` before the optional time restriction.
Choose a single performance. A row with more than one contributing source
needs a placement or instrument selector to disambiguate it.

| Selector | Signal |
| --- | --- |
| `placement(a).instrument(lead).tap(source)` | Source after placement trim, before output inserts |
| `placement(a).instrument(lead).tap(fx2)` | Output after the second insert, including the first |
| `placement(a).instrument(kit).out(out2).tap(post_fx)` | Configured second port after its inserts and before output pan, fader and sends |
| `bus(room).tap(source).range(8s,10s)` | Input sum before bus processing |
| `bus(room).tap(post_fx).range(8s,10s)` | Return before bus pan and fader |

Omitting the port selects the main output. The numbered port must be present
in the selected performance. A verified unique name such as
`placement(a).instrument(kit).out("Bus 2").tap(post_fx)` also works. A missing
inventory, ambiguous name or inactive port causes a refusal. Use a numbered
port when a device supplies no names. A single tap cannot also request dry mode,
stems or other captures. Use `float_wav` with `retain_audio` and pass the
returned `source_render` to analysis. For an audition, prefer its
`native_reference` over the lower-rate clip. When you audition with a
selector, both the receipt and each native audio page carry the address
in `clock.signal_selector`. Two taps can have identical samples and distinct
references. Use a synchronized capture when comparing signals on the
project clock.

Bounce defaults to `.tap(post_fx)` for supported complete placements. Use
`placement(a).tap(source)` to print before output inserts or
`placement(a).tap(fx1)` to print through the first insert. Earlier cuts
require one placement on a supported main output and carry the remaining
inserts and sends on a live bus. A cut after an insert can be refused when
an output also sends the dry signal. Check `print.tap`, `print.insert_bus`
and `print.remaining_inserts` before committing your dry run.

For synchronized float WAV captures the declared export sample rate takes
precedence over the device rate. Set `retain_tracks` to up to 16 distinct
zero-based row numbers to prioritize those rows within the same full mix.
Inspect `retention_manifest` for omissions. Use the returned `native_reference`
for analysis. A worker can pin one capture or a pair, fetch a bounded WAV
page from the original and then release those grants. Keep PCM out of model
messages. Here `before` and `after` are the two render result objects.

```sh
left=$(jq -r .native_reference <<<"$before")
right=$(jq -r .native_reference <<<"$after")
session pin-native-audio "$left" "$right"
jq -n --argjson a "$before" --argjson b "$after" '{
  reference:$a.native_reference, candidate:$b.native_reference,
  alignment:"project_clock", revision_pair:[$a.clock.capture_id,$b.clock.capture_id]
}' | session call audio_compare --id check-pair
session native-audio "$left" --id read-page --start-frame 0 --frame-count 512 |
  jq -r .audio.base64 | base64 --decode > page.wav
session release-native-audio "$left" "$right"
```

Follow `next_frame` until it is null. The limit is 65,536 interleaved samples
per page. A release revokes the session grant and leaves workspace exports
in place.

For offline measurements, use `source_render_format` and the actual retained
file's time span to check available bandwidth, channels and frames. The
analysis reports describe the retained file. Read `measurement_validity`
under `oc.audio_measurement_validity.v1` for exact readings, bounds and band
coverage. Short windows can have usable level measurements while spectral
measurements are unavailable. Read `measurement_validity.score.value`
alongside its `eligible_weight` and `total_weight`. A null reading or score is
unavailable. An older result without a recognized schema has unknown support.

Use `content_libraries {}` for registered libraries or `soundfonts_list {}`
for installed SoundFonts. Both list the bundled GM bank when available. Pass
an id from `soundfonts_list` to inspect its programs. Use `bank`, `query`
and `inspection.next_offset` to filter and page through the results. Directory
scans, alternate catalogs, arbitrary SoundFont paths and signed-index lookup
are available through the desktop workflow. For sampler source keys and
drum-kit voices, query `devices_catalog` with `instrument: "builtin.sampler"`
or `instrument: "builtin.drumkit"`.

For a delay on the first insert of an `echo` bus, ask the same catalog for
the stored timing controls.

```sh
session call devices_catalog --id echo-controls <<<'{"target":"bus:echo","effect_index":0,"intent":"time"}'
```

Use `key` to look up one parameter. For another page, send the same query
with the returned `next_offset`, `revision` and `content_epoch` as
`offset`, `expected_revision` and `expected_content_epoch`.

For a bass preset named `bass`, find the relevant OpenSynth controls with
`{"preset":"bass","intent":"glide"}`. Read `activity`, `requires` and
`unit`. Pass the returned `path` to `project_extract`. Change the intended
`params` in the extracted definition and validate with `project_validate`.
Use that same path and the extraction's `base` and `revision` to guard
`project_edit`, as in the earlier edit example. A preset edit affects each
instrument using it. To isolate one placement first, see
the `make_preset_unique` operation in [Local queries and edits](agent-surface.md#local-queries-and-edits).
Compare short `audition_range` calls with the same placement and time window
before and after the change. Use each request ID with `artifact`.

A structured clip operation that introduces a playback gap fails with
`clip.playback`. The host rolls back the batch, including earlier steps.
Explicit source edits can leave a valid clip document that cannot play. In that
case the receipt includes `playback_gap_code` and a bounded `playback_gap`
explanation for the final revision. Its `owner` and `form` identify the
unsupported feature when known. Intermediate batch steps are omitted.
Absence of a gap does not guarantee that media or plug-ins are available.

## Compare alternatives from one parent

In a saved Clip conversation, prepare two independent batches against the
same current `base`. This example uses the `session` helper and the `line`
clip from the earlier example project. Each candidate changes the written
pitches of the same instrument by a different interval.

```sh
base=$(session call project_dsl --id ab-base <<< '{}' | jq -c .result.base)
trial=$(jq -n --argjson base "$base" '{
  $base,
  a:[{op:"transform_notes", selector:"clip(line).instrument(voice)",
      changes:[{op:"transpose", semitones:2}]}],
  b:[{op:"transform_notes", selector:"clip(line).instrument(voice)",
      changes:[{op:"transpose", semitones:5}]}]
}' | session call trial_prepare --id ab-prepare)
trial_id=$(jq -r .result.trial_id <<< "$trial")
comparison=$(jq -n --arg trial_id "$trial_id" '{
  $trial_id, tap:"master", start:0, end:2
}' | session call trial_compare --id ab-compare)
```

The reply contains aligned measurements in `.result.comparison` and the two
WAV excerpts in `.result.listening.reference_audio` and
`.result.listening.candidate_audio`. Read the excerpts from this reply. A
replay of a successful prepare or compare returns `result_expired`. A trial
uses the same verified tap and clock for both candidates. Preparation and
comparison leave the project, its file and its Undo history intact.

Choose a candidate and submit the adoption in its own request. Reuse the
parent revision from the preparation receipt while the project is unchanged.

```sh
jq -n --arg trial_id "$trial_id" \
  --argjson expected_revision "$(jq .revision <<< "$trial")" \
  '{$trial_id, candidate:"b", $expected_revision}' |
  session call trial_adopt --id ab-adopt
```

To abandon the alternatives, call `trial_discard` with `trial_id`. Adoption
requires the session's current edit permission and records one Undo entry.
If the project or its media changes, read the new parent and prepare again.
For supported taps, devices and limits see
[Compare alternatives from one parent](agent-surface.md#compare-alternatives-from-one-parent).

## Attach to an open desktop

Launch the desktop with `OPENCOMPOSE_SESSION_ATTACH=1` in its environment.
Open a saved project in a workspace that contains it. In the assistant
panel, select a conversation bound to this project or choose
**New conversation**. With attachment enabled, that button creates and
selects an empty conversation for the saved file. No provider, key or
first message is required. Opening the panel alone creates nothing.
An untitled project still waits for the first message. Save it and choose
**New conversation** to attach before sending anything.

In a terminal using that profile, run `ocp session discover`.
After a restart, the desktop can reopen the project before the assistant
panel restores its conversation. If discovery returns `binding` and asks
you to select a conversation, open the panel and check the selection.
Select the project's conversation if needed, then run discovery again.
You can close the panel after selection. Discovery itself never opens or
creates a conversation.

Verify `mode` is `desktop` and check all four identities yourself.
With the same shell function above, set `work`,
the project filename, `conversation` and `host` to the selected values.
Run `session attach` to use that open document, including unsaved changes.
The status bar shows **External agent (ocp) · Connected** while attached.
The client name remains visible during **Editing…** and **Syncing…**. An
attached client can be a script or an agent. You can edit in the desktop
while the terminal is idle.

The assistant panel labels external tool calls by origin and shows the
description you supply for each call. Without a description, the row shows
the operation and target when available. A tool call containing an edit batch
names up to two of its actions in its summary. Expand the row for the bounded
argument preview. DSL fields show their byte count, including inside a batch.

Apply or discard pending source
text in the editor before an edit. The desktop keeps its own save decision.
Finish an open picker or a tempo or meter edit before requesting a change.
During a terminal write the clip editor waits for the result. You can still
stop playback. If a reply takes more than five seconds, use **Retry sync**, then
check the project and request status before repeating an edit. Synchronizing
reads the project again without submitting another edit.

Run `session detach` to release the attachment. The desktop stays open.
Returning to the same conversation after viewing the DSL keeps the
attachment. Switching workspaces revokes it, even if you return to the
same conversation. Starting or selecting another conversation, reopening
the project or using Save As to change its path also revokes the previous
attachment. Discover, verify and attach again. If the desktop is busy,
wait for the current operation to finish before switching.
Restart without the environment variable to disable attachment for
that process.

| Surface | Authority |
|---|---|
| Desktop panel | Offers workspace and tool set selections. Can ask for approval or review an edit. |
| Attached terminal | Requires desktop opt-in, an exact open binding, and a ready editor for changes. The desktop receives one edit publication per changed commit or content epoch refresh. |
| Standalone terminal | Pins one project until shutdown. Writes successful edits through the project save path when launched with edit access. |
| Direct HTTP and MCP | Use the [agent surface](agent-surface.md) on an ordinary host. Their broader authority is unavailable on a terminal-only launch. |

Both terminal modes use the saved permission and respect the last saved tool
selection. If a terminal request holds the conversation, retry permission
changes after the request finishes. A tool requiring a person returns
`approval_required`. A terminal cannot authorize an installation,
replace a project, save to another path,
switch conversations, start playback or drive a provider. The catalog shows
the current policy in `available` and `reason`. A skill gives guidance only.
The assistant panel keeps its own goal and plan. A terminal agent manages its
goal and plan in its own client.
In desktop server mode, external tool calls stream live into the conversation
as individual unfolded entries. When a batch rolls back, the rows distinguish
the failing call, rolled-back calls, and skipped calls. The interactive editor
hold ends as soon as the committed document publishes. The conversation saves
bounded activity details for admitted calls, including reads, no-op edits,
failures, and cancellations. Binding and envelope errors occur before
admission and leave no tool row. A completed row describes execution.
For committed changes, check `outcome.archived` in the receipt separately.
If storage fails, a read or a failed request can remain visible only until
the conversation closes. History identifies the external client.

### Clip-mode session tools

Clip-project sessions expose scoped editing, inspection, reference, and
workspace-contained audio tools:

- **Local transforms.** Use `query` to read an arrangement window or the
  authored events in a sequence. Use `edit` to update chord pitches, velocity
  or existing automation point values on the same checked selection.
- **Scoped authoring:** `project_insert` appends or inserts new top-level
  `@preset`, `@clip`, `@track`, `@bus`, `@section`, `@group`, or `@master`
  blocks without rewriting `project` and returns the created target IDs.
  Pass either `before` or `after` with a current top-level `track:<id>`,
  `clip:<id>`, `preset:<id>` or `bus:<id>` from the inspected document.
  Omit both to append. The anchor retains its leading comments, line suffix
  and trailing indented comments. A nested path cannot anchor a declaration.
  `clip_operation` handles single-placement gestures (`move`, `make_unique`,
  `mute`, `unmute`, `trim`, `split`, and `duplicate` with optional
  `delta_quarters`). By default, the copy begins at the end of the entire
  placement, including every repeat and any partial last pass. Supply a
  positive `delta_quarters` only for `duplicate` to set a different distance
  from the start. The receipt keeps the original `placement_id`. For a
  split or copy, `created_placements` contains the new ID and
  `readback_selector` selects it. For `make_unique`, `created_clip_id`
  identifies the new definition. Read IDs again after reopening.
  Multi-call `project_edit` / `project_insert` batches chain
  the staged `base` automatically across steps.
- **Range & overlap inspection:** `project_get` supports `view: "active_range"`
  and `view: "coincident_triggers"` with optional `start_bar` / `end_bar`
  bounds. `ocp check` and `project_validate` also emit non-blocking
  `authored.placement_overlap` warnings when active placements overlap on the
  same track row.
- **Targeted & paged audition:** `audition_range` and `render_range` accept
  `tracks`, `exclude_tracks`, `clip_id`, `placement_id` (auto-windowing when
  `start`/`end` are omitted), `instrument_id`, `output_id`, and `dry: true`.
  Both accept `bus` to hear a processed return with the full graph and sidechain
  feeds active. Omit target and track selectors for a bus tap. Set `preRoll`
  for host warm-up in seconds. It leaves the published time window unchanged.
  When inline audition audio is capped, `audition_range` returns `truncated: true`
  with `delivered_end_s`, `next_start_s` for contiguous continuation, and the
  untruncated file in `source_render`, when retained. Read
  `source_render_format.frames` for the file's frame count.
- **Workspace-contained media & references:** `audio_reference_attach` imports
  a workspace-contained audio file into the conversation archive and returns a
  `source_render` path usable by `audio_analyze`, `audio_compare`,
  `analyze_notes`, `audition_clip_source`, and `audio_clip_transients`.
  With edit permission, `sample_pull` writes to `media/samples` beside the
  bound project. A local pull reads from the configured sound folders and
  copies to `media/local-samples`. The session schema accepts no `dest`.
  `render_range` requires an existing parent directory inside the workspace.
  With `retain_audio: true`, the same call attaches the exported mix for analysis
  and returns a `source_render` path with file-relative geometry. If retention
  fails, `source_render_unavailable` is true and the workspace export remains
  available. References expire when the archive reclaims them.
  `separate_stems` uses an existing workspace directory for its output, with
  the workspace root as the default. It stages a private copy of the input
  (up to 256 MiB). External separators run with the host's permissions.
  Stage files for `import_aligned_stems`
  in the bound project's `handoff/` directory.

### MIDI handoff

Use a saved clip project with edit permission. Send the current
`expected_revision` with each request. To export only the second timeline
row, call `midi_export_handoff` with `options: {"scope":{"Track":1}}`.
Indices start at zero. Read the loss report and use the returned path
under `handoff/`. A new export never replaces an existing file. Reuse the
same request ID when retrying an uncertain delivery.

For `midi_import_handoff`, supply a staged `.mid` or `.midi` file such as
`handoff/take.mid` in `path`. Channels from the same source track become
instruments in a shared clip. Key gates and pedal events remain separate.
The file supplies the clock only when the arrangement has no rows or
sections. Undo reverses the entire import. The terminal receipt lists up
to 16 imported parts and eight warnings with total counts. Inspect the
arrangement to find additional rows.

## Recover from a failed request

Commands emit one JSON object on stdout. Check `ok` and the exit status.
Diagnostics use stderr. Protocol version 1 accepts up to 4 MiB of input.
Request IDs contain 1 to 96 ASCII letters, digits, dots, underscores or
hyphens. Each conversation holds up to 4096 durable request receipts
within 128 MiB, reserving space for a 12 MiB result. A separate 64 MiB
cache holds read-only results over 8 KiB. If a read returns `result_expired`,
use a new ID to inspect the current document. Eviction keeps the original
ID reserved. A full receipt store requires a new conversation. Receipts
use synced atomic replacements, including directory sync on Unix and
write-through replacement on Windows. These depend on the underlying
filesystem honoring the operating system's flush requests. Receipts
preserve the original host and revision and require current access.

- On `configuration`, read the startup `reason` and `message`. Select a
  dedicated private OpenCompose profile if your configured directory is refused.
- On `invalid_json`, check the JSON supplied on standard input or in `--file`.
- On `archive`, use a reference retained by the selected conversation.
  If the reference expired, attach or render it again.
- On `invalid_args`, read the validation `reason`, `message`, and `field`
  when available. In a batch, `index` identifies the refused call starting
  from zero. Admission failures leave the project and undo history unchanged.
- Run `session progress ID` from another shell with the same binding.
  It returns completed and total call counts while running, then the stored
  reply. `session cancel ID` requests cancellation before finalization.
  Check progress for the outcome. `too_late` leaves the result in place.
- On `busy`, wait for the other request, gesture, preview or transaction.
  The standalone host can wait briefly for background maintenance before
  dispatch.
  On `pending_draft`, check the desktop editor for an active draft. On
  `ui_unresponsive`, the desktop preflight timed out before answering. On
  `tool_failed`, inspect the structured `stage`, `tool`, `tool_code`, `span`,
  `path`, and redacted `message` fields. On `stale`, read the project
  again and plan a fresh edit. On `binding` or `wrong_host`, verify the open
  project and conversation again. There is no automatic fallback.
- On interruption, check progress before sending a new edit. Changed
  arguments under an existing ID return `request_conflict`. Follow the
  saved outcome when you retry the same request.
- On `history`, `save_failed`, or `session_store`, check `outcome`. A committed edit can
  remain in memory. Correct the storage problem and check status before
  shutdown. Only the launching profile with the matching proof can stop a
  standalone host, and shutdown refuses an active job or failed final save.
- After a successful shutdown request, the client waits up to ten seconds
  for the old host to release its profile. If it returns `shutdown_pending`,
  check discovery before restarting. If another host has already taken over,
  use its new binding only after checking the project and conversation.
- If the project moved or its folder redirects elsewhere, use `discover` to
  recover the original binding. A standalone host reports
  `project_available: false`. Pass the original paths and identifiers to
  `shutdown`. The owner can stop a clean host without recreating the file.
  If work remains unsaved, restore the original file and folder before retrying.

OpenCompose instances share a project lock. Before saving, the standalone
host checks that the file still matches the contents it opened or last
saved. Keep the project closed in other editors while the host is running.
An external program can still change the file between that check and the
write.
