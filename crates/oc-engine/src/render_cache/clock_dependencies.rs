//! Qualify the media actually observed by the offline mixer at each tap.

use crate::graph::range_dependencies::{SignalDependencies, SignalNode};
use crate::media_cache::MediaKey;
use crate::render_cancel::{self, CancelToken};
use oc_audio::bounded_file::{FileStamp, open_regular_no_follow};
use oc_dsl::ast::{Effect, EffectType, ParamValue, PresetDef, Project, Track};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap};
use std::io::Read;

pub const MAX_TAP_MEDIA_FACTS: usize = 128;
const MAX_OBSERVED_MEDIA: usize = 1024;
const MAX_HASH_BYTES: u64 = 1024 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DependencyIssue {
    HostedInstrument,
    HostedInsert,
    InstrumentMediaUnverified,
    InstrumentTimingUnverified,
    InsertMediaUnverified,
    ClipMediaUnverified,
    MediaIdentityChanged,
    EvidenceBudget,
    GraphUnavailable,
    ReusedSource,
}

#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub struct MediaDependency {
    /// Opaque identities let a comparison distinguish a new authored resource
    /// from changed bytes behind either the same authored or resolved locator.
    pub reference_id: String,
    pub location_id: String,
    pub sha256: String,
    pub encoded_bytes: u64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct TapDependencies {
    pub engine_build: String,
    pub deterministic: bool,
    pub issues: BTreeSet<DependencyIssue>,
    pub media: BTreeSet<MediaDependency>,
}

impl TapDependencies {
    pub fn new() -> Self {
        Self {
            engine_build: env!("OC_PRESET_TRIM_BUILD").into(),
            deterministic: true,
            issues: BTreeSet::new(),
            media: BTreeSet::new(),
        }
    }

    pub fn issue(&mut self, issue: DependencyIssue) {
        self.deterministic = false;
        self.issues.insert(issue);
    }

    pub fn include(&mut self, source: &Self) {
        if self.issues.contains(&DependencyIssue::EvidenceBudget) {
            return;
        }
        if !source.deterministic {
            self.deterministic = false;
        }
        self.issues.extend(source.issues.iter().copied());
        self.media.extend(source.media.iter().cloned());
        self.limit_media(MAX_TAP_MEDIA_FACTS);
    }

    pub fn limit_media(&mut self, limit: usize) {
        if self.media.len() > limit {
            self.issue(DependencyIssue::EvidenceBudget);
        }
        while self.media.len() > limit {
            self.media.pop_last();
        }
    }
}

impl Default for TapDependencies {
    fn default() -> Self {
        Self::new()
    }
}

pub struct RangeDependencies {
    pub master: TapDependencies,
    pub tracks: Vec<TapDependencies>,
    pub buses: Vec<TapDependencies>,
}

#[derive(Default)]
struct TrackObservation {
    issues: BTreeSet<DependencyIssue>,
    media: BTreeSet<usize>,
    pending_sample_sources: usize,
}

#[derive(Clone, Eq, Hash, PartialEq)]
struct Observation {
    reference_id: String,
    key: MediaKey,
}

#[derive(Default)]
pub(super) struct CaptureDependencies {
    tracks: Vec<TrackObservation>,
    media: HashMap<Observation, usize>,
    signals: Option<SignalDependencies>,
    bus_issues: HashMap<usize, BTreeSet<DependencyIssue>>,
    track_insert_issues: HashMap<usize, BTreeSet<DependencyIssue>>,
    master_issues: BTreeSet<DependencyIssue>,
}

impl CaptureDependencies {
    pub(super) fn prepare_tracks(&mut self, dirty: &[bool]) {
        self.tracks
            .resize_with(dirty.len(), TrackObservation::default);
        for (track, &dirty) in self.tracks.iter_mut().zip(dirty) {
            if !dirty {
                track.issues.insert(DependencyIssue::ReusedSource);
            }
        }
    }

    pub(super) fn source_inserts(&mut self, target: usize, effects: &[Effect]) {
        self.tracks[target].issues.extend(insert_issues(effects));
    }

