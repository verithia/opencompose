//! Remap only the owner that a verified incremental reader replaces.
use super::*;
use crate::authored::session::same_bus_dependencies;

/// Check derived identities against the original session proof and direct
/// reader refresh. `prior_reader` is the exact reader bound to `previous` by
/// the publisher. The resulting identity proof does not validate semantics.
pub fn reconcile_local_checked(
    previous: &Project,
    prior_reader: &OwnedEditSession,
    refreshed: &OwnedEditSession,
    anchor: IdentityAnchor,
    owner: EditOwner,
    proof: &SessionProof,
) -> Option<lowering::Checked> {
    if !refreshed.refreshed_from(prior_reader, owner) {
        return None;
    }
    let (ids, scope) = proof.reconciliation_base(previous, owner)?;
    // A cold parse assigns one identity per object. A refreshed reader can
    // instead use sparse parser IDs, so use its object count for parity.
    let high_water = previous
        .identity_high_water
        .max(ids)
        .max(u64::try_from(refreshed.object_count()).ok()?);
    if !prior_reader.unique_track_names() || !refreshed.unique_track_names() {
        return None;
    }
    let project = reconcile_owner(
        previous,
        refreshed.project(),
        anchor,
        owner,
        high_water,
        Some(prior_reader.project()),
    )?;
    let ids = proof.reconciled_owner_ids(&project, owner)?;
    if !matches!(owner, EditOwner::Bus(_))
        && !references::retained(previous, &project, owner)
        && !matches!(owner, EditOwner::Track(i) if prior_reader.sample_row(i) && refreshed.sample_row(i))
    {
        references::check(previous, &project).ok()?;
    }
    Some(lowering::Checked::from_owner_walk(project, ids, scope))
}

/// Preserve session identities for one clip, track, bus or their supported children.
/// `previous` is the checked live project with its recorded identity watermark.
/// `parsed` must come from refreshing `owner` in the reader bound to that exact
/// project and source, as established by [`OwnedEditSession::refreshed_from`].
/// On an unsupported scope or unproven identity/reference, use
/// [`reconcile_identity_with_anchor`] for the complete check and diagnostic.
pub fn reconcile_local(
    previous: &Project,
    parsed: &Project,
    anchor: IdentityAnchor,
    owner: EditOwner,
) -> Option<Project> {
    let high_water = previous.identity_high_water;
    if high_water == 0 || high_water < parsed.identity_high_water {
        return None;
    }
    if !unique_tracks(previous) || !unique_tracks(parsed) {
        return None;
    }
    let next = reconcile_owner(previous, parsed, anchor, owner, high_water, None)?;
    next.check_reconciled_owner(owner).ok()?;
    if !references::retained(previous, &next, owner) {
        references::check(previous, &next).ok()?;
    }
    Some(next)
}

