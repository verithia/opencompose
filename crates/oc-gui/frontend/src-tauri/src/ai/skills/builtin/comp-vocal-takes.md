---
id: comp-vocal-takes
title: Comp vocal takes
when: Selecting and joining recorded vocal passes into one lead without losing phrasing, breaths, or clean seams.
category: recording
version: 3
tools: [query, edit, project_extract, project_validate, audition_range]
---
Keep the source recordings. Choose a whole take for the lead's emotional arc,
then replace only phrases where another take improves delivery, pitch, or clarity.
Compare candidates against the backing at comparable levels. Check the pickup into
each phrase and the end of the previous phrase before choosing a replacement.

## Choose a passage in a Clip project

1. Query placements with `track(Vox).range(5:1,7:1,overlap)`. Read the
   group, one-based take numbers, placement and track mutes, offsets and
   trims. A take can begin well before the phrase. An onset query misses it.
2. For an existing group, use one change in an `edit` project batch with the
   fresh base from the query. For example, use
   `{"op":"comp_take","selector":"track(Vox).range(5:1,7:1,overlap)","take_group":"verse","take":2,"crossfade_ms":15}`.
   Dry-run the batch before committing. For a hard cut omit the crossfade.
   Leave trim unchanged unless a level comparison calls for a correction.
3. Read the resulting fragments and audition the lead with the backing
   through both joins. Keep the take names and source files. Use Undo to
   restore the entire choice if the consonant, breath or timing is worse.
   A missing pass, gap or incompatible fade needs a revised selection.

## Work with recorded takes

Ask the operator to arm the audio track and set the loop or punch range.
Stop transport to save the passes. Expand Takes to audition them in context.
Take solo lasts for this session. Selecting a span on a take row edits the
document. Inspect the comp row and confirm that competing passes stay muted
outside the intended crossfades.

## Make the seams disappear

Join in a quiet gap or steady sound away from a consonant or pitch change when
possible. If the edit clicks, try a short overlap and complementary placement
fades. Use `fade_out:` on the outgoing take and `fade_in:` on the incoming one.
The explicit crossfade field blocks playback. Check both ends of each pass.
If matching clip copies sum audibly, change the seam.

Audition a continuous sentence across the join, then the adjacent musical phrase.
Listen for repeated consonants, missing inhalations, room-tone jumps and a
sudden change in projection. Level the edited phrase before tuning or compression.
Validate the proposed arrangement and keep the unused takes recoverable.
