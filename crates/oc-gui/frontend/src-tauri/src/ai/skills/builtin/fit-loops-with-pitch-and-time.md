---
id: fit-loops-with-pitch-and-time
title: Fit sample loops without losing their groove
when: A loop drifts, has the wrong key, starts on a pickup, or loses attacks after tempo matching.
category: editing
version: 4
tools: [read_skill, project_get, project_extract, edit_subtree, clip_operation, audition_clip_source, audition_range, audio_analyze, project_validate]
---
Hear the untouched loop and identify its role, downbeat, pickup, beat count and
tail. Treat filename BPM and key as clues. Decide whether the loop sets the groove
or follows the project. Account for half-time labels and leading silence.

## Keep the clocks separate
Measure raw attacks in original file seconds. Read project_get for IDs and revision.
Extract the sample definition and placement separately. Timeline position, source
crop and processed offset use different origins. Playback selects `source_range:`
in the original file before reversal and stretching. A placement `offset:` skips
processed time on every pass.

The selected duration scales by stretch divided by speed. At unit speed a 100 BPM loop at
128 BPM needs 100/128 = 0.78125 if beat counts match. Place the result for four beats.

```ocp
@project
  tempo: 128
@clip groove | sample: "media/loop.wav", stretch: 0.78125
@track "Loop"
  clip: groove [1:1 - 2:1], x2
```

Use the actual retained path. Inspect all uses before changing a shared definition.
For one alternate placement, read dsl-subtree-paths and isolate it first.
Try `pitch: -2st` at fixed stretch for a pitch comparison. Validate before applying.
For a loop with known BPM, set `tempo_follow: true` and `source_tempo: 100`
instead of the manual ratio. Keep `stretch: 1` and `speed: 1` for that
comparison. Each playback window needs a constant project tempo.
For uneven drift, use sparse, increasing warp anchors in source and processed
seconds. Read warp-drum-loops-without-flattening-groove for an example.
Check `authored.playback_gap` and audition the edit. If the processing exceeds
the supported limits, place slices at measured landmarks or use an approved print.
Keep original attacks and the original source. Check the first and last repeat separately.

Hear two consecutive loops plus the next transition at actual project tempo.
Check first and later downbeats, missing tails, doubled hits and graininess.
Check the last repeat against the section boundary, where a small per-copy
error accumulates. If a warp smears the hit, try fewer anchors or slicing in
gaps before more FX, keep the original recoverable, and validate the same source
gesture as well as the timeline window.
