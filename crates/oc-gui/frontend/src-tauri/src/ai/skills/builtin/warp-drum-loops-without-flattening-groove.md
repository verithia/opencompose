---
id: warp-drum-loops-without-flattening-groove
title: Warp drum loops without flattening the groove
when: A live or sampled drum loop misses the bar line, but swing, ghost hits, and fills should retain their feel.
category: editing
version: 10
tools: [audio_clips_list, audio_clip_transients, audio_clip_set_playback, project_get, project_extract, edit_subtree, project_validate, audition_clip_source, audition_range, audio_analyze, audio_compare, transport_state, tracks_list]
---
Audition the entrance against the beat. Anchor the downbeats and backbeats
that must align. Preserve pickups, ghost notes, swing and the untouched source.
Print editable drums unquantized from a known origin with pickups intact.

Use audio_clips_list to find the clip and revision. Measure original-file hits
with audio_clip_transients and confirm fast retriggers with audition_clip_source.

Save a reference with audition_range. At 120 BPM the 0.312 s offbeat is
15% of the first span below, so expect it near 0.300 s after processing.

In a clip project, edit the sample definition. Use sparse increasing anchors
within the source length, unit speed and stretch, and tempo following off.

```ocp
@project
  tempo: 120
@clip groove | sample: "media/loop.wav"
  warp: 2.08s -> 2s
  warp: 4.16s -> 4s
@track "Drums"
  clip: groove [1:1 - 3:1]
```

For uniform drift, try `stretch: 0.961538` without anchors. Check
`authored.playback_gap` and audition with the source file. If the edit cannot
render, try aligned slices or a verified print.

Save the same window and track subset to a different WAV. Use audio_analyze
transients with min_gap_ms: 5 to check anchors and unanchored hits. Compare
start_s + file_seconds against clip start + processed time − clip offset.
Check error against detector resolution. Use narrow windows for quiet hits.

Check tails for dropouts. Use audio_compare with listen: true and
listening_only: true. Align a moved landmark with reference_start and
candidate_start. Hear the last tail into the next downbeat with the backing
and verify it sounds once. Report live listening separately from renders.
