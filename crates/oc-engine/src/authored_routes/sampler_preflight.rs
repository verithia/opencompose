//! Sampler eligibility diagnostics for a resolved playback score.

mod cache;
#[cfg(test)]
mod tests;
pub use cache::SamplerPreflightCache;

use super::MissingSfzSample;
use crate::interpret::{InterpretSettings, sampler_note_onsets};
use oc_dsl::{
    ast::{Pitch, Project as Score},
    authored::{
        ClipContent, ClipId, DeviceKind, EventId, InstrumentId, PlacementId, PresetDefinition,
        PresetId, PresetSource, Project, Value,
        lowering::contributions::{ContributionMap, Performance},
    },
    source_map::ByteSpan,
};
use oc_synth::sampler::{PLUGIN_ID, SamplerCoverage, TriggerCoverage, patch_from_params_in};
use serde::Serialize;
use std::{
    collections::{BTreeSet, HashMap, hash_map::Entry},
    fmt,
    path::Path,
};

const MAX_SUMMARIES: usize = 64;
const MAX_PAGE_SIZE: usize = 128;
const MAX_CACHED_SOURCE_BYTES: usize = 16 * 1024 * 1024;
const MAX_CACHED_SOURCES: usize = 256;
const SOURCE_MISMATCH: &str =
    "Sampler preflight requires the source identities for this playback score";

pub struct SamplerPreflightOptions<'a> {
    pub cache: Option<&'a SamplerPreflightCache>,
    pub root: Option<&'a Path>,
    pub sample_rate: u32,
    /// Look up an authored event's byte span in the same document snapshot.
    pub source_span: Option<&'a dyn Fn(u64) -> Option<ByteSpan>>,
    pub page: Option<SamplerCoveragePageRequest>,
}

impl Default for SamplerPreflightOptions<'_> {
    fn default() -> Self {
        Self {
            cache: None,
            root: None,
            sample_rate: 48_000,
            source_span: None,
            page: None,
        }
    }
}

