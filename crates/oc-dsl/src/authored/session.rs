//! Session snapshots can carry IDs from any revision. Validate links before
//! exposing them to editors or resolving a name for the canonical writer.
use super::*;
use std::collections::{HashMap, HashSet};

type Check = Result<(), &'static str>;

#[derive(Default)]
struct Ids(HashSet<u64>);
impl Ids {
    fn add(&mut self, id: u64) -> Check {
        self.0
            .insert(id)
            .then_some(())
            .ok_or("duplicate object identity")
    }
}

fn output(s: &OutputSelector) -> Check {
    if matches!(s, OutputSelector::Output(0)) {
        return Err("zero output number");
    }
    Ok(())
}

fn check_address(a: &Address) -> Check {
    if let Some(selector) = a.output_selector() {
        output(selector)?
    }
    if matches!(
        a.effect_selector(),
        Some(crate::address::EffectSelector::Position(0))
    ) {
        return Err("zero insert number");
    }
    Ok(())
}

impl Project {
    pub(super) fn check_session(&self) -> Check {
        let mut ids = Ids::default();
        let mut names = HashSet::new();
        let mut placed = HashSet::new();
        let shared = self
            .clips
            .iter()
            .map(|c| (&c.name, c.id))
            .collect::<HashMap<_, _>>();
        for track in &self.tracks {
            ids.add(track.id.0)?;
            for p in &track.placements {
                ids.add(p.id.0)?;
                if let Some(n) = &p.name {
                    if !names.insert(n) {
                        return Err("duplicate placement name");
                    }
                    placed.insert(p.id);
                }
                if let PlacedContent::Shared(r) = &p.content
                    && r.id != shared.get(&r.name).copied()
                {
                    return Err("mismatched shared clip identity");
                }
                match p.loop_length {
                    Some(PlaybackLength::Quarters(q)) if !q.is_positive() => {
                        return Err("invalid loop length");
                    }
                    Some(PlaybackLength::Seconds(t)) if t.is_negative() || t.is_zero() => {
                        return Err("invalid loop length");
                    }
                    _ => {}
                }
                match p.offset {
                    Some(ClipOffset::Quarters(q)) if q.is_negative() => {
                        return Err("negative offset");
                    }
                    Some(ClipOffset::Seconds(t)) if t.is_negative() => {
                        return Err("negative offset");
                    }
                    _ => {}
                }
            }
        }
        names.clear();
        for group in &self.placement_groups {
            ids.add(group.id.0)?;
            if !names.insert(&group.name) {
                return Err("duplicate group name");
            }
            if !group.linked_operations.contains(&GroupOperation::Selection) {
                return Err("group selection missing");
            }
            let mut members = HashSet::new();
            for id in &group.members {
                if !placed.contains(id) || !members.insert(id) {
                    return Err("invalid group member");
                }
            }
        }
        names.clear();
        for c in self.definitions() {
            ids.add(c.id.0)?;
            if !names.insert(&c.name) {
                return Err("duplicate clip name");
            }
            match &c.content {
                ClipContent::Instrument(i) => {
                    let mut instruments = HashSet::new();
                    for d in &i.instruments {
                        ids.add(d.id.0)?;
                        instruments.insert(d.id);
                        for event in &d.events {
                            ids.add(event.id.0)?;
                        }
                    }
                    for o in &i.outputs {
                        ids.add(o.id.0)?;
                        output(&o.selector)?;
                        if o.selector.is_main_port() || !instruments.contains(&o.instrument) {
                            return Err("invalid output owner");
                        }
                    }
                }
                ClipContent::Automation(a) => {
                    check_address(&a.target)?;
                    for point in &a.points {
                        ids.add(point.id.0)?
                    }
                }
                ClipContent::Sample(_) => {}
            }
        }
        names.clear();
        for p in &self.presets {
            ids.add(p.id.0)?;
            if !names.insert(&p.name) {
                return Err("duplicate preset name");
            }
            for group in &p.effects {
                output(&group.selector)?;
                for e in &group.chain {
                    ids.add(e.id.0)?
                }
            }
        }
        for b in &self.buses {
            ids.add(b.id.0)?;
            for e in &b.effects {
                ids.add(e.id.0)?
            }
        }
        if let Some(m) = &self.master {
            for e in &m.effects {
                ids.add(e.id.0)?
            }
        }
        for s in &self.controls.sources {
            let ControlTapAddress::Clip {
                output: selector, ..
            } = &s.from;
            output(selector)?;
        }
        for l in &self.controls.links {
            if let LinkSource::MidiCc { controller, .. } = l.from
                && !crate::midi::is_seven_bit(controller)
            {
                return Err("invalid MIDI controller");
            }
            for t in &l.targets {
                check_address(&t.target)?;
            }
        }
        Ok(())
    }
}
