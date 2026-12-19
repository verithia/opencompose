//! Describe edits in the authored representation, including edits that cannot lower.
use super::{Change, ChangeSet, MAX_CHANGES};
use crate::authored::{Bus, EditOwner, PlacedContent, Project, Shared, TrackRow};
use std::collections::{BTreeMap, BTreeSet};

/// Describe track, project, bus and preset changes between authored snapshots.
pub fn describe_authored(before: &Project, after: &Project) -> ChangeSet {
    let old_tracks: BTreeMap<_, _> = before.tracks.iter().map(|row| (&row.name, row)).collect();
    let new_tracks: BTreeMap<_, _> = after.tracks.iter().map(|row| (&row.name, row)).collect();
    let old_clips: BTreeMap<_, _> = before.clips.iter().map(|clip| (&clip.name, clip)).collect();
    let changed_clips: BTreeSet<_> = after
        .clips
        .iter()
        .filter(|clip| old_clips.get(&clip.name).copied() != Some(*clip))
        .map(|clip| &clip.name)
        .collect();

    let mut changes = ChangeSet::empty();
    for row in &before.tracks {
        changes.track_removal(row, new_tracks.get(&row.name).copied());
    }
    for row in &after.tracks {
        changes.track_change(old_tracks.get(&row.name).copied(), row, || {
            !changed_clips.is_empty()
                && row.placements.iter().any(|placement| {
                    matches!(&placement.content, PlacedContent::Shared(clip) if changed_clips.contains(&clip.name))
                })
        });
    }
    if before.clock != after.clock || before.export != after.export {
        changes.record(|| Change::ProjectSettings);
    }
    if before.name != after.name {
        changes.record(|| Change::ProjectRenamed {
            from: before.name.clone(),
            to: after.name.clone(),
        });
    }
    if before.master != after.master {
        changes.record(|| Change::MasterChanged);
    }
    let old_buses = prior_declarations(&before.buses, |bus| &bus.name);
    for bus in &after.buses {
        if let Some(&prior) = old_buses.get(bus.name.as_str()) {
            changes.bus_change(prior, bus);
        }
    }
    let old_presets = prior_declarations(&before.presets, |preset| &preset.name);
    for preset in &after.presets {
        if let Some(&prior) = old_presets.get(preset.name.as_str())
            && prior.is_none_or(|prior| prior != preset)
        {
            changes.record(|| Change::PresetChanged {
                preset: preset.name.clone(),
            });
        }
    }
    changes.bounded()
}

/// Describe a change within an owner scope the caller has already verified.
/// For a changed shared clip, `clip_users` receives its slot and the maximum
/// number of rows to return. Supply the first distinct row slots in declaration
/// order and the total count, or `None` if the index is unavailable. Invalid
/// owner or row slots also return `None`.
pub fn describe_authored_edit(
    before: &Project,
    after: &Project,
    owner: EditOwner,
    clip_users: impl FnOnce(usize, usize) -> Option<(Vec<usize>, usize)>,
) -> Option<ChangeSet> {
    let mut changes = ChangeSet::empty();
    match owner {
        EditOwner::Bus(slot) => {
            changes.bus_change(Some(before.buses.get(slot)?), after.buses.get(slot)?);
        }
        EditOwner::Clip(slot) => {
            if before.clips.get(slot)? != after.clips.get(slot)? {
                let (rows, count) = clip_users(slot, MAX_CHANGES)?;
                if rows.len() != count.min(MAX_CHANGES) || !rows.windows(2).all(|p| p[0] < p[1]) {
                    return None;
                }
                changes.omit(count - rows.len());
                for row in rows {
                    changes.clips_edited(after.tracks.get(row)?);
                }
            }
        }
        EditOwner::Track(_) | EditOwner::Tracks(..) => {
            let pair = |slot| Some((before.tracks.get(slot)?, after.tracks.get(slot)?));
            let rows = match owner {
                EditOwner::Track(slot) => [Some(pair(slot)?), None],
                EditOwner::Tracks(first, second) if first < second => {
                    [Some(pair(first)?), Some(pair(second)?)]
                }
                _ => return None,
            };
            for (old, new) in rows.into_iter().flatten() {
                changes.track_removal(old, Some(new));
            }
            for (old, new) in rows.into_iter().flatten() {
                changes.track_change(Some(old), new, || false);
            }
        }
    }
    Some(changes.bounded())
}

