---
id: fit-loops-with-pitch-and-time
title: Fit sample loops without losing their groove
when: A loop drifts, has the wrong key, starts on a pickup, or loses attacks after tempo matching.
category: editing
version: 1
tools: [read_skill, audio_clips_list, audio_clip_transients, audio_clip_set_placement, audio_clip_set_playback, project_extract, audition_clip_source, audition_range, audio_analyze, project_validate]
---
Hear the untouched loop and identify its role, actual downbeat, pickup, number
of beats and tail; filename BPM and key are only clues. Decide whether its
performance should follow the project or set the groove, and do not mistake a
half-time label or leading silence for an incorrect tempo.

## Keep the clocks separate
audio_clip_transients returns original source-media seconds. Warp anchors
map source seconds to processed-media seconds; clip placement is project time,
and a source offset chooses media rather than delaying the whole track. Read
actual start, offset, loop, stretch and revision with audio_clips_list, and
re-list after a timing move or a split.

Stretch is output duration divided by input duration. A 100 BPM loop at
128 BPM needs 100/128 = 0.78125 if beat counts match. Stretch keeps the range
and changes the media speed in it; stretch_to moves the edge with the
duration; speed names the audible rate and fits the range to the media shown;
fit_crop stretches the audible crop, or one loop repetition, to fill the clip.
Supply one resize per edit, and fit a known trimmed passage before a whole
source. tempo_follow=true fits the whole source and clears offset and loop.

For a verified clip 0, a ratio-only edit with tempo follow disabled is:
```json
{"clip_index":0,"playback":{"stretch":0.78125,"stretch_mode":"percussive","tempo_follow":false}}
```
Supply the current revision required by the active tool schema.

## Choose the process by the source
Use percussive for drum tests and musical for sustained material; compare both
when a loop mixes attacks with pitched sustains. Use sparse warp anchors at
phrase landmarks, not one per ghost hit. Use independent pitch when tempo must
stay fixed; for vocals, compare formant preservation with the original
identity. Varispeed couples speed and pitch, pitch transposes on top, and an
unreachable formant correction is refused rather than clamped.

Hear two consecutive loops plus the next transition at actual project tempo.
Check first and later downbeats, missing tails, doubled hits and graininess.
Check the last repeat against the section boundary, where a small per-copy
error accumulates. If a warp smears the hit, try fewer anchors or slicing in
gaps before more FX, keep the original recoverable, and validate the same source
gesture as well as the timeline window.
