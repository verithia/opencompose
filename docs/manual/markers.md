# Markers and the loop region

A marker names a point on the timeline. The loop region is a rehearsal window
that the transport repeats. They are stored in different places: a marker
belongs to the project, and the loop region belongs to the playback session.

## Markers

Write `@marker`, a name and a [position](units.md) such as `@9:1` or `@41:1+8th`.

```ocp
@marker "Verse 2" @9:1

@marker outro @41:1+8th
```

Markers are project data. They survive save and load, they appear in the DSL
text, and `ocp fmt` preserves their written order. A project without markers
writes no marker lines.

A marker annotates the timeline and has no effect on the arrangement:

- It may sit after the last audio. The ruler shows it there, and the
  arrangement does not change.
- It never changes what `ocp render` or an export produces.
- Use distinct names. The marker editor rejects a duplicate and names the
  marker that already uses it.
- A position with bar or beat `0` is refused, because bars and beats start at
  `1`. Choose a beat within the active bar.

## Marker controls on the ruler

Each marker is a flag on the ruler with its name beside it.

To add a marker at the playhead, press `Alt+T` or choose
**Add marker at playhead** in the ruler's context menu. The command is
available while a project is loaded. The new marker is named `Marker 1`,
`Marker 2` and so on; rename it if the name should say more.

To work with an existing flag:

- Click it to move the playhead to the marker.
- Drag it to move the marker. The flag follows the pointer, and the move is
  written as one undo entry when you release the pointer, so the whole gesture
  is one step in the history.
- Double-click it to open the **Rename marker** dialog. **OK** stays disabled
  until you enter a name.
- Right-click it for a menu with **Rename marker…** and **Delete marker**.
  Delete asks for confirmation before removing the marker.

The ruler shows saving status while an edit is written and reports an error if
the change fails.

## The loop region

To draw a region, drag in the strip along the bottom edge of the ruler. The
region appears as a tinted band over the ruler, and the **Loop** button in the
transport (`L`) becomes available.

The **Loop** button, `L`, and **Loop the region** in the ruler's context menu
arm and disarm the loop. They require an active region; until you draw one,
the button stays disabled.

Dragging the strip again redraws the region, and the band follows the pointer.
**Clear loop region**, in the context menu of the strip or the ruler, removes
the region and turns **Loop** off.

Loop regions must be at least one beat long and must start before the project
end. If a region starts inside the project and extends past its end, playback
wraps at the project end and the ruler displays a notice.

### Where the region lives

The loop region and its armed state are saved per project on your computer so
they persist across restarts, without modifying the `.ocp` file:

- Because the region is a rehearsal aid, it never alters the `.ocp` file you
  share or commit.
- Both the region and its armed state restore together on reopen.
- If the project becomes shorter than a saved region, the stale region is
  cleared automatically with a notice in the ruler.
- Offline rendering and export ignore the loop region and always render the
  project itself.

### Playback

When **Loop** is armed, playback jumps back to the region start upon reaching
the region end. On projects with instruments that need to re-initialize on seek,
there may be a brief pause at the wrap point. When **Loop** is off, playback
continues past the region to the project end.

The loop region applies to the arrangement timeline and is bounded by the
project end. If the playhead is already past the region end while **Loop** is
armed, pressing **Play** jumps back to the region start.

## Sections, placements and the loop

In a clip project, right-click the ruler and choose **Add section here**.
The section starts at the snapped position and ends at the next bar line.
For a longer passage, drag along the bottom strip of the ruler, then
right-click and choose **Create section from range**.

The **Sections** lane appears below the ruler when the project has a section.
Click a section to set the rehearsal range. This leaves the loop switch
unchanged. The ruler reports any playback limit on that range.

Double-click a name or press F2 while it has focus to rename it. Drag either
edge to adjust the range, or focus the edge and use the left and right arrow
keys. Escape cancels a drag. Right-click and choose **Remove section** to
delete the label and its range. These edits leave placements and notes in
place and can be undone.

`@section` labels a structural range and does not schedule audio. To repeat a clip within one [placement](../arrangement.md) (which still counts as a single placement), add `x2`. For rehearsal, set a transport loop. If the loop covers only the end of the second pass, the transport repeats just that passage. Both written passes remain when you disable the loop.