fn reconcile_owner(
    previous: &Project,
    parsed: &Project,
    anchor: IdentityAnchor,
    owner: EditOwner,
    mut high_water: u64,
    prior: Option<&Project>,
) -> Option<Project> {
    if previous.length_spellings != parsed.length_spellings {
        return None;
    }
    let pair = anchor.pair();
    let mut ids = IdMap {
        ids: HashMap::new(),
        anchors: &Anchors::One(Some(anchor)),
        bound: 0,
    };
    let mut next = previous.clone();
    match owner {
        EditOwner::Clip(index) => {
            let old = previous.clips.get(index)?;
            let new = parsed.clips.get(index)?;
            // Shared references in retained tracks still use this symbol.
            if old.name != new.name || !clip_anchor(old, new, anchor) {
                return None;
            }
            ids.clip(old, new).ok()?;
            let mut clip = (**new).clone();
            ids.allocate(&mut high_water, |visit| for_each_clip_id(&mut clip, visit))
                .ok()?;
            remap_clip(&mut clip, &ids)?;
            next.clips[index] = clip.into();
        }
        EditOwner::Track(index) => {
            let old = previous.tracks.get(index)?;
            let new = parsed.tracks.get(index)?;
            let resized = !old
                .placements
                .iter()
                .map(symbols)
                .eq(new.placements.iter().map(symbols));
            if !track_anchor(old, new, anchor)
                || (resized
                    && !(matches!(anchor, IdentityAnchor::Track(..))
                        && prior.is_some()
                        && previous.placement_groups.is_empty()
                        && old.retains_shared_names(new)))
            {
                return None;
            }
            ids.named_placements(old.placements.iter(), new.placements.iter())
                .ok()?;
            ids.track(old, new).ok()?;
            let mut row = (**new).clone();
            ids.allocate(&mut high_water, |visit| {
                visit(&mut row.id.0);
                for placement in &mut row.placements {
                    visit(&mut placement.id.0);
                    if let PlacedContent::Inline(clip) = &mut placement.content {
                        for_each_clip_id(clip.make_mut(), visit);
                    }
                }
            })
            .ok()?;
            if resized {
                remap_split_track(&mut row, old, prior?.tracks.get(index)?)?;
            } else {
                remap_track(
                    &mut row,
                    old,
                    previous,
                    parsed,
                    &ids,
                    prior.map(|p| &*p.tracks[index]),
                )?;
            }
            next.tracks[index] = row.into();
        }
        EditOwner::Bus(index) => {
            let old = previous.buses.get(index)?;
            let new = parsed.buses.get(index)?;
            if !matches!(anchor, IdentityAnchor::Bus(a, b) if (a, b) == (old.id, new.id)) {
                return None;
            }
            ids.keep(old.id.0, new.id.0);
            ids.effects(&old.effects, &new.effects, "bus effect").ok()?;
            let mut bus = (**new).clone();
            ids.allocate(&mut high_water, |visit| {
                visit(&mut bus.id.0);
                for effect in &mut bus.effects {
                    visit(&mut effect.id.0);
                }
            })
            .ok()?;
            // Only scalar mix controls may change. Retained bus, insert and
            // send topology keeps all outside references bound.
            if !same_bus_dependencies(old, &bus) {
                return None;
            }
            next.buses[index] = bus.into();
        }
        EditOwner::Tracks(..) => return None,
    }
    if pair.0 == 0 || pair.1 == 0 || ids.ids.get(&pair.1) != Some(&pair.0) {
        return None;
    }
    next.revision = parsed.revision;
    next.identity_high_water = high_water;
    Some(next)
}

pub(in crate::authored) fn unique_tracks(project: &Project) -> bool {
    // Full reconciliation uses track names as handles and cannot retain
    // unrelated rows unambiguously when they share a name.
    let mut names = std::collections::HashSet::new();
    project
        .tracks
        .iter()
        .all(|row| names.insert(row.name.as_str()))
}

fn clip_anchor(old: &ClipDefinition, new: &ClipDefinition, anchor: IdentityAnchor) -> bool {
    let instrument = |definition: &ClipDefinition, id| {
        matches!(&definition.content, ClipContent::Instrument(clip)
            if clip.instruments.iter().any(|part| part.id == id))
    };
    match anchor {
        IdentityAnchor::Clip(a, b) => (old.id, new.id) == (a, b),
        IdentityAnchor::Instrument(a, b) => instrument(old, a) && instrument(new, b),
        _ => false,
    }
}

fn track_anchor(old: &TrackRow, new: &TrackRow, anchor: IdentityAnchor) -> bool {
    if let IdentityAnchor::Track(a, b) = anchor {
        return (old.id, new.id) == (a, b);
    }
    old.name == new.name && old.placements.iter().zip(&new.placements).any(|(old, new)| {
        if let IdentityAnchor::Placement(a, b) = anchor {
            return (old.id, new.id) == (a, b);
        }
        matches!((&old.content, &new.content), (PlacedContent::Inline(a), PlacedContent::Inline(b))
            if clip_anchor(a, b, anchor))
    })
}

fn symbols(placement: &Placement) -> (Option<&str>, Option<&str>) {
    let inline = match &placement.content {
        PlacedContent::Inline(clip) => Some(clip.name.as_str()),
        PlacedContent::Shared(_) => None,
    };
    (placement.name.as_deref(), inline)
}