fn prior_declarations<T: PartialEq>(
    declarations: &[Shared<T>],
    name: impl Fn(&T) -> &str,
) -> BTreeMap<&str, Option<&Shared<T>>> {
    let mut index: BTreeMap<_, Option<&Shared<T>>> = BTreeMap::new();
    for declaration in declarations {
        // None marks a name with differing prior values in an unvalidated snapshot.
        index
            .entry(name(declaration))
            .and_modify(|prior| {
                if prior.is_some_and(|first| first != declaration) {
                    *prior = None;
                }
            })
            .or_insert(Some(declaration));
    }
    index
}

impl ChangeSet {
    fn track_removal(&mut self, before: &Shared<TrackRow>, after: Option<&Shared<TrackRow>>) {
        if after.is_none_or(|after| after.name != before.name) {
            self.record(|| Change::TrackRemoved {
                track: before.name.clone(),
            });
        }
    }

    fn track_change(
        &mut self,
        before: Option<&Shared<TrackRow>>,
        after: &Shared<TrackRow>,
        shared_clip_changed: impl FnOnce() -> bool,
    ) {
        let Some(before) = before.filter(|before| before.name == after.name) else {
            self.record(|| Change::TrackAdded {
                track: after.name.clone(),
            });
            return;
        };
        if before.placements != after.placements || shared_clip_changed() {
            self.clips_edited(after);
        } else if !before.same_header(after) {
            self.record(|| Change::TrackChanged {
                track: after.name.clone(),
            });
        }
    }

    fn clips_edited(&mut self, row: &TrackRow) {
        self.record(|| Change::ClipsEdited {
            track: row.name.clone(),
            span: None,
        });
    }

    fn bus_change(&mut self, before: Option<&Shared<Bus>>, after: &Shared<Bus>) {
        if before.is_none_or(|before| before != after) {
            self.record(|| Change::BusChanged {
                bus: after.name.clone(),
            });
        }
    }
}

#[test]
fn authored_summary_reports_differing_prior_buses_and_presets_with_the_same_name() {
    let after = crate::authored::parse(concat!(
        "@preset keys | source: builtin, plugin: \"builtin.open_synth\"\n",
        "@bus mix",
    ))
    .unwrap();
    let mut before = after.clone();
    before.buses.push(after.buses[0].clone());
    before.presets.push(after.presets[0].clone());
    assert!(describe_authored(&before, &after).is_empty());
    before.buses[1].make_mut().muted = true;
    before.presets[1].make_mut().bend_range = Some(7.0);
    assert_eq!(
        describe_authored(&before, &after),
        ChangeSet {
            changes: vec![
                Change::BusChanged { bus: "mix".into() },
                Change::PresetChanged {
                    preset: "keys".into(),
                },
            ],
            more: 0,
        }
    );
}

#[test]
fn authored_summary_bounds_long_labels_in_both_paths() {
    use super::MAX_FACT_TEXT_CHARS;

    let mut before = crate::authored::parse("@track layer").unwrap();
    let long_name = "音".repeat(MAX_FACT_TEXT_CHARS + 1);
    before.tracks[0].make_mut().name = long_name.clone();
    let mut after = before.clone();
    after.tracks[0].make_mut().muted = true;
    let expected = ChangeSet {
        changes: vec![Change::TrackChanged {
            track: format!("{}...", "音".repeat(MAX_FACT_TEXT_CHARS - 3)),
        }],
        more: 0,
    };
    assert_eq!(describe_authored(&before, &after), expected);
    assert_eq!(
        describe_authored_edit(&before, &after, EditOwner::Track(0), |_, _| {
            panic!("no shared clip index needed")
        }),
        Some(expected)
    );
    assert_eq!(after.tracks[0].name, long_name);
}
