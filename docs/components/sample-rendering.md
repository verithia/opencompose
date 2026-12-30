# Sample rendering and media edits

See [Audio clips](../audio-clip.md) for the project format and unsupported playback features. The renderer works on a score prepared from playable clips. A track in this chapter means an engine channel. One placement row can feed several channels.

The timeline sample form sends a sparse patch to `clip_sample_settings`. The shared placement editor checks document identity and revision, optionally isolates one use, and patches scalar values in the original source. The canonical round trip, lowering and undo entry use the same publication as instrument edits. The editor never writes a rendered score back into a clip definition.

After tempo following, the duration multiplier is stretch divided by speed times the source-to-project tempo ratio. Lowering checks the shared range of 0.25 to 4 for tape playback and unpitched musical playback. For transposed musical audio, the engine checks the compensated ratio with the actual integer resampler rate. Per-section limits depend on decoded media and warp anchors.

The editing commands below describe the score editor's operations on its own clip records. An editor working directly on the authored project must retain its original definitions, placements and source-time envelopes.

## Decoding

`oc-engine::audio_clip` uses `symphonia` with `wav`, `pcm`, `flac`, `mp3`,
`aiff`, `ogg` and `vorbis`. Enabled by default, like the existing `hound` /
`claxon` sampler dependencies; the render path is the only consumer.

- Decode loops over packets of the default track; partial packets are rejected
  with the clip name and path in the message.
- Every channel layout is downmixed to stereo. Mono is duplicated; stereo is
  passed through; >2 channels use the standard film matrix (centre and surrounds
  at −3 dB, LFE at −6 dB), keyed by symphonia's `Channels` bit flags.
- Decoding is bounded to 30 minutes of audio per clip, matching the existing
  audio-region media bound.
- Not enabled: OGG Opus, AAC/MP4, CAF, MKV. Adding a symphonia feature is the
  only change needed for the codecs that symphonia supports.

### Source audition

Clip preview and file-path audition read the same window in source seconds.
A one- or two-channel WAV can seek directly. Other media uses a bounded
window of PCM already indexed in the current process, or decodes in packet order
through the requested passage. Cold auditions retain only the selected frames
and leave cache and waveform preparation to their own callers. An early
compressed passage may report source duration from a reliable header. When
that count is unavailable, the result can provide it after reaching the end.

## Resampling

Rates are converted once, at render time, before the clip is placed on the
timeline. The implementation is a deterministic windowed-sinc interpolator:

- 48 taps (24 per side), Kaiser window with β = 8.6, and a per-output-frame
  kernel normalisation so DC gain is exactly unity;
- when downsampling, the cutoff is moved to `0.97 × dst/src` of the source
  Nyquist, so content above the destination Nyquist is filtered rather than
  aliased; when upsampling the cutoff stays at the source Nyquist;
- edge samples clamp to the first/last frame rather than fading to zero.

This is a "decent offline" resampler (≈90 dB stopband with the chosen window),
not a mastering-grade polyphase bank. The 30-minute bound and the decode cost
are intentional: a clip is decoded/rendered on the worker/offline path, never in
the audio callback.

### Transposition and formants

`pitch:` reuses this converter instead of adding a pitch shifter. The media is
resampled to a rate `2^(semitones/12)` times the project rate, then time-stretched
back by the same factor, so the clip keeps its duration. A +12 clip therefore
reads twice as fast and uses a 2× stretch. Quality depends on the stretching algorithm.

By default the resampling step moves pitch and formants together. Set
`preserve_formants: true` to compensate with an approximate spectral-envelope
correction. Set `formant:` in semitones for an independent change in colour.
The two settings can be combined, with a total correction of up to ±12
semitones. Both run in the derived-media bake. Clip corrections wider than
three semitones preserve unvoiced spans and crossfade the filter at the edges
of detected voiced regions. The envelope analysis uses the local pitch period
to keep the excitation harmonics out of the shifted envelope. At standard
recording rates, wide corrections taper from 5 to 10 kHz so the original
high-frequency roll-off is retained.

For a natural vocal, start with a small pitch change and audition the same
phrase with preservation enabled and disabled. Compare at matched listening
levels and leave headroom in the mixer. Formant correction changes the
spectral balance and can raise peaks even when the average level falls.
If a wide shift softens consonants or makes a vowel unstable, reduce the shift
or apply it to a shorter chop. For a stereo vocal, listen to the stereo and
mono versions before settling on the edit.

## Playback

`RenderCache` renders each track's instrument first, then mixes that track's
audio clips into the same stereo buffer:

