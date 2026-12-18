//! Instrument performances reused from an earlier lowering of the same
//! document lineage. A fragment is keyed by the declarations it read: the
//! placement value, the clip and preset handles and the project clock. Any
//! other change, or another lowering purpose, builds the fragment again.
//! Mixer, lanes, samples and score validation always run over the
//! assembled tracks.
use super::*;
use std::sync::{Arc, OnceLock};

/// Fragments of one prepared project. Copies share every fragment.
#[derive(Clone, Debug, Default)]
pub struct LoweringCache {
    inferred: Arc<BTreeMap<ClipId, Shared<ClipDefinition>>>,
    fragments: Arc<BTreeMap<PerformanceId, Arc<Fragment>>>,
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

    pub(super) fn reuse(&self, key: Key<'_>) -> Option<Arc<Fragment>> {
        self.fragments
            .get(&key.id)
            .filter(|f| f.matches(&key))
            .cloned()
    }
}

/// What one performance read from the document.
pub(super) struct Key<'a> {
    pub id: PerformanceId,
    pub placement: &'a Placement,
    pub clip: &'a ClipDefinition,
    pub preset: &'a PresetDefinition,
    pub properties: &'a score::ProjectProperties,
}

#[derive(Debug)]
pub(super) struct Fragment {
    placement: Placement,
    // Handles keep the allocations alive, so equal addresses are the same nodes.
    clip: Shared<ClipDefinition>,
    preset: Shared<PresetDefinition>,
    properties: score::ProjectProperties,
    pub spans: Vec<ownership::Span>,
    /// Applies only to the full routed phrase without a pitch lane. The
    /// cache may survive a failed lowering, so creating it proves nothing.
    pub checked_without_lane: OnceLock<()>,
    pub preset_def: score::PresetDef,
    pub track: score::Track,
    /// Work and payload that building the preset, track and controllers charged.
    pub charge: (usize, usize),
}

impl Fragment {
    fn matches(&self, key: &Key<'_>) -> bool {
        std::ptr::eq(&*self.clip, key.clip)
            && std::ptr::eq(&*self.preset, key.preset)
            && self.placement == *key.placement
            && self.properties == *key.properties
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
    pub(super) previous: &'a LoweringCache,
    inferred: BTreeMap<ClipId, Shared<ClipDefinition>>,
    pub(super) next: BTreeMap<PerformanceId, Arc<Fragment>>,
    validation: crate::validator::ScoreValidation,
}

impl<'a> Refill<'a> {
    pub(super) fn new(previous: &'a LoweringCache) -> Self {
        Self {
            previous,
            inferred: BTreeMap::new(),
            next: BTreeMap::new(),
            validation: Default::default(),
        }
    }

    pub(super) fn finish(self) -> LoweringCache {
        LoweringCache {
            inferred: Arc::new(self.inferred),
            fragments: Arc::new(self.next),
            validation: self.validation,
        }
    }

    /// Validate the assembled score, checking only tracks that may differ
    /// from the previous lowering.
    pub(super) fn validate(&mut self, score: &score::Project) -> Result<()> {
        let (result, next) = self.previous.validation.validate(score);
        self.validation = next;
        result.map_err(LowerError::Score)
    }

    pub(super) fn keep(&mut self, id: PerformanceId, fragment: &Arc<Fragment>) {
        self.next.insert(id, Arc::clone(fragment));
    }

    pub(super) fn store(&mut self, instance: &Instance<'_>, built: Built) {
        let fragment = Fragment {
            placement: instance.placement.clone(),
            clip: instance.clip.clone(),
            preset: instance.preset.clone(),
            properties: built.properties,
            spans: instance
                .events
                .iter()
                .filter_map(ownership::Span::of)
                .collect(),
            checked_without_lane: OnceLock::new(),
            preset_def: built.preset,
            track: built.track,
            charge: built.charge,
        };
        self.next.insert(instance.id, Arc::new(fragment));
    }
}

/// One freshly built performance, before the mixer and lanes change it.
pub(super) struct Built {
    pub properties: score::ProjectProperties,
    pub preset: score::PresetDef,
    pub track: score::Track,
    pub charge: (usize, usize),
}
