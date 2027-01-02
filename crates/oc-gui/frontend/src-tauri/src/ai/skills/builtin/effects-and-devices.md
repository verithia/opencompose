---
id: effects-and-devices
title: Effects and devices
when: Adding an EQ, compressor or any other device to a track, bus or master; or when an effects block fails to parse.
category: mixing
version: 9
tools: [project_extract, edit_subtree, project_validate, devices_catalog]
---
Use `project_extract` to inspect the owning preset, bus, or master. An edit to a preset chain affects all its users.
Start with `devices_catalog`. Use the returned `dsl_id` such as `de_esser` for UI id `de-esser`.
For an existing insert, query its `target` and zero-based `effect_index` with
an `intent` such as `time` or `ducking`. Read `activity`, `requires`, and
`unit` before writing. For a delay, check whether the active controls are the
millisecond times or the quarter-note values. Use `key` for exact lookup and
`next_offset` for more controls.
Read the key, unit, and range from the mixer catalog for inserts and from the selected OpenSynth module for its internal rack.
Use bare linear values for fractional controls: `mix=0.4` is 40% wet. Use `mix=40%` for controls with native percentage units.
Each `effects:` entry starts with `- ` and carries comma-separated `name=value` pairs. Inserts run in order before the fader.
For `invalid typed effect parameter` or `has no parameter`, check the target's parameter, unit, and range.
For `expected effect_entry` or `expected EOI, top_level_block, track_content, or effect_entry`, check indentation and line breaks.
For `expected effect_type` or `unknown effect type:`, check the DSL ID.
Use `effects_add` or `effects_set_param` only in score projects that offer the tool.
For clips, inspect the insert via `effect:<id>`, preserve its label and order, and validate the replacement with `project_validate` before `edit_subtree`.

`eq` has low and high shelves and a mid bell. Use the dedicated `dynamic_eq` cuts to hear a frequency region before making a corrective EQ move.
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
Feed one bus at a time with the same source. An empty bus stays silent.
For parallel space, send into a fully wet effect routed to master. The send controls new input and the return fader controls the tail.
Air Exciter returns only the generated high band. Use it on a parallel return to preserve the dry signal.
Check the smallest useful change in mono and stereo. Compare at matched levels and listen for masking or cancellation.
Key compression after reverb from the vocal to keep words forward. Check recovery between phrases and read separated-vocal-mixing for a baked-in tail.
