use super::{ClipDocument, ClipSession};
use crate::state::clip_document::inspection::clip_uses;
use oc_dsl::authored::{
    self, ClipContent, ClipDefinition, Effect, IdentityAnchor, PlacedContent, PlacementId, Project,
    ShorthandScope,
};

/// The same ordinal in the live project and its source reader names the same
/// declaration even when its stable and parser identities differ.
#[derive(Clone, Copy)]
pub(super) enum Slot {
    Track(usize),
    Placement(usize, usize),
    Clip(ClipSlot),
    Instrument(ClipSlot, usize),
    Preset(usize),
    Bus(usize),
    PresetEffect(usize, usize, usize),
    BusEffect(usize, usize),
    MasterEffect(usize),
}

#[derive(Clone, Copy)]
pub(super) enum ClipSlot {
    Shared(usize),
    Inline(usize, usize),
}

pub(super) struct Target<'a> {
    pub kind: &'static str,
    pub id: u64,
    pub name: &'a str,
}

impl From<authored::DefinitionSlot> for ClipSlot {
    fn from(slot: authored::DefinitionSlot) -> Self {
        match slot {
            authored::DefinitionSlot::TopLevel { index, .. } => Self::Shared(index),
            authored::DefinitionSlot::Inline { row, slot, .. } => Self::Inline(row, slot),
        }
    }
}

fn clips(project: &Project) -> impl Iterator<Item = (ClipSlot, &ClipDefinition)> {
    project
        .definition_slots()
        .map(|(slot, clip)| (slot.into(), &**clip))
}

fn effects(project: &Project) -> impl Iterator<Item = (Slot, &Effect)> {
    let preset = project.presets.iter().enumerate().flat_map(|(i, preset)| {
        preset
            .effects
            .iter()
            .enumerate()
            .flat_map(move |(j, group)| {
                group
                    .chain
                    .iter()
                    .enumerate()
                    .map(move |(k, effect)| (Slot::PresetEffect(i, j, k), effect))
            })
    });
    let bus = project.buses.iter().enumerate().flat_map(|(i, bus)| {
        bus.effects
            .iter()
            .enumerate()
            .map(move |(j, effect)| (Slot::BusEffect(i, j), effect))
    });
    let master = project.master.iter().flat_map(|master| {
        master
            .effects
            .iter()
            .enumerate()
            .map(|(i, effect)| (Slot::MasterEffect(i), effect))
    });
    preset.chain(bus).chain(master)
}

impl ClipSlot {
    fn definition(self, project: &Project) -> Option<&ClipDefinition> {
        match self {
            Self::Shared(i) => Some(project.clips.get(i)?),
            Self::Inline(row, slot) => {
                match &project.tracks.get(row)?.placements.get(slot)?.content {
                    PlacedContent::Inline(clip) => Some(clip),
                    PlacedContent::Shared(_) => None,
                }
            }
        }
    }
}

