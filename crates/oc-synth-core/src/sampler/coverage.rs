//! Mapping decisions shared by sampler voice selection and playback preflight.

use std::num::{NonZeroU8, NonZeroU32};
use std::ops::RangeInclusive;

use super::{SampleRegion, SamplerPatch};

/// Eligibility of a positive-velocity note-on in a resolved sampler mapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TriggerCoverage {
    UnmappedKey,
    UnmappedVelocity,
    /// Sequence positions with no matching layer can leave the note silent.
    PartialSequence {
        cycle_length: u32,
        covered_positions: u32,
    },
    Covered,
}

/// Exact revision of the trigger rules. Excludes sample paths, gain and
/// other fields which cannot change note eligibility.
#[derive(PartialEq, Eq)]
pub struct TriggerRevision(Box<[RegionTrigger]>);

impl TriggerRevision {
    pub fn new(patch: &SamplerPatch) -> Self {
        Self(patch.regions.iter().map(RegionTrigger::from).collect())
    }
}

/// Reusable mapping metadata for one resolved patch. Queries need no decoded media.
#[derive(Debug)]
pub struct SamplerCoverage {
    regions: Box<[RegionTrigger]>,
    key_ranges: Vec<RangeInclusive<u8>>,
}

impl SamplerCoverage {
    pub fn from_patch(patch: &SamplerPatch) -> Self {
        let mut regions: Box<[_]> = patch
            .regions
            .iter()
            .map(RegionTrigger::from)
            .filter(|region| region.has_valid_ranges())
            .collect();
        // Equal positions are adjacent so each note query can count distinct
        // matching positions without storage proportional to the cycle length.
        regions.sort_unstable_by_key(|region| region.position);
        let key_ranges = merge_ranges(regions.iter().map(|region| (region.lokey, region.hikey)));
        Self {
            regions,
            key_ranges,
        }
    }

    /// Return mapping availability across all phases. Velocity zero is a note-off.
    pub fn note(&self, key: u8, velocity: u8) -> Option<TriggerCoverage> {
        let velocity = NonZeroU8::new(velocity)?;
        let Some(cycle) = SequenceCycle::for_note(self.regions.iter().copied(), key, velocity)
        else {
            return Some(
                if self.key_ranges.iter().any(|range| range.contains(&key)) {
                    TriggerCoverage::UnmappedVelocity
                } else {
                    TriggerCoverage::UnmappedKey
                },
            );
        };
        let Some(cycle_length) = cycle.active_length() else {
            return Some(TriggerCoverage::Covered);
        };
        let mut last_position = None;
        let mut covered_positions = 0;
        for region in self
            .regions
            .iter()
            .filter(|region| region.matches(key, velocity))
        {
            match region.position {
                SequencePosition::Unconditional => return Some(TriggerCoverage::Covered),
                SequencePosition::Step(position) if last_position != Some(position) => {
                    last_position = Some(position);
                    covered_positions += 1;
                }
                _ => {}
            }
        }
        Some(if covered_positions == cycle_length {
            TriggerCoverage::Covered
        } else {
            TriggerCoverage::PartialSequence {
                cycle_length,
                covered_positions,
            }
        })
    }

    /// Sorted union of inclusive key ranges accepted by the patch.
    pub fn key_ranges(&self) -> &[RangeInclusive<u8>] {
        &self.key_ranges
    }

    /// Sorted union of inclusive positive note-on velocity ranges at this key.
    pub fn velocity_ranges(&self, key: u8) -> Vec<RangeInclusive<u8>> {
        merge_ranges(
            self.regions
                .iter()
                .filter(|region| region.matches_key(key) && region.hivel > 0)
                .map(|region| (region.lovel.max(1), region.hivel)),
        )
    }
}

