# The window

OpenCompose's desktop app brings together the timeline, clip editor, mixer,
synth workbench, plugin browser, DSL editor, and AI panel over the same `.ocp`
project.

## Layout

```
┌───────────────────────────────────────────────────────────────┐
│ File   Resources   Transport   Position   Tempo   Meter       │
├───────────────┬────────────────────────────────────┬──────────┤
│ Resources     │ Timeline                           │ Sidebar  │
│ New clip      │ Track headers, ruler and clips     │          │
│ Search        ├────────────────────────────────────┤          │
│ Categories    │ Clip editor   Mixer   History      │          │
│ Results       ├──────────────┬─────────────────────┤          │
│               │ Opened clips │ Active clip editor  │          │
├───────────────┴──────────────┴─────────────────────┴──────────┤
│ Status, selection, project and time                           │
└───────────────────────────────────────────────────────────────┘
```

Drag the split between the timeline and the bottom panel to resize them. The
sidebar has a drag handle on its left edge and can be 220 to 600 px wide.

**Resources** opens automatically when you create an empty project. Use
**Resources** in the toolbar or press **R** outside a text field to toggle the
panel. The toolbar tooltip shows the binding configured in **Preferences →
Keymap** when it toggles Resources. While a track is armed or recording, the
binding controls recording and the toolbar button still toggles Resources.
Closing Resources keeps it folded while you edit the same project. Search
reusable clips, files in your sound folders, or available sample providers.
Each category remembers its search and its list, so switching categories does
not re-scan folders or providers.

Hover over a row or focus it with the keyboard to see its details. A clip
card shows its length and, when available, its track, instruments and presets,
sample file or automation target. The card reads the project's existing data.
It does not load an instrument or start a preview.

Right-click a resource row or focus it and press **Shift+F10**. You can open a
clip in the editor, show one of its placements in the timeline, or place a
reusable clip or local sample at the playhead. From a provider row, choose
**Search this provider** or **Open source settings** when setup is required.

Use **Preview clip** to hear the instrument or sample clip from its start.
For a local sample file, choose **Preview**. Open the menu again to pause,
resume, or stop that preview.
Leaving **Samples** stops its local preview. A local file's menu also offers
**Copy path**.

Click a project clip once to highlight it in Resources. Double-click it or
focus it and press **Enter** to open the shared clip in the editor, even before
it has a placement. A sample defined directly on the timeline opens at its
placement. Drag a clip onto a track to add a placement. The piano keyboard
marks an instrument clip, the musical notes mark a sample and the curve marks
automation. The color stripe shows the clip's color or the color of its associated track.

**Samples** lists project samples and a page of files from your sound folders
even when the search is blank. Manage folders from that panel. Select a local
file and choose **Add** to place it at the playhead on the selected track.
Drag a reusable clip or local file onto a track to preview its snapped position,
then drop it to place it. A local file you place from Resources, **New clip**
or the Samples browser moves to the top of the blank-search list, even if
it was outside the first page of files.

**Providers** lists the online sample sources. Choose a source to open its
sample search in **Browse** with only that source included. A source that needs
a key is marked and opens External Sources in Preferences. A source the app
cannot search stays listed but unavailable.

Choose **+** (**New clip**) beside the Resources search field. An empty project
also offers **New clip** directly on the timeline.
Choose an instrument, a local sample or an automation target, then select a track
or choose **New track**. **Place clip** opens the placement it created in the
editor, even when two tracks share a name, and adds one undo entry for the
creation, including a new track. Reuse the new clip from Resources.

## Transport

The toolbar holds stop and play/pause, a beat-position readout, a tempo field
and a meter menu. The tempo field accepts 1–999 BPM.
Click the position to switch between musical position and elapsed time.
In `137:2:3`, the last digit counts four subdivisions of beat 2 from 0 to 3.
Elapsed time follows the tempo map and shows hours on projects over an hour.
Click the timeline ruler to scrub and seek. The timeline follows the cursor
during playback until you scroll it by hand; the next play resumes following.

If you use **Tab** to focus a button, **Space** activates that button.
During a preview, **Space** pauses or resumes it. Otherwise, the active editor
determines what you hear. In **Presets**, it auditions the selected preset.
In the **Clip editor**, it auditions the active instrument or sample clip from
its start. With no preview target or when the timeline is active, **Space**
plays or pauses the timeline. Auditioning leaves the timeline playhead in place.

**Write automation** sits in the **Transport settings** popover. It is one arm
for every surface that writes automation points. It has no default key; you can
bind one in **Preferences → Keymap**. With the arm on, holding a knob records a
curve: while the transport rolls, you get one point per grid cell; while it is
stopped, dragging writes one point at the playhead, which is why the button
stays enabled when stopped. Each drag commits as one undo entry and reports the
recorded point count in the status bar. With the arm off, dragging a knob is an
ordinary edit and creates no automation lane. A parameter with no automation
gets one on its first recorded point.

The toolbar also has the file actions (new, open, save, save as, move
project), MIDI import and export, mix and stem export (WAV, FLAC or MP3),
**Record project playthrough** (renders a timeline preview as `.mp4` with a
moving playhead, the tempo and meter at that position, and rendered stereo
audio), the **AI** button and the **Preferences** button. **Preferences** opens a window
with the pages **Display** (theme family and variant), **Audio** (output device
and live MIDI input), **Keymap** (the shortcut list), **Performance**,
**Storage**, **Network**, **External Sources**, **AI** and **Help & About**
(diagnostics export).

