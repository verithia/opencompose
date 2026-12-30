//! The authored journal stores each line and each typed change once per side.
use super::*;
use oc_dsl::authored::DeclarationOwner;
use std::{collections::HashMap, sync::OnceLock};

pub(super) const HEADER: &[u8] = b"OC-CLIP\x05";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::state) enum Direction {
    Forward,
    Reverse,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
pub(super) struct Sides<T> {
    before: T,
    after: T,
}

impl<T> Sides<T> {
    pub(super) fn new(before: T, after: T) -> Self {
        Self { before, after }
    }

    fn ordered(self, dir: Direction) -> (T, T) {
        match dir {
            Direction::Forward => (self.before, self.after),
            Direction::Reverse => (self.after, self.before),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Hash, Serialize)]
pub(super) enum Anchor {
    Document,
    Clip { slot: usize, id: u64 },
    Track { slot: usize, id: u64 },
    Bus { slot: usize, id: u64 },
    Preset { slot: usize, id: u64 },
    Group { slot: usize, id: u64 },
    Section { slot: usize, name: Stamp },
    Marker { slot: usize, name: Stamp },
    Source { slot: usize, name: Stamp },
    Link { slot: usize, name: Stamp },
    Header,
    Version,
    Master,
    End,
}

impl Anchor {
    pub(super) fn owner(project: &Project, owner: EditOwner) -> Option<Self> {
        Some(match owner {
            EditOwner::Clip(slot) => Self::Clip {
                slot,
                id: project.clips.get(slot)?.id.0,
            },
            EditOwner::Track(slot) => Self::Track {
                slot,
                id: project.tracks.get(slot)?.id.0,
            },
            EditOwner::Bus(slot) => Self::Bus {
                slot,
                id: project.buses.get(slot)?.id.0,
            },
            EditOwner::Tracks(..) => return None,
        })
    }

    fn declaration(project: &Project, owner: DeclarationOwner) -> Option<Self> {
        let name = |value: &str| Sha256::digest(value.as_bytes()).into();
        Some(match owner {
            DeclarationOwner::Clip(slot) => Self::owner(project, EditOwner::Clip(slot))?,
            DeclarationOwner::Track(slot) => Self::owner(project, EditOwner::Track(slot))?,
            DeclarationOwner::Bus(slot) => Self::owner(project, EditOwner::Bus(slot))?,
            DeclarationOwner::Preset(slot) => Self::Preset {
                slot,
                id: project.presets.get(slot)?.id.0,
            },
            DeclarationOwner::Group(slot) => Self::Group {
                slot,
                id: project.placement_groups.get(slot)?.id.0,
            },
            DeclarationOwner::Section(slot) => Self::Section {
                slot,
                name: name(&project.sections.get(slot)?.name),
            },
            DeclarationOwner::Marker(slot) => Self::Marker {
                slot,
                name: name(&project.markers.get(slot)?.name),
            },
            DeclarationOwner::Source(slot) => Self::Source {
                slot,
                name: name(&project.controls.sources.get(slot)?.name),
            },
            DeclarationOwner::Link(slot) => Self::Link {
                slot,
                name: name(&project.controls.links.get(slot)?.name),
            },
            DeclarationOwner::Version => Self::Version,
            DeclarationOwner::Header => Self::Header,
            DeclarationOwner::Master => Self::Master,
        })
    }

    fn identity(self) -> Self {
        match self {
            Self::Clip { id, .. } => Self::Clip { slot: 0, id },
            Self::Track { id, .. } => Self::Track { slot: 0, id },
            Self::Bus { id, .. } => Self::Bus { slot: 0, id },
            Self::Preset { id, .. } => Self::Preset { slot: 0, id },
            Self::Group { id, .. } => Self::Group { slot: 0, id },
            Self::Section { name, .. } => Self::Section { slot: 0, name },
            Self::Marker { name, .. } => Self::Marker { slot: 0, name },
            Self::Source { name, .. } => Self::Source { slot: 0, name },
            Self::Link { name, .. } => Self::Link { slot: 0, name },
            other => other,
        }
    }

    fn span(
        self,
        project: &Project,
        proof: Option<&Proof>,
        layout: Option<&Anchors>,
        len: usize,
    ) -> Option<Range<usize>> {
        let owner = match self {
            Self::Document | Self::End => return Some(0..len),
            Self::Clip { slot, id } if project.clips.get(slot)?.id.0 == id => EditOwner::Clip(slot),
            Self::Track { slot, id } if project.tracks.get(slot)?.id.0 == id => {
                EditOwner::Track(slot)
            }
            Self::Bus { slot, id } if project.buses.get(slot)?.id.0 == id => EditOwner::Bus(slot),
            _ => return layout?.lookup(self),
        };
        proof
            .and_then(|proof| proof.range(owner))
            .or_else(|| layout?.lookup(self))
    }
}

#[derive(Clone)]
pub(super) struct AnchoredSpan {
    pub(super) anchor: Anchor,
    pub(super) span: Range<usize>,
}

pub(super) struct Anchors {
    ordered: Vec<AnchoredSpan>,
    slots: HashMap<Anchor, usize>,
    identities: OnceLock<HashMap<Anchor, Option<usize>>>,
}

impl Anchors {
    pub(super) fn new(project: &Project, reader: &OwnedEditSession) -> Self {
        let ordered: Vec<_> = reader
            .declaration_owners()
            .filter_map(|(owner, span)| {
                Some(AnchoredSpan {
                    anchor: Anchor::declaration(project, owner)?,
                    span,
                })
            })
            .collect();
        let slots = ordered
            .iter()
            .enumerate()
            .map(|(i, entry)| (entry.anchor, i))
            .collect();
        Self {
            ordered,
            slots,
            identities: OnceLock::new(),
        }
    }

    fn lookup(&self, anchor: Anchor) -> Option<Range<usize>> {
        Some(self.ordered.get(*self.slots.get(&anchor)?)?.span.clone())
    }

    fn locate(&self, anchor: Anchor) -> Option<usize> {
        let identities = self.identities.get_or_init(|| {
            let mut identities = HashMap::with_capacity(self.ordered.len());
            for (i, entry) in self.ordered.iter().enumerate() {
                identities
                    .entry(entry.anchor.identity())
                    .and_modify(|slot| *slot = None)
                    .or_insert(Some(i));
            }
            identities
        });
        identities.get(&anchor.identity()).copied().flatten()
    }

    fn gap(&self, source: &str, at: usize) -> Option<Gap> {
        let right = self.ordered.partition_point(|entry| entry.span.start < at);
        let left = right.checked_sub(1).and_then(|i| self.ordered.get(i));
        let next = self.ordered.get(right);
        let left = left.map(|entry| entry.anchor);
        let end = next.map_or(source.len(), |entry| entry.span.start);
        let tail = source.get(at..end)?;
        Some(Gap {
            left,
            right: next.map(|entry| entry.anchor),
            distance: tail.len(),
            tail: Sha256::digest(tail.as_bytes()).into(),
        })
    }

    fn containing(&self, range: &Range<usize>, len: usize) -> AnchoredSpan {
        // For an insertion at a boundary, the preceding surviving owner
        // supplies a stable offset even though the inserted owner does not yet exist.
        let at = self.ordered.partition_point(|entry| {
            if range.start == 0 || !range.is_empty() {
                entry.span.start <= range.start
            } else {
                entry.span.start < range.start
            }
        });
        at.checked_sub(1)
            .and_then(|index| self.ordered.get(index))
            .filter(|entry| range.start >= entry.span.start && range.end <= entry.span.end)
            .cloned()
            .unwrap_or(AnchoredSpan {
                anchor: Anchor::Document,
                span: 0..len,
            })
    }
}

#[derive(Deserialize, Serialize)]
struct Gap {
    left: Option<Anchor>,
    right: Option<Anchor>,
    distance: usize,
    tail: Stamp,
}

impl Gap {
    fn position(&self, anchors: &Anchors, source: &str) -> Option<usize> {
        // Saving an implicit version may install its header ahead of the
        // first declaration. Its grammar was checked by the typed witness.
        let first = usize::from(
            anchors
                .ordered
                .first()
                .is_some_and(|entry| entry.anchor == Anchor::Version),
        );
        let left = self
            .left
            .map_or(Some(first), |left| anchors.locate(left)?.checked_add(1))?;
        let right = self
            .right
            .map_or(Some(anchors.ordered.len()), |right| anchors.locate(right))?;
        if left != right {
            return None;
        }
        let end = anchors
            .ordered
            .get(right)
            .map_or(source.len(), |entry| entry.span.start);
        let start = end.checked_sub(self.distance)?;
        let tail = source.get(start..end)?;
        let stamp: Stamp = Sha256::digest(tail.as_bytes()).into();
        (stamp == self.tail && (start == 0 || source.as_bytes().get(start - 1) == Some(&b'\n')))
            .then_some(start)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct LineSide<T> {
    anchor: Anchor,
    offset: usize,
    lines: T,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    gap: Option<Gap>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct LineHunk<T> {
    sides: Sides<LineSide<T>>,
    #[serde(
        default,
        deserialize_with = "bounded_ranges",
        skip_serializing_if = "Vec::is_empty"
    )]
    edits: Vec<Sides<Range<usize>>>,
}

fn bounded_ranges<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Vec<Sides<Range<usize>>>, D::Error> {
    bounded_list(deserializer)
}

fn bounded_hunks<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> std::result::Result<Vec<LineHunk<T>>, D::Error> {
    bounded_list(deserializer)
}

fn bounded_list<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> std::result::Result<Vec<T>, D::Error> {
    use serde::de::{Error, IgnoredAny, SeqAccess, Visitor};
    struct Items<T>(std::marker::PhantomData<T>);
    impl<'de, T: Deserialize<'de>> Visitor<'de> for Items<T> {
        type Value = Vec<T>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("a bounded clip history list")
        }

        fn visit_seq<S: SeqAccess<'de>>(
            self,
            mut seq: S,
        ) -> std::result::Result<Self::Value, S::Error> {
            let mut items = Vec::new();
            while items.len() < MAX_TEXT_EDITS {
                let Some(item) = seq.next_element()? else {
                    return Ok(items);
                };
                items.push(item);
            }
            if seq.next_element::<IgnoredAny>()?.is_some() {
                return Err(S::Error::custom("Clip history line hunk limit exceeded"));
            }
            Ok(items)
        }
    }
    deserializer.deserialize_seq(Items(std::marker::PhantomData))
}

