//! Persistent integrity stamps for exact source and authored identities.
use super::{INVALID, Result, Stamp, subtrees::EditedDeclaration, users::Users};
use oc_dsl::{
    authored::{
        Bus, ClipContent, ClipDefinition, EditOwner, Effect, OwnedEditSession, PlacedContent,
        PlacementId, Project, TrackRow,
    },
    change::{ChangeSet, describe_authored_edit},
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeSet, HashMap},
    io::{BufWriter, Write},
    ops::Range,
    sync::Arc,
};

struct HashWriter(Sha256);

impl Write for HashWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        #[cfg(test)]
        probe::typed_bytes(bytes.len());
        self.0.update(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Size {
    bytes: usize,
    utf16: usize,
}

#[derive(Debug)]
struct Node {
    digest: Stamp,
    size: Size,
    count: usize,
    children: Option<(Arc<Self>, Arc<Self>)>,
}

impl Node {
    fn leaf(digest: Stamp, size: Size) -> Arc<Self> {
        Arc::new(Self {
            digest,
            size,
            count: 1,
            children: None,
        })
    }

    fn branch(left: Arc<Self>, right: Arc<Self>) -> Arc<Self> {
        let mut digest = Sha256::new();
        digest.update(b"branch");
        digest.update(left.digest);
        digest.update(right.digest);
        Arc::new(Self {
            digest: digest.finalize().into(),
            size: Size {
                bytes: left.size.bytes + right.size.bytes,
                utf16: left.size.utf16 + right.size.utf16,
            },
            count: left.count + right.count,
            children: Some((left, right)),
        })
    }

    fn build(leaves: &[Arc<Self>]) -> Arc<Self> {
        match leaves {
            [leaf] => Arc::clone(leaf),
            _ => {
                let (left, right) = leaves.split_at(leaves.len() / 2);
                Self::branch(Self::build(left), Self::build(right))
            }
        }
    }

    fn replace(&self, index: usize, leaf: Arc<Self>) -> Arc<Self> {
        let Some((left, right)) = &self.children else {
            return leaf;
        };
        if index < left.count {
            Self::branch(left.replace(index, leaf), Arc::clone(right))
        } else {
            Self::branch(Arc::clone(left), right.replace(index - left.count, leaf))
        }
    }

    fn range(&self, index: usize) -> Range<usize> {
        fn start_and_len(node: &Node, index: usize) -> (usize, usize) {
            let Some((left, right)) = &node.children else {
                return (0, node.size.bytes);
            };
            if index < left.count {
                start_and_len(left, index)
            } else {
                let (start, len) = start_and_len(right, index - left.count);
                (left.size.bytes + start, len)
            }
        }
        let (start, len) = start_and_len(self, index);
        start..start + len
    }

    fn same_except(a: &Arc<Self>, b: &Arc<Self>, indices: &[usize], start: usize) -> bool {
        if Arc::ptr_eq(a, b) {
            return true;
        }
        if indices.is_empty() {
            return false;
        }
        match (&a.children, &b.children) {
            (Some((al, ar)), Some((bl, br))) => {
                let middle = start + al.count;
                let (left, right) = indices.split_at(indices.partition_point(|&i| i < middle));
                Self::same_except(al, bl, left, start) && Self::same_except(ar, br, right, middle)
            }
            (None, None) => indices == [start],
            _ => false,
        }
    }
}

fn source_leaf(text: &str) -> Arc<Node> {
    #[cfg(test)]
    probe::source_bytes(text.len());
    let mut digest = Sha256::new();
    digest.update(b"source");
    digest.update((text.len() as u64).to_le_bytes());
    digest.update(text);
    let utf16 = if text.is_ascii() {
        text.len()
    } else {
        text.encode_utf16().count()
    };
    Node::leaf(
        digest.finalize().into(),
        Size {
            bytes: text.len(),
            utf16,
        },
    )
}

// Lengths and tags delimit each identity's owner and the ordered child lists.
// Reference identities also affect replay, even when the spelling is unchanged.
struct Ids(Sha256);

impl Ids {
    fn tag(&mut self, tag: u8) {
        self.0.update([tag]);
    }

    fn number(&mut self, id: u64) {
        self.0.update(id.to_le_bytes());
    }

    fn count(&mut self, count: usize) {
        self.number(count as u64);
    }

    fn effects(&mut self, effects: &[Effect]) {
        self.count(effects.len());
        for effect in effects {
            self.number(effect.id.0);
        }
    }

    fn clip(&mut self, clip: &ClipDefinition) {
        self.number(clip.id.0);
        match &clip.content {
            ClipContent::Instrument(clip) => {
                self.tag(0);
                self.count(clip.instruments.len());
                for part in &clip.instruments {
                    self.number(part.id.0);
                    self.count(part.events.len());
                    for event in &part.events {
                        self.number(event.id.0);
                    }
                }
                self.count(clip.outputs.len());
                for output in &clip.outputs {
                    self.number(output.id.0);
                    self.number(output.instrument.0);
                }
            }
            ClipContent::Automation(clip) => {
                self.tag(1);
                self.count(clip.points.len());
                for point in &clip.points {
                    self.number(point.id.0);
                }
            }
            ClipContent::Sample(_) => self.tag(2),
        }
    }

    fn track(&mut self, track: &TrackRow) {
        self.number(track.id.0);
        self.count(track.placements.len());
        for placement in &track.placements {
            self.number(placement.id.0);
            match &placement.content {
                PlacedContent::Shared(clip) => {
                    self.tag(0);
                    // Zero is reserved and cannot be assigned to a clip.
                    self.number(clip.id.map_or(0, |id| id.0));
                }
                PlacedContent::Inline(clip) => {
                    self.tag(1);
                    self.clip(clip);
                }
            }
        }
    }
}

fn identity_leaf(domain: &[u8], write: impl FnOnce(&mut Ids)) -> Arc<Node> {
    #[cfg(test)]
    probe::identity_owner();
    let mut ids = Ids(Sha256::new());
    ids.0.update(b"identity");
    ids.0.update(domain);
    write(&mut ids);
    Node::leaf(ids.0.finalize().into(), Size::default())
}

fn track_leaf(track: &TrackRow) -> Arc<Node> {
    identity_leaf(b"track", |ids| ids.track(track))
}

fn clip_leaf(clip: &ClipDefinition) -> Arc<Node> {
    identity_leaf(b"clip", |ids| ids.clip(clip))
}

fn bus_leaf(bus: &Bus) -> Arc<Node> {
    identity_leaf(b"bus", |ids| {
        ids.number(bus.id.0);
        ids.effects(&bus.effects);
    })
}

fn identity_tree(project: &Project) -> Arc<Node> {
    let mut leaves = Vec::new();
    leaves.extend(project.tracks.iter().map(|track| track_leaf(track)));
    leaves.extend(project.clips.iter().map(|clip| clip_leaf(clip)));
    leaves.extend(project.presets.iter().map(|preset| {
        identity_leaf(b"preset", |ids| {
            ids.number(preset.id.0);
            ids.count(preset.effects.len());
            for group in &preset.effects {
                ids.effects(&group.chain);
            }
        })
    }));
    leaves.extend(project.buses.iter().map(|bus| bus_leaf(bus)));
    leaves.extend(project.placement_groups.iter().map(|group| {
        identity_leaf(b"group", |ids| {
            ids.number(group.id.0);
            ids.count(group.members.len());
            for id in &group.members {
                ids.number(id.0);
            }
        })
    }));
    leaves.push(identity_leaf(b"master", |ids| {
        ids.tag(u8::from(project.master.is_some()));
        if let Some(master) = &project.master {
            ids.effects(&master.effects);
        }
    }));
    Node::build(&leaves)
}

#[derive(Debug)]
struct OriginalPlacement {
    ordinal: usize,
    row: usize,
    slot: usize,
}

#[derive(Debug)]
struct Layout {
    placements: HashMap<PlacementId, OriginalPlacement>,
    tracks: Vec<usize>,
    clips: Vec<usize>,
    buses: Vec<usize>,
    bus_start: usize,
    clip_by_name: HashMap<String, usize>,
}

fn row_references(row: &TrackRow, clips: &HashMap<String, usize>) -> BTreeSet<usize> {
    row.placements
        .iter()
        .filter_map(|placement| match &placement.content {
            PlacedContent::Shared(reference) => clips.get(&reference.name).copied(),
            PlacedContent::Inline(_) => None,
        })
        .collect()
}

impl Layout {
    fn new(project: &Project, reader: &OwnedEditSession, ranges: &[Range<usize>]) -> Option<Self> {
        let find = |owner| {
            let span = reader.owner_range(owner)?;
            let index = ranges
                .binary_search_by_key(&span.start, |range| range.start)
                .ok()?;
            (ranges[index] == span).then_some(index)
        };
        let tracks = (0..project.tracks.len())
            .map(|row| find(EditOwner::Track(row)))
            .collect::<Option<_>>()?;
        let clips = (0..project.clips.len())
            .map(|slot| find(EditOwner::Clip(slot)))
            .collect::<Option<_>>()?;
        let clip_by_name = project
            .clips
            .iter()
            .enumerate()
            .map(|(slot, clip)| (clip.name.clone(), slot))
            .collect();
        Some(Self {
            placements: HashMap::new(),
            tracks,
            clips,
            buses: (0..project.buses.len())
                .map(|i| find(EditOwner::Bus(i)))
                .collect::<Option<_>>()?,
            bus_start: project.tracks.len() + project.clips.len() + project.presets.len(),
            clip_by_name,
        })
    }

    fn slots(&self, owner: EditOwner) -> Option<(usize, usize)> {
        match owner {
            EditOwner::Bus(i) => Some((*self.buses.get(i)?, self.bus_start + i)),
            EditOwner::Track(row) => Some((*self.tracks.get(row)?, row)),
            EditOwner::Clip(slot) => Some((*self.clips.get(slot)?, self.tracks.len() + slot)),
            EditOwner::Tracks(..) => None,
        }
    }

    fn index_rows(&mut self, project: &Project) -> Option<Users> {
        let mut users = vec![Vec::new(); project.clips.len()];
        for (row, track) in project.tracks.iter().enumerate() {
            for (slot, placement) in track.placements.iter().enumerate() {
                let ordinal = self.placements.len();
                if self
                    .placements
                    .insert(placement.id, OriginalPlacement { ordinal, row, slot })
                    .is_some()
                {
                    return None;
                }
            }
            for clip in row_references(track, &self.clip_by_name) {
                users[clip].push(row);
            }
        }
        Users::new(project.tracks.len(), &users)
    }

    fn clip_leaf(&self, slot: usize, clip: &ClipDefinition) -> Option<Arc<Node>> {
        (self.clip_by_name.get(&clip.name) == Some(&slot)).then(|| clip_leaf(clip))
    }
}

/// An immutable receipt for the active reader's exact source and the session's
/// typed identities. An edit shares every untouched branch with its base.
#[derive(Clone, Debug)]
pub(in crate::state::clip_document) struct Proof {
    source: Arc<Node>,
    identities: Arc<Node>,
    layout: Arc<Layout>,
    users: Users,
    transfers: Users,
    reader: Option<OwnedEditSession>,
}

impl Proof {
    pub(in crate::state::clip_document) fn new(
        project: &Project,
        reader: &OwnedEditSession,
    ) -> Option<Self> {
        if project.tracks.len() != reader.project().tracks.len()
            || project.clips.len() != reader.project().clips.len()
        {
            return None;
        }
        let text = reader.text();
        let ranges: Vec<_> = reader.declaration_ranges().collect();
        let mut layout = Layout::new(project, reader, &ranges)?;
        let users = layout.index_rows(project)?;
        let transfers = Users::empty(project.tracks.len(), layout.placements.len())?;
        let layout = Arc::new(layout);
        let mut end = 0;
        let mut leaves = Vec::with_capacity(ranges.len().max(1));
        for range in ranges {
            if range.start != end {
                return None;
            }
            end = range.end;
            leaves.push(source_leaf(text.get(range)?));
        }
        if end != text.len() {
            return None;
        }
        if leaves.is_empty() {
            leaves.push(source_leaf(""));
        }
        Some(Self {
            source: Node::build(&leaves),
            identities: identity_tree(project),
            layout,
            users,
            transfers,
            reader: Some(reader.clone()),
        })
    }

    pub(in crate::state::clip_document) fn revise(
        &self,
        project: &Project,
        old_reader: &OwnedEditSession,
        new_reader: &OwnedEditSession,
        owner: EditOwner,
    ) -> Option<Self> {
        let parts = self.refreshed_parts(project, old_reader, new_reader, owner)?;
        let mut proof = self.clone();
        proof.bind_refresh(project, new_reader, owner)?;
        for (part, new) in parts {
            let ids = match part {
                EditOwner::Bus(i) => bus_leaf(project.buses.get(i)?),
                EditOwner::Track(row) => {
                    let old = old_reader.project().tracks.get(row)?;
                    let new = project.tracks.get(row)?;
                    proof.revise_track(row, old, new)
                }
                EditOwner::Clip(slot) => self.layout.clip_leaf(slot, project.clips.get(slot)?)?,
                EditOwner::Tracks(..) => return None,
            };
            proof.replace(part, new_reader.text().get(new)?, ids)?;
        }
        Some(proof)
    }

    pub(super) fn reader(&self) -> Option<&OwnedEditSession> {
        self.reader.as_ref()
    }

    pub(in crate::state::clip_document) fn attach_replay(
        &self,
        replay: &super::LocalSource,
        project: &Project,
        old_reader: &OwnedEditSession,
        new_reader: &OwnedEditSession,
        owner: EditOwner,
    ) -> Option<Self> {
        if replay.owner != owner || !replay.base.as_ref()?.same_snapshot(old_reader) {
            return None;
        }
        let parts = self.refreshed_parts(project, old_reader, new_reader, owner)?;
        if parts.len() != replay.fragments.len()
            || replay.proof.source_len() != new_reader.text().len()
            || !parts
                .into_iter()
                .zip(&replay.fragments)
                .all(|((_, range), fragment)| {
                    new_reader.text().get(range) == Some(fragment.as_str())
                })
        {
            return None;
        }
        let mut proof = replay.proof.clone();
        proof.bind_refresh(project, new_reader, owner)?;
        Some(proof)
    }

    fn refreshed_parts(
        &self,
        project: &Project,
        old_reader: &OwnedEditSession,
        new_reader: &OwnedEditSession,
        owner: EditOwner,
    ) -> Option<Vec<(EditOwner, Range<usize>)>> {
        if !self.reader.as_ref()?.same_snapshot(old_reader)
            || !new_reader.refreshed_from(old_reader, owner)
        {
            return None;
        }
        // A new placement identity requires a fresh layout.
        if let EditOwner::Track(row) = owner
            && project
                .tracks
                .get(row)?
                .placements
                .iter()
                .any(|p| !self.layout.placements.contains_key(&p.id))
        {
            return None;
        }
        let (mut old_end, mut new_end) = (0, 0);
        let mut parts = self.source_parts(owner)?;
        for (part, old) in &mut parts {
            let new = new_reader.owner_range(*part)?;
            if old.start.checked_sub(old_end)? != new.start.checked_sub(new_end)? {
                return None;
            }
            old_end = old.end;
            new_end = new.end;
            *old = new;
        }
        (self.source_len().checked_sub(old_end)? == new_reader.text().len().checked_sub(new_end)?)
            .then_some(parts)
    }

    fn bind_refresh(
        &mut self,
        project: &Project,
        reader: &OwnedEditSession,
        owner: EditOwner,
    ) -> Option<()> {
        if matches!(owner, EditOwner::Tracks(..)) {
            let (row, slot) = reader.transfer_destination()?;
            let id = project.tracks.get(row)?.placements.get(slot)?.id;
            let key = self.layout.placements.get(&id)?;
            self.transfers.transfer(key.ordinal, key.row, row);
        }
        self.reader = Some(reader.clone());
        Some(())
    }

    pub(in crate::state::clip_document) fn range(&self, owner: EditOwner) -> Option<Range<usize>> {
        Some(self.source.range(self.layout.slots(owner)?.0))
    }

    /// The declaration spans covered by the proof, in source order.
    pub(in crate::state::clip_document) fn ranges(
        &self,
        owner: EditOwner,
    ) -> Option<Vec<Range<usize>>> {
        Some(
            self.source_parts(owner)?
                .into_iter()
                .map(|(_, range)| range)
                .collect(),
        )
    }

    fn parts(owner: EditOwner) -> Option<[Option<EditOwner>; 2]> {
        Some(match owner {
            EditOwner::Tracks(a, b) if a < b => {
                [Some(EditOwner::Track(a)), Some(EditOwner::Track(b))]
            }
            EditOwner::Tracks(..) => return None,
            _ => [Some(owner), None],
        })
    }

    fn source_parts(&self, owner: EditOwner) -> Option<Vec<(EditOwner, Range<usize>)>> {
        let mut parts = Self::parts(owner)?
            .into_iter()
            .flatten()
            .map(|owner| Some((owner, self.range(owner)?)))
            .collect::<Option<Vec<_>>>()?;
        parts.sort_unstable_by_key(|(_, range)| range.start);
        Some(parts)
    }

    pub(in crate::state::clip_document) fn same_except(
        &self,
        other: &Self,
        owner: EditOwner,
    ) -> bool {
        if !Arc::ptr_eq(&self.layout, &other.layout) {
            return false;
        }
        let indices = || {
            let [first, second] = Self::parts(owner)?;
            let (a, x) = self.layout.slots(first?)?;
            Some(if let Some(second) = second {
                let (b, y) = self.layout.slots(second)?;
                ([a.min(b), a.max(b)], [x.min(y), x.max(y)], 2)
            } else {
                ([a, a], [x, x], 1)
            })
        };
        indices().is_some_and(|(source, ids, n)| {
            Node::same_except(&self.source, &other.source, &source[..n], 0)
                && Node::same_except(&self.identities, &other.identities, &ids[..n], 0)
        })
    }

    pub(in crate::state::clip_document) fn same_source(&self, other: &Self) -> bool {
        self.source.size.bytes == other.source.size.bytes
            && self.source.digest == other.source.digest
    }

    pub(in crate::state::clip_document) fn source_key(&self) -> [u8; 32] {
        self.source.digest
    }

    fn owner_stamp(&self, owner: EditOwner, value: &impl Serialize) -> Result<Stamp> {
        let mut digest = Sha256::new();
        digest.update(b"oc-clip-history-v4");
        digest.update(self.source.digest);
        digest.update(self.identities.digest);
        let (tag, slot) = match owner {
            EditOwner::Bus(i) => (3, i),
            EditOwner::Track(row) => (0, row),
            EditOwner::Clip(slot) => (1, slot),
            EditOwner::Tracks(first, second) if first < second => {
                digest.update((second as u64).to_le_bytes());
                (2, first)
            }
            EditOwner::Tracks(..) => return Err(INVALID.into()),
        };
        digest.update([tag]);
        digest.update((slot as u64).to_le_bytes());
        // The typed patch also commits the declaration's exact wire values.
        // Semantic equality can hide signed zero and position spellings.
        let mut writer = HashWriter(digest);
        {
            let mut buffer = BufWriter::new(&mut writer);
            serde_json::to_writer(&mut buffer, value).map_err(|error| error.to_string())?;
            buffer.flush().map_err(|error| error.to_string())?;
        }
        Ok(writer.0.finalize().into())
    }

    pub(super) fn project_stamp(&self, project: &Project, owner: EditOwner) -> Result<Stamp> {
        match owner {
            EditOwner::Track(row) => {
                self.owner_stamp(owner, project.tracks.get(row).ok_or(INVALID)?)
            }
            EditOwner::Bus(i) => self.owner_stamp(owner, project.buses.get(i).ok_or(INVALID)?),
            EditOwner::Clip(slot) => {
                self.owner_stamp(owner, project.clips.get(slot).ok_or(INVALID)?)
            }
            EditOwner::Tracks(a, b) => self.owner_stamp(
                owner,
                &(
                    project.tracks.get(a).ok_or(INVALID)?,
                    project.tracks.get(b).ok_or(INVALID)?,
                ),
            ),
        }
    }

    pub(super) fn edited_stamp(&self, edited: &EditedDeclaration) -> Result<Stamp> {
        match edited {
            EditedDeclaration::Bus(index, bus) => self.owner_stamp(EditOwner::Bus(*index), bus),
            EditedDeclaration::Track(row, track) => self.owner_stamp(EditOwner::Track(*row), track),
            EditedDeclaration::Clip(slot, clip) => self.owner_stamp(EditOwner::Clip(*slot), clip),
            EditedDeclaration::Tracks(a, b, [first, second]) => {
                self.owner_stamp(EditOwner::Tracks(*a, *b), &(first, second))
            }
        }
    }

    pub(super) fn source_len(&self) -> usize {
        self.source.size.bytes
    }

    pub(in crate::state::clip_document) fn utf16_at(
        &self,
        source: &str,
        byte: usize,
    ) -> Option<usize> {
        if source.len() != self.source_len() || !source.is_char_boundary(byte) {
            return None;
        }
        let mut node = &*self.source;
        let mut offset = Size::default();
        while let Some((left, right)) = &node.children {
            let end = offset.bytes + left.size.bytes;
            if byte < end {
                node = left;
            } else if byte == end {
                return Some(offset.utf16 + left.size.utf16);
            } else {
                offset.bytes = end;
                offset.utf16 += left.size.utf16;
                node = right;
            }
        }
        let units = if byte == offset.bytes + node.size.bytes {
            node.size.utf16
        } else {
            source.get(offset.bytes..byte)?.encode_utf16().count()
        };
        Some(offset.utf16 + units)
    }

    /// Jump directly to the declaration containing a UTF-16 offset.
    /// The caller may already have advanced inside it for a previous edit.
    pub(in crate::state::clip_document) fn utf16_cursor(
        &self,
        units: usize,
    ) -> Option<(usize, usize)> {
        let mut node = &*self.source;
        if units > node.size.utf16 {
            return None;
        }
        let mut offset = Size::default();
        while let Some((left, right)) = &node.children {
            if units < offset.utf16 + left.size.utf16 {
                node = left;
            } else {
                offset.bytes += left.size.bytes;
                offset.utf16 += left.size.utf16;
                node = right;
            }
        }
        Some((offset.utf16, offset.bytes))
    }

    fn replace(&mut self, owner: EditOwner, text: &str, ids: Arc<Node>) -> Option<()> {
        let (source, identity) = self.layout.slots(owner)?;
        self.source = self.source.replace(source, source_leaf(text));
        self.identities = self.identities.replace(identity, ids);
        Some(())
    }

    pub(in crate::state::clip_document) fn placement_slot(
        &self,
        project: &Project,
        id: PlacementId,
    ) -> Option<(usize, usize)> {
        let key = self.layout.placements.get(&id)?;
        let row = self.transfers.row(key.ordinal).unwrap_or(key.row);
        let placements = &project.tracks.get(row)?.placements;
        // Neighbours may have moved into or out of this row since opening.
        let slot = if placements.get(key.slot).is_some_and(|p| p.id == id) {
            key.slot
        } else {
            placements.iter().position(|p| p.id == id)?
        };
        Some((row, slot))
    }

    pub(in crate::state::clip_document) fn clip_user_rows(&self, slot: usize) -> Option<usize> {
        self.layout.clips.get(slot)?;
        Some(self.users.query(slot, 0).1)
    }

    pub(in crate::state::clip_document) fn referencing_rows(
        &self,
        clip: usize,
    ) -> Option<Vec<usize>> {
        self.layout.clips.get(clip)?;
        Some(self.users.query(clip, usize::MAX).0)
    }

    pub(in crate::state::clip_document) fn clip_slot_for_name(&self, name: &str) -> Option<usize> {
        self.layout.clip_by_name.get(name).copied()
    }

    fn revise_track(&mut self, row: usize, old: &TrackRow, new: &TrackRow) -> Arc<Node> {
        let clips = &self.layout.clip_by_name;
        self.users.update(
            row,
            &row_references(old, clips),
            &row_references(new, clips),
        );
        track_leaf(new)
    }

    pub(super) fn replay(
        &self,
        project: &Project,
        edited: &EditedDeclaration,
        text: &[String],
    ) -> Option<Self> {
        let parts = self.source_parts(edited.owner())?;
        if parts.len() != text.len() {
            return None;
        }
        let mut proof = self.clone();
        proof.reader = None;
        for ((part, _), text) in parts.into_iter().zip(text) {
            let ids = match (part, edited) {
                (EditOwner::Bus(_), EditedDeclaration::Bus(_, bus)) => bus_leaf(bus),
                (EditOwner::Track(row), _) => {
                    proof.revise_track(row, project.tracks.get(row)?, edited.track(row)?)
                }
                (EditOwner::Clip(slot), EditedDeclaration::Clip(_, clip)) => {
                    self.layout.clip_leaf(slot, clip)?
                }
                _ => return None,
            };
            proof.replace(part, text, ids)?;
        }
        Some(proof)
    }

    pub(in crate::state::clip_document) fn describe(
        &self,
        a: &Project,
        b: &Project,
        owner: EditOwner,
    ) -> Option<ChangeSet> {
        describe_authored_edit(a, b, owner, |slot, limit| {
            Some(self.users.query(slot, limit))
        })
    }
}

#[test]
fn scoped_row_and_bus_summaries_preserve_authored_precedence() {
    use oc_dsl::change::Change;

    let source = concat!(
        "@clip seed | length: 1q\n",
        "@bus mix\n",
        "@track first\n  clip: seed [0 - 1]\n",
        "@track second\n  clip: seed [1 - 2]\n",
    );
    let reader = OwnedEditSession::open(source, Default::default()).unwrap();
    let before = reader.project();
    let proof = Proof::new(before, &reader).unwrap();
    let expect = |after: &Project, owner, changes| {
        let expected = ChangeSet { changes, more: 0 };
        assert_eq!(proof.describe(before, after, owner), Some(expected.clone()));
        assert_eq!(super::super::changes(before, after), expected);
    };

    let mut after = before.clone();
    after.tracks[0].make_mut().muted = true;
    expect(
        &after,
        EditOwner::Track(0),
        vec![Change::TrackChanged {
            track: "first".into(),
        }],
    );
    after.tracks[0].make_mut().placements[0].muted = true;
    after.tracks[1].make_mut().name = "renamed".into();
    expect(
        &after,
        EditOwner::Tracks(0, 1),
        vec![
            Change::TrackRemoved {
                track: "second".into(),
            },
            Change::ClipsEdited {
                track: "first".into(),
                span: None,
            },
            Change::TrackAdded {
                track: "renamed".into(),
            },
        ],
    );

    let mut after = before.clone();
    after.buses[0].make_mut().muted = true;
    expect(
        &after,
        EditOwner::Bus(0),
        vec![Change::BusChanged { bus: "mix".into() }],
    );
}

#[test]
fn scoped_shared_clip_summary_caps_distinct_rows_in_authored_order() {
    use oc_dsl::change::{Change, MAX_CHANGES};
    use std::fmt::Write as _;

    let mut source = String::from("@clip seed | length: 1q\n@track untouched\n");
    let count = MAX_CHANGES + 2;
    for row in (0..count).rev() {
        writeln!(
            source,
            "@track row{row}\n  clip: seed [0 - 1], mute\n  clip: seed [1 - 2]"
        )
        .unwrap();
    }
    let reader = OwnedEditSession::open(&source, Default::default()).unwrap();
    let before = reader.project();
    let proof = Proof::new(before, &reader).unwrap();
    let mut after = before.clone();
    after.clips[0].make_mut().color = Some("blue".into());
    let expected = ChangeSet {
        changes: (0..count)
            .rev()
            .take(MAX_CHANGES)
            .map(|row| Change::ClipsEdited {
                track: format!("row{row}"),
                span: None,
            })
            .collect(),
        more: 2,
    };
    assert_eq!(
        proof.describe(before, &after, EditOwner::Clip(0)),
        Some(expected.clone())
    );
    assert_eq!(super::super::changes(before, &after), expected);
}

#[cfg(test)]
pub(super) mod probe {
    use std::cell::Cell;

    thread_local! {
        static WORK: Cell<(usize, usize)> = const { Cell::new((0, 0)) };
        static TYPED_BYTES: Cell<usize> = const { Cell::new(0) };
    }

    pub(in crate::state::clip_document) fn source_bytes(bytes: usize) {
        let (source, owners) = WORK.get();
        WORK.set((source + bytes, owners));
    }

    pub(super) fn identity_owner() {
        let (source, owners) = WORK.get();
        WORK.set((source, owners + 1));
    }

    pub(in crate::state::clip_document) fn take() -> (usize, usize) {
        WORK.replace((0, 0))
    }

    pub(super) fn typed_bytes(bytes: usize) {
        TYPED_BYTES.set(TYPED_BYTES.get() + bytes);
    }

    pub(in crate::state::clip_document) fn take_typed_bytes() -> usize {
        TYPED_BYTES.replace(0)
    }
}