The five buttons in the export group are, from left to right, **Export audio
mix**, **Export stems**, **Record project playthrough**, **Import MIDI** and
**Export MIDI**. The file actions menu also opens the audio, MIDI and video
dialogs. Use the arrow keys to change a focused option, or Home and End to
jump to the first or last available option.

- In [audio export](../export-format.md), select the mix or the mix with stems,
  choose a format and adjust its settings. Choose a destination file for a mix
  or a folder for stems. The footer summarizes the export before you write it.
  Leave **Tail limit (s)** blank for a complete tail. Enter a maximum in
  seconds to limit this export only. Zero stops at the arrangement end.
  In a clip project, exporting records your format settings in one undoable
  change. Save the project to keep them for your next session.
- In [MIDI export](../midi-import-export.md), choose the tracks, file format
  and timing resolution (PPQ). Check the channel assignments and the list of
  data the MIDI file will omit. Choose the file when you export.
- In **Record project playthrough**, choose 720p (default), 1080p or **Custom**.
  For a custom frame, enter an even width of 640–1920 pixels and an even height
  of 360–1080 pixels. For example, use 1600 × 900 or 1080 × 1080. Choose 30
  (default) or 60 fps.

With the x264 encoder, constant quality uses CRF 20 by default. Choose 23 for
smaller files or 17 for higher quality. Other encoders offer automatic rate
control. To set a video target, choose **Target bitrate** and enter 250–50,000
kbps. Set the AAC target independently to 128, 192 (default), 256 or 320 kbps.
The size estimate uses both targets and the arrangement duration. A mostly
static picture can use far fewer bits. The finished summary shows the actual
file size and duration alongside the settings you requested.

Recording uses the editor’s timeline, track names, clip previews and toolbar.
The app fits the track rows into the video and moves a separate playhead.
On macOS, the recorder can reuse unchanged areas of the clip timeline between
frames. It switches to full snapshots automatically when needed.
You can keep the editor in the background. Other windows stay out of the
recording. If you change the project during recording, start a new export
to capture the edits.

The playthrough dialog estimates the arrangement length before recording and
reports the finished duration after export. Rendered audio tails can extend
the video past the arrangement.

Videos up to one minute show the whole arrangement. Longer videos start
with a still timeline. When the playhead reaches two thirds of the way
across the timeline, the music scrolls under it at playback speed. Once the
end comes into view, the timeline stops and the playhead moves to the right
edge.

A project has a file from the moment it exists. **New** asks where to put the
project, writes the file there and refuses a path that already holds a file.
With no project open, the start surface offers to open or create one. **Move
Project** gives the open project a new file and takes its edit history and
backup along, so nothing stays at the old place.

Only one process can have a project open. If another OpenCompose process
already has the project, opening it is refused, your current project stays
open, and the window tells you which case it is. Saved conversations follow
the same rule: opening one that another process holds keeps the conversation
the panel already shows. If the project file changes while OpenCompose is
opening it, try opening it again to load the current file.

If you open a project from your file manager or the command line, OpenCompose
checks whether the file belongs to a workspace you selected earlier so projects
in subfolders can share that workspace's conversations. Forgetting that folder
removes it from consideration. A recent folder alone does not determine where
your conversations live.

## Edit history

Each project keeps persistent edit history in your OpenCompose profile folder,
so undo reaches edits from earlier sessions without writing extra files beside
the `.ocp` file. See [On-disk storage](../storage-layout.md#edit-history) for
the exact folder layout.

Every entry records its author—you, the AI assistant, an external client, or an
edit made to the file outside OpenCompose—along with a summary of what changed.

Press **Mod+Z** and **Mod+Shift+Z** to step through the history. The status bar
describes what the step undid or reapplied and names the author. While an agent
turn or batch edit is running, undo waits until the edit finishes.

The **History** tab loads the newest entries first; click **Load older entries**
to fetch earlier pages. History opens over the clip editor without closing it,
so switching back returns to the editor as you left it. Click an entry to jump
the project to the state after it; undone entries stay in the list until a new
edit replaces them.

The tab also shows how much disk space the history uses. **Clear older history**
keeps the number of newest entries you choose and removes the rest after
confirmation. Undo then stops at the oldest kept entry, and entries you undid
are never cleared automatically. When a history grows past the limit set in
**Preferences → Storage** (1 GB by default), the tab and status bar offer to
clear it; nothing is removed without your confirmation.

Moving or copying a `.ocp` file outside the app preserves its history
automatically (copying the history if the original file still exists, or moving
it if the original is gone). A project created with **New** always starts with a
fresh history.

**Move Project…** moves the history, AI note, project-scoped conversations, and
recovery copies to the new path, leaving nothing behind at the old location.
**Save As** copies the history and AI note while leaving conversations and
recovery copies with the old file.

If you keep editing while **Save As** writes the file, the copy may contain only
your earlier edits. If OpenCompose reports that it wrote the file but could not
mark the project as saved, run **Save As** again, then **Save** once the project
switches to the new file.

When a project file or workspace folder is removed, its data is kept for 30 days
before automatic cleanup. Files on unmounted volumes are not treated as removed,
and the open project or an active conversation is never removed.

**Preferences → Storage** lists each project and folder's data (history, AI
note, recovery copies, and conversations) with its size and status, along with
other app folders and the audio media cache. See
[On-disk storage](../storage-layout.md).

