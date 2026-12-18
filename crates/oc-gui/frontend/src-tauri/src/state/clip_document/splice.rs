//! Byte replacements selected by the typed editor. Keep disjoint ranges
//! for history and IPC, but hand the reader a single splice within its owner.
use super::{Candidate, ClipSession, Issue, MAX_TEXT_EDITS, SourceLimits};
use crate::state::SourceEdit;
use oc_dsl::authored::{
    EditOwner, Line, OwnedEditSession, PlacementId, Project, SourceTree, scan_source,
};
use std::ops::Range;

#[derive(Debug)]
pub(crate) struct SourcePatch {
    pub(super) old: Range<usize>,
    pub(super) replacement: String,
    pub(super) ranges: Vec<SourceEdit>,
}

impl SourcePatch {
    pub(crate) fn new(source: &str, mut changes: Vec<(Range<usize>, String)>) -> Option<Self> {
        changes.sort_by_key(|(span, _)| span.start);
        let start = changes.first()?.0.start;
        let end = changes.last()?.0.end;
        let mut cursor = start;
        let mut replacement = String::new();
        let mut ranges = Vec::new();
        let budget = SourceLimits::default()
            .max_source_bytes()
            .checked_sub(source.len().checked_sub(end.checked_sub(start)?)?)?;
        for (span, value) in changes {
            let gap = source.get(cursor..span.start)?;
            let old = source.get(span.clone())?;
            if replacement
                .len()
                .checked_add(gap.len())?
                .checked_add(value.len())?
                > budget
            {
                return None;
            }
            replacement.push_str(gap);
            let at = start + replacement.len();
            replacement.push_str(&value);
            cursor = span.end;
            if value != old && ranges.len() <= MAX_TEXT_EDITS {
                ranges.push((span, at..at + value.len()));
            }
        }
        if ranges.len() > MAX_TEXT_EDITS {
            // Reuse the bounded large-change compactor on this owner alone.
            ranges = super::source_edits(source.get(start..end)?, &replacement)
                .into_iter()
                .map(|(a, b)| {
                    (
                        a.start + start..a.end + start,
                        b.start + start..b.end + start,
                    )
                })
                .collect();
        }
        Some(Self {
            old: start..end,
            replacement,
            ranges,
        })
    }

    pub(super) fn refresh(
        &self,
        reader: &oc_dsl::authored::OwnedEditSession,
    ) -> Option<oc_dsl::authored::OwnedEditSession> {
        if self.ranges.is_empty() {
            return Some(reader.clone());
        }
        reader.refresh_splice(self.old.clone(), &self.replacement)
    }

    /// The cold path has no matching indexed reader.
    pub(crate) fn render(&self, source: &str) -> String {
        let mut out = String::with_capacity(source.len() - self.old.len() + self.replacement.len());
        out.push_str(&source[..self.old.start]);
        out.push_str(&self.replacement);
        out.push_str(&source[self.old.end..]);
        out
    }
}

pub(crate) enum PlacementMuteError {
    Missing,
    Revision,
    Edit(Issue),
}

pub(crate) enum StagedPlacementMute<'a> {
    Changed(Box<Candidate>),
    Unchanged(Option<&'a ClipSession>),
}

/// Stage a detached project, retaining it for the caller when mute is unchanged.
pub(crate) fn stage_placement_mute<'a>(
    project: &mut Project,
    session: Option<&'a ClipSession>,
    source: &str,
    id: PlacementId,
    muted: bool,
) -> Result<StagedPlacementMute<'a>, PlacementMuteError> {
    let local = session.and_then(|session| {
        let reader = session.readback(source)?;
        session.last_id_for(project)?;
        Some((session, reader))
    });
    let admitted = local.map(|(session, _)| session);
    let (row, slot) =
        ClipSession::placement_slot(admitted, project, id).ok_or(PlacementMuteError::Missing)?;
    if project.tracks[row].placements[slot].muted == muted {
        return Ok(StagedPlacementMute::Unchanged(admitted));
    }

    let revision = project
        .revision
        .checked_add(1)
        .ok_or(PlacementMuteError::Revision)?;
    let patch = mute_patch(source, local.map(|(_, reader)| reader), row, slot, muted)
        .map_err(PlacementMuteError::Edit)?;
    project.tracks[row].make_mut().placements[slot].muted = muted;
    project.revision = revision;
    if let Some(session) = admitted
        && let Some(next) =
            Candidate::from_subtree(project, session, &patch, EditOwner::Track(row), Some(slot))
    {
        return Ok(StagedPlacementMute::Changed(Box::new(next)));
    }
    Candidate::from_splice_reusing(
        std::mem::take(project),
        admitted.map(|session| &**session),
        patch.render(source),
    )
    .map(Box::new)
    .map(StagedPlacementMute::Changed)
    .map_err(PlacementMuteError::Edit)
}

pub(crate) fn missing_source_owner() -> Issue {
    Issue::refusal(
        "clip.source",
        "Could not locate this edit in the current source.",
    )
}

pub(crate) fn track_blocks<'a>(tree: &'a SourceTree<'a>) -> impl Iterator<Item = &'a Line<'a>> {
    tree.blocks
        .iter()
        .filter(|row| row.text.split_whitespace().next() == Some("@track"))
}

pub(crate) fn track_block<'a>(tree: &'a SourceTree<'a>, index: usize) -> Option<&'a Line<'a>> {
    track_blocks(tree).nth(index)
}

fn mute_patch(
    source: &str,
    reader: Option<&OwnedEditSession>,
    row: usize,
    slot: usize,
    muted: bool,
) -> Result<SourcePatch, Issue> {
    let tree;
    let header = reader.and_then(|r| r.placement_header(row, slot));
    let line = match &header {
        Some(line) => line,
        None => {
            tree = scan_source(source)?;
            track_block(&tree, row)
                .ok_or_else(missing_source_owner)?
                .children
                .iter()
                .filter(|line| line.is_track_placement())
                .nth(slot)
                .ok_or_else(missing_source_owner)?
        }
    };
    let (span, text) = line
        .placement_mute_edit(muted)
        .ok_or_else(missing_source_owner)?;
    SourcePatch::new(source, vec![(span, text.into())]).ok_or_else(missing_source_owner)
}

#[test]
fn authored_splices_keep_token_ranges_in_both_coordinates() {
    let text = "🎵abcde";
    let patch = SourcePatch::new(text, vec![(7..9, "".into()), (4..5, "αβ".into())]).unwrap();
    assert_eq!(patch.render(text), "🎵αβbc");
    assert_eq!(patch.ranges, [(4..5, 4..8), (7..9, 10..10)]);
    assert!(SourcePatch::new(text, vec![(3..5, "".into())]).is_none());
    assert!(SourcePatch::new(text, vec![(4..6, "".into()), (5..7, "".into())]).is_none());
}
