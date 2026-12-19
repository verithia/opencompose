use super::*;

// Typed identity visitors. IDs are object identities; references are fields
// that bind one object to another and must be remapped through the same map.
pub(super) fn for_each_id(project: &mut Project, f: &mut dyn FnMut(&mut u64)) {
    for clip in &mut project.clips {
        for_each_clip_id(clip.make_mut(), f);
    }
    for track in &mut project.tracks {
        let track = track.make_mut();
        f(&mut track.id.0);
        for placement in &mut track.placements {
            f(&mut placement.id.0);
            if let PlacedContent::Inline(clip) = &mut placement.content {
                for_each_clip_id(clip.make_mut(), f);
            }
        }
    }
    for group in &mut project.placement_groups {
        f(&mut group.id.0);
    }
    for preset in &mut project.presets {
        let preset = preset.make_mut();
        f(&mut preset.id.0);
        for group in &mut preset.effects {
            for effect in &mut group.chain {
                f(&mut effect.id.0);
            }
        }
    }
    for bus in &mut project.buses {
        let bus = bus.make_mut();
        f(&mut bus.id.0);
        for effect in &mut bus.effects {
            f(&mut effect.id.0);
        }
    }
    if let Some(master) = &mut project.master {
        for effect in &mut master.effects {
            f(&mut effect.id.0);
        }
    }
}

pub(super) fn for_each_clip_id(clip: &mut ClipDefinition, f: &mut dyn FnMut(&mut u64)) {
    f(&mut clip.id.0);
    match &mut clip.content {
        ClipContent::Instrument(instrument) => {
            for part in &mut instrument.instruments {
                f(&mut part.id.0);
                for event in &mut part.events {
                    f(&mut event.id.0);
                }
            }
            for output in &mut instrument.outputs {
                f(&mut output.id.0);
            }
        }
        ClipContent::Automation(automation) => {
            for point in &mut automation.points {
                f(&mut point.id.0);
            }
        }
        ClipContent::Sample(_) => {}
    }
}

pub(super) fn for_each_ref(project: &mut Project, f: &mut dyn FnMut(&mut u64)) {
    for clip in &mut project.clips {
        for_each_clip_ref(clip.make_mut(), f);
    }
    for track in &mut project.tracks {
        for placement in &mut track.make_mut().placements {
            match &mut placement.content {
                PlacedContent::Shared(reference) => {
                    if let Some(id) = &mut reference.id {
                        f(&mut id.0);
                    }
                }
                PlacedContent::Inline(clip) => for_each_clip_ref(clip.make_mut(), f),
            }
        }
    }
    for group in &mut project.placement_groups {
        for member in &mut group.members {
            f(&mut member.0);
        }
    }
}

pub(super) fn for_each_clip_ref(clip: &mut ClipDefinition, f: &mut dyn FnMut(&mut u64)) {
    if let ClipContent::Instrument(instrument) = &mut clip.content {
        for output in &mut instrument.outputs {
            f(&mut output.instrument.0);
        }
    }
}
