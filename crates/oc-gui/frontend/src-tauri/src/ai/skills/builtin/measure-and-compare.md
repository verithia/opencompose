---
id: measure-and-compare
title: Measure and compare
when: You changed a mix or a sound and need evidence that it moved in the intended direction.
category: analysis
version: 12
tools: [render_range, audition_clip_source, audition_range, audio_analyze, audio_compare, analyze_notes, project_get]
---
Pick one musical decision; keep the render window, rate, track subset and tail allowance identical.
For a keyed bus, pass bus to audition_range or render_range and omit track and
target selectors so its detector keeps running. Name distinct WAVs in an
existing folder for `before` and `after`. In a terminal session, set
`retain_audio: true` on both renders and pass the returned `source_render`
references to analysis tools.

1. Use render_range for the `before` window and audio_analyze for levels and spectrum.
2. Make one bounded edit and render the same window to `after`. Retain both returned paths, revisions and bounds.
3. Check pre_encode for clipping and inspect silence, disconnected sends and muted placements before comparing.
4. Use audio_compare with reference, candidate, and a short duration.

Before editing, name a specific audible fault and its time, the suspected cause and the expected change; report uncertainty if no fault is identifiable.
Read authored notes directly. analyze_notes estimates external pitch and timing; it is not authoritative MIDI and its default search starts at 65 Hz.

## Listening decisions

For preset A/B, render the same MIDI notes in the same register, with identical
velocity, timing, duration and controller data. Keep mixer and routing fixed.
Include a held note and a repeated figure. Leave enough silence after the held
note for both releases to settle before judging the next attack.
Use audio_analyze with level_window at matching file offsets for raw attack and body RMS and peak. Use
audio_compare to measure corresponding 0.4–8 s windows. Use reference_start
and candidate_start in file seconds. For listening, hear both passages with
audition_clip_source at comparable levels. If your active comparison schema
offers paired audio, check its matching status and level difference before judging.
For unmatched or unmeasured playback, report the limit. Raw level evidence
comes from the original renders. The listening copies apply their own gains.
For a blind pass, record a verdict on neutral matched A/B clips before revealing their identity.
Check delivery rate and channels before judging air or width; mono low-rate audio cannot establish either.
For timing, hear the original timing from a common start before using aligned scores.

## Reading the numbers

Peak/true peak indicate headroom. Floating-point overs risk downstream clipping.
RMS, crest and band energy describe level and spectrum, with multiple causes.
For masking, hear the tracks together, then isolate and compare their attacks and octave bands.
Check correlation alongside an audible mono fold-down and a stereo pass.
DTW, alignment, MFCC and LSD measure specific features. Check the original timing
as well as aligned scores. Match lengths/rates before comparing.
Nearby scores do not prove inaudibility; better scores cannot certify musical quality, vocal dryness or authenticity.
Keep or revert the edit from the matched audible result, then check the complete phrase; distinguish that verdict from measurements and delivery limits.
Use audition-and-listen for delivery checks. Never claim to hear measured-only audio.
