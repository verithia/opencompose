# Arrangement

Write one pass, then choose how much time it occupies. At 4/4 the bass below plays two four-quarter passes. The fill starts on the final beat of the second pass. The section and marker serve as landmarks. Moving either one leaves the music in place.

```ocp
@project
  time_signature: 4/4
@preset bass | source: soundfont, program: 33
@section verse [1:1 - 3:1] | label: "Verse"
@marker "Fill" @2:4
@clip walk
  - bass | preset: bass
    D2 q mf
    A2 q mp
    C3 h mf
@track "Bass"
  clip: walk [1:1 - 2:1], name: opening, x2
  @clip fill [2:4 - 3:1], name: pickup
    - bass | preset: bass
      F2 8th f
      G2 8th f
@group intro | members: [opening, pickup], link: [move, duplicate]
```

## One pass and total length

| Placement suffix | Result for a 4q pass |
|---|---|
| Omitted | One pass, following any edits to the end |
| `x2` or `loop: x2` | 8q in total. Formatting writes `loop: 8q` |
| `loop: 6q` | One complete pass and half of the next |
| `loop: 3s` | Three elapsed seconds across any tempo changes |

Choose one suffix. An explicit total stays fixed when you edit the pass length. Enter the count again to recalculate it. The same `offset:` applies at each pass. If the content ends early, instrument events stop and automation keeps its last value until the pass ends.

## Linked edits

Name each placement you want to group. Selection always travels with the group. The default links are move and duplicate. Include `range` to link boundary edits. A group creates no audio connection. To repeat a section containing several placements, duplicate those placements together. To vary one use of a shared clip, give that placement its own copy of the definition.

## Mapped time seen by plugins

Placements keep their project times. The project tempo and meter determine bar boundaries. A transport loop wraps playback without changing placement lengths or adding plays to the file. See [Markers and the loop region](manual/markers.md).