    pub(super) fn instrument(
        &mut self,
        target: usize,
        hosted: bool,
        builtin: bool,
        preset: Option<&PresetDef>,
        track: &Track,
    ) {
        let id = preset.and_then(|preset| preset.plugin.as_deref());
        let observation = &mut self.tracks[target];
        let sample_instrument = matches!(
            id,
            Some(oc_synth::sampler::PLUGIN_ID | oc_synth::drumkit::PLUGIN_ID)
        );
        let issue = if hosted {
            Some(DependencyIssue::HostedInstrument)
        } else if builtin && sample_instrument {
            observation.pending_sample_sources += 1;
            if id == Some(oc_synth::drumkit::PLUGIN_ID)
                && (preset.is_some_and(|preset| instrument_files(&preset.params))
                    || track.engine_params.as_deref().is_some_and(instrument_files))
            {
                // The duration probe has no version receipt, even when the
                // subsequent kit voice decoder can report its exact files.
                Some(DependencyIssue::InstrumentTimingUnverified)
            } else {
                None
            }
        } else if !builtin
            || !matches!(
                id,
                None | Some("builtin.test_tone" | oc_synth::synth::PLUGIN_ID)
            )
            || preset.is_some_and(|preset| {
                preset.state.is_some()
                    || preset.create_from.is_some()
                    || preset.file.is_some()
                    || instrument_files(&preset.params)
            })
            || track.engine_params.as_deref().is_some_and(instrument_files)
        {
            Some(DependencyIssue::InstrumentMediaUnverified)
        } else {
            None
        };
        observation.issues.extend(issue);
    }

    pub(super) fn observe_instrument_samples(
        &mut self,
        index: usize,
        evidence: oc_synth::sampler::LoadedSampleEvidence,
    ) {
        let track = &mut self.tracks[index];
        track.pending_sample_sources = track.pending_sample_sources.saturating_sub(1);
        if evidence.incomplete {
            track
                .issues
                .insert(DependencyIssue::InstrumentMediaUnverified);
        }
        for file in evidence.files {
            self.observe_file(
                index,
                file.requested.as_os_str().as_encoded_bytes(),
                MediaKey::from_stamp(file.canonical, file.stamp),
            );
        }
    }

    pub(super) fn observe_clip(&mut self, index: usize, reference: &str, key: Option<MediaKey>) {
        if let Some(key) = key.filter(|key| key.version.is_some()) {
            self.observe_file(index, reference.as_bytes(), key);
        } else {
            self.tracks[index]
                .issues
                .insert(DependencyIssue::ClipMediaUnverified);
        }
    }

    fn observe_file(&mut self, index: usize, reference: &[u8], key: MediaKey) {
        let track = &mut self.tracks[index];
        let observation = Observation {
            reference_id: digest(reference),
            key,
        };
        let next = self.media.len();
        if next >= MAX_OBSERVED_MEDIA && !self.media.contains_key(&observation) {
            track.issues.insert(DependencyIssue::EvidenceBudget);
            return;
        }
        track
            .media
            .insert(*self.media.entry(observation).or_insert(next));
    }

    pub(super) fn graph(&mut self, graph: &crate::graph::AudioGraph, project: &Project) {
        let Some(signals) = graph.signal_dependencies() else {
            return;
        };
        self.master_issues = project
            .master
            .iter()
            .flat_map(|master| insert_issues(&master.effects))
            .collect();
        self.track_insert_issues = project
            .tracks
            .iter()
            .enumerate()
            .filter_map(|(index, track)| {
                let issues = insert_issues(&track.effects);
                (!issues.is_empty()).then_some((index, issues))
            })
            .collect();
        self.bus_issues = project
            .buses
            .iter()
            .filter_map(|bus| {
                let &index = signals.buses.get(&bus.name)?;
                let issues = insert_issues(&bus.effects);
                (!issues.is_empty()).then_some((index, issues))
            })
            .collect();
        self.signals = Some(signals);
    }

