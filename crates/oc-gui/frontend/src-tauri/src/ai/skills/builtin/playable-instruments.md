---
id: playable-instruments
title: Playable instruments
when: Choosing or checking a playable preset, articulation or sampled kit, or diagnosing a silent track or a missing SoundFont.
category: render
version: 8
tools: [project_get, project_extract, project_validate, edit_subtree, devices_catalog, render_range, audio_analyze, audition_range, read_skill]
---
Inspect actual source, preset and parameters to identify the sound. Native OpenSynth, SoundFont and supported hosted instruments have different capabilities.
A default is a playable starting point, not a timbral match. Read diagnose-a-sound for corrections, translate-a-production-technique for control mapping, or design-and-verify-supersaw for saw leads.
## Trace a playable part
Use `project_get` for IDs and inspect the placement, clip, instrument and preset with `project_extract`.
A bare track is a row. For a sounding test, place notes inside an instrument that references a preset.

```ocp
@project
  tempo: 108
@preset dusk | source: builtin, plugin: "builtin.open_synth"
  params: {filter.cutoff: 1200Hz}
@clip answer
  - keys | preset: dusk, vol: -6dB
    @0 C4 h mf
    @2 C4 8th mf
    @3 C4 8th mf
@track "Keys"
  clip: answer [1:1 - 2:1]
```

Query `devices_catalog` with an OpenSynth `preset`, an `intent` or exact `key`. Check `activity` and `requires`. Use `instrument: "builtin.open_synth"` with a prefix for schema and family lookup.
In a clip project, pass the returned `path` to `project_extract` and `edit_subtree` to change the preset.
Inspect every instrument using the preset. For a variation, copy the settings into a new named preset and reassign only the intended part.
For a single occurrence isolate the clip as described in `dsl-subtree-paths`. Preserve asset paths and insert order. For library reuse, read `prepare-project-media`.
For a level check, render a held C4 followed by short C4 repeats at fixed velocity. Use `audio_analyze({path, level_window: {start, duration}})` at matching file offsets for the attack and held body. Hear the release too.
The editor's dry keys can play at the authored gain while calibration is pending. Judge the arrangement using its rendered track, including the preset inserts.

## Match the patch to the performance
- For short strings, choose a loaded patch with the right attack and release for each part. If the exact stroke is absent, compare the available short strokes at the intended tempo and dynamic. Give independently phrased sections separate presets where needed.
- For a hosted instrument, confirm the patch, MIDI channel and articulation mapping. Check which controllers shape sustained notes and whether the host path delivers them. Audition an isolated articulation change. When the mapping is uncertain, choose explicit short and long patches and audition each.
- In a sampled `@kit`, use separate velocity windows for soft and hard recordings. Put alternate takes in the same window to rotate repeated hits. Test the soft and hard attacks and then repeat one velocity to isolate the rotation. Group open and closed hat pads with the same nonzero `choke` if the closed hat should cut the open one.

## A SoundFont needs its file
For `source: soundfont`, verify the program and available bank. Resolve any explicit `file:` against the project folder.
For a missing `preset '…'` check its exact name. If a render needs a SoundFont, select an available file or choose an appropriate built-in preset.

## Check the result
Validate the proposed DSL before applying it. Check `authored.playback_gap` and hosted features separately.
Check mute, placement range and events. For silence inspect the output and every downstream route.
When playable, use `audition_range` for sound and `render_range` with `stems: true` plus `audio_analyze` for levels.