fn line_start(source: &str, at: usize, earliest: usize) -> Result<usize> {
    let bytes = source.as_bytes().get(earliest..at).ok_or(INVALID)?;
    Ok(bytes
        .iter()
        .rposition(|&byte| byte == b'\n')
        .map_or(earliest, |pos| earliest + pos + 1))
}

fn line_end(source: &str, at: usize, latest: usize) -> Result<usize> {
    let bytes = source.as_bytes().get(at..latest).ok_or(INVALID)?;
    if at > 0 && source.as_bytes().get(at - 1) == Some(&b'\n') {
        return Ok(at);
    }
    Ok(bytes
        .iter()
        .position(|&byte| byte == b'\n')
        .map_or(latest, |pos| at + pos + 1))
}

/// Both endpoints advance in source order. Cache the physical line end so
/// changing many tokens on a long line costs one scan of that line.
struct LineEnds<'a> {
    source: &'a str,
    limit: usize,
    end: usize,
}

impl LineEnds<'_> {
    fn at(&mut self, position: usize) -> Result<usize> {
        if position >= self.end
            || (position > 0 && self.source.as_bytes().get(position - 1) == Some(&b'\n'))
        {
            self.end = line_end(self.source, position, self.limit)?;
        }
        Ok(self.end)
    }
}