## Timeline

Each row is one track. Click its header to rename, recolor, or mute the track.
Each block places a clip on the timeline. A clip can contain several
instruments; its preview shows their notes on one pitch scale, blending colors
where parts play the same pitch and separating drum hits onto individual rows.
Double-click the block and select an instrument in the clip editor to see and
edit all its notes.

Zoom with the buttons in the timeline footer or with **Mod+wheel** (6 to 120 px
per beat). Drag a block along the shared grid to move it (or drop it on another
track), drag its right edge to resize, **Alt-drag** to copy, and press
**Escape** to cancel. Hover a block for a summary of its range, length, sound,
and note or audio details.

Choose **Add Track** in the lower left of the timeline to append a track.
Right-click a track name and choose **Insert track before** or **Insert track
after** to place one next to it. **Preview** plays the selected track while the
arrangement playhead stays parked; press **Space** to pause or resume. Click
**M** to toggle the track's saved mute setting. To isolate a track, open the
**M** menu with a right-click, **Shift+F10**, or the **Context Menu** key and
choose **Mute other tracks** (also available in the track menu for multiple
tracks). This affects playback for the current session while keeping sidechain
inputs available.

To change a sound, select the instrument and choose **Change preset** in the
instrument header. The unified picker lets you choose a preset from **This
project**, create a new sound under **Create from…**, or copy a self-contained
preset from **Another project…**. Every preset in the current project is listed
with its compatibility status (**Current**, **Compatible**, **Needs mapping**,
**Bound**, or **Unavailable**). For a shared clip, choose **This occurrence**
first to change only the selected block. Notes, velocities, timing, and routes
stay in place while the replacement supplies its own sound and effects. Undo
reverses the change—including any newly created preset or kit pad remapping—in
one step.

Finish any pending note or route edit first. Replacing a kit with a kit that
uses different pad names or notes opens an inline **Map kit pads** step so no
hits are silently dropped. If automation, a control link, or an incoming
sidechain depends on the old sound, check its target in the source first.

Right-click a block or press **Shift+F10** on a focused block or track header.
When blocks overlap, choose one in the menu, then press **Shift+F10** to edit
it.

- **Rename this placement…** sets a label for the selected block. **Mute this
  placement** silences just that block. Track mute leaves these settings intact.
- **Rename clip…** and the color swatches affect every use of the clip. The
  menu shows its name and use count. Existing placement labels stay in place.
  To change the clip for only one placement, choose **Make unique…** first.
  The copy preserves the clip's text and comments. To edit one repeat, split
  at its boundaries first, then make that placement unique. Each menu action
  has its own undo step.
- Right-click a placement to **Split** at the playhead, **Duplicate**
  (**Mod+D**), copy, cut, paste, or delete (**Mod+Z** restores a deleted block).

Use **↑** and **↓** to move through the menu and **←** and **→** to choose a
swatch. Press **Enter** to apply or **Escape** to cancel. The same keys confirm
or cancel a name. Apply or cancel an unfinished note edit before using a
timeline command such as **Mute this placement**, and wait for a submitted edit
to finish. Undo reverses one edit at a time.

### Audio clips

An audio clip shows its waveform with trim handles, can be split at the
playhead, and sits on its exact frame.

To hear the range on the timeline, right-click the audio placement and choose
**Preview this placement**. To hear the clip from its start, open the Clip
Editor and choose **Preview clip**. **Space** pauses and resumes the preview.

The editor can prepare short WAV and FLAC samples from the project folder
while idle. Samples stored elsewhere can reuse audio already rendered in
this project. Muting a track affects its timeline placements. You can still
preview the sample itself. If you replace the file, the next preview checks
the new source before playing.

To change speed or pitch, double-click the clip or choose **Speed and pitch…**
from its menu:

1. Set the playback speed as a multiplier, transpose in fractional semitones, or
   fit the source to the clip's timeline length.
2. Choose **Musical** for sustained material or **Percussive** for sharp
   attacks.
3. Turn on **Preserve formants** to compensate for a pitch shift, or set
   **Formant shift** to change the vocal color.
4. Choose **Apply**.

The edit keeps the original file and the clip's timeline boundaries. To compare,
turn on **Bypass processing** and choose **Apply**: you hear the original media
in the same clip range, and the processing settings are kept.

Warp markers map source time to target time, both measured from the media
origin. Enter the two times to add a marker. **Snap** next to a marker moves
its source time to a nearby attack and keeps its target fixed. Drag a visible
marker to move its target on the timeline.

To stretch and resize together, select the clip and drag its ↔ handle, or
Alt-drag its right edge. A plain edge drag trims. Trimming or splitting a clip
that is fitted to its range keeps the speed it was fitted to.

### Picture timecode

Right-click the timeline ruler and choose **Picture timecode**. Set the
picture's frame rate and the timecode at project start, as `HH:MM:SS:FF`
(`HH:MM:SS;FF` for drop-frame at 29.97 fps). Enter frame labels as the picture
edit shows them.

