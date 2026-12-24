---
id: select-samples-by-role
title: Choose samples for a musical role
when: Finding, auditioning and choosing one-shots, loops or textures that fit a part instead of collecting arbitrary samples.
category: production
version: 5
tools: [read_skill, project_get, content_libraries, sample_search, sample_pull, project_extract, project_validate, edit_subtree, render_range, audio_reference_attach, audio_compare, audition_range, audio_analyze]
---
Define the missing role before searching: short kick body, dry hat texture,
breathy vocal answer, sustained string layer, or a top loop without a kick.
Record target tempo, register, density, tail length and available space.
Inspect project_extract and content_libraries for authorized local candidates before another download.
Use sample_search with the project provider to find verified audio already in
the project. If an item has already_present, reuse media_path without pulling it again.
sample_search lists the user's own matching files first (provider local);
prefer one and use sample_pull with its local: id to copy it into the project.
Use providers=[local] to search only those folders. If no online markets are
available, check the returned reasons and work from authorized local files.

## Search for properties, then listen
Use sample_search with a specific query, appropriate kind and small limit.
Check provider availability. Preserve returned provider and id for sample_pull;
do not fabricate a URL or assume a page-only provider offers an API download.
Try a small shortlist with contrasting source properties. The label and key
are hypotheses: a drum loop may contain a pitched bass or hidden reverb.
Hear attack, body, tail, background noise and variation at the intended rate.

Pull only a plausible candidate into a saved project. Inspect the returned
quality and licence. Keep its attribution sidecar. A preview is useful for
selection but does not become a full-quality original by upsampling it.
For licence_notice, obtain the user's acceptance before accept_licence=true;
otherwise choose material with suitable terms or use an authorized local file.
Use the returned media_path as the sample path. For example, replace the illustrative path below.
```ocp
@project
@track "Test"
  @clip hit [1:1 - 2:1] | sample: "media/hit.wav"
```
Validate the addition in the current project and use edit_subtree, preserving existing music.
Hear the placement with audition_range. To compare takes in a terminal session,
pass their retained source_render paths to audio_compare. Use audio_reference_attach
first to retain a workspace file that has no source_render path.

## Choose what earns its place
Keep the rest of the phrase fixed while swapping candidates at matched level.
For kicks compare attack, low-body duration and interaction with bass.
For top loops check swing and whether claps or pitched lows duplicate our part.
For melodic samples hear the actual root, chord motion and recording space.
Prefer another candidate when heavy repair would erase its useful character.
Choose one and state the role it fills, its audible compromise and its credit.

Once a candidate works, keep its source and edits. For placement, read
fit-loops-with-pitch-and-time or assemble-a-sampled-drum-kit.
