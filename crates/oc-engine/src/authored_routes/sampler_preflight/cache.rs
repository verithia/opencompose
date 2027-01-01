//! Retain only eligibility between explicit checks. Resolve the media again
//! even for a hit, since an SFZ or its samples can change outside the project.
use super::Bank;
use oc_synth::sampler::{SamplerPatch, TriggerRevision};
use std::{collections::VecDeque, sync::Mutex};

pub(super) const MAX_BANKS: usize = 32;
const MAX_REGIONS: usize = 4096;
const MAX_PAIRS: usize = 4096;

pub(super) fn revision(patch: &SamplerPatch) -> Option<TriggerRevision> {
    (patch.regions.len() <= MAX_REGIONS).then(|| TriggerRevision::new(patch))
}

#[derive(Default)]
pub struct SamplerPreflightCache(Mutex<VecDeque<(TriggerRevision, Bank)>>);

impl SamplerPreflightCache {
    // Lease the bank to this audit. Concurrent checks may compute the same
    // result independently but never hold the lock while matching events.
    pub(super) fn take(&self, revision: &TriggerRevision) -> Option<Bank> {
        let mut entries = self.0.lock().ok()?;
        let slot = entries.iter().position(|entry| entry.0 == *revision)?;
        entries.remove(slot).map(|(_, bank)| bank)
    }

    pub(super) fn store(&self, revision: TriggerRevision, bank: Bank) {
        if bank.checked.len() > MAX_PAIRS {
            return;
        }
        if let Ok(mut entries) = self.0.lock() {
            entries.retain(|entry| entry.0 != revision);
            if entries.len() >= MAX_BANKS {
                entries.pop_front();
            }
            entries.push_back((revision, bank));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        tests::{HEADER, bank},
        *,
    };
    use oc_dsl::authored::{parse_document, validation::Capabilities};

    #[test]
    fn sampler_coverage_reuses_only_matching_rules_and_rechecks_assets() {
        let root = bank("<region> key=77 sample=tone.wav\n");
        let cache = SamplerPreflightCache::default();
        let run = |note: &str| {
            let source = format!(
                "{HEADER}@clip voices\n  - texture | preset: bank\n    @0 {note} q v=96\n@track row\n  clip: voices [0 - 4]\n"
            );
            let project = parse_document(&source).unwrap().project;
            let export = project
                .lower_playback_with_contributions(&Capabilities::default())
                .unwrap();
            sampler_preflight(
                &project,
                &export.score,
                &export.contributions,
                SamplerPreflightOptions {
                    root: Some(root.path()),
                    cache: Some(&cache),
                    ..Default::default()
                },
            )
            .unwrap()
        };
        assert_eq!(run("F5").coverage.unmapped_notes, 0);
        assert_eq!(run("G5").coverage.unmapped_notes, 1);
        assert_eq!(cache.0.lock().unwrap().len(), 1);
        assert_eq!(cache.0.lock().unwrap().back().unwrap().1.checked.len(), 2);
        std::fs::write(
            root.path().join("bank.sfz"),
            "<region> key=79 sample=tone.wav\n",
        )
        .unwrap();
        assert_eq!(run("G5").coverage.unmapped_notes, 0);
        assert_eq!(cache.0.lock().unwrap().back().unwrap().1.checked.len(), 1);
        std::fs::remove_file(root.path().join("tone.wav")).unwrap();
        assert_eq!(run("G5").missing_sfz_samples.len(), 1);
    }
}
