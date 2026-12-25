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
    rows: Arc<BTreeMap<TrackId, Arc<ScheduleRow>>>,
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

/// Resolved inputs owned by one immutable row. The running budget is
/// deliberately absent: earlier rows can consume a different amount of it.
#[derive(Debug)]
pub(super) struct ScheduleRow {
    row: Shared<TrackRow>,
    pub inline: Arc<[usize]>,
    pub active: Vec<SchedulePlacement>,
    pub dependencies: BTreeMap<ClipId, Shared<ClipDefinition>>,
}

impl ScheduleRow {
    pub fn new(row: &Shared<TrackRow>, inline: Arc<[usize]>) -> Self {
        Self {
            row: row.clone(),
            inline,
            active: Vec::new(),
            dependencies: BTreeMap::new(),
        }
    }

    fn dependencies_unchanged(
        &self,
        definitions: &BTreeMap<ClipId, &Shared<ClipDefinition>>,
    ) -> Option<bool> {
        let mut unchanged = true;
        for (id, expected) in &self.dependencies {
            // Missing references, including muted ones, must go through
            // the ordinary traversal to report the first affected placement.
            unchanged &= Shared::ptr_eq(definitions.get(id)?, expected);
        }
        Some(unchanged)
    }

    fn retains_clip(&self, placement: &Placement, clip: &Shared<ClipDefinition>) -> bool {
        match &placement.content {
            PlacedContent::Inline(_) => true,
            PlacedContent::Shared(_) => self
                .dependencies
                .get(&clip.id)
                .is_some_and(|previous| Shared::ptr_eq(previous, clip)),
        }
    }

    fn refresh_dependencies(
        &self,
        definitions: &BTreeMap<ClipId, &Shared<ClipDefinition>>,
    ) -> Self {
        Self {
            row: self.row.clone(),
            inline: Arc::clone(&self.inline),
            active: Vec::with_capacity(self.active.len()),
            dependencies: self
                .dependencies
                .keys()
                .map(|id| (*id, (*definitions[id]).clone()))
                .collect(),
        }
    }
}

/// The unchanged row fixes active slot order and inline clip identity, even
/// when a shared definition changes and some timings must be recomputed.
pub(super) struct RowReuse {
    pub row: Arc<ScheduleRow>,
    unchanged: bool,
}

impl RowReuse {
    pub fn timing(
        &self,
        index: usize,
        placement: &Placement,
        clip: &Shared<ClipDefinition>,
    ) -> Option<ScheduleTiming> {
        (self.unchanged || self.row.retains_clip(placement, clip))
            .then(|| self.row.active[index].timing)
    }

    pub fn refreshed(
        &self,
        definitions: &BTreeMap<ClipId, &Shared<ClipDefinition>>,
    ) -> Option<ScheduleRow> {
        (!self.unchanged).then(|| self.row.refresh_dependencies(definitions))
    }
}

pub(super) fn inline_slots(row: &TrackRow) -> impl Iterator<Item = usize> + '_ {
    row.placements
        .iter()
        .enumerate()
        .filter_map(|(index, placement)| {
            crate::probe::record(crate::probe::Stage::ScheduleInlineSlot);
            matches!(placement.content, PlacedContent::Inline(_)).then_some(index)
        })
}

#[derive(Clone, Copy, Debug)]
pub(super) struct SchedulePlacement {
    pub slot: usize,
    pub timing: ScheduleTiming,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct ScheduleTiming {
    pub start: Rational,
    pub period: Rational,
    pub total: Rational,
    pub end: Rational,
    pub work: usize,
    pub pass_bytes: usize,
    pub quadratic_budget: bool,
    pub processing_gap: bool,
}

impl ScheduleTiming {
    pub fn resolve(clock: &Clock, placement: &Placement, clip: &ClipDefinition) -> Result<Self> {
        let (start, period, total) = clock.span(placement)?;
        let end = start.checked_add(total)?;
        let work = match &clip.content {
            ClipContent::Instrument(c) => {
                1 + c
                    .instruments
                    .iter()
                    .map(|entry| 1 + entry.events.len())
                    .sum::<usize>()
            }
            ClipContent::Automation(c) => 1 + c.points.len(),
            ClipContent::Sample(_) => 1,
        };
        let pass_bytes = match &clip.content {
            ClipContent::Sample(s) => {
                s.sample.len()
                    + 2 * instance_key(&clip.name, "sample").len()
                    + placement.take_group.as_ref().map_or(0, String::len)
            }
            ClipContent::Automation(c) if c.lfo.is_none() => c.target.canonical_text().len(),
            _ => 0,
        };
        let quadratic_budget =
            matches!(&clip.content, ClipContent::Automation(c) if c.lfo.is_none());
        let processing_gap = !matches!(clip.content, ClipContent::Sample(_))
            && (placement.fades.fade_in.is_some()
                || placement.fades.fade_out.is_some()
                || placement.fades.crossfade.is_some()
                || (placement.trim.is_some()
                    && matches!(clip.content, ClipContent::Automation(_)))
                || placement.stereo_offset.is_some());
        Ok(Self {
            start,
            period,
            total,
            end,
            work,
            pass_bytes,
            quadratic_budget,
            processing_gap,
        })
    }
}

/// Collects the fragments of the project being lowered.
pub(in crate::authored) struct Refill<'a> {
    previous: &'a LoweringCache,
    clock: Arc<ProjectClockSpec>,
    same_clock: bool,
    inferred: BTreeMap<ClipId, Shared<ClipDefinition>>,
    pub(super) next: BTreeMap<PerformanceId, Arc<Fragment>>,
    pub(super) rows: BTreeMap<TrackId, Arc<ScheduleRow>>,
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
            rows: BTreeMap::new(),
            validation: Default::default(),
        }
    }

    pub(super) fn finish(self) -> LoweringCache {
        LoweringCache {
            inferred: Arc::new(self.inferred),
            fragments: Arc::new(self.next),
            rows: Arc::new(self.rows),
            clock: Some(self.clock),
            validation: self.validation,
        }
    }

    pub(super) fn previous_row(&self, row: &Shared<TrackRow>) -> Option<&Arc<ScheduleRow>> {
        self.previous
            .rows
            .get(&row.id)
            .filter(|prior| Shared::ptr_eq(&prior.row, row))
    }

    pub(super) fn reuse_row(
        &self,
        row: &Shared<TrackRow>,
        definitions: &BTreeMap<ClipId, &Shared<ClipDefinition>>,
    ) -> Option<RowReuse> {
        if !self.same_clock {
            return None;
        }
        let prior = self.previous_row(row)?;
        Some(RowReuse {
            row: Arc::clone(prior),
            unchanged: prior.dependencies_unchanged(definitions)?,
        })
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