- **Read playhead** shows the picture frame closest to the playhead.
- To go the other way, enter a label, choose **Convert**, then **Move
  playhead**. The playhead goes to the frame's time through the current tempo
  map, including positions between grid lines.
- **Save project clock** keeps the rate and start label in the project when it
  is saved and reopened. **Clear saved clock** removes them. Both can be undone.

### Automation clips

Open an automation clip to edit its anchors. The graph shows circular points
with a larger grab area. When grab areas overlap, pressing selects the point
whose center is closest to the pointer and keeps that point selected through
the drag. With a point focused, use **Left** and **Right** to select its
neighbors or **Home** and **End** to select the first or last point. A focus
ring marks the keyboard target.

For a time-valued anchor, enter seconds or milliseconds in **Anchor value**.
The editor preserves up to 18 decimal places in seconds when you apply the edit.

The timeline thumbnail follows the placement's timing and pass. It shows fewer
dots when anchors are close together on screen; the editor and playback still
use the complete authored lane.

## Tempo and meter lane

The **Tempo** chip in the ruler header opens a two-row lane above the tracks,
with tempo points on the upper row and meter changes on the lower one. The lane
starts open when the project already has maps, opens when you add the first
point, and folds away when both maps are cleared. Folded, it takes no timeline
height. The sticky header shows the tempo and meter at the playhead.

- Double-click a row to add a point at the snapped position, or right-click it
  for **Add tempo point here**, **Add meter change here** and the clear items.
  A new point starts with the value already in effect at that position, so
  adding it changes nothing until you edit it.
- Drag a point horizontally. Tempo points follow the shared grid, and meter
  changes snap to bar starts. Alt is the timeline's copy modifier, so no
  modifier turns snapping off here. Bar numbers come from the meter map, so the
  ruler numbers bars the same way the engine counts them.
- Double-click a point, or right-click it and choose **Set value…**, to type a
  value. Tempo points accept 1–999 BPM. A meter numerator is 1–32, and the
  denominator is 1, 2, 4, 8, 16 or 32. Invalid values and duplicate positions
  are refused and the project is left untouched.
- Delete removes the focused point, and the context menu can also clear a whole
  map. Clearing every tempo point returns to the project BPM; clearing the meter
  changes returns to the project meter.
- From the keyboard, **Tab** to the lane or a point. **←/→** nudges the selected
  point by one grid step (a meter change moves by one bar). **↑/↓** changes a
  tempo point by 1 BPM (10 with Shift) or a meter numerator by 1. **Enter**
  edits the value, **Delete/Backspace** removes the point, and **Esc** clears
  the selection.

Every edit is one undo entry and one dirty change. The maps are saved in `.ocp`
as position lines under `tempo:` and `time_signature:`, and the transport, the grid and clip
placement all resolve positions through them.

## Piano roll

The piano roll edits the open clip. Its toolbar has the two tools and a zoom control (10–200 px per
beat, also **Mod+wheel**).

The roll shows the opened clip. Its left edge is the clip's first beat, and the
clip boundary marks the clip's exclusive end. The drum grid can show authored
hits beyond that boundary so you can still edit them.

Bar numbers stay absolute: in a clip that starts at bar 9, the left edge is
labeled "9". A clip that starts mid-bar shows its partial bar at the left edge
and draws its first full bar line where the next bar really begins.

Drawing, dragging, resizing, nudging and duplicating keep note starts inside the
clip. A one-beat clip is exactly one beat wide. Only a zero-length range falls
back to one grid step, so the canvas never collapses.

With the **Select** tool, drag notes to move them, drag their edges to resize,
drag empty space to box-select, and Shift-click to add or remove one note from
the selection. With the **Draw** tool, click to add a note. Delete or Backspace
removes the selection with either tool.

### Drum lane

Select **Used only** above the drum names to hide unused pads. Turn it off to
draw on any pad. The full map stays available when the part has no hits.
The pencil draws notes and the crosshair selects them. Hover over a note to
see its two resize handles.

A drum clip whose preset is a kit (`builtin.drumkit`) gets a drum lane with
one row per pad, in the kit's own order. Each row carries the pad name, and the
toolbar shows the kit name beside the instrument. A note that the kit does not
declare gets an `Other <n>` row, where `<n>` is its MIDI note. A semitone that
the kit does not name and no hit uses gets no row, so the lane shows the kit's
pads instead of 72 lines. A plain drum track keeps the General MIDI rows.

Hits are placed on the current grid, including triplets and 1/32 notes. Use an exact position relative to the clip start. For example, `@1/3q` lands one third of a quarter into the clip. Use a declared pad name to select a sound.

Markers and velocity bars show each authored hit once, including its explicit
timing offset. An outlined hit has no onset that plays in this placement once
the clip's offset, loop and time bounds are applied. You can still
select an outlined hit and edit its velocity.

### Menus and keys

Right-click (Ctrl-click on macOS) opens a menu for whatever is under the
pointer and changes nothing else. A note gets the note menu (copy, paste at the
playhead, duplicate, delete, velocity, mute, grace), a drum hit gets the hit
menu, and empty grid gets the grid menu (draw a note here, paste here, grid
1/4–1/32). The first row names the note (pitch and velocity) or the position
(pitch, bar and beat, or the pad name on a drum lane). The hit menu names and
deletes the hit under the pointer, and the right-click also picks that hit, so
Delete acts on the hit the menu showed.

