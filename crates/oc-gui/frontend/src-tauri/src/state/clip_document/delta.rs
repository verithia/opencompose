//! Reversible history for authored source and its session identities.
use crate::state::SourceEdit;
use oc_dsl::{
    authored::{ClipContent, EditOwner, IsolationReadback, OwnedEditSession, Project},
    change::ChangeSet,
    diff::compressed,
    source_map::SourceLimits,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::ops::Range;

mod proof;
pub(super) use proof::Proof;
#[cfg(test)]
pub(super) use proof::probe::take as take_proof_work;

mod source;
#[cfg(test)]
pub(super) use source::take_diff_bytes;
pub(crate) use source::{MAX_TEXT_EDITS, source_edits};

mod subtrees;
use subtrees::{LocalEdit, ProjectEdit, StagedEdit};
mod users;
pub(crate) use subtrees::{same_clip, same_placement, same_position};

pub(super) const HEADER: &[u8] = b"OC-CLIP\x02";
const LOCAL_HEADER: &[u8] = b"OC-CLIP\x04";
const INVALID: &str = "Invalid clip history delta";

type Result<T> = std::result::Result<T, String>;
type Stamp = [u8; 32];

#[cfg(test)]
thread_local! {
    static FRAGMENT_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(super) fn check_watermark(watermark: u64) -> Result<()> {
    const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;
    // The desktop represents IDs as numbers. Leave room for every identity in one edit.
    let reserve = SourceLimits::default().max_parse_nodes as u64;
    if watermark > MAX_SAFE_INTEGER - reserve {
        return Err("Invalid clip history identity watermark".into());
    }
    Ok(())
}

fn stamp(project: &Project, source: &str) -> Stamp {
    #[cfg(test)]
    proof::probe::source_bytes(source.len());
    let mut digest = Sha256::new();
    digest.update((source.len() as u64).to_le_bytes());
    digest.update(source);
    let mut id = |id: u64| digest.update(id.to_le_bytes());
    for track in &project.tracks {
        id(track.id.0);
        for placement in &track.placements {
            id(placement.id.0);
        }
    }
    for clip in project.definitions() {
        id(clip.id.0);
        match &clip.content {
            ClipContent::Instrument(clip) => {
                for part in &clip.instruments {
                    id(part.id.0);
                    for event in &part.events {
                        id(event.id.0);
                    }
                }
                for output in &clip.outputs {
                    id(output.id.0);
                }
            }
            ClipContent::Automation(clip) => {
                for point in &clip.points {
                    id(point.id.0);
                }
            }
            ClipContent::Sample(_) => {}
        }
    }
    for preset in &project.presets {
        id(preset.id.0);
        for effect in preset.effects.iter().flat_map(|group| &group.chain) {
            id(effect.id.0);
        }
    }
    for bus in &project.buses {
        id(bus.id.0);
        for effect in &bus.effects {
            id(effect.id.0);
        }
    }
    if let Some(master) = &project.master {
        for effect in &master.effects {
            id(effect.id.0);
        }
    }
    for group in &project.placement_groups {
        id(group.id.0);
    }
    // Revision and the allocation watermark can advance when the cursor moves.
    digest.finalize().into()
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct TextEdit<T> {
    start: usize,
    removed: usize,
    insert: T,
}

impl<'a> TextEdit<&'a str> {
    fn from_ranges(removed: Range<usize>, insert: Range<usize>, source: &'a str) -> Self {
        Self {
            start: removed.start,
            removed: removed.len(),
            insert: &source[insert],
        }
    }
}

impl<T: AsRef<str>> TextEdit<T> {
    fn checked_end(&self, text: &str, cursor: usize, limit: usize) -> Result<usize> {
        let end = self.start.checked_add(self.removed).ok_or(INVALID)?;
        if self.start < cursor || end > limit || text.get(self.start..end).is_none() {
            return Err(INVALID.into());
        }
        Ok(end)
    }

    fn apply(self, text: &mut String) -> Result<()> {
        let end = self.checked_end(text, 0, text.len())?;
        let length = text
            .len()
            .checked_sub(self.removed)
            .and_then(|n| n.checked_add(self.insert.as_ref().len()))
            .ok_or(INVALID)?;
        if length > SourceLimits::default().document.max_encoded_bytes {
            return Err(INVALID.into());
        }
        text.replace_range(self.start..end, self.insert.as_ref());
        Ok(())
    }
}

fn apply_text(edits: Vec<TextEdit<impl AsRef<str>>>, source: &mut String) -> Result<()> {
    if edits.len() > MAX_TEXT_EDITS {
        return Err(INVALID.into());
    }
    if edits.len() == 1 {
        return edits
            .into_iter()
            .next()
            .expect("one source edit")
            .apply(source);
    }
    let mut cursor = 0;
    let mut length = source.len();
    for edit in &edits {
        cursor = edit.checked_end(source, cursor, source.len())?;
        length = length
            .checked_sub(edit.removed)
            .and_then(|n| n.checked_add(edit.insert.as_ref().len()))
            .ok_or(INVALID)?;
    }
    if length > SourceLimits::default().document.max_encoded_bytes {
        return Err(INVALID.into());
    }
    if !edits.is_empty() {
        *source = compose_text(&edits, source, 0..source.len(), length);
    }
    Ok(())
}

/// Assemble a checked fragment directly from the borrowed source.
fn compose_text(
    edits: &[TextEdit<impl AsRef<str>>],
    source: &str,
    span: Range<usize>,
    length: usize,
) -> String {
    let mut text = String::with_capacity(length);
    let mut cursor = span.start;
    for edit in edits {
        text.push_str(&source[cursor..edit.start]);
        text.push_str(edit.insert.as_ref());
        cursor = edit.start + edit.removed;
    }
    text.push_str(&source[cursor..span.end]);
    text
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Delta<T, P = ProjectEdit> {
    from: Stamp,
    to: Stamp,
    text: Vec<TextEdit<T>>,
    project: P,
    description: ChangeSet,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    scope: Option<ScopeProof>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    isolation: Option<IsolationProof>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ScopeProof {
    from: Stamp,
    to: Stamp,
    starts: Vec<usize>,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct IsolationProof {
    row: usize,
    first_clip: usize,
    added_clips: usize,
    added_clip_bytes: [usize; 2],
    added_placements: usize,
    append: bool,
}

#[derive(Clone, Copy)]
pub(super) enum PairMode {
    Journal,
    WithProvisionalInverse,
}

pub(super) struct EncodedPair {
    pub(super) forward: Vec<u8>,
    pub(super) inverse: Vec<u8>,
    pub(super) provisional: Option<Vec<u8>>,
    pub(super) samples: crate::edit_history::SampleRefs,
}

fn empty_description() -> ChangeSet {
    ChangeSet {
        changes: Vec::new(),
        more: 0,
    }
}

fn encode_pair<'a, P: Serialize + subtrees::SampleChanges>(
    header: &[u8],
    forward: Delta<&str, P>,
    inverse: impl FnOnce() -> Result<Delta<&'a str, P>>,
    mode: PairMode,
) -> Result<EncodedPair> {
    let mut paths = crate::edit_history::SamplePaths::default();
    forward
        .project
        .visit_samples(&mut |path| paths.record(path));
    let forward = encode_version(header, &forward)?;
    let mut inverse = inverse()?;
    let mut previous = crate::edit_history::SamplePaths::default();
    inverse
        .project
        .visit_samples(&mut |path| previous.record(path));
    let named_inverse = encode_version(header, &inverse)?;
    let provisional = match mode {
        PairMode::Journal => None,
        PairMode::WithProvisionalInverse => {
            // Provisional rollback uses the same typed reverse operation
            // without the published description or selective-rewind proof.
            inverse.description = empty_description();
            inverse.scope = None;
            Some(encode_version(header, &inverse)?)
        }
    };
    Ok(EncodedPair {
        forward,
        inverse: named_inverse,
        provisional,
        samples: paths.changed_refs(previous),
    })
}

fn limits() -> compressed::CodecLimits {
    let mut limits = SourceLimits::default().document;
    limits.max_encoded_bytes -= HEADER.len();
    limits
}
fn encode(delta: &Delta<impl Serialize>) -> Result<Vec<u8>> {
    encode_version(HEADER, delta)
}

fn encode_version(header: &[u8], delta: &Delta<impl Serialize, impl Serialize>) -> Result<Vec<u8>> {
    let data = compressed::encode_value(delta, limits()).map_err(|reason| reason.to_string())?;
    let mut encoded = Vec::with_capacity(header.len() + data.len());
    encoded.extend_from_slice(header);
    encoded.extend(data);
    Ok(encoded)
}

fn decode_local(bytes: &[u8]) -> Result<Delta<String, LocalEdit>> {
    let delta: Delta<String, LocalEdit> =
        compressed::decode_value(bytes.strip_prefix(LOCAL_HEADER).ok_or(INVALID)?, limits())
            .map_err(|reason| reason.to_string())?;
    delta.project.validate_watermark()?;
    if delta.isolation.is_some() {
        return Err(INVALID.into());
    }
    Ok(delta)
}

pub(super) fn is_delta(bytes: &[u8]) -> bool {
    bytes.starts_with(HEADER) || bytes.starts_with(LOCAL_HEADER)
}

fn decode(bytes: &[u8]) -> Result<Delta<String>> {
    let delta: Delta<String> =
        compressed::decode_value(bytes.strip_prefix(HEADER).ok_or(INVALID)?, limits())
            .map_err(|reason| reason.to_string())?;
    delta.project.validate_watermark()?;
    Ok(delta)
}

pub(super) fn pair(old: (&Project, &str), new: (&Project, &str)) -> Result<(Vec<u8>, Vec<u8>)> {
    let EncodedPair {
        forward, inverse, ..
    } = pair_with_ranges(old, new, &source_edits(old.1, new.1), PairMode::Journal)?;
    Ok((forward, inverse))
}

pub(super) fn pair_with_ranges(
    old: (&Project, &str),
    new: (&Project, &str),
    ranges: &[SourceEdit],
    mode: PairMode,
) -> Result<EncodedPair> {
    let (a, before) = old;
    let (b, after) = new;
    let forward = ranges
        .iter()
        .cloned()
        .map(|(a, b)| TextEdit::from_ranges(a, b, after))
        .collect();
    let inverse = ranges
        .iter()
        .cloned()
        .map(|(a, b)| TextEdit::from_ranges(b, a, before))
        .collect();
    let from = stamp(a, before);
    let to = stamp(b, after);
    let direction = |from, to, text, a, b| Delta {
        from,
        to,
        text,
        project: ProjectEdit::between(a, b),
        description: super::changes(a, b),
        scope: None,
        isolation: None,
    };
    encode_pair(
        HEADER,
        direction(from, to, forward, a, b),
        || Ok(direction(to, from, inverse, b, a)),
        mode,
    )
}

pub(super) fn inverse(
    current: (&Project, &str),
    previous: (&Project, &str),
    forward_ranges: &[SourceEdit],
) -> Result<Vec<u8>> {
    let (a, before) = current;
    let (b, after) = previous;
    let text = forward_ranges
        .iter()
        .cloned()
        .map(|(old, new)| TextEdit::from_ranges(new, old, after))
        .collect();
    encode(&Delta {
        from: stamp(a, before),
        to: stamp(b, after),
        text,
        project: ProjectEdit::between(a, b),
        description: empty_description(),
        scope: None,
        isolation: None,
    })
}

fn local_spans(
    old: (&Project, &str),
    new: (&Project, &str),
    owner: EditOwner,
    (before, after): (&Proof, &Proof),
) -> Option<Vec<SourceEdit>> {
    if !before.same_except(after, owner)
        || before.source_len() != old.1.len()
        || after.source_len() != new.1.len()
    {
        return None;
    }
    let (a, b) = (before.ranges(owner)?, after.ranges(owner)?);
    let (mut old_end, mut new_end) = (0, 0);
    let mut spans = Vec::with_capacity(a.len());
    for (a, b) in a.into_iter().zip(b) {
        if a.start.checked_sub(old_end)? != b.start.checked_sub(new_end)? {
            return None;
        }
        old_end = a.end;
        new_end = b.end;
        spans.push((a, b));
    }
    (old.1.len().checked_sub(old_end)? == new.1.len().checked_sub(new_end)?).then_some(spans)
}

fn local_ranges_cover(
    ranges: &[SourceEdit],
    (a, b): (&Range<usize>, &Range<usize>),
    (before, after): (&str, &str),
) -> bool {
    let (mut old_cursor, mut new_cursor) = (a.start, b.start);
    for (old, new) in ranges {
        if old.end > a.end
            || new.end > b.end
            || before.get(old.clone()).is_none()
            || after.get(new.clone()).is_none()
            || before
                .get(old_cursor..old.start)
                .is_none_or(|retained| after.get(new_cursor..new.start) != Some(retained))
        {
            return false;
        }
        old_cursor = old.end;
        new_cursor = new.end;
    }
    before
        .get(old_cursor..a.end)
        .is_some_and(|retained| after.get(new_cursor..b.end) == Some(retained))
}

fn local_split(
    ranges: &[SourceEdit],
    spans: &[SourceEdit],
    text: (&str, &str),
) -> Option<Option<usize>> {
    if ranges.len() > MAX_TEXT_EDITS {
        return None;
    }
    match spans {
        [(a, b)] if local_ranges_cover(ranges, (a, b), text) => Some(None),
        [(a, b), (c, d)] => {
            let first = ranges
                .iter()
                .take_while(|(old, new)| {
                    a.start <= old.start
                        && old.end <= a.end
                        && b.start <= new.start
                        && new.end <= b.end
                })
                .count();
            (local_ranges_cover(&ranges[..first], (a, b), text)
                && local_ranges_cover(&ranges[first..], (c, d), text))
            .then_some(Some(first))
        }
        _ => None,
    }
}

pub(super) fn local_pair(
    old: (&Project, &str),
    new: (&Project, &str),
    ranges: &[SourceEdit],
    owner: EditOwner,
    proofs: (&Proof, &Proof),
    mode: PairMode,
) -> Option<Result<EncodedPair>> {
    let spans = local_spans(old, new, owner, proofs)?;
    let split = local_split(ranges, &spans, (old.1, new.1))?;
    let direction = |from, to, text, a, b, proof: &Proof, next: &Proof| {
        Ok::<_, String>(Delta {
            from,
            to,
            text,
            project: LocalEdit::between_with_split(a, b, owner, split).ok_or(INVALID)?,
            description: proof.describe(a, b, owner).ok_or(INVALID)?,
            scope: Some(ScopeProof {
                from: proof.scope_stamp(a, owner).ok_or(INVALID)?,
                to: next.scope_stamp(b, owner).ok_or(INVALID)?,
                starts: proof
                    .ranges(owner)
                    .ok_or(INVALID)?
                    .into_iter()
                    .map(|range| range.start)
                    .collect(),
            }),
            isolation: None,
        })
    };
    let forward = ranges
        .iter()
        .cloned()
        .map(|(a, b)| TextEdit::from_ranges(a, b, new.1))
        .collect();
    let inverse = ranges
        .iter()
        .cloned()
        .map(|(a, b)| TextEdit::from_ranges(b, a, old.1))
        .collect();
    Some((|| {
        let from = proofs.0.project_stamp(old.0, owner)?;
        let to = proofs.1.project_stamp(new.0, owner)?;
        encode_pair(
            LOCAL_HEADER,
            direction(from, to, forward, old.0, new.0, proofs.0, proofs.1)?,
            || direction(to, from, inverse, new.0, old.0, proofs.1, proofs.0),
            mode,
        )
    })())
}

pub(super) fn local_inverse(
    current: (&Project, &str),
    previous: (&Project, &str),
    ranges: &[SourceEdit],
    owner: EditOwner,
    proofs: (&Proof, &Proof),
) -> Option<Result<Vec<u8>>> {
    let spans = local_spans(previous, current, owner, (proofs.1, proofs.0))?;
    let split = local_split(ranges, &spans, (previous.1, current.1))?;
    let text = ranges
        .iter()
        .cloned()
        .map(|(old, new)| TextEdit::from_ranges(new, old, previous.1))
        .collect();
    let project = LocalEdit::between_with_split(current.0, previous.0, owner, split)?;
    Some((|| {
        encode_version(
            LOCAL_HEADER,
            &Delta {
                from: proofs.0.project_stamp(current.0, owner)?,
                to: proofs.1.project_stamp(previous.0, owner)?,
                text,
                project,
                description: empty_description(),
                scope: None,
                isolation: None,
            },
        )
    })())
}

/// Encode just the staged row and the definitions added at EOF. Both
/// directions carry the same readback shape and use the installed proofs.
pub(super) fn isolation_pair<'a>(
    old: (&'a Project, &'a str),
    new: (&'a Project, &'a str),
    ranges: &[SourceEdit],
    shape: IsolationReadback,
    proofs: (&Proof, &Proof),
    mode: PairMode,
) -> Option<Result<EncodedPair>> {
    let [(old_row, new_row), (old_tail, new_tail)] = ranges else {
        return None;
    };
    let first_clip = old.0.clips.len();
    if !(1..=2).contains(&shape.added_clips)
        || shape.added_placements > 2
        || old_tail != &(old.1.len()..old.1.len())
        || new_tail != &(shape.append_at..new.1.len())
        || proofs.0.range(EditOwner::Track(shape.row))? != *old_row
        || new.0.clips.len() != first_clip.checked_add(shape.added_clips)?
    {
        return None;
    }
    let added_clip_bytes = proofs
        .1
        .appended_clip_bytes(first_clip, shape.added_clips)?;
    let row = old.0.tracks.get(shape.row)?;
    if shape.slot >= row.placements.len()
        || new.0.tracks.get(shape.row)?.placements.len()
            != row.placements.len().checked_add(shape.added_placements)?
        || new.1.get(new_row.clone()).is_none()
        || old.1.get(old_row.clone()).is_none()
        || old_row.start != new_row.start
        || old.1.len().checked_sub(old_row.end)? != new_tail.start.checked_sub(new_row.end)?
    {
        return None;
    }
    let forward_project = ProjectEdit::between_isolation(old.0, new.0, shape.row, first_clip)?;
    let inverse_project = ProjectEdit::between_isolation(new.0, old.0, shape.row, first_clip)?;
    let direction = |append: bool, from, to, project, description| {
        let text = if append {
            vec![
                TextEdit::from_ranges(old_row.clone(), new_row.clone(), new.1),
                TextEdit::from_ranges(old_tail.clone(), new_tail.clone(), new.1),
            ]
        } else {
            vec![
                TextEdit::from_ranges(new_row.clone(), old_row.clone(), old.1),
                TextEdit::from_ranges(new_tail.clone(), old_tail.clone(), old.1),
            ]
        };
        Delta {
            from,
            to,
            text,
            project,
            description,
            scope: None,
            isolation: Some(IsolationProof {
                row: shape.row,
                first_clip,
                added_clips: shape.added_clips,
                added_clip_bytes,
                added_placements: shape.added_placements,
                append,
            }),
        }
    };
    Some((|| {
        let from = proofs.0.isolation_stamp(old.0, shape.row, first_clip)?;
        let to = proofs.1.isolation_stamp(new.0, shape.row, first_clip)?;
        let owner = EditOwner::Track(shape.row);
        let forward = proofs.0.describe(old.0, new.0, owner).ok_or(INVALID)?;
        let backward = proofs.1.describe(new.0, old.0, owner).ok_or(INVALID)?;
        encode_pair(
            HEADER,
            direction(true, from, to, forward_project, forward),
            || Ok(direction(false, to, from, inverse_project, backward)),
            mode,
        )
    })())
}

pub(super) fn describe(bytes: &[u8]) -> Option<ChangeSet> {
    #[derive(Deserialize)]
    struct Description {
        description: ChangeSet,
    }
    let data = bytes
        .strip_prefix(HEADER)
        .or_else(|| bytes.strip_prefix(LOCAL_HEADER))?;
    let stored: Description = compressed::decode_value(data, limits()).ok()?;
    Some(stored.description)
}

#[cfg(test)]
fn apply(bytes: &[u8], project: &mut Project, source: &mut String) -> Result<()> {
    apply_cached(bytes, project, source, &mut None)
        .map(|_| ())
        .map_err(|error| error.to_string())
}

#[derive(Debug)]
pub(super) enum ReplayError {
    BaseChanged,
    Invalid(String),
}

impl From<String> for ReplayError {
    fn from(message: String) -> Self {
        Self::Invalid(message)
    }
}

impl From<&str> for ReplayError {
    fn from(message: &str) -> Self {
        Self::Invalid(message.to_owned())
    }
}

impl std::fmt::Display for ReplayError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BaseChanged => formatter.write_str("Clip history base changed"),
            Self::Invalid(message) => formatter.write_str(message),
        }
    }
}

/// Reuse a receipt belonging to this exact project and source. A legacy edit
/// can change the declaration layout and therefore drops the cached receipt.
pub(super) fn apply_cached(
    bytes: &[u8],
    project: &mut Project,
    source: &mut String,
    proof: &mut Option<Proof>,
) -> std::result::Result<Option<ScopedHint>, ReplayError> {
    if let Some((hint, changes)) = apply_local(bytes, project, source, proof)? {
        changes.apply(source);
        return Ok(Some(hint));
    }
    let delta = decode(bytes)?;
    if let Some(isolation) = delta.isolation {
        apply_isolation(delta, isolation, project, source, proof)?;
        return Ok(None);
    }
    if delta.from != stamp(project, source) {
        return Err(ReplayError::BaseChanged);
    }
    apply_text(delta.text, source)?;
    delta.project.apply(project)?;
    if delta.to != stamp(project, source) {
        return Err(INVALID.into());
    }
    *proof = None;
    Ok(None)
}

/// Verify the exact base and stage the changed row and EOF tail before
/// swapping either representation. Reuse the declaration proof for replay
/// across both directions, including checkpoint seeks.
fn apply_isolation(
    delta: Delta<String>,
    edit: IsolationProof,
    project: &mut Project,
    source: &mut String,
    cache: &mut Option<Proof>,
) -> std::result::Result<(), ReplayError> {
    let cold;
    let proof = if let Some(proof) = cache.as_ref() {
        proof
    } else {
        cold = cold_proof(project, source)?;
        &cold
    };
    let (removed, added) = if edit.append {
        (0, edit.added_clips)
    } else {
        (edit.added_clips, 0)
    };
    if !(1..=2).contains(&edit.added_clips)
        || edit.added_placements > 2
        || edit.added_clip_bytes[..edit.added_clips].contains(&0)
        || edit.added_clip_bytes[edit.added_clips..]
            .iter()
            .any(|&len| len != 0)
        || !delta
            .project
            .isolation_shape(edit.row, edit.first_clip, removed, added)
    {
        return Err(INVALID.into());
    }
    if edit.first_clip.checked_add(removed) != Some(project.clips.len())
        || proof.source_len() != source.len()
        || delta.from != proof.isolation_stamp(project, edit.row, edit.first_clip)?
    {
        return Err(ReplayError::BaseChanged);
    }
    let [row, tail] = delta.text.as_slice() else {
        return Err(INVALID.into());
    };
    let owner = proof.range(EditOwner::Track(edit.row)).ok_or(INVALID)?;
    let row_end = row.checked_end(source, owner.start, owner.end)?;
    let tail_end = tail.checked_end(source, row_end, source.len())?;
    let clip_bytes = edit.added_clip_bytes[0]
        .checked_add(edit.added_clip_bytes[1])
        .ok_or(INVALID)?;
    if row.start != owner.start || row_end != owner.end.min(tail.start) || tail_end != source.len()
    {
        return Err(INVALID.into());
    }
    let separator = if edit.append {
        if tail.start != source.len() {
            return Err(INVALID.into());
        }
        let len = tail.insert.len().checked_sub(clip_bytes).ok_or(INVALID)?;
        tail.insert.get(..len)
    } else {
        if !tail.insert.is_empty()
            || proof.appended_clip_bytes(edit.first_clip, edit.added_clips)
                != Some(edit.added_clip_bytes)
        {
            return Err(INVALID.into());
        }
        let clip_start = source.len().checked_sub(clip_bytes).ok_or(INVALID)?;
        source.get(tail.start..clip_start)
    };
    if !matches!(separator, Some("" | "\n" | "\r\n")) {
        return Err(INVALID.into());
    }
    let row_written_end = row.start.checked_add(row.insert.len()).ok_or(INVALID)?;
    let row_length = project
        .tracks
        .get(edit.row)
        .ok_or(INVALID)?
        .placements
        .len();
    let expected = if edit.append {
        row_length.checked_add(edit.added_placements)
    } else {
        row_length.checked_sub(edit.added_placements)
    };
    let mut next = project.clone();
    delta.project.apply(&mut next)?;
    if Some(next.tracks[edit.row].placements.len()) != expected {
        return Err(INVALID.into());
    }
    let length = source
        .len()
        .checked_sub(row.removed)
        .and_then(|length| length.checked_sub(tail.removed))
        .and_then(|length| length.checked_add(row.insert.len()))
        .and_then(|length| length.checked_add(tail.insert.len()))
        .filter(|&length| length <= SourceLimits::default().document.max_encoded_bytes)
        .ok_or(INVALID)?;
    let text = compose_text(&delta.text, source, 0..source.len(), length);
    let revised = proof
        .replay_isolation(project, &next, &text, edit, row_end..row_written_end)
        .ok_or(INVALID)?;
    if delta.to != revised.isolation_stamp(&next, edit.row, edit.first_clip)? {
        return Err(INVALID.into());
    }
    *project = next;
    *source = text;
    *cache = Some(revised);
    Ok(())
}

fn cold_proof(project: &Project, source: &str) -> Result<Proof> {
    let reader = OwnedEditSession::open(source, Default::default()).map_err(|e| e.to_string())?;
    Proof::new(project, &reader).ok_or_else(|| INVALID.into())
}

/// The verified replacement bodies are enough for one undo or redo.
/// Longer seeks also need to materialize each intermediate source.
pub(super) struct LocalSource {
    spans: Vec<Range<usize>>,
    fragments: Vec<String>,
    owner: EditOwner,
    base: Option<OwnedEditSession>,
    proof: Proof,
}

impl LocalSource {
    pub(super) fn get(&self, range: Range<usize>) -> Option<&str> {
        let mut old_end = 0;
        let mut new_end = 0usize;
        for (span, fragment) in self.spans.iter().zip(&self.fragments) {
            let start = new_end.checked_add(span.start.checked_sub(old_end)?)?;
            new_end = start.checked_add(fragment.len())?;
            if range.start >= start && range.end <= new_end {
                return fragment.get(range.start - start..range.end - start);
            }
            old_end = span.end;
        }
        None
    }

    pub(super) fn apply(self, source: &mut String) {
        for (span, fragment) in self.spans.into_iter().zip(self.fragments).rev() {
            source.replace_range(span, &fragment);
        }
    }
}

#[derive(Debug)]
pub(super) struct ScopedHint {
    pub(super) owner: EditOwner,
    pub(super) ranges: Vec<SourceEdit>,
    /// A checked single-position edit in a retained track layout.
    pub(super) placement_slot: Option<usize>,
}

struct CheckedLocalEdit {
    staged: StagedEdit,
    hint: ScopedHint,
    source: LocalSource,
}

/// Apply the typed change only after both typed and text endpoints verify.
/// The caller applies the returned text changes to that same base.
pub(super) fn apply_local(
    bytes: &[u8],
    project: &mut Project,
    source: &str,
    cache: &mut Option<Proof>,
) -> std::result::Result<Option<(ScopedHint, LocalSource)>, ReplayError> {
    if !bytes.starts_with(LOCAL_HEADER) {
        return Ok(None);
    }
    let delta = decode_local(bytes)?;
    let cold;
    let proof = if let Some(proof) = cache.as_ref() {
        proof
    } else {
        cold = cold_proof(project, source)?;
        &cold
    };
    let checked = check_local_delta(delta, project, source, proof, false)?;
    checked.staged.apply(project);
    *cache = Some(checked.source.proof.clone());
    Ok(Some((checked.hint, checked.source)))
}

/// Verify a scoped reverse edit against the live cursor before a journal
/// head can depend on it. The source proof covers retained bytes, so this
/// check only materializes the edited declaration fragments.
pub(super) fn verifies_local_reversal(
    bytes: &[u8],
    owner: EditOwner,
    from: (&Project, &str, &Proof),
    to: (&Project, &Proof),
) -> bool {
    let Ok(delta) = decode_local(bytes) else {
        return false;
    };
    if delta.project.owner() != owner || to.1.project_stamp(to.0, owner).ok() != Some(delta.to) {
        return false;
    }
    check_local_delta(delta, from.0, from.1, from.2, false).is_ok()
}

/// Rebase a reversal only when its authored owners still match the exact
/// bytes and identities the entry installed. A moved source offset within
/// the document is harmless when those owner proofs still match.
pub(super) fn rewind_cached(
    bytes: &[u8],
    project: &mut Project,
    source: &mut String,
    cache: &mut Option<Proof>,
) -> std::result::Result<(), ReplayError> {
    let revision = project.revision;
    let watermark = project.identity_high_water;
    if !bytes.starts_with(LOCAL_HEADER) {
        apply_cached(bytes, project, source, cache)?;
        project.revision = revision;
        project.identity_high_water = watermark.max(project.identity_high_water);
        return Ok(());
    }
    let delta = decode_local(bytes)?;
    let cold;
    let proof = if let Some(proof) = cache.as_ref() {
        proof
    } else {
        cold = cold_proof(project, source)?;
        &cold
    };
    let checked = check_local_delta(delta, project, source, proof, true)?;
    checked.staged.apply(project);
    project.revision = revision;
    project.identity_high_water = watermark.max(project.identity_high_water);
    *cache = Some(checked.source.proof.clone());
    checked.source.apply(source);
    Ok(())
}

fn check_local_delta(
    mut delta: Delta<String, LocalEdit>,
    project: &Project,
    source: &str,
    proof: &Proof,
    rebase: bool,
) -> std::result::Result<CheckedLocalEdit, ReplayError> {
    let owner = delta.project.owner();
    if proof.source_len() != source.len() {
        return Err(ReplayError::BaseChanged);
    }
    let spans = proof.ranges(owner).ok_or(INVALID)?;
    let count = delta.text.len();
    let first = delta.project.first_source_edits().unwrap_or(count);
    if count > MAX_TEXT_EDITS || first > count || (spans.len() == 1 && first != count) {
        return Err(INVALID.into());
    }
    let rebased_to = if proof.project_stamp(project, owner)? == delta.from {
        None
    } else if rebase
        && let Some(scope) = delta.scope
        && proof.scope_stamp(project, owner) == Some(scope.from)
        && scope.starts.len() == spans.len()
    {
        let (left, right) = delta.text.split_at_mut(first);
        for ((span, old_start), edits) in spans.iter().zip(scope.starts).zip([left, right]) {
            for edit in edits {
                let relative = edit.start.checked_sub(old_start).ok_or(INVALID)?;
                edit.start = span.start.checked_add(relative).ok_or(INVALID)?;
            }
        }
        Some(scope.to)
    } else {
        return Err(ReplayError::BaseChanged);
    };
    let (left, right) = delta.text.split_at(first);
    let mut ranges = Vec::with_capacity(count);
    let (mut removed, mut added) = (0, 0);
    let mut lengths = [0; 2];
    for ((span, edits), length) in spans.iter().zip([left, right]).zip(&mut lengths) {
        let mut cursor = span.start;
        let (prior_removed, prior_added) = (removed, added);
        for edit in edits {
            let end = edit.checked_end(source, cursor, span.end)?;
            let new_start = edit
                .start
                .checked_sub(removed)
                .and_then(|start| start.checked_add(added))
                .ok_or(INVALID)?;
            let new_end = new_start.checked_add(edit.insert.len()).ok_or(INVALID)?;
            ranges.push((edit.start..end, new_start..new_end));
            cursor = end;
            removed += edit.removed;
            added = added.checked_add(edit.insert.len()).ok_or(INVALID)?;
        }
        *length = source
            .get(span.clone())
            .and_then(|fragment| fragment.len().checked_sub(removed - prior_removed))
            .and_then(|len| len.checked_add(added - prior_added))
            .filter(|len| *len <= SourceLimits::default().document.max_encoded_bytes)
            .ok_or(INVALID)?;
    }
    if source
        .len()
        .checked_sub(removed)
        .and_then(|len| len.checked_add(added))
        .is_none_or(|len| len > SourceLimits::default().max_source_bytes())
    {
        return Err(INVALID.into());
    }
    let fragments = spans
        .iter()
        .zip([left, right])
        .zip(lengths)
        .map(|((span, edits), length)| {
            let text = compose_text(edits, source, span.clone(), length);
            #[cfg(test)]
            FRAGMENT_BYTES.set(FRAGMENT_BYTES.get() + text.len());
            text
        })
        .collect::<Vec<_>>();
    let placement = delta.project.single_placement();
    let staged = delta.project.stage(project)?;
    let next = proof
        .replay(project, &staged.declaration, &fragments)
        .ok_or(INVALID)?;
    if match rebased_to {
        Some(to) => next.scope_stamp(project, owner) != Some(to),
        None => next.edited_stamp(&staged.declaration)? != delta.to,
    } {
        return Err(INVALID.into());
    }
    let placement_slot = placement.and_then(|(row, slot)| {
        let before = project.tracks.get(row)?.placements.get(slot)?;
        let after = staged.declaration.track(row)?.placements.get(slot)?;
        (!same_placement(before, after)).then_some(slot)
    });
    Ok(CheckedLocalEdit {
        staged,
        hint: ScopedHint {
            owner,
            ranges,
            placement_slot,
        },
        source: LocalSource {
            spans,
            fragments,
            owner,
            base: proof.reader().cloned(),
            proof: next,
        },
    })
}

#[cfg(test)]
mod scoped_tests;

#[cfg(test)]
fn verify_result(bytes: &[u8], project: &Project, source: &str) -> Result<()> {
    verify_result_cached(bytes, project, source)
        .map(|_| ())
        .map_err(|error| error.to_string())
}

pub(super) fn verify_result_cached(
    bytes: &[u8],
    project: &Project,
    source: &str,
) -> std::result::Result<Option<Proof>, ReplayError> {
    let (expected, actual, proof) = if bytes.starts_with(LOCAL_HEADER) {
        let delta = decode_local(bytes)?;
        let proof = cold_proof(project, source)?;
        let actual = proof.project_stamp(project, delta.project.owner())?;
        (delta.to, actual, Some(proof))
    } else {
        let delta = decode(bytes)?;
        if let Some(isolation) = delta.isolation {
            let proof = cold_proof(project, source)?;
            let actual = proof.isolation_stamp(project, isolation.row, isolation.first_clip)?;
            (delta.to, actual, Some(proof))
        } else {
            (delta.to, stamp(project, source), None)
        }
    };
    if expected != actual {
        return Err(ReplayError::BaseChanged);
    }
    Ok(proof)
}

#[test]
fn renaming_shared_references_keeps_intervening_source_out_of_history() {
    let before = format!("clip: short [0 - 1]\n// {}\n", "x".repeat(512)).repeat(512);
    let after = before.replace("short", "longer");
    let ranges = source_edits(&before, &after);
    assert_eq!(ranges.len(), 512);
    assert!(ranges.iter().all(|(a, b)| a.len() <= 5 && b.len() <= 6));
    let edits = ranges
        .into_iter()
        .map(|(a, b)| TextEdit::from_ranges(a, b, &after))
        .collect();
    let mut text = before;
    apply_text(edits, &mut text).unwrap();
    assert_eq!(text, after);
}

#[cfg(test)]
fn round_trip(before: &str, after: &str, ranges: Vec<(Range<usize>, Range<usize>)>) {
    let forward = ranges
        .iter()
        .cloned()
        .map(|(a, b)| TextEdit::from_ranges(a, b, after))
        .collect();
    let inverse = ranges
        .into_iter()
        .map(|(a, b)| TextEdit::from_ranges(b, a, before))
        .collect();
    let mut text = before.to_owned();
    apply_text(forward, &mut text).unwrap();
    assert_eq!(text, after);
    apply_text(inverse, &mut text).unwrap();
    assert_eq!(text, before);
}

#[test]
fn more_separate_changes_than_the_former_cap_stay_sparse() {
    // 5,000 distant renames: one range each, none carrying the retained lines.
    let before = format!("clip: short\n// {}\n", "x".repeat(64)).repeat(5_000);
    let after = before.replace("short", "longer");
    let ranges = source_edits(&before, &after);
    assert_eq!(ranges.len(), 5_000);
    assert!(ranges.iter().all(|(a, b)| a.len() <= 5 && b.len() <= 6));
    round_trip(&before, &after, ranges);
}

#[test]
fn changes_beyond_the_range_table_fold_by_position_and_still_apply() {
    // 40,000 separate renames exceed the table. Neighbours fold within a
    // bounded number of position bins instead of replacing the whole source.
    let before = format!("clip: short\n// {}\n", "x".repeat(24)).repeat(40_000);
    let after = before.replace("short", "longer");
    let ranges = source_edits(&before, &after);
    assert!(ranges.len() <= MAX_TEXT_EDITS);
    assert!(ranges.len() > MAX_TEXT_EDITS / 2);
    let sent: usize = ranges.iter().map(|(_, b)| b.len()).sum();
    assert!(sent < after.len() / 2, "sent {sent} of {}", after.len());
    assert!(ranges.windows(2).all(|w| w[0].0.end <= w[1].0.start));
    round_trip(&before, &after, ranges);
}

#[test]
fn sparse_text_edits_keep_utf8_and_unedited_lines_out_of_both_directions() {
    let between = "// unrelated notes 🎧\r\n".repeat(500);
    let before = format!("// color 🎄\r\n{between}// end 🔙");
    let after = format!("// color 🎸\r\n{between}// ended 🔚");
    let ranges = source_edits(&before, &after);
    let forward: Vec<_> = ranges
        .iter()
        .cloned()
        .map(|(a, b)| TextEdit::from_ranges(a, b, &after))
        .collect();
    let inverse: Vec<_> = ranges
        .into_iter()
        .map(|(a, b)| TextEdit::from_ranges(b, a, &before))
        .collect();
    assert_eq!(forward.len(), 2);
    assert_eq!(inverse.len(), 2);
    let mut restored = before.clone();
    apply_text(forward, &mut restored).unwrap();
    assert_eq!(restored, after);
    apply_text(inverse, &mut restored).unwrap();
    assert_eq!(restored, before);
}

#[test]
fn distant_replacements_keep_the_middle_of_a_long_line_out_of_history() {
    let retained = "🎧".repeat(512 * 1024);
    let before = format!("// 🎄{retained}🔙\r\n");
    let after = format!("// 🎸{retained}🔚\r\n");
    let ranges = source_edits(&before, &after);
    assert_eq!(ranges.len(), 2);
    assert!(ranges.iter().all(|(a, b)| a.len() == 4 && b.len() == 4));
    round_trip(&before, &after, ranges);
}

#[test]
fn distant_insertions_align_beyond_the_first_bounded_line_index() {
    let head = (0..66_000)
        .map(|i| format!("// retained {i}\n"))
        .collect::<String>();
    let middle = (0..2_000)
        .map(|i| format!("// middle {i}\n"))
        .collect::<String>();
    let inserted = (0..24)
        .map(|i| format!("// inserted 🎸 {i}\n"))
        .collect::<String>();
    let before = format!("// start A\n{head}{middle}// end A\n");
    let after = format!("// start B\n{head}{inserted}{middle}// end B\n");
    for (old, new, added) in [(&before, &after, inserted.len()), (&after, &before, 0)] {
        let ranges = source_edits(old, new);
        assert_eq!(ranges.len(), 3);
        assert_eq!(
            ranges.iter().map(|(_, b)| b.len()).sum::<usize>(),
            added + 2
        );
        round_trip(old, new, ranges);
    }
}

#[test]
fn source_ranges_skip_unchanged_lines_after_distant_insertions_and_deletions() {
    let common = (0..200)
        .map(|i| format!("// unchanged 🎧 line {i}\r\n"))
        .collect::<String>();
    let before = format!("// deleted 左\r\n{common}// after 音\r\n// tail 🎷\r\n");
    let after = format!("{common}// after 音\r\n// added 右\r\n// tail 🎷\r\n");
    let ranges = source_edits(&before, &after);
    assert_eq!(ranges.len(), 2);
    assert!(ranges.iter().all(|(a, b)| a.is_empty() || b.is_empty()));
    let mut restored = before.clone();
    apply_text(
        ranges
            .iter()
            .cloned()
            .map(|(a, b)| TextEdit::from_ranges(a, b, &after))
            .collect(),
        &mut restored,
    )
    .unwrap();
    assert_eq!(restored, after);
    apply_text(
        ranges
            .into_iter()
            .map(|(a, b)| TextEdit::from_ranges(b, a, &before))
            .collect(),
        &mut restored,
    )
    .unwrap();
    assert_eq!(restored, before);
    assert!(source_edits(&before, &before).is_empty());
}

#[test]
fn source_ranges_keep_distant_unchanged_blocks_out_of_insertions_and_moves() {
    let moved = (0..24)
        .map(|i| format!("// moved 🎸 {i}\r\n"))
        .collect::<String>();
    let retained = (0..400)
        .map(|i| format!("// retained 🎧 {i}\r\n"))
        .collect::<String>();
    let before = format!("{moved}{retained}// old end\r\n");
    for after in [
        format!("{retained}// new end\r\n"),
        format!("{retained}{moved}// new end\r\n"),
    ] {
        for (old, new) in [(&before, &after), (&after, &before)] {
            let edits: Vec<_> = source_edits(old, new)
                .into_iter()
                .map(|(a, b)| TextEdit::from_ranges(a, b, new))
                .collect();
            assert!(edits.iter().all(|edit| {
                !old[edit.start..edit.start + edit.removed].contains("retained")
                    && !edit.insert.contains("retained")
            }));
            let mut text = old.to_string();
            apply_text(edits, &mut text).unwrap();
            assert_eq!(&text, new);
        }
    }
}

#[cfg(test)]
fn many_events() -> Project {
    let notes = (0..500)
        .map(|onset| format!("    @{onset} C4 q\n"))
        .collect::<String>();
    let source = format!(
        "@preset keys | source: builtin, plugin: \"builtin.open_synth\"\n@clip line\n  - voice | preset: keys\n{notes}"
    );
    oc_dsl::authored::parse(&source).unwrap()
}

#[test]
fn clip_and_part_headers_and_distant_event_deletions_store_only_changed_subtrees() {
    use oc_dsl::authored::{Level, OutputMix};

    let before = many_events();
    let mut after = before.clone();
    after.clips[0].make_mut().name = "renamed".into();
    after.clips[0].make_mut().color = Some("blue".into());
    let ClipContent::Instrument(clip) = &mut after.clips[0].make_mut().content else {
        unreachable!()
    };
    clip.instruments[0].main_mix = Some(OutputMix {
        gain: Some(Level::Db(-6.0)),
        ..OutputMix::default()
    });
    clip.instruments[0].events.remove(430);
    clip.instruments[0].events.remove(40);
    clip.instruments[0].events[230].channel = Some(7.try_into().unwrap());

    let mut restored = before.clone();
    for (a, b) in [(&before, &after), (&after, &before)] {
        let wire = serde_json::to_vec(&ProjectEdit::between(a, b)).unwrap();
        assert!(
            wire.len() < 2_000,
            "{} bytes to encode three events and two headers",
            wire.len()
        );
        let patch: ProjectEdit = serde_json::from_slice(&wire).unwrap();
        patch.apply(&mut restored).unwrap();
        assert!(same_clip(&restored.clips[0], &b.clips[0]));
    }
}

#[test]
fn authored_delta_refuses_an_exhausted_watermark_before_changing_content() {
    let mut old = many_events();
    let mut next = old.clone();
    next.identity_high_water = u64::MAX;
    let (forward, _) = pair((&old, "before"), (&next, "after")).unwrap();
    let mut source = "before".to_owned();
    assert_eq!(
        apply(&forward, &mut old, &mut source).unwrap_err(),
        "Invalid clip history identity watermark"
    );
    assert_eq!(source, "before");
    assert_ne!(old.identity_high_water, u64::MAX);
}