/// Expand each aligned edit to both line boundaries. A later change in the
/// expanded context absorbs that context and sets the merged hunk's end.
fn line_edits(
    before: &str,
    after: &str,
    edits: &[SourceEdit],
    old: &Range<usize>,
    new: &Range<usize>,
) -> Result<Vec<SourceEdit>> {
    let mut lines: Vec<SourceEdit> = Vec::new();
    let mut old_lines = LineEnds {
        source: before,
        limit: old.end,
        end: old.start,
    };
    let mut new_lines = LineEnds {
        source: after,
        limit: new.end,
        end: new.start,
    };
    for (a, b) in edits {
        if a.end > old.end
            || b.end > new.end
            || a.start < old.start
            || b.start < new.start
            || a.start > a.end
            || b.start > b.end
        {
            return Err(INVALID.into());
        }
        let overlaps = lines
            .last()
            .is_some_and(|(x, y)| a.start < x.end || b.start < y.end);
        let (a_start, b_start) = if overlaps {
            let (x, y) = lines.last().ok_or(INVALID)?;
            (x.start, y.start)
        } else {
            let left = (a.start - line_start(before, a.start, old.start)?)
                .max(b.start - line_start(after, b.start, new.start)?);
            (
                a.start
                    .checked_sub(left)
                    .filter(|&start| start >= old.start)
                    .ok_or(INVALID)?,
                b.start
                    .checked_sub(left)
                    .filter(|&start| start >= new.start)
                    .ok_or(INVALID)?,
            )
        };
        let right = (old_lines.at(a.end)? - a.end)
            .max(new_lines.at(b.end)? - b.end)
            .min(old.end - a.end)
            .min(new.end - b.end);
        let (a_end, b_end) = (a.end + right, b.end + right);
        if overlaps
            || lines
                .last()
                .is_some_and(|(x, y)| a_start < x.end || b_start < y.end)
        {
            let (x, y) = lines.last_mut().ok_or(INVALID)?;
            x.end = a_end;
            y.end = b_end;
        } else {
            lines.push((a_start..a_end, b_start..b_end));
        }
    }
    Ok(lines)
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Record<T, P> {
    from: Stamp,
    to: Stamp,
    #[serde(
        deserialize_with = "bounded_hunks",
        bound(deserialize = "T: Deserialize<'de>")
    )]
    text: Vec<LineHunk<T>>,
    project: Sides<P>,
    description: ChangeSet,
    scope: Option<ScopeProof>,
    isolation: Option<IsolationProof>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rewind: Option<RewindPlan>,
}

