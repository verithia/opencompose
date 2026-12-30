---
id: route-groups-and-returns
title: Route groups and parallel returns
when: You need drum or vocal groups, shared effects, separate processing, or a route that avoids doubled dry audio.
category: mixing
version: 5
tools: [project_get, project_extract, project_validate, render_range, audio_compare, audition_range, read_skill, edit_subtree]
---
Draw the audible path from source to main output, then the detector/control paths separately. Inspect outputs, sends,
inserts and every downstream gain. An enabled strip can feed a silent parent; a named empty bus proves no processing.

## Separate a group from a parallel path
For a group, give each source output `routes: [band]` and route the band bus onward to master. A
retained direct path can double the source and bypass the group's processing. Validate downstream names and cycles. A
group compressor responds to the sum, not as separate compressors per take. A monophonic pitch processor on several
voices can mistrack the group.

For parallel space, use `routes: [master, room: 25%]` on the source and a fully wet room effect.
Use `tap: pre_fx` before inserts, `tap: pre` after inserts but before the fader, or `tap: post` after the fader.
Closing the feed stops new input. Return level changes the whole tail. Check the bus volume and pan.
An explicit `routes: []` disconnects the output. Follow every path through to master before raising gain.

## Separate the detector from the audible feed
```ocp
@project
  tempo: 120
@preset low | source: soundfont, program: 33
@preset kit | source: soundfont, program: 0
@clip groove
  - kick | preset: kit, ch: 10, routes: [master, bass.fx(duck).sidechain1]
    @0 C2 8th f
    @2 C2 8th f
  - bass | preset: low, routes: [bass]
    @0 C2 w mf
@track "Rhythm"
  clip: groove [1:1 - 2:1]
@bus bass
  effects:
    - duck | compression: threshold=-24dB, ratio=4:1
```
The kick keys the labelled compressor without adding dry kick to the bass. Verify the detector port.
Playback rejects control taps and links. Avoid restricted scopes and unsupported auxiliary sends.

## Prove the routes you keep
Save the same render_range twice, first with bus and no tracks to retain the detector graph, then the full mix.
Keep distinct paths. Hear both files with audio_compare, listen=true and listening_only=true for a 0.4–8 second passage.
Compare sparse and dense passages. Check key timing, doubled paths, silence and pre_encode clipping.
Restore temporary monitoring settings and hear the full mix before keeping the change.
