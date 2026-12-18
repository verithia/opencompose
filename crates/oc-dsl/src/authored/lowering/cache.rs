//! Instrument performances reused from an earlier lowering of the same
//! document lineage. A fragment is keyed by the declarations it read: the
//! placement value, the clip and preset handles and the project clock. Other
//! lowering purposes build their own performances. The assembled score reads
//! export settings from the current header and still validates them. Mixer,
//! lanes and samples are assembled from the current document.
use super::*;
use std::sync::{Arc, OnceLock};

/// Fragments of one prepared project. Copies share every fragment.
#[derive(Clone, Debug, Default)]
pub struct LoweringCache {
    inferred: Arc<BTreeMap<ClipId, Shared<ClipDefinition>>>,
    fragments: Arc<BTreeMap<PerformanceId, Arc<Fragment>>>,
    clock: Option<Arc<ProjectClockSpec>>,
    validation: crate::validator::ScoreValidation,
}

impl LoweringCache {
    /// Number of retained instrument performances.
    pub fn len(&self) -> usize {
        self.fragments.len()
    }

    pub fn is_empty(&self) -> bool {
        self.fragments.is_empty()
    }
}

/// What one performance read from the document.
pub(super) struct Key<'a> {
    pub id: PerformanceId,
    pub placement: &'a Placement,
    pub clip: &'a ClipDefinition,
    pub preset: &'a PresetDefinition,
}

#[derive(Debug)]
pub(super) struct Fragment {
    placement: Placement,
    // Handles keep the allocations alive, so equal addresses are the same nodes.
    clip: Shared<ClipDefinition>,
    preset: Shared<PresetDefinition>,
    pub spans: Vec<ownership::Span>,
    /// Applies only to the full routed phrase without a pitch lane. The
    /// cache may survive a failed lowering, so creating it proves nothing.
    pub checked_without_lane: OnceLock<()>,
    pub preset_def: score::PresetDef,
    pub track: score::Track,
    /// Completed passes of the placement, including rests and the partial pass.
    pub passes: usize,
    /// Work and payload that building the preset, track and controllers charged.
    pub charge: (usize, usize),
}

impl Fragment {
    fn matches(&self, key: &Key<'_>) -> bool {
        std::ptr::eq(&*self.clip, key.clip)
            && std::ptr::eq(&*self.preset, key.preset)
            && self.placement.pass.same_spelling(&key.placement.pass)
            && self.placement == *key.placement
    }
}

/// Extent is a context-free property of the definition. Only inferred
/// lengths need to inspect content. Retain successful checks for exactly
/// the definitions still present, including those without placements.
pub(super) fn check_extent(
    clip: &Shared<ClipDefinition>,
    fill: Option<&mut Refill<'_>>,
) -> Result<()> {
    let inferred = fill.filter(|_| clip.authored_length.is_none());
    let known = inferred.as_ref().is_some_and(|f| {
        f.previous
            .inferred
            .get(&clip.id)
            .is_some_and(|old| Shared::ptr_eq(old, clip))
    });
    if !known {
        if clip.authored_length.is_none() {
            crate::probe::record(crate::probe::Stage::InferredExtent);
        }
        if matches!(clip.extent()?,Extent::Musical(q) if !q.is_positive()) {
            return Err(LowerError::Empty(clip.id));
        }
    }
    if let Some(f) = inferred {
        f.inferred.insert(clip.id, clip.clone());
    }
    Ok(())
}

/// Collects the fragments of the project being lowered.
pub(in crate::authored) struct Refill<'a> {
    previous: &'a LoweringCache,
    clock: Arc<ProjectClockSpec>,
    same_clock: bool,
    inferred: BTreeMap<ClipId, Shared<ClipDefinition>>,
    pub(super) next: BTreeMap<PerformanceId, Arc<Fragment>>,
    validation: crate::validator::ScoreValidation,
}

impl<'a> Refill<'a> {
    pub(super) fn new(previous: &'a LoweringCache, clock: &ProjectClockSpec) -> Self {
        let retained_clock = previous.clock.as_ref().filter(|prior| {
            crate::probe::record(crate::probe::Stage::LoweringClock);
            prior.same_spelling(clock)
        });
        Self {
            previous,
            clock: retained_clock
                .cloned()
                .unwrap_or_else(|| Arc::new(clock.clone())),
            same_clock: retained_clock.is_some(),
            inferred: BTreeMap::new(),
            next: BTreeMap::new(),
            validation: Default::default(),
        }
    }

    pub(super) fn finish(self) -> LoweringCache {
        LoweringCache {
            inferred: Arc::new(self.inferred),
            fragments: Arc::new(self.next),
            clock: Some(self.clock),
            validation: self.validation,
        }
    }

    /// Validate the assembled score, checking only tracks that may differ
    /// from the previous lowering.
    pub(super) fn validate(&mut self, score: &score::Project) -> Result<()> {
        // The validator compares value equality, which can equate distinct
        // tempo and meter anchors.
        let previous = if self.same_clock {
            &self.previous.validation
        } else {
            &self.validation
        };
        let (result, next) = previous.validate(score);
        self.validation = next;
        result.map_err(LowerError::Score)
    }

    pub(super) fn reuse(&self, key: Key<'_>) -> Option<Arc<Fragment>> {
        if !self.same_clock {
            return None;
        }
        self.previous
            .fragments
            .get(&key.id)
            .filter(|fragment| fragment.matches(&key))
            .cloned()
    }

    pub(super) fn can_reuse(&self) -> bool {
        self.same_clock && !self.previous.fragments.is_empty()
    }

    pub(super) fn keep(&mut self, id: PerformanceId, fragment: &Arc<Fragment>) {
        self.next.insert(id, Arc::clone(fragment));
    }

    pub(super) fn store(&mut self, instance: &Instance<'_>, built: Built) {
        let fragment = Fragment {
            placement: instance.placement.clone(),
            clip: instance.clip.clone(),
            preset: instance.preset.clone(),
            spans: instance
                .events
                .iter()
                .filter_map(ownership::Span::of)
                .collect(),
            checked_without_lane: OnceLock::new(),
            preset_def: built.preset,
            track: built.track,
            passes: built.passes,
            charge: built.charge,
        };
        self.next.insert(instance.id, Arc::new(fragment));
    }
}

/// One freshly built performance, before the mixer and lanes change it.
pub(super) struct Built {
    pub preset: score::PresetDef,
    pub track: score::Track,
    pub passes: usize,
    pub charge: (usize, usize),
}
