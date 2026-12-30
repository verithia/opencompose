//! Stage one placement or repeat edit against the installed source snapshot.
use super::splice::Changes;
use super::*;
use crate::state::clip_document::splice::{header_updates, partition, render_splices};
use oc_dsl::{
    authored::{
        IsolationReadback, OwnedEditSession, Placement,
        ops::{IsolatedPlacement, PlacementIsolation},
    },
    position::Position,
    source_map::SourceLimits,
};
use std::{num::NonZeroU64, ops::Range};

#[cfg(test)]
mod tests;

#[derive(Clone, Copy)]
pub(in crate::commands) struct Request {
    pub id: PlacementId,
    pub pass: Option<NonZeroU64>,
    pub make_unique: bool,
}

pub(in crate::commands) struct Staged {
    pub candidate: Candidate,
    pub placement: PlacementId,
    pub clip: ClipId,
    pub created_placements: Vec<PlacementId>,
}

pub(in crate::commands) fn stage(
    project: Project,
    session: &ClipSession,
    source: &str,
    request: Request,
    apply: impl FnOnce(&mut Project, ClipId, &mut Ids) -> Result<(), Issue>,
) -> Result<Option<Staged>, Issue> {
    let selected = select(project, session, request, None)?;
    if !selected.split && !selected.shared {
        let clip = selected.prepared.selected;
        return stage_prepared(selected.prepared, Some(session), source, apply).map(|candidate| {
            candidate.map(|candidate| Staged {
                candidate,
                placement: request.id,
                clip,
                created_placements: Vec::new(),
            })
        });
    }
    let Some(edit) = isolate(selected, session, source, request, None, apply)? else {
        return Ok(None);
    };
    let PreparedIsolation {
        project,
        row,
        slot,
        isolated,
        patches,
    } = edit;
    let copy = patches.added.ok_or_else(target)?;
    let (text, append_at) = append_copy(
        source,
        session.readback(source).ok_or_else(target)?.newline(),
        patches.edits,
        &copy.source,
    )?;
    let mut candidate = Candidate::from_isolated_splice(
        project,
        session,
        text,
        IsolationReadback {
            row,
            slot,
            added_placements: isolated.created_placements.len(),
            added_clips: 1,
            append_at,
        },
        &isolated,
    )?;
    candidate.warnings.extend(patches.warnings);
    Ok(Some(Staged {
        candidate,
        placement: isolated.placement,
        clip: isolated.clip,
        created_placements: isolated.created_placements,
    }))
}

pub(in crate::commands) fn batch_patches(
    project: Project,
    session: &ClipSession,
    source: &str,
    clip: ClipId,
    request: Request,
    fit_end: Option<Position>,
    apply: impl FnOnce(&mut Project, ClipId, &mut Ids) -> Result<(), Issue>,
) -> Result<BatchPatches, Issue> {
    let selected = select(project, session, request, Some(clip))?;
    // Resizing a single placement without changing its sample is local,
    // even if other placements use the same definition. For a split or
    // fork the placement serializer below owns the entire replacement.
    let mut resize = Vec::new();
    if !selected.split
        && let Some(end) = &fit_end
    {
        let SelectedPlacement {
            prepared,
            row,
            slot,
            ..
        } = &selected;
        let project = &prepared.project;
        let original = &project.tracks[*row].placements[*slot];
        let mut resized = original.clone();
        resize_pass(&mut resized, end);
        let reader = session.readback(source).ok_or_else(target)?;
        let header = reader.placement_header(*row, *slot).ok_or_else(target)?;
        resize = header_updates(project, &header, original, &resized)?;
    }
    let mut patches = if !selected.split && !selected.shared {
        batch_content_patches(selected.prepared, session, source, apply)?
    } else {
        if let Some(edit) = isolate(selected, session, source, request, fit_end, apply)? {
            return Ok(edit.patches);
        }
        BatchPatches::default()
    };
    patches.edits.extend(resize);
    Ok(patches)
}

fn resize_pass(placement: &mut Placement, end: &Position) {
    placement.pass.end = end.clone();
    placement.loop_length = None;
}

struct SelectedPlacement {
    prepared: Prepared,
    row: usize,
    slot: usize,
    definition: DefinitionSlot,
    pass: Option<u32>,
    split: bool,
    shared: bool,
}

fn select(
    project: Project,
    session: &ClipSession,
    request: Request,
    clip: Option<ClipId>,
) -> Result<SelectedPlacement, Issue> {
    let prepared = prepare(
        project,
        Some(session),
        Target::Placement {
            id: request.id,
            clip,
            isolate: false,
        },
    )?;
    let Source::Placement { row, slot } = prepared.source else {
        return Err(target());
    };
    let definition = prepared.ids.selected_definition_slot()?;
    let original = &prepared.project.tracks[row].placements[slot];
    let pass = request
        .pass
        .map(|pass| u32::try_from(pass.get()).map_err(|_| bad_pass()))
        .transpose()?;
    let split = match pass {
        Some(pass) => {
            let clock = prepared.project.prepared_clock().ok_or_else(bad_pass)?;
            let span = clock.placement_span(original).map_err(|_| bad_pass())?;
            let selected = clock
                .pass_window(original, span, pass)
                .map_err(|_| bad_pass())?;
            span.start < selected.start || selected.end < span.end
        }
        None => false,
    };
    let shared = shares_definition(
        &prepared.project,
        Some(session),
        definition,
        row,
        request.id,
    );
    Ok(SelectedPlacement {
        prepared,
        row,
        slot,
        definition,
        pass,
        split,
        shared,
    })
}