1. `ProjectClock` converts the clip's bar/beat range to an exact sample start
   and length, so tempo maps and meter changes are honoured.
2. Decoded media is resampled to the project rate; a non-bypass stretch plan
   swaps in the baked variant from the derived-media cache (see
   `docs/audio-clip-stretch.md`). The buffer is then trimmed by `offset`, scaled
   by `gain`, and multiplied by linear fade envelopes.
3. The summed track buffer goes through the normal `AudioGraph`: track effects,
   a balance pan law for stereo clip sources (constant power for mono ones),
   fader, mute/solo, aux sends, buses and master.

Because the mix happens before the graph, audio clips inherit routing and FX
without a parallel code path. They also extend the render length: the last clip
end participates in the total-duration calculation.

The existing `render_to_buffer` / `render_to_buffer_per_track` legacy paths have
no resource root, so they return an explicit error for projects with audio clips
instead of silently dropping them. `ocp render` always selects the resource-root
per-track path when clips are present. Live playback uses the separate clip lane
described in Streaming playback; both paths feed the same track buffer and graph.

## Errors

The project directory is the directory of the `.ocp` file. Every load resolves a
clip's relative `sample:` against it, including the first load after opening a
project, because the load request carries the directory instead of reading it
back from panel state. An absolute `sample:` is used as written and needs no
directory; a relative one with no directory is refused. Preset assets follow the
same rule. The engine reports missing or unreadable media with the clip name and the resolved path.

```
audio clip 'intro': file not found: /project/media/intro.flac
audio clip 'intro': cannot decode /project/media/intro.flac: unsupported or invalid container: ...
audio clip 'intro': pitch 25 is outside -24..=24 semitones
audio clip 'intro': pitch needs a stretch mode other than off
audio clip 'intro': stretch ratio 8.0000 is outside 0.25..=4
```

The last message reports the composed ratio `stretch × pitch`, so a pitch that
lands inside the range on its own can still be refused next to a large stretch.

## Streaming playback

Live playback has an audio-clip lane alongside the per-track instrument
sources. Clips are deliberately not a `BlockSource`: an instrument source
renders a fresh block from MIDI state, while a clip lane is a placement over
immutable decoded samples addressed by absolute project frame. `ClipLanes` is
built on the render thread when the project loads and mixes each clip into its
track buffer before the track's graph processing, so mix, sends, mute/solo,
effects, buses and master apply exactly as they do offline.

- **Placement and chunk boundaries.** A lane stores the start frame, playable
  length, media offset, gain and fade lengths in project-rate frames. Mixing a
  chunk that starts at absolute frame `F` intersects `[start, start+frames)`
  with `[F, F+chunk)` and reads `offset + (absolute - start)`; a clip starting
  inside a 4096-frame chunk therefore begins on its exact frame. The lane keeps
  no transport cursor, so seek, replay and loop restart all resume the same
  source sample instead of retriggering the clip.
- **Lookahead rule.** There is no partial lookahead window: the whole clip is
  decoded and resampled to the project rate once, on the worker/render thread,
  at project load (or when a backward seek rebuilds the source graph). Chunk
  rendering then only copies from that buffer and never touches the file. The
  existing DSP block is 4096 frames, and the ring buffer pre-queues up to
  12,000 frames (250 ms at 48 kHz) ahead of the audio callback, unchanged.
- **Project directory.** The load carries the directory the clips resolve
  against (`RenderCommand::ProjectChanged.root`), and the render thread keeps it
  for a later mixer edit that has to reload the graph. The worker holds no panel
  state, so the first load after opening a file binds its clips without waiting
  for an "open project" path to be stored, and a project whose `.ocp` file names
  `media/samples/x.wav` finds that file beside itself.
- **Memory cost.** Project-rate stereo f32 is 8 bytes per frame: 384 kB/s
  (0.366 MiB/s), 23.0 MB/min (21.9 MiB/min), and 659 MiB at the 30-minute
  decode bound. When the media rate differs, the cache also keeps the
  native-rate decode, so a clip can cost up to about twice that. A loaded
  project pins its clips: the lane holds the `Arc` even if cache LRU eviction
  drops the entry, so the cost lasts until the project is reloaded. A stretched
  clip pins the baked variant instead of the decoded buffer, and the lane load
  refuses a project whose variants exceed the derived-media budget (see
  `docs/audio-clip-stretch.md`).
- **Cache interaction.** Lanes use the cache identity `(absolute path, mtime,
  size)`. A file that changes while the project is open keeps the decode loaded
  with the project; it is re-read only when the project is (re)loaded (project
  edit, reopen, or a backward seek that rebuilds the graph). That reload logs
  one line, `audio clip '<name>' media changed; reloading its decode`.
