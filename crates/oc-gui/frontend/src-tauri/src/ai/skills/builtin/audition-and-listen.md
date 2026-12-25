---
id: audition-and-listen
title: Audition and listen
when: You need to know how a section sounds, not only how loud it measures.
category: render
version: 12
tools: [render_range, audition_range, project_get, audition_clip_source, audio_analyze, audio_compare, separate_stems]
---
Start with the full mix, then name one audible issue and its passage. Read diagnose-a-sound to isolate its cause.

## Source and arrangement
Use audition_clip_source with a retained path or the clip selector in its schema. In a clip project, get clip_id from project_get.
Match an attack or lyric across source and project time.
Use `audition_range({start: 12, end: 28})` for the processed arrangement, or `start_bar` and `end_bar` for bars.
Use `tracks` for a subset. For a processed return set `bus` and omit track and target selectors so the graph keeps running.
Hear the suspect alone, with its competitor and in the mix. Include its tail and check `truncated`.
If capped, resume from `next_start_s`. Check the actual delivered span before judging the end.
For repeatable A/B, write distinct WAVs with `render_range`. In a terminal session use `retain_audio: true` and keep `source_render`.
Supply the retained reference to `audition_clip_source` with file-relative `source_start_seconds` and a `duration_seconds` up to 30 s.
For a window starting at project 52 s, project 64 s is file 12 s. If the archive expires, attach an existing copy or render a new one.

## Splitting a part out of the mix
Use separate_stems with a configured separator. Where plugin_search is offered, find its runtime ID there. Ask the operator to configure a separator if needed.
Check the returned method and vocals/accompaniment outputs.
Band filtering is not source separation and neither promises a dry vocal.
Place imported stems at their shared start with original lengths. Compare with the source for bleed, missing parts, and timing.
Read separated-vocal-mixing before applying FX to wet vocals.

After eight windows shorter than one bar (and under 4 s) on one project revision, `render_range` refuses with `narrow-window loop: ...`. Audition the section.

## Evidence and delivery
Match playback levels where possible. Metric normalization does not level-match the delivered audio.
16 kHz mono cannot certify stereo width or full-band detail. Use a full-rate stereo render, then check the mono fold. For retained files, check the actual rate, channels and frame count in `source_render_format`.
Read `measurement_validity` before using an analysis or comparison value. Check per-band coverage, and treat a masked value as unavailable even if a legacy field shows zero.
Use the versioned score with its eligible weight when judging a comparison from supported measurements.
If delivery fails, use audio_analyze with a retained render path. Never claim to hear measured-only audio.
Read review-a-complete-arrangement for sequential coverage. Report a failed stage explicitly.
