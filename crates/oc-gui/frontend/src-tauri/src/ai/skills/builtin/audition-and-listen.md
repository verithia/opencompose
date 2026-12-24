---
id: audition-and-listen
title: Audition and listen
when: You need to know how a section sounds, not only how loud it measures.
category: render
version: 10
tools: [render_range, audition_range, project_get, audition_clip_source, audio_analyze, audio_compare, separate_stems]
---
Start with the full mix. Name one audible issue and its section; read diagnose-a-sound to isolate its cause.

## Source and arrangement

Use audition_clip_source with a retained audio path or the clip selector shown
in its current schema. In a clip project, get clip_id from project_get.
Match an attack or lyric across source and project time.

Use `audition_range({start: 12, end: 28})` to hear the processed arrangement.
Use `start_bar`/`end_bar` for bars and `tracks` for a track subset. Use `bus` to hear a processed return with the whole graph running. Omit
track and target selectors for a bus tap.
Hear the suspect alone, with its competitor and in the mix; include its tail
within 30 s and check `truncated`.
The inline byte budget may shorten delivery. Check its actual duration/end, then
request the remainder. A requested window does not prove its ending was delivered.

Audition uses reclaimable scratch. For repeatable A/B, write distinct WAVs
with `render_range`. In a terminal session, set `retain_audio: true`
and use the returned `source_render` for analysis or source listening.
After reopening, pass the exact saved render path from this conversation to
`audition_clip_source`. Use `source_start_seconds` relative to that file and
`duration_seconds` up to 30 s. For a render starting at project 52 s, project
64 s is file 12 s. If the archive expired, attach a retained copy or render the current project and label it new.

## Splitting a part out of the mix
Use separate_stems with a configured separator. If the selected session lacks
a separator, inspect the refusal and ask the operator to configure one. Check
the method and returned stems.
Band filtering is not source separation and neither promises a dry vocal. Place
imported stems at their shared start, keeping their original lengths.
Compare against the original before judging bleed, missing parts, or timing.
For wet vocals, read separated-vocal-mixing before adding FX.

After eight windows shorter than one bar (and under 4 s) on one project revision,
`render_range` refuses with `narrow-window loop: ...`. Audition the section.

## Evidence and delivery
Match playback levels where possible. Metric normalization alone does not
level-match the delivered audio. 16 kHz mono cannot certify stereo width or
full-band detail. Check stereo if the model keeps both channels, then mono.
If inline delivery fails, use audio_analyze with a retained render path.
For final sequential coverage read review-a-complete-arrangement. Rendering, delivery, and listening are distinct; report a failed stage explicitly.
Never claim to have listened to audio you only measured or did not receive.