fn remap_clip(clip: &mut ClipDefinition, ids: &IdMap) -> Option<()> {
    let mut complete = true;
    for_each_clip_ref(clip, &mut |id| {
        if let Some(final_id) = ids.ids.get(id) {
            *id = *final_id;
        } else {
            complete = false;
        }
    });
    complete.then_some(())
}

// Fragment ordinals no longer correspond to the original slots. Resolve
// through the original track's parser/live pairs and refuse new clip bindings.
fn remap_split_track(row: &mut TrackRow, old: &TrackRow, prior: &TrackRow) -> Option<()> {
    let named = |p: &Placement| p.name.is_some().then_some(p.id);
    if old.placements.len() != prior.placements.len()
        || !old
            .placements
            .iter()
            .filter_map(named)
            .eq(row.placements.iter().filter_map(named))
    {
        return None;
    }
    let mut refs = HashMap::new();
    for (before, original) in prior.placements.iter().zip(&old.placements) {
        let (PlacedContent::Shared(parser), PlacedContent::Shared(live)) =
            (&before.content, &original.content)
        else {
            return None;
        };
        if parser.name != live.name || before.name != original.name {
            return None;
        }
        refs.insert(parser.name.as_str(), (parser.id?, live.id?));
    }
    for placement in &mut row.placements {
        let PlacedContent::Shared(reference) = &mut placement.content else {
            return None;
        };
        let &(parser, live) = refs.get(reference.name.as_str())?;
        if reference.id != Some(parser) {
            return None;
        }
        reference.id = Some(live);
    }
    Some(())
}