Only the primary button selects, draws or scrubs. A secondary click never
selects a note, starts a marquee or moves the playhead.

Delete or Backspace removes the selection, **Mod+D** duplicates it, **Mod+A**
selects every note and **Esc** clears the selection. Left/Right nudges by one
grid step, and Shift+Left/Right by one beat.

## Mixer

The mixer graph shows buses, the master, and the connections between them.
Select a bus or the master to adjust its **Incoming streams** in the sidebar;
selecting a connection opens its destination. Projects without buses show just
the master, with all direct inputs in its sidebar. Each input shows its source,
output port, and tap, and has a separate send level. Dashed sidechain
connections identify the receiving effect and input. Use **Channel** to inspect
an instrument port or sample output directly, including sidechains limited to a
single placement. The output fader above the list adjusts the selected node's
own level (for a sample, its output volume rather than source gain). Every fader
is the same dial as the clip editor's level controls, and each move is one
undoable edit of the definition so every placement of a shared clip hears it. A
sidechain into a clip that has no placement has no node; the inspector lists it
with an explanation instead. Use **+ Bus** next to the channel selector to
create a project bus, or mute and delete an unused bus from its channel
inspector. On **Master** and buses, the effects section embeds the full device
rack so you can add, reorder, bypass, edit, and load presets for any built-in
DSP device or plugin effect, and open automation controls for supported inserts.

Presets and drum kits are editable in the bottom **Presets** and **Drum Kit**
tabs, from the **Presets** category in the left **Resources** panel, or directly
from an instrument row in the Clip Editor (**Edit preset** or double-click).

Open **Drum Kit** and choose **+ New kit** for an empty project preset.
Enter a unique name. Choose **+ Add pad** to pick a WAV or FLAC file, or
drop a sample onto an empty pad. Dropping on an occupied pad replaces its
first layer. Each change has its own undo entry. To use the kit in a clip,
choose it under **Reuse** in the instrument picker. Creating a kit directly
from the instrument picker gives you seven synthesized pads.

Use **Pads** for a compact map or **List** to compare sample names and
layers. Search by pad, MIDI note or filename. Arrow keys inspect pads
silently. Click a pad or press Enter to audition it.

To automate a plugin on a secondary output, select that output in the mixer or
the clip editor, then choose the control on its insert. The lane stays bound to
that output and plugin; an insert with the same name on the main output does not
receive the automation.

Every control commits once per gesture, so one fader move, one send edit, or one
connection change is one undo entry. See [Mixer routing](../mixer-routing.md).

## Device rack

Each track, bus and master has an effect chain. `+` opens the built-in device
picker, and a slot expands into the panel for its device. The slot's context
menu has **Bypass** (for devices that define it) and **Remove effect**.

The dynamic EQ opens the full curve editor. Drag a node to set frequency and
gain, scroll over it for Q, Alt-drag a dynamic band to set its range, and
double-click to reset. Arrow keys make fine moves. Each band has a solo, and a
channel view switches between `All`, `L`, `R`, `M` and `S`.

The fixed EQ and the passive EQ have their own curve views. Device panels can
show gain reduction while audio plays, and the parametric EQ can draw a live
spectrum analyzer. Plugin effects show their raw parameter list.

## Patch editor

