//! A placement transfer is one publication. Transport its parser slots with
//! its subtree, so groups and inline references remain bound across rows.
use super::*;
use crate::authored::session::TrackMoveSlots;

#[derive(Debug)]
pub(super) struct Transfer {
    previous: Weak<()>,
    rows: [usize; 2],
    slots: TrackMoveSlots,
    changes: [(Range<usize>, Range<usize>); 2],
}

impl Transfer {
    pub(super) fn owner(&self) -> EditOwner {
        EditOwner::Tracks(self.rows[0], self.rows[1])
    }

    pub(super) fn matches(&self, previous: &OwnedEditSession, a: usize, b: usize) -> bool {
        self.rows == [a, b]
            && std::ptr::eq(self.previous.as_ptr(), Arc::as_ptr(&previous.0.identity))
    }
}

pub(super) struct Part {
    pub(super) block: usize,
    pub(super) target: Shared<TrackRow>,
    pub(super) ids: Arc<[usize]>,
}

impl Part {
    pub(super) fn new(snapshot: &Snapshot, row: usize) -> Option<Self> {
        let block = snapshot.owner_block(EditOwner::Track(row))?;
        let source = &snapshot.blocks[block];
        let ids = if source.relocated.is_empty() {
            let entry = &snapshot.index[block];
            (0..source.ids.len())
                .map(|local| entry.location(local, source.ids.len(), &source.extra))
                .collect::<Option<Vec<_>>>()?
                .into()
        } else {
            Arc::clone(&source.relocated)
        };
        Some(Self {
            block,
            target: snapshot.project.tracks.get(row)?.clone(),
            ids,
        })
    }

    pub(super) fn start(&self, slot: usize) -> Option<usize> {
        let id = if slot == self.target.placements.len() {
            self.target.id.0
        } else {
            self.target.placements.get(slot)?.id.0
        };
        self.ids.iter().position(|v| *v as u64 + 1 == id)
    }
}

pub(super) fn assign(
    fragment: &mut Document<'_>,
    entry: &Entry,
    ids: &[usize],
    expected: Option<(&Project, &TrackRow)>,
) -> Option<()> {
    if fragment.lines.len() != ids.len() {
        return None;
    }
    let map = |id: u64| {
        let index = usize::try_from(id.checked_sub(1)?)
            .ok()?
            .checked_sub(entry.before)?;
        Some((*ids.get(index)? + 1) as u64)
    };
    reindex_track(fragment, map, expected)
}

pub(super) fn reindex_track(
    fragment: &mut Document<'_>,
    map: impl Fn(u64) -> Option<u64>,
    expected: Option<(&Project, &TrackRow)>,
) -> Option<()> {
    let [track] = fragment.project.tracks.as_mut_slice() else {
        return None;
    };
    let track = track.make_mut();
    track.id.0 = map(track.id.0)?;
    for (slot, placement) in track.placements.iter_mut().enumerate() {
        placement.id.0 = map(placement.id.0)?;
        if let PlacedContent::Inline(clip) = &mut placement.content {
            identity::reindex_clip(clip.make_mut(), &map)?;
            if let Some((project, row)) = expected {
                // Reuse only identical inline subtrees, including source spellings
                // that typed equality alone cannot distinguish (e.g. negative zero).
                let content = &row.placements.get(slot)?.content;
                if &placement.content != content {
                    return None;
                }
                let mut retained = placement.clone();
                retained.content = content.clone();
                if serialize_placement(project, placement).ok()?
                    != serialize_placement(project, &retained).ok()?
                {
                    return None;
                }
                placement.content = retained.content;
            }
        }
    }
    Some(())
}

impl OwnedEditSession {
    /// Destination row and slot verified by the most recent two-row transfer.
    /// Resolve the live placement ID there, independently of the parser IDs.
    pub fn transfer_destination(&self) -> Option<(usize, usize)> {
        Some(self.0.transfer.as_ref()?.slots.1)
    }

    /// The removal and insertion slots verified against this exact base.
    pub(in crate::authored) fn transfer_slots_from(
        &self,
        previous: &Self,
        first: usize,
        second: usize,
    ) -> Option<TrackMoveSlots> {
        let transfer = self.0.transfer.as_ref()?;
        transfer
            .matches(previous, first, second)
            .then_some(transfer.slots)
    }

