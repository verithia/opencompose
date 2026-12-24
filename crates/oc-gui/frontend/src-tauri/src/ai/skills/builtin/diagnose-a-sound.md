---
id: diagnose-a-sound
title: Diagnose a sound and correct the cause
when: A lead, arp, kick, vocal or sample sounds wrong and repeated parameter changes are not improving it.
category: analysis
version: 3
tools: [read_skill, project_get, project_extract, devices_catalog, audition_clip_source, render_range, audition_range, audio_compare, audio_analyze]
---
State the intended role and one audible failure in a named passage. Describe attack, timing, register, intelligibility, or release.
Read the current preset, notes, and signal path.

## Locate the cause before treating it
Hear the phrase, the suspect alone, and the suspect with its competitor. For a sample, use audition_clip_source for the original.
Check register, note length, velocity, and sample choice before adding effects.
If the source sounds wrong, change the source or patch. If later edits smear it, inspect stretch, offset, and envelopes.
If the fault appears only in the mix, test overlap, level, and routing. A loudness difference can mimic these problems.

## Make a falsifiable edit
Keep a before render with its revision, range, and routing. Predict what one control family should change.
Read the parameter, unit, range, and enum with devices_catalog before editing.
For weak attacks, test source fades or compression. Choose another source if the original lacks attack.
For a late pulse, check retrigger and phase. For lost bass notes, check tuning, note length, and mono summing.
Render the same passage after the edit. Read measure-and-compare for matched listening and raw level evidence.
For terminal comparison, set `retain_audio: true` on both renders and pass their `source_render` references to audio_compare.
Hear both passages with audition_clip_source and check the delivered channels before judging width.

## Paired playback in the panel
When audio_compare offers paired audio and the provider supports stereo, replace the two placeholders with retained references.
```json
{"reference":"BEFORE_SOURCE_RENDER","candidate":"AFTER_SOURCE_RENDER","duration":4,"listen":true,"listening_only":true,"channel":"stereo","clip_sample_rate":48000}
```
Check level matching and the delivered format before judging the pair.

## Finish the decision
Listen for the predicted cue and the following note. If the cue does not improve, restore the before state and test the next cause.
Keep the simpler treatment when the result is unclear. Record the passage, hypothesis, control, heard outcome, and delivery limit.
If inline audio was absent or unsupported, state listening pending. Use measurements as evidence for the diagnosis.
