---
id: effects-and-devices
title: Effects and devices
when: Adding an EQ, compressor or any other device to a track, bus or master; or when an effects block fails to parse.
category: mixing
version: 8
tools: [project_extract, edit_subtree, project_validate, devices_catalog]
---
Use `project_extract` to inspect the owning preset, bus or master.
`effects:` holds one device per line. Entries run in signal order before the fader.
An edit to a preset chain affects all instruments using that output.

    effects:
      - eq: low_gain=6dB, mid_freq=800Hz, mid_gain=-3dB, high_gain=-6dB

Start with `devices_catalog`. Use the returned `dsl_id` in DSL, such as
`de_esser` for UI id `de-esser`. Read parameter names, ranges and units there.
For an OpenSynth rack module, read that module’s parameter list in the OpenSynth
catalog. Use the mixer catalog for inserts, even when the rack and mixer effects
have similar names.
Catalog unit `fraction` means a physical number: compression/multiband `mix=0.4` is 40% wet.
For native percentage controls such as reverb mix use `mix=40%`.
Use bare physical numbers for fractional controls and check the result at matched gain.
Each entry begins with `- `. Keep comma-separated `name=value` pairs on that line.
For `invalid typed effect parameter` or `has no parameter` check the parameter, unit and range. Score tools `effects_add` and `effects_set_param` require a score project.
For `expected effect_entry` or `expected EOI, top_level_block, track_content, or effect_entry` check line breaks and indentation.
For `expected effect_type` or `unknown effect type:` check the DSL ID.
Inspect a single insert at `effect:<id>` and preserve its label, order and unrelated settings.
Use `project_validate` before `edit_subtree` and confirm the resulting signal path.
`eq` is a low shelf, mid bell and high shelf. Use the dedicated cuts on
`dynamic_eq` to audition a frequency region before making a corrective EQ move.
```ocp
@project
  tempo: 120
@bus reference | routes: [master]
  effects:
    - dynamic_eq: high_cut_freq=250Hz, high_cut_enabled=1

@bus reference_top | routes: [master]
  effects:
    - dynamic_eq: low_cut_freq=300Hz, low_cut_enabled=1
```
Feed one of these buses at a time with the same instrument or sample. An empty return stays silent.
Choose the smallest edit that addresses the heard problem. If a part disappears
in mono, check for a competing frequency range or cancellation, then return to
stereo to confirm balance. A useful solo EQ setting can differ from the mix setting.
For parallel space, send to a fully wet effect on a bus routed to master. The send
controls new signal entering the effect; the return fader controls the whole tail.
Air Exciter returns only the generated high band. Put it on a parallel return
to keep the dry signal.
Key a compressor after reverb from the vocal if words need to stay forward; compare
at similar playback level and check recovery between phrases. For a baked-in tail,
read `separated-vocal-mixing`.