Selecting an OpenSynth preset opens the synth workbench. It has the views
**SOUND** (with OSC, FILTER and AMP pages), **MOD**, **FX** and **VOICE**; a
preset field that opens the factory and user-library browser; a **LOAD** button
that imports an external preset file; a `⋯` patch menu; a **COMPACT**/**EXPAND**
toggle; and an audition keyboard. The editor writes the preset's `params`, so
every edit is an undoable project change. Details are in [OpenSynth](synth.md).

Hover over or focus a rotary control to read its value. Press the knob and move
the pointer up to increase the value or down to decrease it; hold Shift for
finer steps. The side indicator follows the gesture, so you do not have to move
the pointer onto it. Releasing commits the edit. The mouse wheel also turns a
knob. From the keyboard, focus the knob and use the arrow keys, Home or End.
Enter or Space opens a vertical editor, and Escape closes it. Double-click
restores the parameter's default.

The patch field shows the name of the project preset. The smaller label after it
names the patch it was loaded from (a factory patch, a user-library entry or an
imported file name). The `⋯` menu
manages the patch:

- **Rename…** renames the project preset and updates instrument references in the same undo step.
- **Duplicate** and **Save as…** create an independent copy and point the
  players at it, so editing the copy leaves the original alone.
- **Save to library…** stores the whole patch (parameters, effect chain and
  provenance) under `~/.opencompose/presets` for use in other projects. The
  OpenSynth wavetables and samples it depends on are copied into the library,
  so the source project can move on its own.

The browser lists the factory bank and a **User library** section with the same
search and audition controls; the search also matches library tags. Loading a
row replaces the whole patch (parameters, effect chain and source label) and
resets every key the row does not declare, in one undo entry. See
[Factory patches](synth.md#factory-patches) for the audition and reset rules.

## Plugin browser

The **Plugins** sidebar tab lists scanned CLAP, VST3, VST2, AU and LV2 plugins
and the built-in assets. It has search, format and type filters, a **Rescan**
button, and **Check project**, which reports plugins the project references but
the app cannot find. **Add preset** creates a project preset from the selected
source.

LV2 and VST2 plugins have no in-app editor. Edit LV2 control ports as preset
`params` in the DSL or the preset editor, and VST2 parameters in the preset
editor.

The **Store** tab opens external plugin, sample, SoundFont and preset sites in
a separate window and lists the bundled catalog of free plugins.

## DSL editor

Press **D** to open the DSL sidebar, which shows the project as highlighted
text. **Mod+Enter** validates and applies your draft against the document
revision it started from. A syntax error appears inline and keeps the draft
available for correction. If the document changes before you apply the draft,
the editor refuses the stale edit. Each successful apply is one undo entry.
For long documents the editor scrolls horizontally and highlights a window
around the visible lines. The full document stays editable.

## AI panel

On macOS, **Access key** asks the system to read your saved API key.
If you trust the app on your Mac, **Always Allow** reduces repeat prompts.
Choose **Allow** for one request or **Later** in the panel to defer access.
Sending a message or checking credentials in settings can still prompt you.

The **AI** sidebar tab is a chat about the open project. It has provider
settings (endpoint, model, key or sign-in), quick prompts such as **Describe
arrangement**, **Add reverb bus**, **Add drum beat** and **Improve mix**, a tool
log and a diff view.

**Project edit permission** decides how the agent's edits land. With **Ask**,
each change to the project DSL waits on a card with **Approve**, **Always
allow** and **Reject**, one change at a time. **Review** validates each change,
records its diff in the conversation and applies it in the same turn. **Auto**
applies changes directly, though a destructive call still asks first. When a
proposed edit is open for preview, the preview bar offers **Accept** and
**Decline**. Limits are listed in [AI assistant and agent API](agents.md).

## Diagnostics

Press **Mod+Shift+D**, or choose **Export diagnostics…** on the **Help &
About** page of Preferences, and pick where to save
`opencompose-diagnostics-<stamp>.tar.gz`. The app writes the archive and reveals
it in the file manager. The archive contains `manifest.json`,
`logs/recent.log`, `project/project.ocp`, `environment.json`,
`plugins/scan-summary.json` and `errors/last-error.txt`. A section that could
not be collected is recorded in the manifest as `missing`, with a reason.

## Keyboard shortcuts

Every shortcut is a command in the frontend registry, so the key a surface shows
is the key that runs it (see [Remapping shortcuts](#remapping-shortcuts)).
**Mod** is Cmd on macOS and Ctrl elsewhere. Letter shortcuts do nothing while a
text field has focus.

| Shortcut | Action |
|---|---|
| Space | Play or pause playback. Start a preview for the active preset or clip, or pause or resume the current preview |
| L | Toggle the loop |
| Mod+N / Mod+O | New project / open project |
| Mod+S / Mod+Shift+S | Save / Save As |
| Mod+E | Export audio |
| Mod+Z / Mod+Shift+Z | Undo / redo |
| C | Toggle the Clips panel |
| R | Start or stop recording when armed; otherwise toggle Resources |
| P | Toggle the Presets panel |
| M | Toggle the Mixer |
| K | Toggle the Drum Kit panel |
| D | Toggle the DSL sidebar |
| Esc | Close the bottom panel; in the focused piano roll, clear selection and menu |
| Delete / Backspace | Remove selected notes, the selected timeline clip, or the selected tempo/meter point |
| Mod+D | Duplicate selected notes or the selected clip |
| Mod+A | Select all notes in the focused piano roll |
| ← / → | Nudge selected notes by one grid step (Shift: one beat); move a selected tempo/meter point |
| ↑ / ↓ | Change the selected tempo point by 1 BPM (Shift: 10) or the meter numerator by 1 |
| Enter | Edit the selected tempo/meter point value |
| Mod+C / Mod+X / Mod+V | Copy / cut / paste the selected timeline clip |
| Mod+G / Mod+Shift+G | Group / ungroup clips |
| Alt+T | Add a marker at the playhead |
| F2 | Rename the selection |
| Mod+wheel | Zoom the timeline or the piano roll |
| Mod++ / Mod+- / Mod+0 | Interface scale up / down / reset |
| Mod+Enter | Parse and apply DSL edits in the DSL sidebar |
| Mod+Shift+D | Export the diagnostic bundle |
| Mod+Shift+P | Open the command palette |

### Remapping shortcuts

Open **Preferences → Keymap** to search the command list, pick a command, and
press a new key combination. The command palette (**Mod+Shift+P**) shares the
same bindings, so any custom shortcut updates immediately in both places and
persists on this computer.

If you bind a key that another command already uses, the binding is refused,
the message names that command, and the old binding stays. **Reset** drops one
override; **Restore defaults** clears them all after you confirm. Escape, Tab,
modifier-only presses, and **Mod+Shift+P** are reserved and cannot be assigned.

## Files on disk

Projects are `.ocp` text, and a saved project is the same document the CLI
reads. The other files the app uses:

- Media cache: `<config>/cache/media` when a profile is selected, otherwise the
  platform cache directory (`~/Library/Caches/OpenCompose/media` on macOS). It
  holds decoded audio, stretch variants and vocal analyses, all of which can be
  recomputed.
- Edit history, recovery copies, AI conversations and caches: see
  [On-disk storage](../storage-layout.md).
- Live MIDI preferences: `~/.opencompose/midi.json`.
- Audio devices, sample rate, buffer, capture layout and monitoring:
  `~/.opencompose/audio.json`. See [Audio devices](../audio-devices.md).
- Agent endpoint and token: `~/.opencompose/agent.json`.
- AI provider settings: `~/.opencompose/ai-providers.yaml`. Keys are kept in the
  OS credential store and never in the project.

## Opening project files from the desktop

**New project**, **Create starter sketch**, and **Open project file…** all open
`.ocp` projects directly in the timeline; invalid syntax is rejected cleanly
without leaving partial state.

OpenCompose registers `.ocp` files with the operating system. Opening a project
in Finder, Explorer, or a desktop file manager brings the document window to the
front. A second launch hands its project to the running app instead of starting
a separate editing session. Desktop launches accept local file paths and `file:`
URLs (network URLs are rejected).

If the open project has unsaved edits, choose **Save**, **Don't Save**, or
**Cancel** before replacing it. If saving fails or you cancel, your current
project stays open. Reopening the currently open file simply brings its window
to the front while preserving your edits. Requests that arrive while the app is
starting or another dialog is open wait until the document can respond safely.

If you have an unapplied draft in a note, name, tempo, or meter input, apply or
cancel it before saving or switching projects. If **Open**, **New**, or **Quit**
reports that an edit is still in progress, wait for it to finish and repeat the
command (OS open requests wait automatically). If a connected terminal session
tries to edit while the desktop holds an unapplied draft, apply or cancel that
draft first.

Closing the last document window quits the app after the same unsaved-work
prompt. Hiding or minimizing the window keeps the project and playback active;
on macOS, clicking the Dock icon brings the window back. **Quit OpenCompose**
uses the same unsaved-work prompt.

## Inspecting a clip

Right-click a block to select it and read its properties, or choose **Open clip
editor** to edit it while keeping the playhead in place. Clicking a clip on the
timeline adds it to **Opened clips**; double-clicking opens it in the editor.
The **Opened clips** column lists clips in opening order—a shared clip has one
entry and remembers its most recent placement. Use the arrow keys, **Home**, and
**End** to switch entries, or click **×** to close one without affecting the
project or undo history. Search reusable clips in **Resources** (most recently
used first): opening a named clip there edits its shared definition, while
opening a timeline block works from that specific placement.

Right-click an item in **Opened clips** or focus it and press **Shift+F10** to
show it in the editor or close it.

### Edit notes in a clip

Select an instrument in the clip editor to open its piano roll. The editor
header holds the drawing and selection tools and the grid control. On narrow
layouts, use **…** for zoom and additional roll controls.

The ruler above the notes shows bar numbers on the project clock and stays in
place while you scroll. Click or drag the ruler, or drag its playhead, to move
the playhead (it commits on release so scrubbing stays silent). When editing a
placement, drag the **Clip end** handle to trim where the placement ends.

The keyboard beside the grid follows the rows. Press a key to hear its pitch
on an OpenSynth or drum kit instrument. Shift-click a key to select every note
on it.

- **Draw** (**D**): click to add a note on the grid cell under the pointer. It
  uses the length of the last note you drew, resized or pressed. Drag sideways
  before you release to set a new length, or up and down to change the key.
- **Select** (**S**): drag empty space to box-select. Shift adds to the
  selection.
- With either tool, drag a note to move it, drag its right edge to change its
  length or its left edge to trim its start. Right-click or right-drag over
  notes to erase them. Shift-click a note to add or remove it.
- Open **Velocity** in the roll actions to edit note velocities directly on the
  velocity lane (including **Ramp**, **+15% / −15%**, and **Compress**), or use
  **Quantize**, **Humanize**, and **Legato** (also available from the Command
  Palette).
- In the clip arrangement, toggle **Tempo** in the footer to edit the project's
  tempo and time-signature maps, right-click the ruler to add or manage
  markers, and right-click a placement to **Split** at the playhead or
  **Duplicate** (**Mod+D**).

Erasing a note can leave a rest in the clip source to keep later notes in
place or preserve the clip’s inferred length. If the timing depends on the
placement, the editor keeps the rest. Existing rests stay intact.

Keys act on the whole selection: **↑**/**↓** transpose, **Shift+↑**/**↓**
change velocity and **Shift+←**/**→** move by one grid step. **Delete** removes
the selection, **Mod+A** selects all notes and **Esc** clears the selection.
**Mod+C** copies, **Mod+V** pastes at the playhead when it is inside the clip
(otherwise at the clip start) and **Mod+D** places a copy right after the
selection. With nothing selected, these keys change nothing.