#[derive(Clone, Copy)]
pub struct SamplerCoveragePageRequest {
    pub offset: usize,
    pub limit: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct SamplerPreflight {
    pub missing_sfz_samples: Vec<MissingSfzSample>,
    pub coverage: SamplerCoverageReport,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct SamplerCoverageReport {
    pub sample_rate: u32,
    pub diagnostics: Vec<SamplerCoverageDiagnostic>,
    pub unmapped_notes: usize,
    pub partial_sequence_notes: usize,
    /// Findings outside the bounded set of summary groups.
    pub omitted_occurrences: usize,
    pub page: Option<SamplerCoveragePage>,
}

impl SamplerCoverageReport {
    pub fn is_empty(&self) -> bool {
        self.unmapped_notes == 0 && self.partial_sequence_notes == 0
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SamplerCoveragePage {
    pub offset: usize,
    pub total: usize,
    /// Individual findings in onset order, including those outside the summary.
    pub occurrences: Vec<SamplerCoverageDiagnostic>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum SamplerCoverageCode {
    #[serde(rename = "sampler.unmapped_note")]
    UnmappedNote,
    #[serde(rename = "sampler.partial_sequence")]
    PartialSequence,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SamplerCoverageSeverity {
    Warning,
    Info,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SamplerCoverageReason {
    MissingKey,
    MissingVelocity,
    PartialSequence {
        cycle_length: u32,
        covered_positions: u32,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct SamplerCoverageRange {
    pub min: u8,
    pub max: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct SamplerCoverageOccurrence {
    pub event: EventId,
    /// Zero-based note index in the authored event.
    pub member: usize,
    /// Zero-based placement pass.
    pub pass: usize,
    pub time_samples: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SamplerCoverageDiagnostic {
    pub code: SamplerCoverageCode,
    pub severity: SamplerCoverageSeverity,
    pub reason: SamplerCoverageReason,
    pub preset: String,
    pub clip: String,
    pub clip_id: ClipId,
    pub instrument: String,
    pub instrument_id: InstrumentId,
    pub placement: PlacementId,
    pub placement_name: Option<String>,
    pub note: u8,
    pub velocity: u8,
    pub count: usize,
    pub first: SamplerCoverageOccurrence,
    pub span: Option<ByteSpan>,
    pub entirely_unmapped: bool,
    /// Mapped keys for a key gap, or mapped velocities for a velocity gap.
    pub available_ranges: Vec<SamplerCoverageRange>,
}

impl fmt::Display for SamplerCoverageDiagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let pitch =
            Pitch::from_midi(self.note).map_or_else(|| self.note.to_string(), |p| p.to_text());
        write!(
            f,
            "{} (preset '{}'), {pitch} (MIDI {}) at velocity {}: ",
            self.instrument, self.preset, self.note, self.velocity
        )?;
        match self.reason {
            SamplerCoverageReason::MissingKey => write!(f, "no region maps this key")?,
            SamplerCoverageReason::MissingVelocity => write!(f, "no region maps this velocity")?,
            SamplerCoverageReason::PartialSequence {
                cycle_length,
                covered_positions,
            } => {
                write!(
                    f,
                    "the round-robin map covers {covered_positions} of {cycle_length} positions"
                )?;
            }
        }
        if !self.available_ranges.is_empty() {
            let label = match self.reason {
                SamplerCoverageReason::MissingKey => "mapped MIDI keys",
                _ => "mapped velocities",
            };
            write!(f, " ({label} ")?;
            for (index, range) in self.available_ranges.iter().enumerate() {
                if index > 0 {
                    write!(f, ", ")?;
                }
                write!(f, "{}", range.min)?;
                if range.max != range.min {
                    write!(f, "–{}", range.max)?;
                }
            }
            write!(f, ")")?;
        }
        write!(
            f,
            ". {} occurrence{}",
            self.count,
            if self.count == 1 { "" } else { "s" }
        )?;
        if self.entirely_unmapped {
            write!(f, ". Every checked note for this instrument is unmapped")?;
        }
        Ok(())
    }
}

/// A sampler with a single sample maps every key and velocity by definition.
/// Only SFZ banks need a coverage report or SFZ media inspection.
pub fn has_sfz_samplers(project: &Project) -> bool {
    project
        .presets
        .iter()
        .any(|preset| sfz_label(preset).is_some())
}

pub(super) fn sfz_label(preset: &PresetDefinition) -> Option<&str> {
    if !matches!(&preset.source, PresetSource::Device { kind: DeviceKind::Builtin, plugin: Some(plugin), .. }
        if plugin == PLUGIN_ID)
    {
        return None;
    }
    let mut file = None;
    for (key, value) in &preset.params {
        if let Some([group, field]) = key.schema_path()
            && group == "sampler"
            && let Value::Text(text) | Value::Symbol(text) = value
        {
            match field.as_str() {
                "sfz_text" => return Some("<inline sfz>"),
                "sfz_file" => file = Some(text.as_str()),
                _ => {}
            }
        }
    }
    file
}

struct Bank {
    coverage: Option<SamplerCoverage>,
    checked: HashMap<(u8, u8), TriggerCoverage>,
}

#[derive(Clone, Copy)]
struct Finding {
    track: usize,
    note: u8,
    velocity: u8,
    reason: SamplerCoverageReason,
    first: SamplerCoverageOccurrence,
    count: usize,
}

/// Check the nonzero note-ons in the same lowered score and source-lane
/// projection used for playback. A selected score retains its detector inputs.
pub fn sampler_preflight(
    project: &Project,
    score: &Score,
    contributions: &ContributionMap,
    options: SamplerPreflightOptions<'_>,
) -> Result<SamplerPreflight, String> {
    let mut report = SamplerPreflight::default();
    report.coverage.sample_rate = options.sample_rate;
    report.coverage.page = options.page.map(|request| SamplerCoveragePage {
        offset: request.offset,
        total: 0,
        occurrences: Vec::new(),
    });
    let authored_presets: HashMap<_, _> = project
        .presets
        .iter()
        .filter_map(|preset| {
            sfz_label(preset).map(|label| (preset.id, (preset.name.as_str(), label)))
        })
        .collect();
    if authored_presets.is_empty() {
        return Ok(report);
    }
    let sources = contributions.sources();
    if sources.len() != score.tracks.len() {
        return Err(SOURCE_MISMATCH.into());
    }
    let score_presets: HashMap<_, _> = score.presets.iter().map(|p| (p.name.as_str(), p)).collect();
    let mut banks = HashMap::<PresetId, Bank>::new();
    let mut revisions = HashMap::new();
    let mut sfz_sources = HashMap::new();
    let mut cached_source_bytes = 0;
    let mut target_tracks = BTreeSet::new();
    for (track_index, (track, source)) in score.tracks.iter().zip(sources).enumerate() {
        let Performance::Instrument { preset, notes, .. } = &source.performance else {
            continue;
        };
        let Some(&(preset_name, label)) = authored_presets.get(preset) else {
            continue;
        };
        let settings = track
            .preset
            .as_deref()
            .and_then(|name| score_presets.get(name))
            .filter(|settings| settings.plugin.as_deref() == Some(PLUGIN_ID))
            .ok_or(SOURCE_MISMATCH)?;
        let bank = match banks.entry(*preset) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                let cached_sources = sfz_sources.len();
                let patch = patch_from_params_in(&settings.params, options.root, &mut sfz_sources)?;
                // Retain a bounded source snapshot for banks sharing file
                // bytes. Compiled maps remain shared by authored preset ID.
                if sfz_sources.len() > cached_sources {
                    cached_source_bytes += patch.sfz.as_ref().map_or(0, String::len);
                    if sfz_sources.len() > MAX_CACHED_SOURCES
                        || cached_source_bytes > MAX_CACHED_SOURCE_BYTES
                    {
                        sfz_sources.clear();
                        cached_source_bytes = 0;
                    }
                }
                let reused = options
                    .cache
                    .filter(|_| {
                        patch.missing_samples.is_empty() && revisions.len() < cache::MAX_BANKS
                    })
                    .and_then(|cache| {
                        let revision = cache::revision(&patch)?;
                        let hit = cache.take(&revision);
                        revisions.insert(*preset, revision);
                        hit
                    });
                let bank = reused.unwrap_or_else(|| Bank {
                    coverage: patch
                        .missing_samples
                        .is_empty()
                        .then(|| SamplerCoverage::from_patch(&patch)),
                    checked: HashMap::new(),
                });
                report.missing_sfz_samples.extend(
                    patch
                        .missing_samples
                        .into_iter()
                        .map(|entry| MissingSfzSample::from_entry(preset_name, label, entry)),
                );
                entry.insert(bank)
            }
        };
        if bank.coverage.is_some() && !notes.is_empty() {
            target_tracks.insert(track_index);
        }
    }
    let retain = |mut banks: HashMap<PresetId, Bank>| {
        if let Some(cache) = options.cache {
            for (id, revision) in revisions {
                if let Some(bank) = banks.remove(&id) {
                    cache.store(revision, bank);
                }
            }
        }
    };
    if target_tracks.is_empty() {
        retain(banks);
        return Ok(report);
    }
    let lanes = crate::source_lanes::plan(score)?;
    let target_lanes = lanes
        .targets
        .iter()
        .enumerate()
        .filter_map(|(lane, track)| target_tracks.contains(track).then_some(lane))
        .collect();
    let onsets = sampler_note_onsets(
        lanes.tracks(),
        &InterpretSettings {
            sample_rate: options.sample_rate,
            ..InterpretSettings::default()
        },
        options.root,
        &target_lanes,
    )?;

    let mut totals = HashMap::<InstrumentId, (usize, usize)>::new();
    let mut groups = Vec::<Finding>::new();
    let mut group_slots = HashMap::<(usize, u8, u8), usize>::new();
    let mut page = Vec::new();
    let mut occurrence = 0;
    for onset in onsets {
        let track = *lanes.targets.get(onset.track).ok_or(SOURCE_MISMATCH)?;
        let Performance::Instrument {
            id, preset, notes, ..
        } = &sources[track].performance
        else {
            continue;
        };
        let origin = notes
            .get(onset.ordinal)
            .filter(|_| onset.phrase == 0)
            .ok_or("Sampler preflight could not trace a note to its authored event")?;
        let bank = banks.get_mut(preset).ok_or(SOURCE_MISMATCH)?;
        let coverage = bank.coverage.as_ref().ok_or(SOURCE_MISMATCH)?;
        let outcome = bank
            .checked
            .entry((onset.note, onset.velocity))
            .or_insert_with(|| {
                coverage
                    .note(onset.note, onset.velocity)
                    .unwrap_or(TriggerCoverage::Covered)
            });
        let (total, unmapped) = totals.entry(*id).or_default();
        *total += 1;
        let reason = match *outcome {
            TriggerCoverage::Covered => continue,
            TriggerCoverage::UnmappedKey => SamplerCoverageReason::MissingKey,
            TriggerCoverage::UnmappedVelocity => SamplerCoverageReason::MissingVelocity,
            TriggerCoverage::PartialSequence {
                cycle_length,
                covered_positions,
            } => SamplerCoverageReason::PartialSequence {
                cycle_length,
                covered_positions,
            },
        };
        if matches!(reason, SamplerCoverageReason::PartialSequence { .. }) {
            report.coverage.partial_sequence_notes += 1;
        } else {
            *unmapped += 1;
            report.coverage.unmapped_notes += 1;
        }
        let finding = Finding {
            track,
            note: onset.note,
            velocity: onset.velocity,
            reason,
            count: 1,
            first: SamplerCoverageOccurrence {
                event: origin.event,
                member: origin.member,
                pass: origin.occurrence.pass,
                time_samples: onset.time_samples,
            },
        };
        let key = (track, onset.note, onset.velocity);
        if let Some(&slot) = group_slots.get(&key) {
            groups[slot].count += 1;
        } else if groups.len() < MAX_SUMMARIES {
            group_slots.insert(key, groups.len());
            groups.push(finding);
        } else {
            report.coverage.omitted_occurrences += 1;
        }
        if options.page.is_some_and(|request| {
            occurrence >= request.offset && page.len() < request.limit.min(MAX_PAGE_SIZE)
        }) {
            page.push(finding);
        }
        occurrence += 1;
    }
    if report.coverage.is_empty() {
        retain(banks);
        return Ok(report);
    }

    let mut clips = HashMap::new();
    let mut instruments = HashMap::new();
    for clip in project.definitions() {
        clips.insert(clip.id, clip.name.as_str());
        if let ClipContent::Instrument(content) = &clip.content {
            instruments.extend(content.instruments.iter().map(|i| (i.id, i.name.as_str())));
        }
    }
    let placements: HashMap<_, _> = project
        .tracks
        .iter()
        .flat_map(|t| &t.placements)
        .map(|p| (p.id, p.name.as_deref()))
        .collect();
    let diagnostic = |finding: Finding| -> Result<SamplerCoverageDiagnostic, String> {
        let source = sources.get(finding.track).ok_or(SOURCE_MISMATCH)?;
        let Performance::Instrument {
            placement,
            id,
            preset,
            ..
        } = source.performance
        else {
            return Err(SOURCE_MISMATCH.into());
        };
        let (total, unmapped) = totals.get(&id).ok_or(SOURCE_MISMATCH)?;
        let clip = *clips.get(&source.clip).ok_or(SOURCE_MISMATCH)?;
        let name = instruments.get(&id).ok_or(SOURCE_MISMATCH)?;
        let &(preset_name, _) = authored_presets.get(&preset).ok_or(SOURCE_MISMATCH)?;
        let placement_name = placements.get(&placement).ok_or(SOURCE_MISMATCH)?;
        let bank = banks
            .get(&preset)
            .and_then(|bank| bank.coverage.as_ref())
            .ok_or(SOURCE_MISMATCH)?;
        let (code, severity, ranges) = match finding.reason {
            SamplerCoverageReason::MissingKey => (
                SamplerCoverageCode::UnmappedNote,
                SamplerCoverageSeverity::Warning,
                bank.key_ranges().to_vec(),
            ),
            SamplerCoverageReason::MissingVelocity => (
                SamplerCoverageCode::UnmappedNote,
                SamplerCoverageSeverity::Warning,
                bank.velocity_ranges(finding.note),
            ),
            SamplerCoverageReason::PartialSequence { .. } => (
                SamplerCoverageCode::PartialSequence,
                SamplerCoverageSeverity::Info,
                Vec::new(),
            ),
        };
        Ok(SamplerCoverageDiagnostic {
            code,
            severity,
            reason: finding.reason,
            preset: preset_name.into(),
            clip: clip.into(),
            clip_id: source.clip,
            instrument: format!("{clip}.{name}"),
            instrument_id: id,
            placement,
            placement_name: placement_name.map(str::to_owned),
            note: finding.note,
            velocity: finding.velocity,
            count: finding.count,
            first: finding.first,
            span: options
                .source_span
                .and_then(|lookup| lookup(finding.first.event.0)),
            entirely_unmapped: total == unmapped,
            available_ranges: ranges
                .into_iter()
                .map(|range| SamplerCoverageRange {
                    min: *range.start(),
                    max: *range.end(),
                })
                .collect(),
        })
    };
    report.coverage.diagnostics = groups
        .into_iter()
        .map(&diagnostic)
        .collect::<Result<_, _>>()?;
    if let Some(result) = &mut report.coverage.page {
        result.total = occurrence;
        result.occurrences = page.into_iter().map(diagnostic).collect::<Result<_, _>>()?;
    }
    retain(banks);
    Ok(report)
}