fn merge_ranges(ranges: impl Iterator<Item = (u8, u8)>) -> Vec<RangeInclusive<u8>> {
    let mut ends = [None; u8::MAX as usize + 1];
    for (low, high) in ranges {
        let end = &mut ends[usize::from(low)];
        *end = (*end).max(Some(high));
    }
    let mut merged: Vec<RangeInclusive<u8>> = Vec::new();
    for (low, end) in (0..=u8::MAX).zip(ends) {
        let Some(high) = end else {
            continue;
        };
        if let Some(last) = merged.last_mut()
            && low <= last.end().saturating_add(1)
        {
            *last = *last.start()..=high.max(*last.end());
        } else {
            merged.push(low..=high);
        }
    }
    merged
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
enum SequencePosition {
    Unconditional,
    Invalid,
    Step(NonZeroU32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct RegionTrigger {
    lokey: u8,
    hikey: u8,
    lovel: u8,
    hivel: u8,
    position: SequencePosition,
    cycle_length: u32,
}

impl From<&SampleRegion> for RegionTrigger {
    fn from(region: &SampleRegion) -> Self {
        let position = match region.seq_position {
            None => SequencePosition::Unconditional,
            Some(position) => {
                NonZeroU32::new(position).map_or(SequencePosition::Invalid, SequencePosition::Step)
            }
        };
        Self {
            lokey: region.lokey,
            hikey: region.hikey,
            lovel: region.lovel,
            hivel: region.hivel,
            position,
            cycle_length: region
                .seq_length
                .unwrap_or(0)
                .max(region.seq_position.unwrap_or(0)),
        }
    }
}

impl RegionTrigger {
    pub(super) fn has_valid_ranges(self) -> bool {
        self.lokey <= self.hikey && self.lovel <= self.hivel
    }

    fn matches_key(self, key: u8) -> bool {
        (self.lokey..=self.hikey).contains(&key)
    }

    pub(super) fn matches(self, key: u8, velocity: NonZeroU8) -> bool {
        self.matches_key(key) && (self.lovel..=self.hivel).contains(&velocity.get())
    }

    pub(super) fn matches_position(self, selected: Option<NonZeroU32>) -> bool {
        let Some(selected) = selected else {
            return true;
        };
        match self.position {
            SequencePosition::Unconditional => true,
            SequencePosition::Invalid => false,
            SequencePosition::Step(position) => position == selected,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct SequenceCycle(u32);

impl SequenceCycle {
    pub(super) fn for_note(
        regions: impl Iterator<Item = RegionTrigger>,
        key: u8,
        velocity: NonZeroU8,
    ) -> Option<Self> {
        regions
            .filter(|region| region.matches(key, velocity))
            .map(|region| region.cycle_length)
            .max()
            .map(Self)
    }

    fn active_length(self) -> Option<u32> {
        (self.0 > 1).then_some(self.0)
    }

    pub(super) fn selected(self, counter: u64) -> Option<NonZeroU32> {
        self.active_length()
            .and_then(|length| NonZeroU32::new((counter % u64::from(length)) as u32 + 1))
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::super::tests::{patch_with_regions, region};
    use super::*;
    use TriggerCoverage::{Covered, PartialSequence, UnmappedKey, UnmappedVelocity};

    #[test]
    fn coverage_distinguishes_key_and_velocity_gaps_at_inclusive_boundaries() {
        let sample = PathBuf::from("unused.wav");
        let patch = patch_with_regions(vec![
            SampleRegion {
                lovel: 11,
                hivel: 30,
                ..region(sample.clone(), 60, 63)
            },
            SampleRegion {
                lovel: 28,
                hivel: 40,
                ..region(sample.clone(), 62, 65)
            },
            SampleRegion {
                lovel: 42,
                ..region(sample.clone(), 62, 62)
            },
            SampleRegion {
                hivel: 0,
                ..region(sample.clone(), 68, 68)
            },
            SampleRegion {
                lovel: 50,
                hivel: 49,
                ..region(sample.clone(), 67, 67)
            },
            region(sample, 71, 70),
        ]);
        let coverage = SamplerCoverage::from_patch(&patch);

        for (key, velocity, expected) in [
            (59, 30, Some(UnmappedKey)),
            (60, 10, Some(UnmappedVelocity)),
            (60, 11, Some(Covered)),
            (60, 30, Some(Covered)),
            (60, 31, Some(UnmappedVelocity)),
            (62, 29, Some(Covered)),
            (62, 41, Some(UnmappedVelocity)),
            (62, 42, Some(Covered)),
            (65, 40, Some(Covered)),
            (66, 41, Some(UnmappedKey)),
            (67, 49, Some(UnmappedKey)),
            (68, 1, Some(UnmappedVelocity)),
            (68, 0, None),
            (70, 127, Some(UnmappedKey)),
        ] {
            assert_eq!(
                coverage.note(key, velocity),
                expected,
                "key {key}, velocity {velocity}"
            );
        }
        assert_eq!(coverage.key_ranges(), &[60..=65, 68..=68]);
        assert_eq!(coverage.velocity_ranges(62), [11..=40, 42..=127]);
        assert!(coverage.velocity_ranges(68).is_empty());
    }

    #[test]
    fn coverage_counts_distinct_sequence_positions_without_allocating() {
        let sample = PathBuf::from("unused.wav");
        let layer = SampleRegion {
            lovel: 24,
            hivel: 96,
            seq_position: Some(1),
            seq_length: Some(u32::MAX),
            ..region(sample.clone(), 60, 61)
        };
        let patch = patch_with_regions(vec![
            SampleRegion {
                seq_position: Some(u32::MAX),
                ..layer.clone()
            },
            SampleRegion {
                seq_position: Some(0),
                ..layer.clone()
            },
            layer.clone(),
            layer,
            SampleRegion {
                lovel: 80,
                ..region(sample.clone(), 61, 61)
            },
            SampleRegion {
                seq_position: Some(2),
                ..region(sample.clone(), 62, 62)
            },
            SampleRegion {
                seq_position: Some(1),
                ..region(sample.clone(), 62, 62)
            },
            SampleRegion {
                seq_position: Some(0),
                ..region(sample, 63, 63)
            },
        ]);
        let coverage = SamplerCoverage::from_patch(&patch);
        let operations = crate::test_alloc::operations(|| {
            for (key, velocity) in [(60, 80), (61, 79)] {
                assert_eq!(
                    coverage.note(key, velocity),
                    Some(PartialSequence {
                        cycle_length: u32::MAX,
                        covered_positions: 2,
                    }),
                );
            }
            assert_eq!(coverage.note(61, 80), Some(Covered));
            assert_eq!(coverage.note(62, 96), Some(Covered));
            assert_eq!(coverage.note(63, 96), Some(Covered));
        });
        assert_eq!(operations, 0);
    }
}
