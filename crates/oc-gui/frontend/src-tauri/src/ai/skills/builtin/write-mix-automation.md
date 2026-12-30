---
id: write-mix-automation
title: Write mix and effects automation
when: A word, transition or effect needs a local ride, filter sweep, or delay throw without moving the whole mix.
category: mixing
version: 6
tools: [project_extract, edit_subtree, project_validate, devices_catalog, render_range, audition_range, audio_compare]
---
Name the musical change: a clearer word, rising tension or a strong arrival after a fill.
Set a stable static balance. Use clip gain or a gain lane for level, and a device lane for tone.

## Place an automation clip

```ocp
@project
  tempo: 120
@preset pad | source: builtin, plugin: "builtin.open_synth"
@clip chord
  - keys | preset: pad, routes: [room]
    @0 [D3 F3 A3] w mp
@bus room | vol: -6dB, routes: [master]
@clip rise | automation: bus(room).vol
  @0 -6dB
  @2 -2dB
  @4 -6dB
@track "Keys"
  clip: chord [1:1 - 2:1]
  clip: rise [1:1 - 2:1]
```

Positions are local quarters. The target survives a move to another row. Check both placements when moving a phrase.
Use `clip(chord).keys.mix.vol` to ride only that instrument, or address a labelled insert such as `bus(room).fx(air).mix`.
Check catalog units and keep one active writer per target. A normal placement releases the target at its end.
Add `hold` only when the last value must persist. An offset can start midway through a gesture.
Playback rejects route-level, pan and auxiliary output automation. Try a dedicated feed bus and automate its volume.

## Let the next section recover
Save a render from the build through the next complete phrase, including effect tails.
Increase rhythmic density in only part of the build; retain a main accent and space for the arrival.
Treat filter opening, gain trim and echo feed as separate gestures before coordinating their handover.
Restore the intended filter and gain at the arrival. Close an echo feed while leaving its return open for decay.
Keep the delay on a separate downstream bus so the feed fader leaves the tail intact.
Compare density-only, control-only and combined versions over the same window at matched listening level.
Use audio_compare with listen: true and listening_only: true on corresponding short passages, then audition the whole phrase.
If the arrival loses its attack, thin the last fill hits or shorten their tails before boosting the next section.
If repeats wash over it, reduce the preceding feed; if the next phrase stays thin, inspect resets and competing lanes.
Validate, render and hear both the first transition and its later repeat after correcting one cause.