- **Threading.** Decoding, resampling, stretching, cache locking and buffer
  construction all happen at load. `ClipLane::mix_into` only does bounds arithmetic and `+=` on
  pre-decoded slices: no allocation, no lock and no I/O; the audio callback
  still only drains the ring buffer. `tests/clip_lane_alloc.rs` counts
  allocations while mixing a two-minute clip and requires zero.
- **Clip-only tracks.** A track whose audio comes only from clips (no preset
  and no musical events) is served by `BlockSource::Silent` instead of falling
  back to a SoundFont, so it does not depend on an installed font.
- **Duration.** The last clip end participates in the streaming duration, so a
  project whose last content is a clip is not cut at the 2 s instrument tail.

Covered by streaming tests: chunked mixing equals a one-shot offline clip mix
exactly; one clip with offset, gain and fades renders sample-identically in the
offline and streaming paths; a looped clip renders the same samples chunked,
one-shot and against the offline render; a seek into a clip resumes the same source sample;
rewind/replay does not double the clip; an off-grid clip starts on its exact
frame; a long clip mixes with zero allocations; and unmuting a clip-only track
plays the clip exactly once.

### Remaining gaps

- **Codecs**: Opus/AAC are not compiled in; no video-container audio.
- **Caching**: decoded media is cached by absolute path + mtime + size, see
  Peaks and the media cache; stretched variants have their own derived key and budget
  (`docs/audio-clip-stretch.md`). A file changed while the project is open is
  picked up on the next load, not live.
- **Sample-rate mismatch of the offset**: offset is applied after resampling in
  project-rate frames, so it can differ from an exact source-frame trim by less
  than one output sample.

## Peaks and the media cache

Peaks are a min/max/rms pyramid computed from the decoded samples:
256-frame base bucket, each level halving the resolution, at most 20 levels.
The encoded form (`OCPK` v1, 30-byte header, one f32 triple per bucket) is
written to disk and rebuilt only when the source file's mtime or size changes.

The cache is keyed by `(absolute path, mtime, size)` and holds decoded samples
and their resampled variants. Memory cap 512 MiB (`OCP_MEDIA_CACHE_BYTES`),
disk cap 2 GiB, LRU eviction; the default disk directory is
`~/Library/Caches/OpenCompose/media` (platform cache dir elsewhere). Peak
computation and decoding run on a worker thread — the UI never decodes.
Stretched variants live in a separate derived layer in the same directory
(`.ocd` files, its own key and 256 MiB default budget); see
`docs/audio-clip-stretch.md`.

The timeline draws the pyramid for the visible zoom level and supports
trim and split through the normal mutation/undo path; the GUI warms the peaks
for every clip when a project opens.

## Timeline gain and fade handles

The timeline block exposes the score editor’s envelope, so a gain or fade edit
does not need a trip to the project text. The clip menu offers the
same values as sliders and a point editor (Gain envelope window) when a line is too small
to hit.

- **Gain line.** A horizontal line across the block sits at the clip's gain
  level, with unity on the block's middle. Drag it up or down; the readout
  follows the pointer.
- **Fade corners.** One square at each top corner. Drag the left one right for
  `fade_in:` and the right one left for `fade_out:`; the ramps are painted over
  the waveform, and the block's waveform columns shrink inside them.
- **Range and floor.** Clip gain is clamped to **-60 dB … +24 dB**; the handle
  label states the range and the readout appends `limit` when a drag reaches
  one. A fade is clamped at the clip length. A fade shorter than **20 ms** is
  refused — `A fade needs at least 20 ms.` — because a shorter ramp clicks
  instead of fading. Zero clears the fade.
- **One history entry per gesture.** Each completed drag or key press writes one
  `set_audio_clip_envelope` edit inside the normal undo gesture, so a drag is
  one undo step, not one per pointer move.
- **Keyboard.** With a clip selected, `Alt+Up` / `Alt+Down` nudge its gain by
  0.5 dB and `Alt+0` returns it to 0 dB.
- **Missing media.** A clip whose file cannot be resolved has no waveform to
  draw a ramp on, so its handles stay inert and report
  `This clip has no audio media, so its gain and fades cannot be edited.`

`set_audio_clip_envelope` takes the clip index plus any of `gain_db`,
`fade_in_seconds`, `fade_out_seconds`, `crossfade_seconds` and
`gain_envelope`. Only the fields present are written, so one edit cannot
clobber the others, and the command returns the project snapshot like its
neighbours (`move_audio_clip`, `trim_audio_clip`).

