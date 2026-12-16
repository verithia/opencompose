# First run

You can write and play a piano phrase with the sounds that come with
OpenCompose. You can try the whole example offline, without an AI provider.

Confirm the language after the splash. OpenCompose follows the system language
and theme until you choose your own. A project supplied at launch takes
priority over setup. Opening the guide leaves your project and settings in
place.

Use **Jump to a page** to choose a lesson, or move through the guide with
**Continue** and **Back**. **Skip setup** and **Finish** stop the guide from
opening automatically. Return to your last page from
**Preferences → Help & About → Getting started**. The guide saves your place
on this device, separately from the first-run marker.

## Optional command-line tools

For terminal use, download `OpenCompose-CLI-<version>-<platform>.zip` for
your desktop app's version and platform from the same release. The
[terminal session guide](terminal-sessions.md#get-a-matching-cli) explains
how to use the extracted CLI with your installed desktop app.

## Play the same clip twice

Choose **Copy example** on **Put a clip on a track** or copy the text below.
Leave setup, choose **New project** on the start screen and choose a new file. Open **DSL**, replace the
blank project's text and choose **Apply**.

```ocp
@project "Two phrases"
  tempo: 96
@preset piano | source: soundfont, program: 0
@clip line
  - keys | preset: piano
    D4 q
    F4 q
    A4 h
@track Piano
  clip: line [1:1 - 2:1], name: first
  clip: line [2:1 - 3:1], name: reply
```

The preset `piano` uses program 0 of the bundled SoundFont. The instrument
`keys` uses that preset for three notes in the clip `line`. The track
`Piano` places the clip twice. The text and timeline describe one document.

1. Change `F4` to `G4` in the clip and choose **Apply**. Both plays change.
2. In **Placement**, select **Piano / reply**. Enter `3:1` in **New position**
   and choose **Move**. The first placement stays at bar 1. Bar 2 is silent.
3. Play from the start and save the file. Use **Open project file** to
   reopen it. A pending text edit must be applied or reverted before a move.

The desktop opens `.ocp` files as clip projects by default, including
files opened from the operating system or passed at launch. To work with
a score, choose **New score project** or **Open score project**.
In a score you can open **Clips**, **Piano Roll**, **Presets** and **Mixer** in
the bottom panel. The guide shows your current shortcuts. In a clip project,
use **DSL** and its placement controls for these edits.

## Keep the piano dry and share the room

Try the two [mixer routing examples](mixer-routing.md) in separate blank clip
projects. The first sends the piano directly to master and feeds the room bus
at 25%. Add the same bus to another instrument's routes to share one reverb.
Omit `routes` for direct output. An empty `routes: []` disconnects it.

In the second example, the kick goes to master and separately to the bass
compressor's sidechain. Listen for the bass to dip on each kick. The sidechain
controls the compressor without mixing the kick into the bass.

## Find local sounds

Startup uses the last saved plugin list and this build’s built-in sounds.
**Scan this computer** checks for plugin changes and searches sound folders.
This can request access to Documents, external drives or network locations.
Skip the scan to keep using the current list. If the inventory was still
updating when the counts were taken, choose **Update counts**.

If the scan reports a timeout or denied access in a sound folder, the
guide shows that folder above the counts. A zero can mean your files were
unreachable. Plugin folders can have inaccessible subfolders without a
warning. Restore access and choose **Scan again**. On macOS, answer any
folder access prompt. For access you denied, see
[Preferences → Folders](preferences.md#folders).

Expand a list and scroll within it to see plugins, instruments or folders.
Unreadable plugins carry a warning. Instruments include SoundFonts, SFZ and
sampler files. Samples have a count only. If a resource is missing, reconnect
its drive or use **Add plugin folder…** or **Add sound folder…**. Adding a
folder refreshes an existing scan. **Scan again** checks every plugin, including those
quarantined by an earlier scan.

## Choose optional downloads

**Recommended** offers free plugins and starter sounds before a scan or
when you have fewer than 10 readable plugins, 3 instruments or 100 samples.
Choose **Load catalog** to check local files and fetch the signed index if
needed. If a local list fails, **Try again** reloads the failed list without
reinstalling anything. A successful install stays marked **Installed** even
when the next list cannot be read.

You may have to wait up to five minutes to refresh the index, even after
a failed download. **Find a proxy** tests connection routes. Applying a
working route retries the download unless the guide shows a wait time.
When the countdown ends, choose **Try again** to start the download.
Choose **Install later** to continue offline.

Inspect the size, licence and publisher before choosing **Install**. Some
plugins open a vendor installer. Sound packs show download, verification and
extraction progress. A successful local installation refreshes any existing scan results.
**Skip setup** leaves a download running. Use **Cancel** on its card or in the
editor notice and check the outcome.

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

A terminal client can run project tools without a model. Follow
[Run session tools from a terminal](terminal-sessions.md) to prepare matching
builds and an isolated profile. `ocp session start` opens a saved clip project
by default. Add `--score` for a score. Omit `--allow-edits` for read-only
access. With edit access, the windowless host saves permitted edits to that
project.

To use the open document instead, launch the desktop with
`OPENCOMPOSE_SESSION_ATTACH=1` and open a saved project in its workspace.
In the AI panel, select its conversation or choose **+ (New conversation)**
to create one without a provider. Run `ocp session discover` in the same
profile. Verify desktop mode and the exact host, workspace, project and
conversation. Supply those four values
to `attach` and `detach`. The desktop retains control of saving. Both modes
use the saved permissions and tool selection. A call that needs human
approval is refused in the terminal.
