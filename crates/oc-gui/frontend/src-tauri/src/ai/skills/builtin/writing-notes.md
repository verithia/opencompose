---
id: writing-notes
title: Writing notes and phrases
when: Adding or editing notes, chords, rests, dynamics, or drum hits, shaping a groove, arranging phrases, checking an interrupted MIDI take, or fixing a note-line parse error.
category: editing
version: 8
tools: [project_get, project_extract, edit_subtree, project_validate, clip_operation, audition_range, read_skill]
---
Read `dsl-subtree-paths` to distinguish a shared clip from one placement.
For a Parse error or Syntax error at line, inspect the first marked token. For a trailing comma, comma list, “rest is not a chord member” or Unknown pattern reference in a score, confirm the workspace before editing.
Define clips at the top level, place them using `clip:` on a track and start every timed event with its clip-local position.
```ocp
@project
  tempo: 112
@preset piano | source: soundfont, program: 0
@clip intro | length: 4q
  - keys | preset: piano
    @0 G4 q mf
    @1 rest q
    @2 [C4 E4 G4] q v=90
    @3 C3 q f articulation=accent
@track "Keys"
  clip: intro [1:1 - 2:1], x4
```
MIDI pitches span `C-1` through `G9`. Durations include `w h q 8th 16th 32nd 64th`, dotted `q.` and triplet `q3:2`.
A rest marks an interval from its written position. Changing its duration leaves the other onsets in place.
`@1.5` places an onset 1.5 quarters from clip start. One bar repeats four times above, ending at 5:1.
A bracket chord shares duration and velocity. Use separate lines at the same position for different values.
## Shape the part
- Draw the phrase's velocity contour first. In a fast repeated string figure, try quieter notes between accents, then listen at the softest dynamic to make sure they still speak. Move only the onsets that need space, using decimal `@` positions within the phrase. Check for notes pushed past clip boundaries.
- Under a lead, start with wider spacing in the lower register. Carry useful common tones across chord changes and move the remaining voices a small distance when their ranges allow it. Audition with the lead for space.
- Build related sections from one recognisable motif. Place a simpler version earlier, leave a deliberate gap before the main entrance, and keep the core rhythm when changing the later repeat. Compare the bars on both sides of the entrance.

## Program a groove
Use pad names declared on the instrument's `@kit`. Enter hits under the instrument with the same timing as notes.

    @0 kick 16th v=106
    @0.75 snare 16th v=25
    @1 snare 16th v=100

Set the kick and backbeat first. Put a few softer hits in gaps and leave room around doubled kicks. The velocities above are starting points. Move them to suit the kit and listen for a quiet pickup into the backbeat.
For a late offbeat try `@0.55` instead of `@0.5`. Keep coincident hits together unless a flam is intended.
Non-neutral swing and controller events can prevent playback. Write explicit timing for a playable pass.
## Check an interrupted MIDI take
Use `project_get` and `project_extract` to inspect the last notes and sustain. Controller lines use `cc64 127` and `cc64 0`.
Confirm release points against an authorized reference. Preserve uncertain notes and report where capture stopped.
Validate with `project_validate` before `edit_subtree`. Check playback readiness.
Compare the same `audition_range` before and after, including the release and the lead or bass.
