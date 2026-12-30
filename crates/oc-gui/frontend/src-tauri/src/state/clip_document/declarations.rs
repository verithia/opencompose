//! Order live declaration slots once, without copying names or parser IDs.
//! Shared clip and placement addresses use the existing ownership maps.
use super::ClipSession;
use oc_dsl::authored::{EditOwner, Project};
use std::sync::Arc;

#[derive(Clone, Debug)]
pub(super) struct Declarations {
    pub(super) tracks: Slots,
    pub(super) presets: Slots,
    pub(super) buses: Slots,
    pub(super) sections: Slots,
    pub(super) markers: Slots,
}

#[derive(Clone, Debug)]
pub(super) struct Slots {
    pub(super) names: Arc<[usize]>,
    pub(super) ids: Arc<[usize]>,
}

fn order<'a, T, K: Ord>(rows: &'a [T], key: impl Fn(&'a T) -> K) -> Arc<[usize]> {
    let mut indices: Vec<_> = (0..rows.len()).collect();
    // Retain declaration order for duplicate-name suggestions.
    indices.sort_unstable_by_key(|&i| (key(&rows[i]), i));
    indices.into()
}

impl Slots {
    fn new<'a, T>(rows: &'a [T], name: impl Fn(&'a T) -> &'a str, id: impl Fn(&T) -> u64) -> Self {
        Self {
            names: order(rows, name),
            ids: order(rows, id),
        }
    }
    fn named<'a, T>(rows: &'a [T], name: impl Fn(&'a T) -> &'a str) -> Self {
        Self {
            names: order(rows, name),
            ids: Arc::default(),
        }
    }
}

// A local edit preserves live root IDs. A rename can move one slot in the
// lexical order. Preserve the existing order of all other declarations.
fn relocate<'a, T>(
    names: &mut Arc<[usize]>,
    rows: &'a [T],
    slot: usize,
    key: impl Fn(&'a T) -> &'a str,
) {
    let target = (key(&rows[slot]), slot);
    let mut order = Vec::with_capacity(names.len());
    order.extend(names.iter().copied().filter(|&i| i != slot));
    let at = order.partition_point(|&i| (key(&rows[i]), i) < target);
    order.insert(at, slot);
    *names = order.into();
}

impl Declarations {
    pub(super) fn new(p: &Project) -> Self {
        Self {
            tracks: Slots::new(&p.tracks, |r| &r.name, |r| r.id.0),
            presets: Slots::new(&p.presets, |r| &r.name, |r| r.id.0),
            buses: Slots::new(&p.buses, |r| &r.name, |r| r.id.0),
            sections: Slots::named(&p.sections, |r| &r.name),
            markers: Slots::named(&p.markers, |r| &r.name),
        }
    }

    pub(super) fn refresh(
        self: &mut Arc<Self>,
        before: &Project,
        after: &Project,
        owner: EditOwner,
    ) {
        match owner {
            EditOwner::Track(i) if before.tracks[i].name != after.tracks[i].name => relocate(
                &mut Arc::make_mut(self).tracks.names,
                &after.tracks,
                i,
                |r| &r.name,
            ),
            EditOwner::Bus(i) if before.buses[i].name != after.buses[i].name => {
                relocate(&mut Arc::make_mut(self).buses.names, &after.buses, i, |r| {
                    &r.name
                })
            }
            _ => {}
        }
    }
}

// Look up live IDs on the same base used for placement and clip resolution.
// A missing ID on an indexed base is conclusive.
fn by_id<T>(slots: Option<&Slots>, rows: &[T], id: u64, key: impl Fn(&T) -> u64) -> Option<usize> {
    match slots {
        Some(order) => {
            let at = order
                .ids
                .binary_search_by_key(&id, |&i| key(&rows[i]))
                .ok()?;
            Some(order.ids[at])
        }
        None => rows.iter().position(|row| key(row) == id),
    }
}

impl ClipSession {
    pub(crate) fn track_slot(
        session: Option<&Self>,
        project: &Project,
        id: oc_dsl::authored::TrackId,
    ) -> Option<usize> {
        by_id(
            session
                .and_then(Self::integrity)
                .map(|p| &p.declarations.tracks),
            &project.tracks,
            id.0,
            |r| r.id.0,
        )
    }
    pub(crate) fn preset_slot(
        session: Option<&Self>,
        project: &Project,
        id: oc_dsl::authored::PresetId,
    ) -> Option<usize> {
        by_id(
            session
                .and_then(Self::integrity)
                .map(|p| &p.declarations.presets),
            &project.presets,
            id.0,
            |r| r.id.0,
        )
    }
    pub(crate) fn bus_slot(
        session: Option<&Self>,
        project: &Project,
        id: oc_dsl::authored::BusId,
    ) -> Option<usize> {
        by_id(
            session
                .and_then(Self::integrity)
                .map(|p| &p.declarations.buses),
            &project.buses,
            id.0,
            |r| r.id.0,
        )
    }
}
