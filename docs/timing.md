# Tempo, meter and swing

The project clock converts written positions to seconds. Three kinds of
declaration feed it: the header values `tempo:` and `time_signature:`, their
change position lines, and `swing:`. You write all
of them in the project file. The interpreter reads them and never rewrites the
notes.

## Base values

```ocp
@project "Clock"
  tempo: 120
  time_signature: 4/4
```

`tempo` is in quarter notes per minute. `time_signature` sets the meter of
bar 1 and of every later bar until a change point sets another one.

## Change points

```ocp
@project "Clock"
  tempo: 120
    @9:1 90
    @17:1 132
  time_signature: 4/4
    @25:1 3/4
```

A tempo change is a position line such as `@9:1 90` under `tempo:`, and a
meter change is `@25:1 3/4` under `time_signature:`. Each point goes on its own
line, indented deeper than its start value; commas do not separate points. Both
maps use absolute positions. List the points in timeline order, with no
position used twice. A point at `1:1` replaces the header value.

The loader enforces these rules:

- A meter change must start a bar (beat 1).
- Tempo changes are steps: a tempo holds until the next point. There are no
  ramps. Write a gradual change as a series of points.
- A map with an ambiguous or out-of-order position is rejected when the file is
  parsed. The loader neither repairs nor sorts it.
- When a tempo change falls between grid positions, write the residual term in
  its position expression, for example `@1:1+1/8q 60`.

A meter change affects bar arithmetic only. A beat is the meter's denominator
note (a quarter in 4/4, an eighth in 6/8). Note durations stay in quarter notes, so a half
note is two quarter notes in every meter.

## What the maps drive

- Rendering converts positions to seconds through the maps, so a tempo change
  shortens or lengthens everything after it.
- A meter change shifts later bar anchors. A duration in quarters keeps its musical length.
- MIDI export writes tempo changes as tempo events and meter changes as
  time-signature events, so the exported file keeps the mapped clock.
- Hosted plugins that ask for musical time receive the mapped positions. A
  project with a tempo map plays through the AU path. The VST3 path takes its
  positions from the transport and does not read the file again.

## Swing

A project setting of `swing: 55%` places the offbeat 55% of the way through a pair of grid steps. Choose `swing_subdivision: 8th` or `16th`. At 50% the steps are evenly spaced. Playback preparation supports straight timing only. Write the shifted points explicitly to hear the rhythm.

```ocp
@project "Swing"
  tempo: 120
@kit hats
  pad closed | note: F#2
@clip pulse
  - kit | preset: hats, ch: 10
    @0 closed 8th f
    @0.55 closed 8th mp
    @1 closed 8th f
    @1.55 closed 8th mp
@track "Hats"
  clip: pulse [1:1 - 1:3]
```

### Calculate an offset

Use `delay = (percentage / 100 − 0.5) × pair length`. An eighth-note pair lasts 1q, a sixteenth-note pair 0.5q. At 120 quarters per minute, the eighth grid gives these offsets.

| Swing | Offbeat | Delay |
|---|---|---|
| 50% | `@0.5` | 0ms |
| 55% | `@0.55` | 25ms |
| About 66.67% | `@2/3q` | About 83.33ms |
| 100% | `@1` | 250ms |

At 55% the sixteenth grid delays the second note by 12.5ms. Put it at `@0.275`. Keep the written duration to move the release by the same amount. At 100% check for overlapping notes. A hit exactly at the placement end lies outside the pass.