fn remap_track(
    row: &mut TrackRow,
    old: &TrackRow,
    previous: &Project,
    parsed: &Project,
    ids: &IdMap,
    prior: Option<&TrackRow>,
) -> Option<()> {
    let mut clips = None;
    if previous.clips.len() != parsed.clips.len() {
        return None;
    }
    for (slot, (placement, original)) in row.placements.iter_mut().zip(&old.placements).enumerate()
    {
        // The outside group declarations continue to hold these live IDs.
        if placement.name.is_some() && placement.id != original.id {
            return None;
        }
        match &mut placement.content {
            PlacedContent::Inline(clip) => remap_clip(clip.make_mut(), ids)?,
            PlacedContent::Shared(reference) => {
                if let Some(before) = prior.and_then(|row| row.placements.get(slot))
                    && let PlacedContent::Shared(parser) = &before.content
                    && let PlacedContent::Shared(live) = &original.content
                    && reference == parser
                    && live.name == reference.name
                {
                    reference.id = live.id;
                    continue;
                }
                let names = clips.get_or_insert_with(|| {
                    previous
                        .clips
                        .iter()
                        .zip(&parsed.clips)
                        .filter(|(a, b)| a.name == b.name)
                        .map(|(a, b)| (a.name.as_str(), (a.id, b.id)))
                        .collect::<HashMap<_, _>>()
                });
                let &(live, parser) = names.get(reference.name.as_str())?;
                if reference.id != Some(parser) {
                    return None;
                }
                reference.id = Some(live);
            }
        }
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCE: &str = r#"@preset p | source: vst3
@preset q | source: builtin
@clip c
  - lead | preset: p
    @0q C4 q
    @1q D4 q
  - lead.out2 | vol: -6dB
@clip d
  - other | preset: q
    @0 A4 q
@clip inline
  - voice | preset: q
    @0q E4 q

@track a
  clip: c [0 - 4], name: one
  clip: inline [4 - 6], name: inside
@track b
  clip: d [0 - 4], name: two
@group g | members: [one, two], link: [move]
"#;

    fn live(reader: &OwnedEditSession) -> Project {
        let mut project = reader.project().clone();
        for_each_id(&mut project, &mut |id| *id += 1000);
        for_each_ref(&mut project, &mut |id| *id += 1000);
        project.identity_high_water = project.checked_last_id().unwrap() + 17;
        project.revision = 8;
        project
    }

    fn refresh(reader: &OwnedEditSession, from: &str, to: &str) -> OwnedEditSession {
        let at = reader.text().find(from).unwrap();
        reader.refresh_splice(at..at + from.len(), to).unwrap()
    }

    fn instrument(clip: &ClipDefinition) -> &InstrumentDefinition {
        let ClipContent::Instrument(body) = &clip.content else {
            panic!("expected an instrument clip");
        };
        &body.instruments[0]
    }

    fn compare(
        live: &Project,
        prior: &OwnedEditSession,
        refreshed: &OwnedEditSession,
        anchor: IdentityAnchor,
        owner: EditOwner,
    ) -> Project {
        let parsed = refreshed.project();
        let proof = SessionProof::new(live).unwrap();
        let checked =
            reconcile_local_checked(live, prior, refreshed, anchor, owner, &proof).unwrap();
        assert_eq!(
            checked.proof().covered_ids(checked.project()),
            Some(checked.project().walk_ids().unwrap())
        );
        assert!(
            reconcile_local_checked(live, refreshed, refreshed, anchor, owner, &proof).is_none()
        );
        let local = checked.into_project();
        let full = reconcile_with_anchor(live, parsed, Some(anchor)).unwrap();
        assert_eq!(
            serde_json::to_vec(&local).unwrap(),
            serde_json::to_vec(&full).unwrap()
        );
        assert_eq!(serialize(&local), serialize(parsed));
        assert!(Shared::ptr_eq(&local.clips[1], &live.clips[1]));
        assert!(Shared::ptr_eq(&local.tracks[1], &live.tracks[1]));
        assert!(Shared::ptr_eq(&local.presets[0], &live.presets[0]));
        local
    }

    #[test]
    fn local_reconciliation_requires_the_exact_checked_base() {
        let source = format!("@project Song | swing: 0%\n{SOURCE}");
        let reader = OwnedEditSession::open(&source, Default::default()).unwrap();
        let live = live(&reader);
        let proof = SessionProof::new(&live).unwrap();
        let next = refresh(&reader, "C4 q", "D4 q");
        let owner = EditOwner::Clip(0);
        let anchor = IdentityAnchor::Clip(live.clips[0].id, next.project().clips[0].id);
        let check = |project: &Project| {
            reconcile_local_checked(project, &reader, &next, anchor, owner, &proof)
        };
        assert!(check(&live.clone()).is_some());

        let mut stale = live.clone();
        stale.clock.swing = Some(-0.0);
        assert_eq!(proof.covered_ids(&stale), proof.covered_ids(&live));
        assert!(check(&stale).is_none());

        let mut stale = live.clone();
        stale.clips[0].make_mut();
        assert_eq!(proof.covered_ids(&stale), proof.covered_ids(&live));
        assert!(check(&stale).is_none());
    }

    #[test]
    fn local_identity_reconciliation_matches_full_and_shares_retained_owners() {
        let reader = OwnedEditSession::open(SOURCE, Default::default()).unwrap();
        let live = live(&reader);
        let clip = EditOwner::Clip(0);
        let row = EditOwner::Track(0);

        let renamed = "- lead | preset: p\n    @0q C4 q\n    @1q D4 q\n  - lead.out2";
        let next = refresh(&reader, renamed, &renamed.replace("lead", "new"));
        assert!(next.refreshed_from(&reader, clip));
        let parsed = next.project();
        let added = compare(
            &live,
            &reader,
            &next,
            IdentityAnchor::Clip(live.clips[0].id, parsed.clips[0].id),
            clip,
        );
        assert!(instrument(&added.clips[0]).id.0 > live.identity_high_water);
        assert!(Shared::ptr_eq(&added.tracks[0], &live.tracks[0]));
        let anchored = compare(
            &live,
            &reader,
            &next,
            IdentityAnchor::Instrument(
                instrument(&live.clips[0]).id,
                instrument(&parsed.clips[0]).id,
            ),
            clip,
        );
        assert_eq!(
            instrument(&anchored.clips[0]).id,
            instrument(&live.clips[0]).id
        );

        let next = refresh(&reader, "@track a", "@track renamed");
        assert!(next.refreshed_from(&reader, row));
        let parsed = next.project();
        let renamed = compare(
            &live,
            &reader,
            &next,
            IdentityAnchor::Track(live.tracks[0].id, parsed.tracks[0].id),
            row,
        );
        assert!(Shared::ptr_eq(&renamed.clips[0], &live.clips[0]));

        let next = refresh(&reader, "clip: c [0 - 4]", "clip: d [0 - 4]");
        assert!(next.refreshed_from(&reader, row));
        let parsed = next.project();
        let anchor = IdentityAnchor::Placement(
            live.tracks[0].placements[0].id,
            parsed.tracks[0].placements[0].id,
        );
        let moved = compare(&live, &reader, &next, anchor, row);
        assert!(matches!(&moved.tracks[0].placements[0].content,
            PlacedContent::Shared(reference) if reference.id == Some(live.clips[1].id)));
        assert_eq!(moved.placement_groups, live.placement_groups);
        assert!(reconcile_local(&live, parsed, anchor, EditOwner::Track(1)).is_none());

        let next = refresh(&reader, "@0q E4 q", "@0q F4 q");
        assert!(next.refreshed_from(&reader, EditOwner::Clip(2)));
        let parsed = next.project();
        compare(
            &live,
            &reader,
            &next,
            IdentityAnchor::Instrument(
                instrument(&live.clips[2]).id,
                instrument(&parsed.clips[2]).id,
            ),
            EditOwner::Clip(2),
        );
    }

    #[test]
    fn local_identity_reconciliation_adds_and_deletes_events_with_cold_parse_parity() {
        let reader = OwnedEditSession::open(SOURCE, Default::default()).unwrap();
        let mut live = reader.project().clone();
        live.identity_high_water = live.walk_ids().unwrap();
        let read = |old: &Project, prior: &OwnedEditSession, next: &OwnedEditSession| {
            let owner = EditOwner::Clip(0);
            let anchor = IdentityAnchor::Clip(old.clips[0].id, next.project().clips[0].id);
            let proof = SessionProof::new(old).unwrap();
            let counted = crate::probe::scope();
            let checked = reconcile_local_checked(old, prior, next, anchor, owner, &proof).unwrap();
            assert_eq!(counted.counts().identity_walks, 0);
            drop(counted);
            assert_eq!(
                checked.proof().covered_ids(checked.project()),
                Some(checked.project().walk_ids().unwrap())
            );
            let result = checked.into_project();
            let checked_fallback = next.reconcile_with_anchor(old, Some(anchor)).unwrap();
            let cold = parse(next.text()).unwrap();
            let cold_anchor = IdentityAnchor::Clip(old.clips[0].id, cold.clips[0].id);
            let full = reconcile_with_anchor(old, &cold, Some(cold_anchor)).unwrap();
            let full_bytes = serde_json::to_vec(&full).unwrap();
            assert_eq!(serde_json::to_vec(&checked_fallback).unwrap(), full_bytes);
            assert_eq!(serde_json::to_vec(&result).unwrap(), full_bytes);
            assert!(Shared::ptr_eq(&result.clips[1], &old.clips[1]));
            assert!(Shared::ptr_eq(&result.tracks[0], &old.tracks[0]));
            result
        };

        let added = "    @2q E4 q\n    @3q F4 q\n";
        let next = refresh(&reader, "    @1q D4 q\n", &format!("    @1q D4 q\n{added}"));
        let grown = read(&live, &reader, &next);
        let unchanged = &instrument(&live.clips[0]).events;
        let events = &instrument(&grown.clips[0]).events;
        assert_eq!(&events[..2], unchanged.as_slice());
        assert_eq!(events[2].id.0, live.identity_high_water + 3);
        assert_eq!(events[3].id.0, live.identity_high_water + 4);

        // Remove the full consecutive tail of allocated live identities.
        // The next largest identity is outside this clip and the complete
        // walk supplies it without lowering the allocation watermark.
        let deleted = refresh(&next, added, "");
        let anchor = IdentityAnchor::Clip(grown.clips[0].id, deleted.project().clips[0].id);
        let proof = SessionProof::new(&grown).unwrap();
        assert!(
            reconcile_local_checked(&grown, &next, &deleted, anchor, EditOwner::Clip(0), &proof)
                .is_none()
        );
        let cold = parse(deleted.text()).unwrap();
        let cold_anchor = IdentityAnchor::Clip(grown.clips[0].id, cold.clips[0].id);
        let reverted = deleted.reconcile_with_anchor(&grown, Some(anchor)).unwrap();
        let full = reconcile_with_anchor(&grown, &cold, Some(cold_anchor)).unwrap();
        assert_eq!(
            serde_json::to_vec(&reverted).unwrap(),
            serde_json::to_vec(&full).unwrap()
        );
        assert_eq!(reverted.identity_high_water, grown.identity_high_water);
        assert_eq!(&instrument(&reverted.clips[0]).events, unchanged);

        let deleted = refresh(&reader, "    @1q D4 q\n", "");
        let shrunk = read(&live, &reader, &deleted);
        assert_eq!(shrunk.identity_high_water, live.identity_high_water);
        assert_eq!(&instrument(&shrunk.clips[0]).events, &unchanged[..1]);
    }

    #[test]
    fn local_bus_reconciliation_keeps_bus_and_insert_identities() {
        let source = format!(
            "{SOURCE}@bus room | vol: -8dB, routes: [master: -6dB]\n\
             \x20 effects:\n    - compression: ratio=2:1\n@bus other\n"
        );
        let reader = OwnedEditSession::open(&source, Default::default()).unwrap();
        let live = live(&reader);
        let edited = refresh(&reader, "master: -6dB", "master: -4dB");
        let anchor = IdentityAnchor::Bus(live.buses[0].id, edited.project().buses[0].id);
        let owner = EditOwner::Bus(0);
        let reconciled = compare(&live, &reader, &edited, anchor, owner);
        assert_eq!(
            reconciled.buses[0].effects[0].id,
            live.buses[0].effects[0].id
        );
        assert!(Shared::ptr_eq(&reconciled.buses[1], &live.buses[1]));
        assert_eq!(reconciled.identity_high_water, live.identity_high_water);

        let changed = refresh(&reader, "master: -6dB", "bus(other): -6dB");
        let proof = SessionProof::new(&live).unwrap();
        assert!(reconcile_local_checked(&live, &reader, &changed, anchor, owner, &proof).is_none());
    }

    #[test]
    fn local_identity_reconciliation_refuses_rebound_external_receivers() {
        let source = r#"@preset a | source: builtin
  effects:
    - compression: ratio=2:1
@preset b | source: builtin
  effects:
    - compression: ratio=3:1
@clip c
  - lead | preset: a
    @0 C4 q
@track t
  clip: c [0 - 1]
@bus key | routes: [clip(c).lead.out(main).fx1.sidechain1]
"#;
        let reader = OwnedEditSession::open(source, Default::default()).unwrap();
        let live = live(&reader);
        let next = refresh(&reader, "- lead | preset: a", "- lead | preset: b");
        let parsed = next.project();
        let anchor = IdentityAnchor::Instrument(
            instrument(&live.clips[0]).id,
            instrument(&parsed.clips[0]).id,
        );
        assert!(next.refreshed_from(&reader, EditOwner::Clip(0)));
        assert!(reconcile_local(&live, parsed, anchor, EditOwner::Clip(0)).is_none());
        assert!(matches!(
            reconcile_with_anchor(&live, parsed, Some(anchor)),
            Err(IdentityError::ReferenceRebound { .. })
        ));
    }

    #[test]
    fn master_effect_insert_plus_unnamed_edit_preserves_unique_kind_identity() {
        let before = r#"@project "Insert identity"
  tempo: 120
@preset saw | source: builtin, plugin: "builtin.open_synth"
@clip One
  - Key | preset: saw
    @0 D#4 q v=83

@track Keys
  clip: One [0 - 4]
@master | vol: -3dB
  effects:
    - gain: factor=6.68
    - limiter: ceiling=-1dB
"#;
        let after = r#"@project "Insert identity"
  tempo: 120
@preset saw | source: builtin, plugin: "builtin.open_synth"
@clip One
  - Key | preset: saw
    @0 D#4 q v=83

@track Keys
  clip: One [0 - 4]
@master | vol: -3dB
  effects:
    - polish | dynamic_eq: band1_enabled=true, band1_type=bell, band1_freq=520Hz, band1_gain=-0.66dB, band1_q=1.1
    - gain: factor=6.78
    - limiter: ceiling=-1dB
"#;
        let old = crate::authored::parse(before).unwrap();
        let parsed = crate::authored::parse(after).unwrap();
        let reconciled = super::super::reconcile(&old, &parsed).expect("unique kind should pair");
        let old_fx = &old.master.as_ref().unwrap().effects;
        let new_fx = &reconciled.master.as_ref().unwrap().effects;
        assert_eq!(new_fx.len(), 3);
        assert_eq!(new_fx[1].id, old_fx[0].id);
        assert_eq!(new_fx[2].id, old_fx[1].id);
        assert_ne!(new_fx[0].id, old_fx[0].id);
        assert_ne!(new_fx[0].id, old_fx[1].id);

        // Automation targeting the edited unnamed gain keeps its effect ID
        // when another effect is prepended in the same edit.
        let with_auto_before = r#"@project "Insert identity"
  tempo: 120
@preset saw | source: builtin, plugin: "builtin.open_synth"
@clip One
  - Key | preset: saw
    @0 D#4 q v=83

@clip GainAuto | automation: master.fx1.factor
  @0 6.68
  @4 6.78

@track Keys
  clip: One [0 - 4]
@track Auto
  clip: GainAuto [0 - 4]
@master | vol: -3dB
  effects:
    - gain: factor=6.68
    - limiter: ceiling=-1dB
"#;
        let with_auto_after = r#"@project "Insert identity"
  tempo: 120
@preset saw | source: builtin, plugin: "builtin.open_synth"
@clip One
  - Key | preset: saw
    @0 D#4 q v=83

@clip GainAuto | automation: master.fx2.factor
  @0 6.68
  @4 6.78

@track Keys
  clip: One [0 - 4]
@track Auto
  clip: GainAuto [0 - 4]
@master | vol: -3dB
  effects:
    - polish | dynamic_eq: band1_enabled=true, band1_type=bell, band1_freq=520Hz, band1_gain=-0.66dB, band1_q=1.1
    - gain: factor=6.78
    - limiter: ceiling=-1dB
"#;
        let auto_old = crate::authored::parse(with_auto_before).unwrap();
        let auto_new = crate::authored::parse(with_auto_after).unwrap();
        let auto_reconciled = super::super::reconcile(&auto_old, &auto_new)
            .expect("automation target should remain bound to the same gain effect");
        assert_eq!(
            auto_reconciled.master.as_ref().unwrap().effects[1].id,
            auto_old.master.as_ref().unwrap().effects[0].id
        );

        // Genuinely conflicting duplicate effect kinds must still be rejected.
        let dup_after = r#"@project "Insert identity"
  tempo: 120
@preset saw | source: builtin, plugin: "builtin.open_synth"
@clip One
  - Key | preset: saw
    @0 D#4 q v=83

@track Keys
  clip: One [0 - 4]
@master | vol: -3dB
  effects:
    - gain: factor=6.78
    - gain: factor=1.20
    - limiter: ceiling=-1dB
"#;
        let dup_parsed = crate::authored::parse(dup_after).unwrap();
        assert!(matches!(
            super::super::reconcile(&old, &dup_parsed),
            Err(IdentityError::Ambiguous {
                owner: "master effect",
                ..
            })
        ));
    }
}
