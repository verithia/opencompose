---
id: share-portable-synth-presets
title: Share and reuse portable synth presets
when: Deliver an OpenSynth sound with its samples and inserts, or reuse a received .ocppatch bundle in another project.
category: sound-design
version: 3
tools: [project_get, project_extract, render_range, audio_compare, audition_range]
---
Find the named preset with project_get and inspect its insert chain and output
ownership with project_extract. A portable bundle captures OpenSynth, its samples
and internal inserts. Remove external insert sidechains before sharing or render
audio for delivery. Keep the source project and its media.

Use the desktop OpenSynth patch menu for bundle export and import. Save the source
project, finish any active edit, then select **Share preset**. OpenCompose writes
a new bundle inside the project's `handoff/` folder.

Stage a received bundle in the saved recipient project's `handoff/` folder.
Select the destination OpenSynth preset and choose **Load** in the patch menu.
The destination name and track references stay while the voice and its inserts
are replaced. The library keeps a separate reusable copy.

For a portability check, use a disposable recipient and the same short MIDI phrase,
velocity, sample rate and mixer routing as the sender. Render matched passages before
and after with render_range. In a terminal session, set `retain_audio: true` and
use both returned `source_render` paths with audio_compare. Use audition_range to
hear the edited section.
Account for track, bus and master effects outside the exported preset. Those are not
in the bundle. Confirm the recipient still renders after the original project samples
and exchange file are unavailable. Do not remove the operator's working source files.
Report a bundle as delivered only after the archive exists and a receiving project
has loaded it successfully. A valid archive alone does not prove the intended sound.