## Gain envelope window

The clip menu carries the precise controls, so a gain or envelope edit does not
depend on hitting a one-pixel line.

- **Clip gain.** The `Clip gain` row is a slider from -60 dB to +24 dB; release
  commits one undoable edit.
- **Gain envelope.** The row reads `Add gain envelope` when the clip has none
  and `Edit gain envelope` otherwise. It opens one non-modal floating window;
  opening it for another clip re-points the same window instead of creating a
  second one.
- **Basic tab.** Sliders for `fade_in:`, `fade_out:` and `crossfade:`. Values
  are clamped to the clip length; a non-zero fade shorter than 20 ms is
  refused.
- **Envelope tab.** The curve is relative to `gain:`. Drag a point, double-click
  the line to add one, and double-click or right-click a point to remove it. The
  first point stays at position 0 and the last at position 1; interior points
  stay ordered. Each drag commits one undoable edit.
- **Window.** Drag the title bar to move it. It never blocks the arrangement and
  closes with its close button or Escape.
- **Edits keep the curve.** Trimming or splitting remaps the points to the new
  clip length, adding a seam endpoint so the two halves join without a jump.

The envelope is a point curve, not an effect insert: the engine evaluates it per
sample inside the clip mix, after `gain:` and the fades/crossfade, before track
effects.

## Comping recorded takes

For Clip projects, the take planner reuses the existing placement split
operation and its clock. The selector supplies all intersecting placements
on one track. The planner checks coverage within the named group and
preserves each fragment's source, take number and adjusted playback offset.
The first fragment retains the placement name. Other groups are untouched.
A timed transition uses two pairs of overlapping placement fades. The
clock resolves the two boundaries independently so the same time in
milliseconds can span different quarter-note durations across a tempo change.
No rendered file is created. The ordinary edit batch stages the changed
placement headers, then validates and publishes them together. Save As
collects both active and muted sample definitions.

When a shared sample row gains anonymous fragments, the editor can keep
named placements bound to their existing identities. It resolves each
fragment through the original track and checks the new overlap warnings
with the same routine as a full project check. Changes to named bindings,
linked groups or unresolved inputs can require a wider check.

## Bounce and consolidate

Two edits turn rendered audio back into a clip. Both render offline, write one
media file, and replace their source in a single undo entry. Both refuse with
the reason in front of the change instead of publishing a half-applied edit.

### Authored Clip projects

