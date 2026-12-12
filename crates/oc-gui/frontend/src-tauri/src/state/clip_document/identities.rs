//! A source parse allocates IDs in declaration order. An editor operation
//! can allocate them in a different order. For a local edit, carry over
//! identity only when the entire set of declaration slots still corresponds.
//! A structural rewrite establishes a new ID map at its new revision.
use oc_dsl::authored::*;

fn pairs<'a, T>(
    old: &'a [T],
    new: &'a mut [T],
) -> Option<impl Iterator<Item = (&'a T, &'a mut T)>> {
    (old.len() == new.len()).then(|| old.iter().zip(new))
}

fn chain(old: &[Effect], new: &mut [Effect]) -> Option<()> {
    for (a, b) in pairs(old, new)? {
        if a.label != b.label || a.device != b.device {
            return None;
        }
        b.id = a.id;
    }
    Some(())
}

fn clip(old: &ClipDefinition, new: &mut ClipDefinition) -> Option<()> {
    if old.name != new.name {
        return None;
    }
    new.id = old.id;
    match (&old.content, &mut new.content) {
        (ClipContent::Instrument(a), ClipContent::Instrument(b)) => {
            for (old, new) in pairs(&a.instruments, &mut b.instruments)? {
                if old.name != new.name {
                    return None;
                }
                new.id = old.id;
                for (first, second) in pairs(&old.events, &mut new.events)? {
                    second.id = first.id;
                }
            }
            for (first, second) in pairs(&a.outputs, &mut b.outputs)? {
                if first.selector != second.selector {
                    return None;
                }
                second.id = first.id;
                second.instrument = first.instrument;
            }
        }
        (ClipContent::Sample(_), ClipContent::Sample(_)) => {}
        (ClipContent::Automation(a), ClipContent::Automation(b)) => {
            for (first, second) in pairs(&a.points, &mut b.points)? {
                second.id = first.id;
            }
        }
        _ => return None,
    }
    Some(())
}

pub(super) fn reconcile(old: &Project, parsed: &Project) -> Option<Project> {
    let mut new = parsed.clone();
    for (a, b) in pairs(&old.clips, &mut new.clips)? {
        clip(a, b)?;
    }
    for (a, b) in pairs(&old.tracks, &mut new.tracks)? {
        if a.name != b.name {
            return None;
        }
        b.id = a.id;
        for (first, second) in pairs(&a.placements, &mut b.placements)? {
            if first.name != second.name {
                return None;
            }
            second.id = first.id;
            match (&first.content, &mut second.content) {
                (PlacedContent::Inline(a), PlacedContent::Inline(b)) => clip(a, b)?,
                (PlacedContent::Shared(a), PlacedContent::Shared(b)) if a.name == b.name => {
                    b.id = a.id
                }
                _ => return None,
            }
        }
    }
    for (a, b) in pairs(&old.placement_groups, &mut new.placement_groups)? {
        if a.name != b.name {
            return None;
        }
        b.id = a.id;
        b.members.clone_from(&a.members);
    }
    for (a, b) in pairs(&old.presets, &mut new.presets)? {
        if a.name != b.name {
            return None;
        }
        b.id = a.id;
        for (first, second) in pairs(&a.effects, &mut b.effects)? {
            if first.selector != second.selector {
                return None;
            }
            chain(&first.chain, &mut second.chain)?;
        }
    }
    for (a, b) in pairs(&old.buses, &mut new.buses)? {
        if a.name != b.name {
            return None;
        }
        b.id = a.id;
        chain(&a.effects, &mut b.effects)?;
    }
    match (&old.master, &mut new.master) {
        (Some(a), Some(b)) => chain(&a.effects, &mut b.effects)?,
        (None, None) => {}
        _ => return None,
    }
    // Rebinding must preserve every reference and the exact authored semantics.
    (serialize(&new) == serialize(parsed)).then_some(new)
}
