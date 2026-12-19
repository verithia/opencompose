---
id: align-and-stretch-audio
title: Align imported audio and stems
when: Imported stems drift, long recordings have mixed sample rates, or a clip needs time stretch or transposition.
category: editing
version: 12
tools: [audio_clip_set_placement, import_aligned_stems, audio_clips_list, audio_clip_transients, audio_clip_set_playback, audio_clip_edit_range, project_get, project_extract, project_set_tempo, tempo_map_set, edit_subtree, project_validate, audition_range]
---
Find the file origin and tempo. For synchronized stems, keep their lengths
and leading silence. Audition them against the original before editing.
For an editable project or tracker loop, note meter, tempo changes and
downbeats. Export same-origin WAVs with pickups and optional clock MIDI.
Stage files in handoff/ beside a saved empty project, then use
import_aligned_stems with those relative paths and the project_get revision.
Use the prints if MIDI omits tracker timing.

Use audio_clip_transients in early, middle and late source windows of up to
30 seconds. Check the same event across stems by ear. Measure source seconds
including leading silence. Sample rates do not change the unit. A constant
error suggests placement or trim. Move both range endpoints by the same elapsed term
to shift the whole sound. Growing error suggests a rate mismatch.
Variable drift may need a tempo map or separately aligned regions.

Read `project_get` and `project_extract`. Edit the placement for its timeline range,
`offset:` and fades. Adjust `stretch:` or `pitch: -2st` on the shared sample definition.
For one variation isolate a placement first. Read dsl-subtree-paths for the steps.
The raw `source_range:` selects original media before processing. An `offset:`
skips processed time within the placement. A placement trim changes level.
Tempo following uses explicit source BPM and a constant project tempo within
the playback window. For uneven drift, use sparse increasing warp anchors
within the source length. Inspect `authored.playback_gap` before requesting a
render and audition with the actual files to check media-dependent limits.
At unit speed, stretch is output length divided by the selected source length.
For an equal-length phrase, source BPM / target BPM gives 130 / 150 ≈ 0.867.

Offset is in output time after stretch. Compare bypassed and processed
versions in the same placement, then restore processing. Compare equivalent
events when a timing edit changes their positions. Use the same mapping for
stems with a shared origin. Otherwise map matching events to the same project
positions. Check measured offsets within detector resolution, then listen at
the start, end and joins for flams and stereo changes. Report measurements
and listening separately. If disk space is tight, use shorter musical
regions and audition the seams. Preserve the untouched source for later edits.
