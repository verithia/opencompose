---
id: fix-a-render-error
title: Fix a render error
when: A render or audition fails; read the message before changing anything.
category: render
version: 2
tools: [render_range, render_compat_report, project_get, project_extract, project_validate, edit_subtree, read_skill]
---
Inspect the error code, original location and suggested skill. Preserve the failing source for comparison.
Use `project_get` to inspect `authored.playback_gap`. A valid edit can still leave playback unavailable.
For a syntax failure correct the smallest affected block and run `project_validate` before submitting it.
For a playback gap preserve the valid source and report the unsupported feature. Offer a playable variation.

## `output directory `

    output directory '/tmp/renders' does not exist

`render_range` writes a file and never creates directories. Use an existing
parent such as `/tmp` or the project's `renders/`, and keep the path absolute.

## `cannot be used as an effect`

An instrument plugin belongs on a preset referenced by a clip instrument.
Keep audio processors on preset, bus or master insert chains. Inspect the input ports
before using an unfamiliar device. Check where the processed signal goes next.

## `needs a SoundFont`

Read `playable-instruments` and check the actual file and program on this system.

## `refused: ` / `unknown tool '`

The tool is not offered here: `refused: '<name>' is excluded from the built-in
AI panel`, or `unknown tool '<name>'` when the name is not a tool at all. Do not retry it;
use the listed tool or say which toolset switch would enable it. `render_offline`
is always excluded: use `render_range`.

## `stale revision` / `Project changed`

Refresh `project_get` and inspect the changed source. Recheck IDs and placement scope.
Use the fresh revision on a guarded edit only after reconciling the change.
Review earlier changes in the batch separately. Respect a declined proposal.
Verify the resulting source and render status before reporting recovery.
