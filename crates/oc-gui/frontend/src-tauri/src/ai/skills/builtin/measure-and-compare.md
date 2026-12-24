---
id: measure-and-compare
title: Measure and compare
when: You changed a mix or a sound and need evidence that it moved in the intended direction.
category: analysis
version: 13
tools: [render_range, audition_clip_source, audition_range, audio_analyze, audio_compare, analyze_notes, project_get]
---
Keep window, sample rate, track selection, and tail allowance fixed around one musical decision.
For a keyed return, use `bus` with audition_range or render_range and omit track and target selectors.
Write distinct before and after WAVs in an existing directory. For terminal renders set `retain_audio: true` and save both `source_render` references.
1. Name one audible fault, when it occurs, and the expected change. Use render_range and audio_analyze for a before reading.
2. Make one bounded edit and render the same window. Check pre_encode, silence, sends, and muted placements.
3. Use audio_compare with the two files and a short duration. Keep the revisions and file bounds.
Read authored notes directly. analyze_notes estimates external pitch and timing; it is not authoritative MIDI and its default search starts at 65 Hz.

## Listening decisions
For a preset A/B, keep MIDI notes, velocity, register, timing, controllers, and routing fixed.
Include a held note, repeated attacks, and enough silence to hear release and effect tails.
Use audio_analyze with level_window at matching file offsets for raw attack and body RMS and peak.
Use audio_compare to measure corresponding 0.4–8 s windows. Set reference_start and candidate_start in file seconds.
If the active comparison schema offers paired audio, use `listen: true` and `listening_only: true`. Check `listening.status` and `delta_lu` before judging the pair.
Otherwise hear both passages with audition_clip_source at comparable levels. Report any matching or delivery limits.
Keep raw levels from the original renders. Listening copies apply separate gain.
Check delivered rate and channels before judging air or stereo width. Hear timing from a common start before judging aligned scores.

## Reading the numbers
Peak and true peak describe headroom. RMS, crest, and band energy describe level and spectrum.
For masking, hear both tracks together, then isolate and compare their attacks and octave bands.
Check correlation alongside an audible mono fold-down and a stereo pass.
DTW, alignment, MFCC, and LSD measure specific features. Match lengths and sample rates before comparing.
Nearby scores do not prove inaudibility. Keep or revert the edit after listening, then check the complete phrase.
Use audition-and-listen for delivery checks. Never claim to hear measured-only audio.
