//! Instrument performances reused from an earlier lowering of the same
//! document lineage. A fragment is keyed by the declarations it read: the
//! placement value, the clip and preset handles and the project clock. Any
//! other change, or another lowering purpose, builds the fragment again.
//! Mixer, lanes, samples and score validation always run over the
//! assembled tracks.
use super::*;
use std::sync::Arc;

/// Fragments of one prepared project. Copies share every fragment.
#[derive(Clone, Debug, Default)]
pub struct LoweringCache {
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
    pub events: Vec<CachedEvent>,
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

/// A scheduled event by its position in the instrument's event list.
#[derive(Clone, Copy, Debug)]
pub(super) struct CachedEvent {
    index: usize,
    pass: usize,
    start: Rational,
    end: Option<Rational>,
    channel: u8,
    window_end: Rational,
}

impl CachedEvent {
    pub fn of(event: &ScheduledEvent<'_>) -> Self {
        Self {
            index: event.index,
            pass: event.pass,
            start: event.start,
            end: event.end,
            channel: event.channel,
            window_end: event.window_end,
        }
    }

    pub fn restore<'a>(
        &self,
        placement: PlacementId,
        instrument: &'a InstrumentDefinition,
    ) -> Result<ScheduledEvent<'a>> {
        Ok(ScheduledEvent {
            placement,
            pass: self.pass,
            index: self.index,
            event: instrument
                .events
                .get(self.index)
                .ok_or(LowerError::InvalidProject)?,
            start: self.start,
            end: self.end,
            channel: self.channel,
            window_end: self.window_end,
        })
    }
}

/// Collects the fragments of the project being lowered.
pub(super) struct Refill<'a> {
    pub previous: &'a LoweringCache,
    pub next: BTreeMap<PerformanceId, Arc<Fragment>>,
    handles: Option<Handles>,
    validation: crate::validator::ScoreValidation,
}

// Built once per lowering that stores a fragment. Handles are shared.
struct Handles {
    clips: HashMap<*const ClipDefinition, Shared<ClipDefinition>>,
    presets: HashMap<*const PresetDefinition, Shared<PresetDefinition>>,
    placements: HashMap<PlacementId, Placement>,
}

impl<'a> Refill<'a> {
    pub fn new(previous: &'a LoweringCache) -> Self {
        Self {
            previous,
            next: BTreeMap::new(),
            handles: None,
            validation: Default::default(),
        }
    }

    pub fn finish(self) -> LoweringCache {
        LoweringCache {
            fragments: Arc::new(self.next),
            validation: self.validation,
        }
    }

    /// Validate the assembled score, checking only tracks that may differ
    /// from the previous lowering.
    pub fn validate(&mut self, score: &score::Project) -> Result<()> {
        let (result, next) = self.previous.validation.validate(score);
        self.validation = next;
        result.map_err(LowerError::Score)
    }

    pub fn keep(&mut self, id: PerformanceId, fragment: &Arc<Fragment>) {
        self.next.insert(id, Arc::clone(fragment));
    }

    pub fn store(
        &mut self,
        project: &Project,
        instance: &Instance<'_>,
        built: Built,
    ) -> Result<()> {
        let handles = self.handles.get_or_insert_with(|| Handles::of(project));
        let clip = handles
            .clips
            .get(&std::ptr::from_ref(instance.clip))
            .ok_or(LowerError::InvalidProject)?;
        let preset = handles
            .presets
            .get(&std::ptr::from_ref(instance.preset))
            .ok_or(LowerError::InvalidProject)?;
        let placement = handles
            .placements
            .get(&instance.id.placement)
            .ok_or(LowerError::InvalidProject)?;
        let fragment = Fragment {
            placement: placement.clone(),
            clip: clip.clone(),
            preset: preset.clone(),
            properties: built.properties,
            events: instance.events.iter().map(CachedEvent::of).collect(),
            preset_def: built.preset,
            track: built.track,
            charge: built.charge,
        };
        self.next.insert(instance.id, Arc::new(fragment));
        Ok(())
    }
}

/// One freshly built performance, before the mixer and lanes change it.
pub(super) struct Built {
    pub properties: score::ProjectProperties,
    pub preset: score::PresetDef,
    pub track: score::Track,
    pub charge: (usize, usize),
}

impl Handles {
    fn of(project: &Project) -> Self {
        let mut clips = HashMap::new();
        let mut placements = HashMap::new();
        for clip in &project.clips {
            clips.insert(std::ptr::from_ref::<ClipDefinition>(clip), clip.clone());
        }
        for p in project.tracks.iter().flat_map(|row| &row.placements) {
            placements.insert(p.id, p.clone());
            if let PlacedContent::Inline(clip) = &p.content {
                clips.insert(std::ptr::from_ref::<ClipDefinition>(clip), clip.clone());
            }
        }
        let presets = project
            .presets
            .iter()
            .map(|p| (std::ptr::from_ref::<PresetDefinition>(p), p.clone()))
            .collect();
        Self {
            clips,
            presets,
            placements,
        }
    }
}

use std::collections::HashMap;