struct PreparedIsolation {
    project: Project,
    row: usize,
    slot: usize,
    isolated: IsolatedPlacement,
    patches: BatchPatches,
}

fn isolate(
    selected: SelectedPlacement,
    session: &ClipSession,
    source: &str,
    request: Request,
    fit_end: Option<Position>,
    apply: impl FnOnce(&mut Project, ClipId, &mut Ids) -> Result<(), Issue>,
) -> Result<Option<PreparedIsolation>, Issue> {
    let SelectedPlacement {
        mut prepared,
        row,
        slot,
        definition,
        pass,
        split,
        ..
    } = selected;
    let before = definition
        .get(&prepared.project)
        .ok_or_else(target)?
        .clone();
    apply(&mut prepared.project, prepared.selected, &mut prepared.ids)?;
    let edited = definition.get(&prepared.project).ok_or_else(target)?;
    if !(split && fit_end.is_some())
        && before.same_header(edited)
        && same_content(&before.content, &edited.content)
    {
        return Ok(None);
    }
    if !request.make_unique {
        let mut issue = Issue::refusal(
            "clip.isolation_required",
            if split {
                "This edit would affect other repeats of the placement."
            } else {
                "This edit would affect other placements that use this clip."
            },
        );
        issue.hint = "Retry with make_unique: true to isolate the selected use.".into();
        return Err(issue);
    }
    let changes = Changes::between(&before.content, &edited.content)?;
    let DefinitionSlot::TopLevel { index, .. } = definition else {
        return Err(target());
    };
    let edited = std::mem::replace(&mut prepared.project.clips[index], before).into_inner();
    let proof = &**session;
    let isolated = prepared
        .project
        .isolate_placement_edit(
            PlacementIsolation {
                row,
                slot,
                id: request.id,
                definition,
                pass,
                make_unique: request.make_unique,
                identity_floor: prepared.ids.last,
            },
            edited,
            proof,
        )
        .map_err(operation)?;
    let reader = session.readback(source).ok_or_else(target)?;
    let canonical = serialize_clip(&prepared.project, prepared.project.clips.len() - 1)?;
    let copy = changes.isolated_copy(reader, &parse_document(&canonical)?, definition.into())?;
    // Batch edits are rechecked against the finished source. Only the
    // selected piece changes length, never its left or right siblings.
    if let Some(end) = fit_end {
        let selected = prepared.project.tracks[row]
            .make_mut()
            .placements
            .get_mut(slot..=slot + isolated.created_placements.len())
            .and_then(|parts| parts.iter_mut().find(|part| part.id == isolated.placement))
            .ok_or_else(target)?;
        resize_pass(selected, &end);
    }
    let edits = placement_patches(reader, &prepared.project, row, slot, &isolated)?;
    let name = prepared
        .project
        .clips
        .last()
        .ok_or_else(target)?
        .name
        .clone();
    let mut warnings = Vec::new();
    if split {
        warnings.push(Issue::refusal(
            "clip.split_playback",
            "Splitting a loop can change instrument state and release tails at the new boundaries.",
        ));
    }
    Ok(Some(PreparedIsolation {
        project: prepared.project,
        row,
        slot,
        isolated,
        patches: BatchPatches {
            edits,
            added: Some(MaterializedClip { name, source: copy }),
            warnings,
        },
    }))
}

fn bad_pass() -> Issue {
    Issue::refusal("clip.pass", "Choose an existing one-based placement pass.")
}

fn placement_patches(
    reader: &OwnedEditSession,
    project: &Project,
    row: usize,
    slot: usize,
    isolated: &IsolatedPlacement,
) -> Result<Vec<(Range<usize>, String)>, Issue> {
    let before = &reader.project().tracks[row].placements[slot];
    let original = reader.placement_header(row, slot).ok_or_else(target)?;
    let parts = project.tracks[row]
        .placements
        .get(slot..slot + 1 + isolated.created_placements.len())
        .ok_or_else(target)?;
    partition(
        reader.text(),
        reader.newline(),
        project,
        &original,
        before,
        parts,
    )
}

fn append_copy(
    source: &str,
    newline: &str,
    changes: Vec<(Range<usize>, String)>,
    copy: &str,
) -> Result<(String, usize), Issue> {
    let mut output = render_splices(source, changes)?;
    let append_at = output.len();
    let copy = copy
        .strip_suffix("\r\n")
        .or_else(|| copy.strip_suffix('\n'))
        .unwrap_or(copy);
    let separator = if output.ends_with('\n') { "" } else { newline };
    let ending = if source.ends_with('\n') { newline } else { "" };
    let added = separator.len() + copy.len() + ending.len();
    if output.len().saturating_add(added) > SourceLimits::default().max_source_bytes() {
        return Err(Issue::refusal("authored.limit", "Source limit exceeded."));
    }
    output.push_str(separator);
    output.push_str(copy);
    output.push_str(ending);
    Ok((output, append_at))
}