pub(super) fn encode<'a, P: Serialize>(
    forward: Delta<&str, P>,
    reverse: Delta<&str, P>,
    text: (&'a str, &'a str),
    groups: impl IntoIterator<Item = (AnchoredSpan, AnchoredSpan, &'a [SourceEdit])>,
    header: &[u8],
    anchors: Option<(&Anchors, &Anchors)>,
    rewind: Option<RewindPlan>,
) -> Result<Vec<u8>> {
    let mut hunks = Vec::new();
    let local = header == LOCAL_REVERSIBLE_HEADER;
    for (old, new, edits) in groups {
        let mut remaining = edits;
        for (a, b) in line_edits(text.0, text.1, edits, &old.span, &new.span)? {
            let side = |range: Range<usize>, anchor: &AnchoredSpan, source: &'a str, gap| {
                Ok::<_, String>(LineSide {
                    anchor: anchor.anchor,
                    offset: match anchor.anchor {
                        Anchor::End => anchor.span.end.checked_sub(range.end).ok_or(INVALID)?,
                        _ => range.start.checked_sub(anchor.span.start).ok_or(INVALID)?,
                    },
                    lines: source.get(range).ok_or(INVALID)?,
                    gap,
                })
            };
            let (old, new) = match anchors {
                Some((old, new)) => (
                    old.containing(&a, text.0.len()),
                    new.containing(&b, text.1.len()),
                ),
                None => (old.clone(), new.clone()),
            };
            let mut offsets = Vec::new();
            if local {
                let count = remaining
                    .iter()
                    .take_while(|(x, y)| x.end <= a.end && y.end <= b.end)
                    .count();
                for (x, y) in &remaining[..count] {
                    if x.start < a.start || y.start < b.start {
                        return Err(INVALID.into());
                    }
                    offsets.push(Sides::new(
                        x.start - a.start..x.end - a.start,
                        y.start - b.start..y.end - b.start,
                    ));
                }
                if offsets.is_empty() {
                    return Err(INVALID.into());
                }
                remaining = &remaining[count..];
            }
            hunks.push(LineHunk {
                sides: {
                    let gap = if rewind.is_some() && b.is_empty() {
                        anchors.and_then(|(_, layout)| layout.gap(text.1, b.start))
                    } else {
                        None
                    };
                    Sides::new(side(a, &old, text.0, None)?, side(b, &new, text.1, gap)?)
                },
                edits: offsets,
            });
        }
        if local && !remaining.is_empty() {
            return Err(INVALID.into());
        }
    }
    if hunks.len() > MAX_TEXT_EDITS {
        return Err(INVALID.into());
    }
    let rewind = rewind.filter(|_| {
        !hunks.is_empty()
            && hunks.iter().all(|hunk| {
                let side = &hunk.sides.after;
                if side.lines.is_empty() {
                    side.gap.is_some()
                } else {
                    !matches!(side.anchor, Anchor::Document | Anchor::End)
                }
            })
    });
    let record = Record {
        from: forward.from,
        to: forward.to,
        text: hunks,
        project: Sides::new(reverse.project, forward.project),
        description: forward.description,
        scope: forward.scope,
        isolation: forward.isolation,
        rewind,
    };
    let data = compressed::encode_value(&record, limits()).map_err(|error| error.to_string())?;
    let mut bytes = Vec::with_capacity(header.len() + data.len());
    bytes.extend_from_slice(header);
    bytes.extend(data);
    Ok(bytes)
}

