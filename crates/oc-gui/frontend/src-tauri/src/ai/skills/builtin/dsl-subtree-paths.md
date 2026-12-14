---
id: dsl-subtree-paths
title: DSL subtree paths
when: Before extracting or replacing any subtree, or when a path fails with an unknown segment or an unsupported replace path.
category: editing
version: 4
tools: [project_get, project_extract, project_validate, edit_subtree, project_diff, clip_operation, audition_range]
---
Start with `project_get` and `{"view":"summary"}`. Keep the revision and content epoch.
In a clip workspace request `{"view":"targets","expected_revision":7,"expected_content_epoch":12}`, replacing both numbers with the summary values.
Pass each `next_offset` as `offset` until it is null. Refresh the summary on a stale page.
Filter `placements` by track ID, `instruments` and `points` by clip ID, or `events` by instrument ID using `owner_id`.
Read `automation` for point owners. Inspect `outputs` and `routes` by instrument, sample clip or bus ID.
Join extra ports to routes by `output_id`. Extract `clip:<clip_id>` for exact sibling output declarations. Labels may be shortened.
For an oversized row, extract the exact owner. An empty request returns the full snapshot and can be very large.
In a score project, use exact names or zero-based track indices, for example
`track:bass`, `track:0.mix`, `bus:room` or `project.properties`. Validate the score text at that path.
Only a full clip snapshot has `authored.project`. Use its IDs for the clip paths and operations below.
Use the returned IDs even when several items share a display name.

For `Unknown path segment:`, `Unsupported replace path` or `Invalid track child for replace`, check the workspace. Score paths use a different grammar. Refresh IDs and extract before retrying.

## Pick the clip project owner
- `project` is the complete authored document. Use it to add related definitions and placements together.
- `track:<id>` is a timeline row. `placement:<id>` selects one use on that row.
- `clip:<id>` owns shared music, sample processing or automation.
- `instrument:<id>` owns one part inside a clip, including its events and main mix.
- `preset:<id>` owns the shared sound and insert chains. `bus:<id>` owns a return.
- `effect:<id>` selects an insert. Check the chain owner before changing a shared effect.

## Change one use
Pass `expected_revision`, `expected_content_epoch` and `placement_id` from the latest inspection to `clip_operation`. The epoch advances for provisional edits too.
For a later entrance, choose `action: "move"` with destination `track_id` and `start`.
Moving the row assignment preserves the routing.
To silence only one placement, call `clip_operation` with `action: "mute"`, its
`placement_id` and the current revision guard. Use `"unmute"` to clear the flag.
Keep the shared definition and its other uses intact. A muted track still blocks output.
For different notes on the second use, choose `action: "make_unique"` and a fresh `name`.
Read the IDs again and edit the copied definition. Check the first use as a control.
A copied clip can still reference the same preset. A repeated placement plays the same music each pass.
To change just one pass, separate it into its own placement first.

## Validate and apply
1. Read `project_extract` with the chosen `path`. Preserve unrelated text in a replacement of the same shape.
2. For a large change inspect `project_diff` with `old_dsl` and `new_dsl` before applying.
3. Give `project_validate` the `path` and replacement `dsl`. Correct any reported source location and retry.
4. In the panel send `edit_subtree` the same `path` and the validated text as `new_dsl`. Wait for the result.
5. Respect a decline. On a stale revision, refresh the IDs and source before reconsidering the change.
6. Read back the result. Check the summary’s `playback_gap` separately from validity.
7. For playable changes compare the same `audition_range` before and after the edit.