Each gesture or key is one edit and one undo step on the selected instrument.
You can keep working while an edit is being saved: the next change shows at
once and is saved after it. If an edit is refused, the changes queued behind
it are discarded. **Note details** shows the exact position, length and
velocity of the selected note.

### Add an instrument to a clip

Focus a selected note placement and press **Tab**, or right-click it and choose
**Add instrument**. The **+** in the clip editor's instrument list opens the
same picker. Type to filter, use the arrow keys to move through matches, and
press **Enter** to add the selected sound. **Page Up** and **Page Down** jump
between sections, and **Escape** returns to the opener. After closing the picker
with Escape, press **Tab** again to leave the block.

- **Create from…** adds an Instrument Preset and assigns it atomically.
  Choose OpenSynth, a seven-pad synthesized drum kit, a program in the current
  SoundFont or an installed instrument plugin's initial sound. The plugin list
  comes from the published scan; built-in and project presets remain available
  offline.
- **This project / Reuse…** lists every preset and kit in the project,
  including unused definitions. Right-click a project preset to rename,
  duplicate, or safely delete it when unused.
- **Another project…** browses workspace projects or any `.ocp` file and copies
  the chosen preset together with its required media, SFZ, and state files into
  this project so it reopens cleanly offline without linking back to the source
  project. If the scan inventory changes while the picker is open, it refreshes
  without clearing your search.