    pub(super) fn finish(
        self,
        tracks: usize,
        buses: &[String],
        cancel: Option<&CancelToken>,
    ) -> Result<RangeDependencies, String> {
        if render_cancel::stopped(cancel) {
            return Err(render_cancel::cancelled());
        }
        let mut by_index = vec![None; self.media.len()];
        for (key, index) in &self.media {
            by_index[*index] = Some(key);
        }
        let mut hashed = HashMap::new();
        let mut remaining_bytes = MAX_HASH_BYTES;
        let mut remaining_walk = 262_144;
        let mut prove = |root| {
            let mut proof = TapDependencies::new();
            let (Some(signals), Some(root)) = (&self.signals, root) else {
                proof.issue(DependencyIssue::GraphUnavailable);
                return Ok(proof);
            };
            let mut media = BTreeSet::new();
            let complete = signals.visit(root, &mut remaining_walk, |node| {
                use SignalNode::*;
                match node {
                    TrackSource(index) => {
                        if let Some(track) = self.tracks.get(index) {
                            proof.issues.extend(track.issues.iter().copied());
                            if track.pending_sample_sources != 0 {
                                proof.issue(DependencyIssue::InstrumentMediaUnverified);
                            }
                            media.extend(track.media.iter().copied());
                        } else {
                            proof.issue(DependencyIssue::GraphUnavailable);
                        }
                    }
                    Master => proof.issues.extend(self.master_issues.iter().copied()),
                    BusInsert(index) => proof
                        .issues
                        .extend(self.bus_issues.get(&index).into_iter().flatten().copied()),
                    TrackInsert(index) => proof.issues.extend(
                        self.track_insert_issues
                            .get(&index)
                            .into_iter()
                            .flatten()
                            .copied(),
                    ),
                    TrackOutput(_) | BusOutput(_) => {}
                }
            });
            if !complete || media.len() > MAX_TAP_MEDIA_FACTS {
                proof.issue(DependencyIssue::EvidenceBudget);
            }
            for index in media.into_iter().take(MAX_TAP_MEDIA_FACTS) {
                let observed = by_index[index].expect("observed media index");
                let result = hashed
                    .entry(&observed.key)
                    .or_insert_with(|| fingerprint(&observed.key, &mut remaining_bytes, cancel));
                if render_cancel::stopped(cancel) {
                    return Err(render_cancel::cancelled());
                }
                match result {
                    Ok((sha256, encoded_bytes)) => {
                        proof.media.insert(MediaDependency {
                            reference_id: observed.reference_id.clone(),
                            location_id: digest(observed.key.path.as_os_str().as_encoded_bytes()),
                            sha256: sha256.clone(),
                            encoded_bytes: *encoded_bytes,
                        });
                    }
                    Err(issue) => proof.issue(*issue),
                }
            }
            proof.deterministic = proof.issues.is_empty();
            Ok(proof)
        };
        let master = prove(Some(SignalNode::Master))?;
        let buses =
            buses
                .iter()
                .map(|name| {
                    prove(self.signals.as_ref().and_then(|graph| {
                        graph.buses.get(name).copied().map(SignalNode::BusOutput)
                    }))
                })
                .collect::<Result<_, _>>()?;
        let tracks = (0..tracks)
            .map(|index| prove(Some(SignalNode::TrackOutput(index))))
            .collect::<Result<_, _>>()?;
        Ok(RangeDependencies {
            master,
            tracks,
            buses,
        })
    }
}

fn insert_issues(effects: &[Effect]) -> BTreeSet<DependencyIssue> {
    effects
        .iter()
        .filter_map(|effect| match effect.effect_type {
            EffectType::Plugin(_) => Some(DependencyIssue::HostedInsert),
            EffectType::TransferShaper
                if effect.params.iter().any(|(key, value)| {
                    key == "curve_file"
                        && matches!(value, ParamValue::String(path) if !path.is_empty())
                }) =>
            {
                Some(DependencyIssue::InsertMediaUnverified)
            }
            _ => None,
        })
        .collect()
}

fn instrument_files(params: &[(String, ParamValue)]) -> bool {
    oc_synth::synth::project_patch_asset_paths(params)
        .into_iter()
        .any(|asset| asset.is_some())
        || params.iter().any(|(key, value)| {
            matches!(value, ParamValue::String(path) if !path.is_empty())
                && oc_dsl::media::instrument_parameter_media(key).is_some()
        })
}

fn digest(value: &[u8]) -> String {
    format!("{:x}", Sha256::digest(value))
}

fn fingerprint(
    key: &MediaKey,
    budget: &mut u64,
    cancel: Option<&CancelToken>,
) -> Result<(String, u64), DependencyIssue> {
    let changed = DependencyIssue::MediaIdentityChanged;
    let expected = key.version.ok_or(changed)?;
    let mut file = open_regular_no_follow(&key.path).map_err(|_| changed)?;
    if FileStamp::read(&file).ok() != Some(expected) {
        return Err(changed);
    }
    *budget = budget
        .checked_sub(expected.length)
        .ok_or(DependencyIssue::EvidenceBudget)?;
    let mut remaining = expected.length;
    let mut hasher = Sha256::new();
    let mut block = [0; 64 * 1024];
    while remaining > 0 {
        if render_cancel::stopped(cancel) {
            return Err(changed);
        }
        let len = remaining.min(block.len() as u64) as usize;
        file.read_exact(&mut block[..len]).map_err(|_| changed)?;
        hasher.update(&block[..len]);
        remaining -= len as u64;
    }
    if FileStamp::read(&file).ok() != Some(expected)
        || FileStamp::read_path_metadata(&key.path).ok() != Some(expected)
    {
        return Err(changed);
    }
    Ok((format!("{:x}", hasher.finalize()), expected.length))
}