pub(super) fn decode<P: serde::de::DeserializeOwned>(
    bytes: &[u8],
    header: &[u8],
) -> Result<Record<String, P>> {
    compressed::decode_value(bytes.strip_prefix(header).ok_or(INVALID)?, limits())
        .map_err(|error| error.to_string())
}

impl<P> Record<String, P> {
    pub(super) fn uses_proof(&self) -> bool {
        self.isolation.is_some()
            || self.text.iter().any(|hunk| {
                [hunk.sides.before.anchor, hunk.sides.after.anchor]
                    .iter()
                    .any(|anchor| !matches!(anchor, Anchor::Document | Anchor::End))
            })
    }

    pub(super) fn verify_endpoint(
        &self,
        project: &Project,
        source: &str,
        proof: Option<&Proof>,
        anchors: Option<&Anchors>,
    ) -> std::result::Result<(), ReplayError> {
        if self.text.len() > MAX_TEXT_EDITS {
            return Err(INVALID.into());
        }
        for hunk in &self.text {
            hunk.sides.after.check(project, source, proof, anchors)?;
        }
        Ok(())
    }

    pub(super) fn orient(
        self,
        direction: Direction,
        project: &Project,
        source: &str,
        proof: Option<&Proof>,
        anchors: Option<&Anchors>,
    ) -> std::result::Result<Delta<String, P>, ReplayError> {
        if self.text.len() > MAX_TEXT_EDITS {
            return Err(INVALID.into());
        }
        let (from, to) = Sides::new(self.from, self.to).ordered(direction);
        let mut edits = Vec::with_capacity(self.text.len());
        let (mut local_anchor, mut local_removed, mut local_added) = (None, 0usize, 0usize);
        // Reverse replay uses the same ordered source coordinates. Inversion
        // exchanges the two endpoints while source assembly reads each base once.
        for hunk in self.text {
            let (expected, replacement) = hunk.sides.ordered(direction);
            let start = expected.check(project, source, proof, anchors)?;
            if hunk.edits.is_empty() {
                edits.push(TextEdit {
                    start,
                    removed: expected.lines.len(),
                    insert: replacement.lines,
                });
                continue;
            }
            if expected.anchor != replacement.anchor {
                return Err("Clip history hunk owner changed".into());
            }
            if local_anchor != Some(expected.anchor) {
                local_anchor = Some(expected.anchor);
                local_removed = 0;
                local_added = 0;
            }
            if expected
                .offset
                .checked_sub(local_removed)
                .and_then(|offset| offset.checked_add(local_added))
                != Some(replacement.offset)
            {
                return Err("Clip history hunk endpoints do not align".into());
            }
            local_removed = local_removed
                .checked_add(expected.lines.len())
                .ok_or(INVALID)?;
            local_added = local_added
                .checked_add(replacement.lines.len())
                .ok_or(INVALID)?;
            if edits
                .len()
                .checked_add(hunk.edits.len())
                .is_none_or(|count| count > MAX_TEXT_EDITS)
            {
                return Err(INVALID.into());
            }
            let (mut old_cursor, mut new_cursor) = (0, 0);
            for pair in hunk.edits {
                let (old, new) = pair.ordered(direction);
                let old_retained = expected.lines.get(old_cursor..old.start).ok_or(INVALID)?;
                let new_retained = replacement
                    .lines
                    .get(new_cursor..new.start)
                    .ok_or(INVALID)?;
                if old_retained != new_retained {
                    return Err("Clip history hunk retained lines disagree".into());
                }
                expected.lines.get(old.clone()).ok_or(INVALID)?;
                let insert = replacement
                    .lines
                    .get(new.clone())
                    .ok_or(INVALID)?
                    .to_owned();
                edits.push(TextEdit {
                    start: start.checked_add(old.start).ok_or(INVALID)?,
                    removed: old.len(),
                    insert,
                });
                old_cursor = old.end;
                new_cursor = new.end;
            }
            if expected.lines.get(old_cursor..) != replacement.lines.get(new_cursor..) {
                return Err("Clip history hunk trailing lines disagree".into());
            }
        }
        let scope = self.scope.map(|mut scope| {
            if direction == Direction::Reverse {
                std::mem::swap(&mut scope.from, &mut scope.to);
            }
            scope
        });
        let project = self.project.ordered(direction).1;
        Ok(Delta {
            from,
            to,
            text: edits,
            project,
            description: self.description,
            scope,
            isolation: self.isolation.map(|mut isolation| {
                isolation.append = direction == Direction::Forward;
                isolation
            }),
        })
    }