The agent batch operations `consolidate` and `bounce` share the
[Clip editing contract](../agent-surface.md#local-queries-and-edits).
`commands/clip_print.rs` resolves whole placements, checks common output
settings and pins source file stamps. The existing preview graph and
contribution map select the pre-fader signal. Both the CLI and agent
use `ExportScore::into_row_print`. The mixer records the bus slot and
insert count before folding balance into the same stage. Without inserts
the engine sums physical taps. With inserts the projection retains the
source trim and actual insert buses, then stops before output balance,
gain, sends and master. The existing exact range renderer sums those
signals. The tail takes the longest serial source release and insert
path, including lookahead and bounce-only decay. A returned stereo print
uses the existing balance law even when its channels match. This prevents
applying the mono centre attenuation twice. A dry branch and a detector
input cannot be collapsed into this output without changing the graph.

Rendering runs outside the document lock. A dry run prepares the graph
and checks the proposed splice without writing or decoding the print.
It cannot guarantee that a subsequent decode will succeed.

The declaration batch owns the source splice and its inverse.
`HandoffMedia` owns the WAV until the outer transaction commits. The host
checks the project folder, input stamps and staged file before publication.
Rollback withdraws only the file it still owns. A successful Undo retains
the media for Redo. The print duration uses the project export rate when
declared and otherwise the captured device rate.

The committing edit owns a journal record for each generated WAV. It
captures the selected placement IDs, operation, rate, frame count, size and
SHA-256 of the complete file. The project-relative name is derived from two
numeric IDs. A print record cannot supply an arbitrary source path.
A failed outer transaction publishes no record.

On Save As or Move to another folder, the Clip save captures live references
and pins older Undo and newer Redo journal ranges. The save worker streams
their reference fields without replaying patches. In-place saves skip that
work. The existing collector stages each print once, checks its length and
digest, and refuses a missing, redirected or replaced file before publishing
the copy. A verified print can contain up to 128 MiB of stereo float PCM
plus its WAV header. An ordinary file at the same path still has the 64 MiB
limit. The shared 256 MiB and 1,024 file project limits still apply. The
journal capture also limits the cold index snapshot to one million entries.
Clearing history drops references without deleting audio from disk.

For ordinary sample clips, each edit collects relative paths from replaced
and inserted content in the forward and inverse deltas before compression.
Only paths present on one side are recorded. A level edit keeps the same
source and adds no path. The current document and these transitions cover
the retained linear history, including states reached through checkpoints.
No older unindexed entry is backfilled.

A cross-folder copy deduplicates historical paths within 1,024 names and
128 KiB of path text. Exceeding either budget stops the copy. Ordinary
audio uses the project folder handle, refuses redirected paths, and must
have a supported suffix and a readable audio header. The existing collector
checks file budgets and includes required sample credits. Generated prints
are verified first, even when a sample also references the print. Ordinary
sample references do not archive earlier bytes at the same filename.

The following desktop commands describe score projects.

### Bounce

`bounce_track_to_audio(track, from, to, mode)` renders one track's
**post-insert, pre-fader** signal over `[from, to)` at the project rate, writes
`<project>/media/bounce-<track>-<n>.wav`, and adds a clip record at `from`
with `offset_seconds = 0` and a range ending at `to`. `ocp bounce` runs the same
engine entry point (`oc_engine::render::render_track_post_fx_range`) without the
GUI.

- **What is rendered.** The track tap, after its insert chain and before its
  fader, polarity, mute, sends and pan. A send or bus return, and the master
  chain, never reach the bounce; the clip inherits its routing from the track
  it lands on.
- **Alignment rule.** The render is a slice of the same timeline the mix
  renders: the graph runs from the project start, so insert state and latency
  handling are the ones the full mix uses, and sample 0 of the file is the
  track tap at `from`. The clip covers exactly the rendered span, so it plays
  back on the same samples. Destination latency compensation is applied once by
  the graph when the clip plays, exactly as it was for the source track; a
  bounce never carries a second copy of it. An insert chain that reports
  latency keeps that latency inside the waveform, so a bounced track whose
  source had a lookahead device sits later than the source did by that amount.
- **The fader is not baked.** Volume, pan, polarity, sends and routing stay on
  the destination track or are copied to the new one, so a bounce never applies
  them twice.
- **Modes.** `mode: "new_track"` adds `<track> (bounced)` with the same mix,
  sends and output routing, no insert effects, and the source track muted (not
  cleared). `mode: "in_place"` removes the track's blocks that overlap the
  range, adds the clip on the same track, and bypasses the baked chain: every
  insert gets `bypass=true` and a post-insert gain envelope is cleared. The
  report names the bypassed devices.
- **FX-baking rule.** Effects are baked exactly once. `new_track` bakes them
  into the file and adds no chain, so the source's chain is irrelevant because
  the source is muted. `in_place` bakes them and then takes them out of the
  path. If bypassing the chain would change a block outside the range, the
  command refuses and names that block; bounce the whole track, or move the
  block first.
- **Media.** `<project>/media/bounce-<track>-<n>.wav`, 32-bit float, stereo, at
  the project rate (no dither and no clipping: a hot track keeps its headroom).
  `<track>` is the track name reduced to file-safe characters, and `n` is the
  first free number. The file is written to a dot-prefixed temporary
  name in `media/` and renamed into place; a failed render, a refused edit or a
  project that changed during the render removes it.

### Consolidate

`consolidate_selection(track, clip_indices)` renders the union of the selected
audio clips on one track, at clip level: the clips' own gain, fades and
crossfades are applied and the track's insert chain is **not**, because the new
clip stays on that track and runs through the chain once. The selection is
replaced by one clip at the union start, named `<track> consolidate` in
`media/consolidate-<track>-<n>.wav`.

The command refuses a selection that is empty, that spans more than one track,
that names an out-of-range clip, or whose span also contains content the new
clip would duplicate: an event, an instrument part or an unselected audio clip. The refusal names the first offending item.

### Shared behaviour

- **One undo entry.** Each command pushes one `bounce track` or
  `consolidate clips` entry with the whole edit in it.
- **Snapshot publishing.** The render runs with the project lock released. The
  edit publishes only if the project's content epoch is unchanged; otherwise the
  command refuses and removes the staged media, so a concurrent edit is never
  overwritten.
- **Unsaved project.** Both refuse with a save-first message, because a relative
  media path needs the project directory.
- **GUI.** The track menu carries "Bounce track to audio…" and the audio-clip
  menu carries "Consolidate selection". Both prompts default to the track's
  content bounds, show a pending state, keep a refusal inside the prompt, and
  put the report line in the status bar.
