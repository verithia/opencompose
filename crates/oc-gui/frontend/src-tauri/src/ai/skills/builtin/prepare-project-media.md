---
id: prepare-project-media
title: Prepare portable project media
when: A project uses imported audio, sample libraries or hosted patches and needs to reopen reliably elsewhere.
category: workflow
version: 11
tools: [project_get, project_extract, project_validate, edit_subtree, render_range, audition_range]
---
Inventory source clips, sample zones, SoundFonts, tables, hosted states and
required sibling files with project_extract. Confirm the saved directory using
project_get. Retain chosen media and provenance beside the project; scratch
renders and preview files are not permanent dependencies.

If a sample import reports `project_unsaved`, save the project first. If the
original project folder has moved or is inaccessible, recover its location or
have the operator restore folder access before retrying. A new folder with
the same name does not establish the original media identity. For denied
source access, have the operator select or reauthorize the source folder.

## Retain the actual sound
Use distinct render filenames and preserve originals. For a native table or
patch state, stage its real asset under media/tables/ or media/patches/.
Extract the owning preset, update wavetable.file or open_synth_state_file to
a relative path, preserve other fields and validate before edit_subtree.
Check all references to a shared preset and inspect its `state:` and `params:`.
For a variation, keep an independently named copy and its actual asset paths.
An audible fallback does not prove the intended sample or articulation loaded.

For delivery, Save As collects library-owned native states. Other external
states can require named sibling samples: stage them and use relative paths.
A reference mix describes intent; include a printed track for a dependency the
receiver lacks and say what remains editable. Preserve required credits.
Do not delete a currently unused file if retained session states still use it.

## Verify the saved project
Reopen a copy from another folder through the supported project flow. Confirm
the actual project identity and check authored.playback_gap before rendering.
When playable, hear a short part exercising each unusual dependency and a dense part
with complete routing. Check pickups, sample starts, releases and shared tails.
A file being present or a nonzero meter cannot prove the intended sound.

When a library asset's ownership is uncertain, use two disposable projects.
Save a preset variation from A and load it into B, where the same relative path
holds a different table. Reopen B and verify its same-note render uses A's table.

Use Share preset and test the .ocppatch on the receiver, including its inserts.
Deliver the project, media, tempo map and reference mix together. Record
missing resources, required plug-in licenses and what you auditioned.
