//! Remap only the owner that a verified incremental reader replaces.
use super::*;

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
    let ids = proof.covered_ids(previous)?;
    if previous.identity_high_water < ids || !refreshed.refreshed_from(prior_reader, owner) {
        return None;
    }
    let parsed = refreshed.project();
    // If no identities are allocated, retaining the original maximum relies
    // on keeping the entire old set. A refresh preserves the parser's object
    // count; also check the live owner's count before inheriting its proof.
    if owner_ids(previous, owner)? != owner_ids(parsed, owner)? {
        return None;
    }
    let project = reconcile_local(previous, parsed, anchor, owner)?;
    let allocated = project.identity_high_water > previous.identity_high_water;
    let ids = if allocated {
        project.identity_high_water
    } else {
        ids
    };
    Some(lowering::Checked::from_walk(project, ids))
}

fn owner_ids(project: &Project, owner: EditOwner) -> Option<usize> {
    fn clip_ids(clip: &ClipDefinition) -> usize {
        1 + match &clip.content {
            ClipContent::Instrument(clip) => {
                clip.outputs.len()
                    + clip
                        .instruments
                        .iter()
                        .map(|part| 1 + part.events.len())
                        .sum::<usize>()
            }
            ClipContent::Automation(clip) => clip.points.len(),
            ClipContent::Sample(_) => 0,
        }
    }
    Some(match owner {
        EditOwner::Clip(slot) => clip_ids(project.clips.get(slot)?),
        EditOwner::Track(row) => {
            1 + project
                .tracks
                .get(row)?
                .placements
                .iter()
                .map(|placement| {
                    1 + match &placement.content {
                        PlacedContent::Inline(clip) => clip_ids(clip),
                        PlacedContent::Shared(_) => 0,
                    }
                })
                .sum::<usize>()
        }
    })
}

/// Preserve session identities for a clip, track or their supported children.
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
    let mut high_water = previous.identity_high_water;
    if high_water == 0
        || high_water < parsed.identity_high_water
        || previous.length_spellings != parsed.length_spellings
        || !unique_tracks(previous)
        || !unique_tracks(parsed)
    {
        return None;
    }
    let pair = anchor.pair();
    let mut ids = IdMap {
        ids: HashMap::new(),
        anchor: Some(pair),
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
            if !track_anchor(old, new, anchor)
                || !old
                    .placements
                    .iter()
                    .map(symbols)
                    .eq(new.placements.iter().map(symbols))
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
            remap_track(&mut row, old, previous, parsed, &ids)?;
            next.tracks[index] = row.into();
        }
    }
    if pair.0 == 0 || pair.1 == 0 || ids.ids.get(&pair.1) != Some(&pair.0) {
        return None;
    }
    next.revision = parsed.revision;
    next.identity_high_water = high_water;
    next.check_reconciled_owner(owner).ok()?;
    references::check(previous, &next).ok()?;
    Some(next)
}

fn unique_tracks(project: &Project) -> bool {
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

fn remap_track(
    row: &mut TrackRow,
    old: &TrackRow,
    previous: &Project,
    parsed: &Project,
    ids: &IdMap,
) -> Option<()> {
    let mut clips = HashMap::new();
    if previous.clips.len() != parsed.clips.len() {
        return None;
    }
    for (old, new) in previous.clips.iter().zip(&parsed.clips) {
        if old.name != new.name {
            return None;
        }
        clips.insert(old.name.as_str(), (old.id, new.id));
    }
    for (placement, original) in row.placements.iter_mut().zip(&old.placements) {
        // The outside group declarations continue to hold these live IDs.
        if placement.name.is_some() && placement.id != original.id {
            return None;
        }
        match &mut placement.content {
            PlacedContent::Inline(clip) => remap_clip(clip.make_mut(), ids)?,
            PlacedContent::Shared(reference) => {
                let &(live, parser) = clips.get(reference.name.as_str())?;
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

    const SOURCE: &str = concat!(
        "@preset p | source: vst3\n@preset q | source: builtin\n",
        "@clip c\n  - lead | preset: p\n    @0q C4 q\n    @1q D4 q\n  - lead.out2 | vol: -6dB\n",
        "@clip d\n  - other | preset: q\n    A4 q\n",
        "@track a\n  clip: c [0 - 4], name: one\n",
        "  @clip inline [4 - 6], name: inside\n    - voice | preset: q\n      @0q E4 q\n",
        "@track b\n  clip: d [0 - 4], name: two\n",
        "@group g | members: [one, two], link: [move]\n",
    );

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

    fn inline(row: &TrackRow) -> &ClipDefinition {
        let PlacedContent::Inline(clip) = &row.placements[1].content else {
            panic!("expected an inline clip");
        };
        clip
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
        assert!(next.refreshed_from(&reader, row));
        let parsed = next.project();
        compare(
            &live,
            &reader,
            &next,
            IdentityAnchor::Instrument(
                instrument(inline(&live.tracks[0])).id,
                instrument(inline(&parsed.tracks[0])).id,
            ),
            row,
        );
    }

    #[test]
    fn local_identity_reconciliation_refuses_rebound_external_receivers() {
        let source = concat!(
            "@preset a | source: builtin\n  effects:\n    - compression: ratio=2:1\n",
            "@preset b | source: builtin\n  effects:\n    - compression: ratio=3:1\n",
            "@clip c\n  - lead | preset: a\n    C4 q\n",
            "@track t\n  clip: c [0 - 1]\n",
            "@bus key | routes: [clip(c).lead.out(main).fx1.sidechain1]\n",
        );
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
}
