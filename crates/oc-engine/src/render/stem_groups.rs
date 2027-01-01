//! Turn physical taps into the authored playback channels and buses published
//! in the stem set. Grouping happens after every renderer processes its tail.
use super::StemExportBuffer;
use crate::graph::StemCaptureSelection;
use oc_dsl::{
    ast::Project as Score,
    authored::{
        ClipContent, InstrumentId, Project,
        lowering::{
            LowerError,
            contributions::{ExportScore, MixOwner, Performance, Receiver, Stage},
            instance_key,
        },
        validation::Capabilities,
    },
};
use std::collections::{BTreeMap, BTreeSet, HashMap};

#[derive(Clone, Default)]
pub struct StemGroups {
    tracks: BTreeMap<String, String>,
    buses: BTreeMap<String, String>,
}

impl StemGroups {
    /// Lower once so the captured graph and the provenance have identical
    /// indices, including aliases resolved by the native output inventory.
    pub fn lower(
        project: &Project,
        capabilities: &Capabilities,
    ) -> Result<(Score, Self), LowerError> {
        let (export, groups) = Self::lower_with_contributions(project, capabilities)?;
        Ok((export.score, groups))
    }

    /// Retain the source identities alongside the exact score used for stems.
    pub fn lower_with_contributions(
        project: &Project,
        capabilities: &Capabilities,
    ) -> Result<(ExportScore, Self), LowerError> {
        let export = project.lower_with_contributions_and_capabilities(capabilities)?;
        let ExportScore {
            score,
            contributions,
        } = &export;
        let definitions: BTreeMap<_, _> =
            project.definitions().map(|clip| (clip.id, clip)).collect();
        let instruments: BTreeMap<InstrumentId, _> = definitions
            .values()
            .filter_map(|clip| match &clip.content {
                ClipContent::Instrument(parts) => Some(&parts.instruments),
                _ => None,
            })
            .flatten()
            .map(|part| (part.id, part.name.as_str()))
            .collect();
        let mut groups = Self::default();
        let mut channels = HashMap::new();
        let mut track_ids = Vec::new();
        for (track, source) in score.tracks.iter().zip(contributions.sources()) {
            let part = match source.performance {
                Performance::Instrument { id, .. } => Some(id),
                Performance::Sample { .. } => None,
            };
            let next_id = channels.len();
            track_ids.push(*channels.entry((source.clip, part)).or_insert(next_id));
            let clip = definitions[&source.clip];
            let name = part.map_or("sample", |id| instruments[&id]);
            groups
                .tracks
                .insert(track.name.clone(), instance_key(&clip.name, name));
        }

        let mut stages = HashMap::new();
        let mut bus_ids = Vec::new();
        for (bus, &stage) in score.buses.iter().zip(contributions.stages()) {
            let stage = match stage {
                Stage::Input { owner, routing } => Stage::Input {
                    owner: match owner {
                        MixOwner::Bus(_) => owner,
                        MixOwner::Main(source) => MixOwner::Main(track_ids[source]),
                        MixOwner::Additional {
                            source,
                            output,
                            port,
                        } => MixOwner::Additional {
                            source: track_ids[source],
                            output,
                            port,
                        },
                    },
                    routing,
                },
                Stage::Inserts { input } => Stage::Inserts {
                    input: bus_ids[input],
                },
                Stage::Fader { input } => Stage::Fader {
                    input: bus_ids[input],
                },
                Stage::Send { input, ordinal } => Stage::Send {
                    input: bus_ids[input],
                    ordinal,
                },
                Stage::Detector {
                    receiver: Receiver::Inserts(index),
                    slot,
                    input,
                } => Stage::Detector {
                    receiver: Receiver::Inserts(bus_ids[index]),
                    slot,
                    input,
                },
                Stage::Detector { .. } | Stage::Sink | Stage::MasterSum => stage,
            };
            let next_id = stages.len();
            let id = *stages.entry(stage).or_insert(next_id);
            bus_ids.push(id);
            let name = if matches!(
                stage,
                Stage::Input {
                    owner: MixOwner::Bus(_),
                    ..
                }
            ) {
                bus.name.clone()
            } else {
                format!("\u{1f}stage.{id}")
            };
            groups.buses.insert(bus.name.clone(), name);
        }
        Ok((export, groups))
    }

    /// Resolve public bus names to all graph taps in that bus stem.
    pub fn capture_selection(
        &self,
        mut selection: StemCaptureSelection,
    ) -> Result<StemCaptureSelection, String> {
        if let Some(names) = &mut selection.buses {
            let available: BTreeSet<_> = self.buses.values().map(String::as_str).collect();
            if let Some(name) = names.iter().find(|name| !available.contains(name.as_str())) {
                return Err(format!("stem bus '{name}' does not exist"));
            }
            let requested: BTreeSet<_> = names.iter().map(String::as_str).collect();
            *names = self
                .buses
                .iter()
                .filter(|(_, group)| requested.contains(group.as_str()))
                .map(|(tap, _)| tap.clone())
                .collect();
        }
        Ok(selection)
    }

    pub(super) fn track<'a>(&'a self, name: &'a str) -> &'a str {
        self.tracks.get(name).map_or(name, String::as_str)
    }

    pub(super) fn bus<'a>(&'a self, name: &'a str) -> &'a str {
        self.buses.get(name).map_or(name, String::as_str)
    }
}

/// Add buffers only when both their displayed routing and their contribution
/// to the master agree. A stem marked as a summand must contain only summands.
pub(super) fn combine(stems: Vec<StemExportBuffer>) -> Vec<StemExportBuffer> {
    let mut groups = HashMap::new();
    let mut combined: Vec<StemExportBuffer> = Vec::new();
    for stem in stems {
        let key = (
            stem.role,
            stem.name.clone(),
            stem.output.clone(),
            stem.mix_sum_member,
        );
        match groups.entry(key) {
            std::collections::hash_map::Entry::Occupied(entry) => {
                let group: &mut StemExportBuffer = &mut combined[*entry.get()];
                for (sample, other) in group.samples.iter_mut().zip(stem.samples) {
                    *sample += other;
                }
            }
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert(combined.len());
                combined.push(stem);
            }
        }
    }
    combined
}