For repeated placements, check the scope before adding. **This occurrence**
isolates the placement. Select **Add to all** to edit every use of the clip.
Undo reverses the addition and any isolation together. Only successful choices
move to the top of their section.

Under **Instruments**, a distinct preset name appears below the instrument
name. Hover over the instrument for its sound source, output levels, effects
and routes. Right-click the instrument or focus it and press **Shift+F10** to
choose **Change preset** or **Show audio outputs**.

### Edit clip output effects

In the clip editor, choose an instrument and its **Audio output**. Under
**Effect stages**, open **+ FX** or the chain summary. The chain belongs to the
instrument preset on that output. The output's **Level** knob adjusts its
mix level separately. Its **0 dB** position is at the center of the dial.
Click the **Audio output** header to collapse or expand the panel. The panel
keeps its selected output. In the compact view, long route names can wrap
at their number so you can tell similar buses apart. Hover over a destination
to read the full route, level and tap.

Right-click **+ FX** or the effect chain summary, or focus it and press
**Shift+F10**, to add a built-in effect. Use the same menu shortcut on an effect
row or its controls to toggle bypass or reset an editable Gain factor.

- Choose **Add Gain** or **Add Compression** to append a device. Gain
  starts at 1 (unity) and Compression starts bypassed.
- Use **Bypass** or **Bypassed** to turn a built-in device off or on while
  keeping its place in the chain. Drag the **Gain factor** knob to adjust
  the Gain device. Double-click the knob or press **F2** to enter an exact
  factor, then press **Enter** to apply it or **Escape** to cancel.

The effect scope defaults to **All preset uses**, including instruments
in other clips that reuse the preset. Opening a clip from **Resources**
also edits all uses. From a timeline placement, choose **This occurrence**
inside the effects panel to limit the change to its selected instrument.
The editor makes the clip and preset independent when needed. One undo
reverses the effect change and any copies together. The editor refuses a
copy when it cannot preserve existing automation.

Finish or cancel open note and source edits before changing effects. If the
selected output or any effect group in the preset uses a named port, add
effects in the project source. Edit the `.ocp` source directly to add plugin
inserts, reorder or remove inserts, or adjust additional built-in parameters.

### Route a clip instrument to a bus

Select an instrument and its **Audio output** in the clip editor. Check the
edit scope before changing a shared clip. **This occurrence** makes an
independent copy when other placements share the clip. Finish or cancel a
note edit before changing a route. While a route is being saved, you can
select other notes and inspect instruments.

- Click a destination to replace it and keep the send settings. Use **+**
  beside **Routes** or press **Shift+B** in the editor to add another path.
  Parallel sends can raise the level. Removing the last send with **×**
  disconnects the output.
- Right-click an output name, the output level or a send row. You can also focus
  the name or one of the row's controls and press **Shift+F10**. Use the menu to
  reset that level to **0 dB**. The output menu also adds sends. The send menu
  can replace an eligible destination or remove the send.
- Type a bus name and use the arrow keys and **Enter** to connect. **Escape**
  closes the picker. If the project uses control links, edit connections to
  existing buses in the project source so the full graph can be checked.
- Choose **+ Bus** to create a project bus that feeds Master. If the output
  uses its default Master connection, creation replaces that path by default.
  Confirm the connection mode before choosing **Create and connect**. One
  undo reverses creation, connection and any clip isolation together.

## First launch and appearance

Until you choose otherwise, OpenCompose follows the system light or dark
appearance and picks its interface language from the system's preferred browser
languages. A language the app does not support falls back to English. The setup
screen shows these choices, with **Follow system**, **Light** and **Dark** and
an explicit language control. **Follow system** keeps following later system
changes; an explicit theme or language stays as you set it. The same settings
are in Preferences, and **Help & About → Getting started** reopens setup without
replacing the project.

Open **Preferences → Display** to try a different palette. The source editor
and the AI panel use the same colours for OCP code. **Default → Dark** uses
muted highlights for long editing sessions. Choose **Classic → Signal** for
stronger contrast and visible control outlines. Changing the palette leaves
track colours saved in the project intact.

Choose **Play test sound** to hear a quiet built-in phrase, **Stop test sound**
to end it, or **Audio settings** to choose the output. You need no API key and
no plugins. In the workspace chooser, **Create starter sketch** asks for a new
file name and writes a complete built-in example; it refuses to overwrite an
existing file.

## Help and support

Expand the offline manual and choose a chapter to read it in place.

The **Help & About** page holds the bundled English manual, the build, source
and platform identity, a link to the public repository, the license and
SoundFont notices (available offline) and diagnostics export. The diagnostics
file is saved locally and contains the project source, paths, logs, plugin
information and system details, so read through it before you share it.
