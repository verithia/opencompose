# First run

You can write and play a piano phrase with the sounds that come with
OpenCompose. You can try the whole example offline, without an AI provider.

After the splash screen, confirm your interface language. OpenCompose follows
your system language and theme until you change them. Launching OpenCompose
with a project file skips setup and opens that project directly, while opening
the guide manually leaves your current project and settings untouched.

Use **Jump to a page** to pick a topic, or step through the guide with
**Continue** and **Back**. Choosing **Skip setup** or **Finish** stops the guide
from opening automatically on startup. You can return to your place anytime from
**Preferences → Help & About → Getting started**. OpenCompose remembers which
page you were on so you can pick up where you left off.

## Optional command-line tools

For terminal use, download `OpenCompose-CLI-<version>-<platform>.zip` for
your desktop app's version and platform from the same release. The
[terminal session guide](terminal-sessions.md#get-a-matching-cli) explains
how to use the extracted CLI with your installed desktop app.

## Play the same clip twice

Click **Copy example** on **Put a clip on a track** or copy the text below.
Close setup, click **New project** on the start screen, and pick a save path.
Open the **DSL** sidebar, replace the blank project text, and click **Apply**.

```ocp
@project "Two phrases"
  tempo: 96
@preset piano | source: soundfont, program: 0
@clip line
  - keys | preset: piano
    @0 D4 q
    @1 F4 q
    @2 A4 h
@track Piano
  clip: line [1:1 - 2:1], name: first
  clip: line [2:1 - 3:1], name: reply
```

Here, the `piano` preset loads program 0 from the bundled SoundFont, the `keys`
instrument plays three notes inside the `line` clip, and the `Piano` track
places that clip twice. Both the text and the timeline represent the same
project.

1. Change `F4` to `G4` in the clip and click **Apply**. Both placements update
   together.
2. In **Placement**, select **Piano / reply**. Enter `3:1` in **New position**
   and click **Move**. The first placement stays at bar 1, leaving bar 2 silent.
3. Play from the start and save the file. Use **Open project file…** to reopen
   it later. Apply or revert any pending DSL edits before moving a placement.

OpenCompose opens every `.ocp` file directly in the timeline, including files
launched from your operating system or command line. Use the bottom panel to
open **Clip Editor** (piano roll, velocity lane, note transforms, sample clip
routing, and automation), **Presets**, **Drum Pads**, **Mixer** (bus routing
and 34 built-in devices), and **History**, or edit the source directly in
**DSL**. The guide reflects your current shortcuts.

## Keep the piano dry and share the room

Try the two [mixer routing examples](mixer-routing.md) in separate blank
projects. The first sends the piano directly to master and feeds the room bus
at 25%. Add the same bus to another instrument's routes to share one reverb.
Omit `routes` for direct output, or set `routes: []` to disconnect it.

In the second example, the kick goes to master and separately to the bass
compressor's sidechain. Listen for the bass to dip on each kick. The sidechain
controls the compressor without mixing the kick into the bass.

## Find local sounds

At startup, OpenCompose loads your saved plugin list along with its built-in
sounds. Click **Scan this computer** to check for plugin changes and search
sound folders (this may prompt for access to Documents, external drives, or
network locations). Skip the scan to keep using the current list. If the totals
are still updating, click **Update counts** to refresh them.

If the scan reports a timeout or denied access in a sound folder, the guide
lists that folder above the counts. A zero count can mean files were
unreachable, and plugin folders may have inaccessible subfolders without a
separate warning. Restore access and click **Scan again**. On macOS, answer any
folder access prompt; to restore access you previously denied, see
[Preferences → Folders](preferences.md#folders).

Expand a list and scroll within it to inspect plugins, instruments, or folders.
Unreadable plugins display a warning. Instruments include SoundFonts, SFZ, and
sampler files; audio samples are shown as a total count only. If a resource is
missing, reconnect its drive or use **Add plugin folder…** or **Add sound
folder…**. Adding a folder refreshes an existing scan. **Scan again** checks
every plugin, including plugins quarantined after failing or timing out in an
earlier scan.

## Choose optional downloads

**Recommended** offers free plugins and starter sounds before a scan or when
you have fewer than 10 readable plugins, 3 instruments, or 100 samples. Click
**Load catalog** to check local files and fetch the signed index if needed. If
loading the catalog fails, click **Try again** to refresh without affecting
anything you have already installed.

You may need to wait up to five minutes before manually refreshing the index,
even after a failed download. **Find a proxy** tests connection routes and
retries automatically unless a wait countdown is active. Once the countdown
ends, click **Try again** to start the download, or **Install later** to
continue offline.

Review the size, license, and publisher before clicking **Install**. Some
plugins launch a vendor installer, while sound packs show download,
verification, and extraction progress. Local installations automatically
refresh existing scan results. Active downloads continue if you click **Skip
setup**; use **Cancel** on the card or editor notice to stop one.

## Ask for one change

**Open AI settings** leads to the provider and model controls in Preferences.
If you want to try the assistant, reopen the piano project, select **Ask**
for project edits in the AI panel and send this request.

> In the clip line, change only the last note from A4 to B4. Keep its length
> and both placements.

Inspect the proposed edit. Choose **Approve** only if the last note is the
only change. Once the turn ends, play both phrases. Use **Undo** to hear the
original ending again.

## Work from a terminal

You can also inspect and edit projects from a terminal or external agent without
configuring a model provider. Start a windowless session with `ocp session start`,
or launch the desktop app with `OPENCOMPOSE_SESSION_ATTACH=1` and attach to a
live conversation in the AI panel. Both modes follow your saved permissions and
tool settings, and the desktop app remains in control of saving. See
[Run session tools from a terminal](terminal-sessions.md) for the full workflow.
