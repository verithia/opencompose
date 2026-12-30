//! Preset isolation leaves authored control sources in place. An opted-in
//! copy gives the new preset its own writers at the same project times.
use super::*;
use crate::authored::routing::{OutputLookup, PortCatalog};

impl Project {
    /// Inherited targets that can write during an active use of this instrument.
    /// A receiver-compatible clip parameter lane shadows preset inheritance,
    /// using the same predicate as playback and automation validation.
    pub fn preset_automation_losses(
        &self,
        instrument: InstrumentId,
        capabilities: &validation::Capabilities,
    ) -> Vec<Address> {
        let Some((clip, part)) = self.definitions().find_map(|clip| {
            let ClipContent::Instrument(score) = &clip.content else {
                return None;
            };
            let part = score
                .instruments
                .iter()
                .find(|part| part.id == instrument)?;
            Some((clip, part))
        }) else {
            return Vec::new();
        };
        let placements = || {
            self.tracks
                .iter()
                .filter(|row| !row.muted)
                .flat_map(|row| &row.placements)
                .filter(|placement| !placement.muted)
        };
        let Some(clock) = self.prepared_clock() else {
            return Vec::new();
        };
        let clip_id = |placement: &Placement| match &placement.content {
            PlacedContent::Shared(reference) => reference.id,
            PlacedContent::Inline(clip) => Some(clip.id),
        };
        let mut uses = Vec::new();
        for placement in placements().filter(|placement| clip_id(placement) == Some(clip.id)) {
            uses.extend(clock.placement_window(placement));
        }
        if uses.is_empty() {
            return Vec::new();
        }
        let ports = PortCatalog::new(self, capabilities);
        let receivers = OutputLookup::new(self, &ports, capabilities);
        if self.definitions().any(|clip_definition| {
            matches!(&clip_definition.content, ClipContent::Automation(lane)
                if matches!(&lane.target, Address::ClipParameter { clip: name, instrument, .. }
                    if name == &clip.name && instrument == &part.name)
                    && receivers.accepts_automation_receiver(lane))
        }) {
            return Vec::new();
        }
        let Some(preset) = self
            .presets
            .iter()
            .find(|preset| preset.name == part.preset)
        else {
            return Vec::new();
        };
        let lanes: BTreeMap<_, _> = self
            .definitions()
            .filter_map(|definition| {
                let ClipContent::Automation(lane) = &definition.content else {
                    return None;
                };
                if lane.target.preset_name() != Some(&part.preset)
                    || lane.points.is_empty()
                    || !lane.has_valid_receiver_target()
                    || !receivers.accepts_automation_receiver(lane)
                {
                    return None;
                }
                if let Address::PresetOutputEffect { output, effect, .. } = &lane.target {
                    let port = ports.resolve(preset.id, output).ok()?;
                    ports
                        .insert_effect(preset, &port.canonical(), effect)
                        .ok()?;
                    let ClipContent::Instrument(score) = &clip.content else {
                        return None;
                    };
                    ports
                        .selected_output(score, part, preset.id, &port.canonical())
                        .ok()?;
                }
                Some((definition.id, lane))
            })
            .collect();
        if lanes.is_empty() {
            return Vec::new();
        }
        let mut writes: BTreeMap<_, Vec<_>> = BTreeMap::new();
        for placement in placements() {
            if let Some(lane) = clip_id(placement).and_then(|id| lanes.get(&id))
                && let Some((start, end)) = clock.placement_window(placement)
            {
                writes
                    .entry(lane.target.canonical_text())
                    .or_default()
                    .push((start, end, *lane));
            }
        }
        // Compress use windows before testing writes. The sorted ends allow
        // each writer to find the earliest relevant instrument use directly.
        uses.sort_unstable();
        let mut covered: Vec<(_, _)> = Vec::new();
        for (start, end) in uses {
            if let Some(previous) = covered.last_mut()
                && start <= previous.1
            {
                previous.1 = previous.1.max(end);
            } else {
                covered.push((start, end));
            }
        }
        writes
            .into_values()
            .filter_map(|mut writes| {
                writes.sort_by_key(|(start, _, _)| *start);
                writes
                    .iter()
                    .enumerate()
                    .find_map(|(index, (start, end, lane))| {
                        let end = if lane.hold {
                            writes.get(index + 1).map(|(next, _, _)| *next)
                        } else {
                            Some(*end)
                        };
                        let next = covered.partition_point(|(_, end)| end <= start);
                        covered
                            .get(next)
                            .filter(|(use_start, _)| end.is_none_or(|end| *use_start < end))
                            .map(|_| lane.target.clone())
                    })
            })
            .collect()
    }

    pub(super) fn copy_preset_automation(
        &mut self,
        from: &str,
        to: &str,
        ids: &mut Ids,
    ) -> Result<()> {
        let mut names: BTreeSet<_> = self.definitions().map(|clip| clip.name.clone()).collect();
        let mut definitions = BTreeMap::new();
        for clip in self.clips.iter() {
            if matches!(&clip.content, ClipContent::Automation(lane) if lane.target.preset_name() == Some(from))
            {
                definitions.insert(clip.id, copy_lane(clip, to, &mut names, ids)?);
            }
        }
        for row in &mut self.tracks {
            let mut copies = Vec::new();
            for placement in &row.placements {
                let content = match &placement.content {
                    PlacedContent::Shared(source) => {
                        let Some(clip) = source.id.and_then(|id| definitions.get(&id)) else {
                            continue;
                        };
                        ids.reserve(&clip.name)?;
                        reference(clip)
                    }
                    PlacedContent::Inline(clip) if matches!(&clip.content, ClipContent::Automation(lane) if lane.target.preset_name() == Some(from)) => {
                        PlacedContent::Inline(copy_lane(clip, to, &mut names, ids)?.into())
                    }
                    _ => continue,
                };
                ids.reserve(placement)?;
                let mut copy = placement.clone();
                copy.id = PlacementId(ids.next()?);
                // External references and linked groups keep pointing at the
                // source placement. The new writer needs no external name.
                copy.name = None;
                copy.content = content;
                copies.push(copy);
            }
            if !copies.is_empty() {
                row.make_mut().placements.extend(copies);
            }
        }
        self.clips
            .extend(definitions.into_values().map(Shared::new));
        Ok(())
    }
}

fn copy_lane(
    clip: &ClipDefinition,
    preset: &str,
    names: &mut BTreeSet<String>,
    ids: &mut Ids,
) -> Result<ClipDefinition> {
    ids.reserve(clip)?;
    ids.reserve(&preset)?;
    let stem = format!("{} copy", clip.name);
    let name = std::iter::once(stem.clone())
        .chain((2..=names.len() + 2).map(|suffix| format!("{stem} {suffix}")))
        .find(|name| names.insert(name.clone()))
        .ok_or(EditError::Limit)?;
    ids.reserve(&name)?;
    let mut copy = clip.clone();
    Project::reidentify_clip(&mut copy, &name, ids)?;
    let ClipContent::Automation(lane) = &mut copy.content else {
        return Err(EditError::Target);
    };
    preset.clone_into(preset_symbol(&mut lane.target).ok_or(EditError::Target)?);
    Ok(copy)
}
