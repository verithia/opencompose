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
    @0 D2 q mf
    @1 A2 q mp
    @2 C3 h mf
@clip fill
  - bass | preset: bass
    @0 F2 8th f
    @0.5 G2 8th f
@track "Bass"
  clip: walk [1:1 - 2:1], name: opening, x2
  clip: fill [2:4 - 3:1], name: pickup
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

On the timeline, Shift-click placements to toggle them, or Shift-drag from
empty space to select everything the box touches. Use Command on macOS or
Ctrl elsewhere to extend a box selection. Press Command/Ctrl+G to group and
Command/Ctrl+Shift+G to ungroup. A link icon marks each group member.
Option/Alt-click or drag to work on one member. Ungroup first to delete only
one member. Moving across tracks keeps the row spacing. If any member would
leave the track list, the whole move is refused.

Command/Ctrl+D repeats the selection after its last end. Use Command/Ctrl+C
or X then V to copy or cut and paste at the cursor within the same project.
Click empty space on the destination track first to choose the top row.
Shared placements keep their clip references. Delete and Backspace remove
placements and leave the clip definitions available. Each edit takes one
Undo. The placement menu also offers Split at an interior cursor position.
Assign a shortcut to Split in Preferences if needed.

In the DSL, name each placement you want to group. The timeline supplies
missing names when you create a group. Selection always travels with the group. The default links are move and duplicate. Include `range` to link boundary edits. A group creates no audio connection. To repeat a section containing several placements, duplicate those placements together. To vary one use of a shared clip, give that placement its own copy of the definition.

If the last instrument placement ends with a rest, playback and whole-project export keep that time. A longer release can still ring out. Rendering a selected range keeps its own endpoints.

## Split and trim without losing the source

On an instrument placement, `trim: -6dB` scales each selected output before its inserts and fader. It affects every repeat of this placement and leaves other uses of the clip unchanged. The range is silence through 400% linear gain. Unity adds no processing. Playback rejects `fade_in:`, `fade_out:`, `crossfade:` and `stereo_offset:` on instrument placements. To fade one use of a shared instrument clip, give the placement its own clip definition and automate that clip's instrument gain.

Sample placements support trim, stereo offsets and boundary fades. Each fade curve needs a duration on the same edge. Take groups and take numbers describe sample takes. Use mute to silence a take. Playback rejects placement crossfades. On automation placements, adjust the lane's points instead of applying placement trim or fades.

Suppose `walk` lasts 4q and its placement lasts 9q. The arrangement plays two full passes and one quarter of a third. To edit the second pass separately, split at 4q. The left use ends after 4q and the right starts from the same source position for 5q in total.

```ocp
@track "Bass"
  clip: walk [0 - 4], name: opening
  clip: walk [4 - 8], name: reply, loop: 5q
```

Because a single placement has only one `offset:`, splitting in the middle of a
looped pass (such as at 3q) cannot both finish the current pass and restart from
zero in the same right-hand placement. If the editor rejects that split, cut at
the next loop wrap point first, and remove any crossfade before splitting. Check
sidechain routes scoped to the original placement and decide which half should
feed the detector.

Split inside a long note and each half gets a separate event window. An attack may sound again at the seam. The two placements share one definition. Fade-in stays at the outer start and fade-out at the outer end. To make an independent variation, copy the definition before changing any notes.

An elapsed offset follows the tempo map when trimming. If the first two quarters run at 120 and the next two at 60, trimming 4q removes three seconds. A recording that already skipped one second now begins four seconds into the audio.

## Mapped time seen by plugins

Placements keep their project times. The project tempo and meter determine bar boundaries. A transport loop wraps playback without changing placement lengths or adding plays to the file. See [Markers and the loop region](manual/markers.md).

Hosted instruments and effects receive one clock context per `process` call,
offline and in streaming playback. The renderer splits a block at the next
authored tempo or meter change. While a map is active it also splits
instruments at the 128-frame source quantum, and effects at every 1024th frame
of the timeline, so an effect sees the same calls in an offline pass as in
streaming chunks. No call spans a change, and a split never drops or repeats a
frame. A change exactly on a block boundary starts the next call. A change on
the first frame of a block applies to that call.

The values passed to a plugin follow one convention:

- PPQ is quarter notes since the start of the written timeline. It is
  continuous across tempo changes, so a plugin never sees it jump: the frame
  where a change lands belongs to the new tempo, and the PPQ accumulated before
  it stays as integrated.
- A beat is the meter's denominator note. In 4/4 one beat is a quarter note; in
  6/8 it is an eighth note. Musical position queries derive beat boundaries and
  the measure downbeat from the meter in force.
- The bar number is zero-based on the host side (a plugin sees the first bar as
  0) and counts on across meter changes. A meter change always starts a bar, so
  bars never merge or restart at the change.
- The measure downbeat is the quarter-note position of the current bar's first
  beat. When a new meter starts, it moves to the authored change point.

The same snapshots feed CLAP transport events, the VST3 process context and
AUv2 host callbacks. A tempo-synced delay, LFO or arpeggiator therefore computes
the same time in every hosted format, offline and in streaming playback.

## Listen to a selection

Click **Preview** in a track header to hear the track. To hear one placement,
right-click it in the timeline and choose **Preview this placement**. These
previews use the arrangement clock, trims, repeats and mute settings. They
preserve the selected bus paths and the sidechain detector feeds those paths
need. Editing ends the preview and leaves the arrangement playhead where it is.

Use **Preview clip** in the Clip Editor or Resources to hear one pass from
the start of an instrument or sample clip. The Clip Editor also auditions
clips defined directly on a track. This preview uses the project clock from
bar 1, the clip's routes and internal sidechains, and the bus and master
processing they reach. Placement trims and repeats, track and placement mutes,
arrangement automation, and sidechain signals from other clips apply to
timeline playback. Automation clips have no preview action.

A MIDI CC link to a built-in bus insert can control the arrangement during
live playback. An offline export uses the authored parameter values. The
editor preserves declared control sources and other link targets when you
save, and reports unsupported controls when you play or export. You can
audition a clip or track when its audible and sidechain paths are independent
of those controls.

### Following and previewing

Playback follows the playhead automatically. Scrolling horizontally detaches
the view so you can inspect another passage; click **Follow the playhead** or
restart playback to reattach. Dragging either ruler brings the playhead into
view temporarily—release to seek, or press **Escape** to cancel.

During a timeline preview, the toolbar and status bar follow its arrangement
position, including while paused. A clip preview from the editor or Resources
shows its own elapsed time in the status bar.

The note roll brings the first occupied lane into view when you open an
instrument for the first time. Returning to an instrument restores its scroll
position. Drag the center of a note to move it or an edge horizontally to
resize it. A vertical drag from the edge of a short note also moves it between
lanes. Pitch-bend editors and thumbnails keep a quarter-note horizontal
axis and interpolate in elapsed time at the placement. Double-clicking on a
linear bend adds an anchor on the existing curve at the snapped position.
Repeated pitch-bend thumbnails draw each tempo-dependent pass with its own
clock. Dense repeats can show a subset of the curves.