    pub(super) fn result_stamp(&self) -> Stamp {
        self.to
    }

    pub(super) fn typed_endpoint(self) -> P {
        self.project.after
    }

    pub(super) fn isolation(&self) -> Option<IsolationProof> {
        self.isolation
    }
}

impl Record<String, ProjectEdit> {
    pub(super) fn can_rewind(&self) -> bool {
        self.rewind.is_some()
    }

    pub(super) fn rewind(
        self,
        project: &Project,
        source: &str,
        reader: &OwnedEditSession,
    ) -> std::result::Result<(Project, Vec<TextEdit<String>>), ReplayError> {
        let plan = self.rewind.ok_or(INVALID)?;
        let anchors = Anchors::new(project, reader);
        let edits = self
            .text
            .into_iter()
            .map(|hunk| {
                let expected = hunk.sides.after;
                let start = if expected.lines.is_empty() {
                    expected
                        .gap
                        .as_ref()
                        .and_then(|gap| gap.position(&anchors, source))
                } else {
                    anchors.locate(expected.anchor).and_then(|i| {
                        let span = &anchors.ordered[i].span;
                        let start = span.start.checked_add(expected.offset)?;
                        let end = start.checked_add(expected.lines.len())?;
                        (end <= span.end && source.get(start..end) == Some(expected.lines.as_str()))
                            .then_some(start)
                    })
                }
                .ok_or(ReplayError::BaseChanged)?;
                Ok(TextEdit {
                    start,
                    removed: expected.lines.len(),
                    insert: hunk.sides.before.lines,
                })
            })
            .collect::<std::result::Result<_, ReplayError>>()?;
        let next = self.project.before.rewind(project, plan)?;
        Ok((next, edits))
    }
}