    /// Exact old and new byte ranges of a row in a two-row transfer.
    pub fn track_change(&self, row: usize) -> Option<(Range<usize>, Range<usize>)> {
        let t = self.0.transfer.as_ref()?;
        Some(t.changes[t.rows.iter().position(|&r| r == row)?].clone())
    }

    /// Move one placement between different rows. Slots are the old removal
    /// and new insertion indices. Both edits address the original source in
    /// removal, insertion order. No intermediate reader is published.
    pub fn refresh_track_move(
        &self,
        from: (usize, usize),
        to: (usize, usize),
        changes: [(Range<usize>, &str); 2],
    ) -> Option<Self> {
        if from.0 == to.0 {
            return None;
        }
        for (row, (range, _)) in [from.0, to.0].into_iter().zip(&changes) {
            let owner = self.owner_range(EditOwner::Track(row))?;
            if range.start > range.end || range.start < owner.start || range.end > owner.end {
                return None;
            }
        }
        let mut left = Part::new(&self.0, from.0)?;
        let mut right = Part::new(&self.0, to.0)?;
        let first = left.start(from.1)?;
        let end = left.start(from.1.checked_add(1)?)?;
        let at = right.start(to.1)?;
        if first >= end || end >= left.ids.len() {
            return None;
        }
        let moved = left.target.make_mut().placements.remove(from.1);
        right.target.make_mut().placements.insert(to.1, moved);
        let mut source = left.ids.to_vec();
        let mut dest = right.ids.to_vec();
        dest.splice(at..at, source.drain(first..end));
        left.ids = source.into();
        right.ids = dest.into();
        let [(removed, remainder), (inserted, content)] = changes;
        let [a, b] = [from.0.min(to.0), from.0.max(to.0)];
        let removes_first = left.block < right.block;
        let new_range = |start: usize, len: usize| Some(start..start.checked_add(len)?);
        let shifted = |start: usize, old: &Range<usize>, replacement: &str| {
            start.checked_sub(old.len())?.checked_add(replacement.len())
        };
        let insert_at = if removes_first {
            shifted(inserted.start, &removed, remainder)?
        } else {
            inserted.start
        };
        let remove_at = if removes_first {
            removed.start
        } else {
            shifted(removed.start, &inserted, content)?
        };
        let change_from = (removed.clone(), new_range(remove_at, remainder.len())?);
        let change_to = (inserted.clone(), new_range(insert_at, content.len())?);
        let blocks = [left.block, right.block];
        let final_len = self
            .text()
            .len()
            .checked_sub(removed.len())?
            .checked_add(remainder.len())?
            .checked_sub(inserted.len())?
            .checked_add(content.len())?;
        if final_len > self.0.limits.max_source_bytes() {
            return None;
        }
        // Reserve for both lengths so the private removal buffer can become
        // the final source without reallocating the retained text.
        let intermediate = self.refresh_part(removed, remainder, Some(left), final_len)?;
        let mut next = intermediate.refresh_in_place(
            new_range(insert_at, inserted.len())?,
            content,
            Some(right),
        )?;
        let slots = track_move_slots(self.project(), next.project(), a, b)?;
        if slots != (from, to) {
            return None;
        }
        let snapshot = Arc::get_mut(&mut next.0)?;
        let moved = Arc::make_mut(&mut snapshot.slots.moved);
        for i in blocks {
            for (local, &id) in snapshot.blocks[i].relocated.iter().enumerate() {
                if snapshot.index[i].before + local == id && id < snapshot.index[i].after {
                    moved.remove(&id);
                } else {
                    moved.insert(id, (i, local));
                }
            }
        }
        snapshot.previous = None;
        snapshot.transfer = Some(Transfer {
            previous: Arc::downgrade(&self.0.identity),
            rows: [a, b],
            slots,
            changes: if from.0 == a {
                [change_from, change_to]
            } else {
                [change_to, change_from]
            },
        });
        Some(next)
    }
}