impl Slot {
    pub(super) fn shorthand(self, project: &Project) -> Option<ShorthandScope<'_>> {
        match self {
            Self::Track(_) | Self::Clip(ClipSlot::Shared(_)) => Some(ShorthandScope::Blocks),
            Self::Clip(ClipSlot::Inline(..)) => Some(ShorthandScope::InlineClip),
            Self::Placement(row, _) => Some(ShorthandScope::Placement {
                track: &project.tracks.get(row)?.name,
            }),
            Self::Instrument(slot, _) => {
                let ClipContent::Instrument(body) = &slot.definition(project)?.content else {
                    return None;
                };
                Some(ShorthandScope::Instrument { step: body.step })
            }
            _ => None,
        }
    }

    pub(super) fn find(
        project: &Project,
        kind: &str,
        id: u64,
        session: Option<&ClipSession>,
    ) -> Option<Self> {
        match kind {
            "track" => {
                ClipSession::track_slot(session, project, authored::TrackId(id)).map(Self::Track)
            }
            "placement" => {
                let (row, slot) = ClipSession::placement_slot(session, project, PlacementId(id))?;
                Some(Self::Placement(row, slot))
            }
            "clip" => ClipSession::definition_slot(session, project, authored::ClipId(id))
                .map(|slot| Self::Clip(slot.into())),
            "instrument" => clips(project).find_map(|(slot, clip)| {
                let ClipContent::Instrument(body) = &clip.content else {
                    return None;
                };
                let index = body.instruments.iter().position(|part| part.id.0 == id)?;
                Some(Self::Instrument(slot, index))
            }),
            "preset" => {
                ClipSession::preset_slot(session, project, authored::PresetId(id)).map(Self::Preset)
            }
            "bus" => ClipSession::bus_slot(session, project, authored::BusId(id)).map(Self::Bus),
            "effect" => {
                effects(project).find_map(|(slot, effect)| (effect.id.0 == id).then_some(slot))
            }
            _ => None,
        }
    }

    pub(super) fn target(self, project: &Project) -> Option<Target<'_>> {
        let (kind, id, name) = match self {
            Self::Track(i) => {
                let track = project.tracks.get(i)?;
                ("track", track.id.0, track.name.as_str())
            }
            Self::Placement(i, j) => {
                let placement = project.tracks.get(i)?.placements.get(j)?;
                (
                    "placement",
                    placement.id.0,
                    placement.name.as_deref().unwrap_or_default(),
                )
            }
            Self::Clip(slot) => {
                let clip = slot.definition(project)?;
                ("clip", clip.id.0, clip.name.as_str())
            }
            Self::Instrument(slot, i) => {
                let ClipContent::Instrument(body) = &slot.definition(project)?.content else {
                    return None;
                };
                let part = body.instruments.get(i)?;
                ("instrument", part.id.0, part.name.as_str())
            }
            Self::Preset(i) => {
                let preset = project.presets.get(i)?;
                ("preset", preset.id.0, preset.name.as_str())
            }
            Self::Bus(i) => {
                let bus = project.buses.get(i)?;
                ("bus", bus.id.0, bus.name.as_str())
            }
            Self::PresetEffect(..) | Self::BusEffect(..) | Self::MasterEffect(_) => {
                let effect = self.effect(project)?;
                (
                    "effect",
                    effect.id.0,
                    effect.label.as_deref().unwrap_or_default(),
                )
            }
        };
        Some(Target { kind, id, name })
    }

    pub(super) fn anchor(self, id: u64, replacement: u64) -> IdentityAnchor {
        match self {
            Self::Track(_) => {
                IdentityAnchor::Track(authored::TrackId(id), authored::TrackId(replacement))
            }
            Self::Placement(..) => {
                IdentityAnchor::Placement(PlacementId(id), PlacementId(replacement))
            }
            Self::Clip(_) => {
                IdentityAnchor::Clip(authored::ClipId(id), authored::ClipId(replacement))
            }
            Self::Instrument(..) => IdentityAnchor::Instrument(
                authored::InstrumentId(id),
                authored::InstrumentId(replacement),
            ),
            Self::Preset(_) => {
                IdentityAnchor::Preset(authored::PresetId(id), authored::PresetId(replacement))
            }
            Self::Bus(_) => IdentityAnchor::Bus(authored::BusId(id), authored::BusId(replacement)),
            Self::PresetEffect(..) | Self::BusEffect(..) | Self::MasterEffect(_) => {
                IdentityAnchor::Effect(authored::EffectId(id), authored::EffectId(replacement))
            }
        }
    }

    fn effect(self, project: &Project) -> Option<&Effect> {
        match self {
            Self::PresetEffect(i, j, k) => project.presets.get(i)?.effects.get(j)?.chain.get(k),
            Self::BusEffect(i, j) => project.buses.get(i)?.effects.get(j),
            Self::MasterEffect(i) => project.master.as_ref()?.effects.get(i),
            _ => None,
        }
    }

    pub(super) fn extract_count(
        self,
        project: &Project,
        document: Option<&ClipDocument>,
    ) -> Option<usize> {
        match self {
            Self::Track(i) => Some(project.tracks.get(i)?.placements.len()),
            Self::Placement(..) => Some(1),
            Self::Clip(slot) | Self::Instrument(slot, _) => {
                let id = slot.definition(project)?.id;
                let definition = match slot {
                    ClipSlot::Shared(index) => authored::DefinitionSlot::TopLevel { index, id },
                    ClipSlot::Inline(row, slot) => {
                        authored::DefinitionSlot::Inline { row, slot, id }
                    }
                };
                Some(
                    document
                        .and_then(|doc| doc.indexed_clip_uses(definition))
                        .unwrap_or_else(|| clip_uses(project, id)),
                )
            }
            Self::Preset(slot) | Self::PresetEffect(slot, ..) => document?
                .inspection_targets()
                .preset_owner_uses(slot, project.presets.get(slot)?.id),
            Self::Bus(_) | Self::BusEffect(..) | Self::MasterEffect(_) => Some(0),
        }
    }
}