impl LineSide<String> {
    fn check(
        &self,
        project: &Project,
        source: &str,
        proof: Option<&Proof>,
        anchors: Option<&Anchors>,
    ) -> std::result::Result<usize, ReplayError> {
        let span = self
            .anchor
            .span(project, proof, anchors, source.len())
            .ok_or(ReplayError::BaseChanged)?;
        let start = match self.anchor {
            Anchor::End => span
                .end
                .checked_sub(self.offset)
                .and_then(|end| end.checked_sub(self.lines.len())),
            _ => span.start.checked_add(self.offset),
        }
        .ok_or(INVALID)?;
        let end = start
            .checked_add(self.lines.len())
            .filter(|&end| end <= span.end)
            .ok_or(INVALID)?;
        if source.get(start..end) != Some(self.lines.as_str()) {
            return Err(ReplayError::BaseChanged);
        }
        Ok(start)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(bytes: &[u8]) -> Record<String, ProjectEdit> {
        decode(bytes, HEADER).unwrap()
    }

    fn reencode(record: &Record<String, ProjectEdit>) -> Vec<u8> {
        let mut bytes = HEADER.to_vec();
        bytes.extend(compressed::encode_value(record, limits()).unwrap());
        bytes
    }

    #[test]
    fn a_line_changed_in_two_places_is_written_once_per_side() {
        let before = "unrelated\r\n    @2 [C4 G4] q // café\r\nnext";
        let after = "unrelated\r\n    @2 [D4 A4] q // café\r\nnext";
        let edits = source_edits(before, after);
        let lines =
            line_edits(before, after, &edits, &(0..before.len()), &(0..after.len())).unwrap();
        assert_eq!(lines.len(), 1);
        assert_eq!(&before[lines[0].0.clone()], "    @2 [C4 G4] q // café\r\n");
        assert_eq!(&after[lines[0].1.clone()], "    @2 [D4 A4] q // café\r\n");
    }

    #[test]
    fn anchored_multiline_changes_restore_crlf_and_an_unterminated_end() {
        let before =
            "// preface\r\n@clip one | length: 1q\r\n// retained\r\n@clip two | length: 1q";
        let after =
            "// preface\r\n@clip one | length: 2q\r\n// retained\r\n@clip three | length: 1q\r\n";
        let old = OwnedEditSession::open(before, Default::default()).unwrap();
        let new = OwnedEditSession::open(after, Default::default()).unwrap();
        let encoded = super::super::edit_with_ranges(
            (old.project(), before),
            (new.project(), after),
            &source_edits(before, after),
            Some((&old, &new)),
        )
        .unwrap();
        let row = record(&encoded.bytes);
        assert_eq!(row.text.len(), 2);
        let changed = &row.text[0].sides;
        assert!(matches!(
            changed.before.anchor,
            Anchor::Clip { slot: 0, .. }
        ));
        assert_eq!(changed.before.offset, 0);
        assert_eq!(changed.before.lines, "@clip one | length: 1q\r\n");
        assert_eq!(changed.after.lines, "@clip one | length: 2q\r\n");
        assert!(row.text[1].sides.after.lines.ends_with("\r\n"));
        assert!(!row.text[1].sides.before.lines.ends_with('\n'));
        let mut project = old.project().clone();
        let mut text = before.to_owned();
        for (direction, expected) in [(Direction::Forward, after), (Direction::Reverse, before)] {
            apply_cached(
                &encoded.bytes,
                direction,
                &mut project,
                &mut text,
                &mut None,
            )
            .unwrap();
            assert_eq!(text, expected);
        }
        assert_eq!(&project, old.project());
    }

    #[test]
    fn malformed_lines_and_offsets_leave_both_document_representations_unchanged() {
        let base = "@clip first | length: 1q\r\n";
        let next = "@clip first | length: 2q\r\n";
        let old = oc_dsl::authored::parse(base).unwrap();
        let new = oc_dsl::authored::parse(next).unwrap();
        let edit = super::super::edit_with_ranges(
            (&old, base),
            (&new, next),
            &source_edits(base, next),
            None,
        )
        .unwrap();
        let mut bad_source = record(&edit.bytes);
        bad_source.text[0].sides.before.lines = base.replace("\r\n", "\n");
        let mut bad_offset = record(&edit.bytes);
        bad_offset.text[0].sides.before.offset = usize::MAX;
        let mut bad_result = record(&edit.bytes);
        bad_result.to[0] ^= 1;
        for damaged in [bad_source, bad_offset, bad_result] {
            let (mut project, mut text) = (old.clone(), base.to_owned());
            assert!(
                apply_cached(
                    &reencode(&damaged),
                    Direction::Forward,
                    &mut project,
                    &mut text,
                    &mut None
                )
                .is_err()
            );
            assert_eq!((&project, text.as_str()), (&old, base));
        }
        let (mut project, mut text) = (old.clone(), base.replace("\r\n", "\n"));
        assert!(
            apply_cached(
                &edit.bytes,
                Direction::Forward,
                &mut project,
                &mut text,
                &mut None
            )
            .is_err()
        );
        assert_eq!(text, "@clip first | length: 1q\n");
    }

    #[test]
    fn an_overfull_hunk_list_is_rejected_during_decoding() {
        let project = Project::default();
        let edit = super::super::edit_with_ranges(
            (&project, "// one"),
            (&project, "// two"),
            &[(3..6, 3..6)],
            None,
        )
        .unwrap();
        let mut row = record(&edit.bytes);
        let one = serde_json::to_vec(&row.text[0]).unwrap();
        row.text
            .resize_with(MAX_TEXT_EDITS + 1, || serde_json::from_slice(&one).unwrap());
        let error = decode::<ProjectEdit>(&reencode(&row), HEADER)
            .err()
            .unwrap();
        assert!(error.contains("line hunk limit"), "{error}");
    }
}
