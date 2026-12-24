//! Bounded preparation of authored placements. The event plan keeps source
//! ownership and exact musical time until the score adapter needs samples.
use super::window::{Clock, Window, WindowError};
use super::*;
use crate::{ast as score, error::PlaybackGap, units::UnitError};
use contributions::ContributionMap;
use std::collections::BTreeMap;
use std::sync::Arc;

/// A disconnected audio output still owns its MIDI performance and can
/// still be requested explicitly as an isolated source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScorePurpose {
    Playback,
    FullPerformance,
    /// Schedule MIDI receivers without preparing audio routes or resources.
    Midi,
}

#[derive(Debug, thiserror::Error)]
pub enum LowerError {
    #[error(transparent)]
    Version(#[from] crate::version::VersionError),
    #[error("invalid project snapshot")]
    InvalidProject,
    #[error("unknown bus {0}")]
    UnknownBus(String),
    #[error("overlapping writers {first:?} and {second:?} for {parameter}")]
    Overlap {
        first: PlacementId,
        second: PlacementId,
        parameter: String,
    },
    #[error("invalid playback score: {0:?}")]
    Score(Vec<crate::error::ValidationError>),
    #[error("missing shared clip on placement {0:?}")]
    MissingClip(PlacementId),
    #[error("missing preset for instrument {0:?}")]
    MissingPreset(InstrumentId),
    #[error("empty clip {0:?} needs a positive length")]
    Empty(ClipId),
    #[error("clip expansion budget exceeded")]
    Limit,
    #[error("cannot play {owner}: {form}")]
    NotYetPlayable { owner: String, form: PlaybackGap },
    #[error(transparent)]
    Window(#[from] WindowError),
    #[error(transparent)]
    Units(#[from] UnitError),
}
type Result<T> = std::result::Result<T, LowerError>;

fn gap(owner: impl Into<String>, form: PlaybackGap) -> LowerError {
    LowerError::NotYetPlayable {
        owner: owner.into(),
        form,
    }
}

/// Escape delimiters inside a component so even quoted names are injective.
pub fn instance_key(clip: &str, entry: &str) -> String {
    let part = |s: &str| s.replace('%', "%25").replace('.', "%2E");
    format!("clip.{}.{}", part(clip), part(entry))
}

/// One logical performance: the instrument use of one placement. Repeats of
/// the placement are passes of this performance. Another placement, including
/// another use of the same clip and preset, always owns a different identity.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize)]
pub struct PerformanceId {
    pub placement: PlacementId,
    pub instrument: InstrumentId,
}

/// Score-facing name of a performance. The placement suffix makes the name
/// independent of every other use of the definition. The suffix is appended
/// after the injective `instance_key`, so the final `@` always separates the
/// decimal placement identity. Callers address performance identity through
/// [`PerformanceId`]; this text is an interface for the score's string-keyed
/// tracks and presets, not an authored address.
pub fn performance_key(clip: &str, entry: &str, placement: PlacementId) -> String {
    format!("{}@{}", instance_key(clip, entry), placement.0)
}

#[derive(Debug)]
pub struct ScheduledEvent<'a> {
    pub placement: PlacementId,
    pub pass: usize,
    /// Position of `event` in its instrument's event list.
    pub index: usize,
    pub event: &'a InstrumentEvent,
    pub start: Rational,
    /// Exclusive note end. Controllers are instantaneous.
    pub end: Option<Rational>,
    pub channel: u8,
    pub window_end: Rational,
}

#[derive(Debug)]
pub struct Instance<'a> {
    /// Typed identity of this performance. The score name is derived from it
    /// and must never be used to recover or compare performance identity.
    pub id: PerformanceId,
    /// Score-facing track and preset name derived from `id`.
    pub name: String,
    /// Keep the handles already resolved by the scheduler. A cache miss
    /// can retain these declarations without indexing the project again.
    pub clip: &'a Shared<ClipDefinition>,
    pub placement: &'a Placement,
    pub instrument: &'a InstrumentDefinition,
    pub preset: &'a Shared<PresetDefinition>,
    pub events: Vec<ScheduledEvent<'a>>,
}

impl Instance<'_> {
    /// Authored-level owner used in diagnostics. Generated performance names
    /// are an execution detail and do not belong in user-facing gaps.
    pub fn label(&self) -> String {
        instance_key(&self.clip.name, &self.instrument.name)
    }
}

#[derive(Debug)]
struct Occurrence<'a> {
    clip: &'a ClipDefinition,
    placement: &'a Placement,
    index: usize,
    window: Window,
}

#[derive(Clone, Copy)]
struct PerformanceInput<'a> {
    placement: &'a Placement,
    clip: &'a Shared<ClipDefinition>,
    instrument: &'a InstrumentDefinition,
}

impl PerformanceInput<'_> {
    fn id(self) -> PerformanceId {
        PerformanceId {
            placement: self.placement.id,
            instrument: self.instrument.id,
        }
    }

    fn reuse(
        self,
        fill: &cache::Refill<'_>,
        preset: &PresetDefinition,
    ) -> Option<Arc<cache::Fragment>> {
        fill.reuse(cache::Key {
            id: self.id(),
            placement: self.placement,
            clip: self.clip,
            preset,
        })
    }
}

#[derive(Debug)]
pub struct Schedule<'a> {
    /// One performance per placement and instrument use. The map is ordered by
    /// typed identity, so document order is independent of clip names.
    pub instances: BTreeMap<PerformanceId, Instance<'a>>,
    /// Score-facing names, which are also the track and preset names of the
    /// projection. The name never replaces `PerformanceId` for identity.
    names: BTreeMap<String, PerformanceId>,
    occurrences: Vec<Occurrence<'a>>,
    horizon: Rational,
    placement_processing_gap: Option<&'a str>,
    budget: Budget,
    /// Performances whose events and score fragments come from a cache.
    reused: BTreeMap<PerformanceId, Arc<cache::Fragment>>,
}

impl<'a> Schedule<'a> {
    /// Score-facing name lookup for consumers that hold a track name.
    pub fn instance_by_name(&self, name: &str) -> Option<&Instance<'a>> {
        self.instances.get(&self.performance_id(name)?)
    }

    /// Identity behind a score track name.
    pub fn performance_id(&self, name: &str) -> Option<PerformanceId> {
        self.names.get(name).copied()
    }

    fn register(
        &mut self,
        input: PerformanceInput<'a>,
        preset: Option<&'a Shared<PresetDefinition>>,
        retained: Option<Arc<cache::Fragment>>,
    ) -> Result<()> {
        let id = input.id();
        let name = retained.as_ref().map_or_else(
            || performance_key(&input.clip.name, &input.instrument.name, id.placement),
            |fragment| fragment.track.name.clone(),
        );
        self.budget.payload(2 * name.len())?;
        let preset = preset.ok_or(LowerError::MissingPreset(id.instrument))?;
        if let Some(retained) = retained {
            self.reused.insert(id, retained);
        }
        self.instances.insert(
            id,
            Instance {
                id,
                name,
                clip: input.clip,
                placement: input.placement,
                instrument: input.instrument,
                preset,
                events: Vec::new(),
            },
        );
        Ok(())
    }
}

#[derive(Debug)]
struct Budget {
    work: usize,
    payload: usize,
}

impl Budget {
    fn charge(&mut self, n: usize) -> Result<()> {
        self.work = self.work.checked_sub(n).ok_or(LowerError::Limit)?;
        Ok(())
    }

    // A small number of expanded nodes may still carry large shared paths
    // or preset states. Bound their copies separately from event counts.
    fn payload(&mut self, bytes: usize) -> Result<()> {
        self.payload = self.payload.checked_sub(bytes).ok_or(LowerError::Limit)?;
        Ok(())
    }
}

/// A session check covers one immutable document, including its allocation
/// watermark. No caller can reuse this proof after modifying a declaration.
struct CheckedProject<'a> {
    document: &'a Project,
    last_id: u64,
    /// Semantic validation with unknown capabilities found no error.
    validated: bool,
}

/// An owned project with the result of its single session identity walk.
/// The proof moves with the value and ends when the project is released,
/// so an editor can stage, verify and lower one candidate without walking
/// its identities again.
#[derive(Debug)]
pub struct Checked {
    project: Project,
    /// The largest identity in use, excluding the allocation watermark.
    ids: u64,
    validated: bool,
    reuse: Option<LoweringCache>,
    subtree: Option<super::session::SubtreeProof>,
}

/// A prepared editor candidate.
#[derive(Debug)]
pub struct Prepared {
    pub project: Project,
    pub score: Result<score::Project>,
    /// The walk and the performances to reuse for the next edit.
    pub proof: SessionProof,
}

impl Checked {
    /// Walk the session identities once. A failure returns the project
    /// unchanged; lowering it reports [`LowerError::InvalidProject`].
    pub fn new(project: Project) -> std::result::Result<Self, Box<Project>> {
        match project.walk_ids() {
            Ok(ids) => Ok(Self::from_walk(project, ids)),
            Err(_) => Err(Box::new(project)),
        }
    }

    /// Check typed replacements from the editor or history against their
    /// immutable base. A miss returns the candidate for full verification.
    /// This checks identity and scope, not the meaning of the new source.
    pub fn from_subtree(
        project: Project,
        proof: &SessionProof,
        owner: EditOwner,
    ) -> std::result::Result<Self, Box<Project>> {
        let result = match owner {
            EditOwner::Clip(i) => proof.clip_edit_ids(&project, i),
            EditOwner::Track(i) => proof.track_edit_ids(&project, i),
            EditOwner::Bus(i) => proof.bus_edit_ids(&project, i),
            EditOwner::Tracks(a, b) => {
                return match proof.track_transfer_ids(&project, a, b) {
                    Some((ids, scope)) => Ok(Self::from_owner_walk(project, ids, scope)),
                    None => Err(Box::new(project)),
                };
            }
        };
        match result {
            Some(ids) => Ok(Self::from_owner_walk(
                project,
                ids,
                proof.subtree_proof(owner),
            )),
            None => Err(Box::new(project)),
        }
    }

    /// Reuse the scope established during staging. Candidates without scope
    /// evidence still need to check the retained declarations.
    pub fn covers_subtree(&self, proof: &SessionProof, owner: EditOwner) -> bool {
        match &self.subtree {
            Some(scope) => scope.matches(proof, owner),
            None => proof.covers_local_edit(&self.project, owner),
        }
    }

    pub(super) fn transfer_slots(&self) -> Option<super::session::TrackMoveSlots> {
        self.subtree.as_ref()?.transfer
    }

    /// Resolve the source and destination slots once, and retain the scope
    /// for publication if a deferred edit has supplied only identity evidence.
    pub fn track_move_slots(
        &mut self,
        proof: &SessionProof,
        first: usize,
        second: usize,
    ) -> Option<((usize, usize), (usize, usize))> {
        if self.subtree.is_none() {
            self.subtree = Some(proof.track_transfer_scope(&self.project, first, second)?);
        }
        let scope = self.subtree.as_ref()?;
        scope
            .matches(proof, EditOwner::Tracks(first, second))
            .then_some(scope.transfer)
            .flatten()
    }

    pub(super) fn from_owner_walk(
        project: Project,
        ids: u64,
        scope: super::session::SubtreeProof,
    ) -> Self {
        let mut checked = Self::from_walk(project, ids);
        checked.subtree = Some(scope);
        checked
    }

    /// Check one clip against the identities it owned and the session allocation
    /// watermark. With unchanged external bindings and sibling declarations,
    /// only new IDs above that watermark can enter the set. Use [Self::new]
    /// when the remaining maximum cannot be proved. Neither validates semantics.
    pub fn from_clip_edit(
        project: Project,
        proof: &SessionProof,
        index: usize,
    ) -> std::result::Result<Self, Box<Project>> {
        Self::from_subtree(project, proof, EditOwner::Clip(index))
    }

    /// Check scalar levels and pan on a bus and its existing sends. The
    /// edited mix must preserve bus and insert IDs and the route topology.
    pub fn from_bus_edit(
        project: Project,
        proof: &SessionProof,
        index: usize,
    ) -> std::result::Result<Self, Box<Project>> {
        Self::from_subtree(project, proof, EditOwner::Bus(index))
    }

    /// Keep the original identity walk for a track name, color or mute edit
    /// or for changes to placement mute flags on that track. The caller must
    /// still validate the changed semantics before publication.
    pub fn from_track_header(
        project: Project,
        proof: &SessionProof,
        row: usize,
    ) -> std::result::Result<Self, Box<Project>> {
        match proof.track_header_ids(&project, row) {
            Some(ids) => Ok(Self::from_owner_walk(
                project,
                ids,
                proof.subtree_proof(EditOwner::Track(row)),
            )),
            None => Err(Box::new(project)),
        }
    }

    /// Recheck a transfer of one placement between two retained track rows.
    /// The placement keeps its subtree and IDs. Its pass may change.
    pub fn from_track_transfer(
        project: Project,
        proof: &SessionProof,
        first: usize,
        second: usize,
    ) -> std::result::Result<Self, Box<Project>> {
        Self::from_subtree(project, proof, EditOwner::Tracks(first, second))
    }

    pub(super) fn from_walk(project: Project, ids: u64) -> Self {
        Self {
            project,
            ids,
            validated: false,
            reuse: None,
            subtree: None,
        }
    }

    /// Keep this walk for the next edit of the same declarations.
    pub fn proof(&self) -> SessionProof {
        SessionProof::from_walk(&self.project, self.ids)
    }

    /// Reuse the instrument performances that an earlier preparation of this
    /// lineage built, wherever their declarations are unchanged.
    pub fn reusing(mut self, previous: Option<&SessionProof>) -> Self {
        self.reuse = previous.map(|proof| proof.lowering.clone());
        self
    }

    pub fn project(&self) -> &Project {
        &self.project
    }

    /// The validated allocation watermark, including retired identities.
    pub fn last_id(&self) -> u64 {
        self.ids.max(self.project.identity_high_water)
    }

    pub fn into_project(self) -> Project {
        self.project
    }

    /// Record that semantic validation of this project, or of a copy reopened
    /// from its canonical text, found no error with unknown capabilities.
    /// Reopening only renumbers identities, which validation does not observe.
    /// Lowering then skips its own check before treating a receiver as dormant.
    pub fn validated(mut self) -> Self {
        self.validated = true;
        self
    }

    /// Prepare an editor candidate as [`Project::prepare_playback`] does,
    /// reusing this proof instead of walking the identities again.
    pub fn prepare_playback(self) -> (Project, Result<score::Project>) {
        let Prepared { project, score, .. } = self.prepare();
        (project, score)
    }

    /// Keep the checked authored changes and the previous lowering cache
    /// when the edit has independently proved that playback is unchanged.
    pub fn into_session_reusing(self, previous: &SessionProof) -> (Project, SessionProof) {
        self.into_session(previous.lowering.clone(), previous.playable)
    }

    fn into_session(mut self, lowering: LoweringCache, playable: bool) -> (Project, SessionProof) {
        self.project.identity_high_water = self.last_id();
        let mut proof = SessionProof::from_walk(&self.project, self.ids);
        proof.lowering = lowering;
        proof.playable = playable;
        (self.project, proof)
    }

    /// Prepare the candidate and keep what the next edit can reuse.
    pub fn prepare(mut self) -> Prepared {
        let checked = CheckedProject {
            document: &self.project,
            last_id: self.last_id(),
            validated: self.validated,
        };
        let (score, lowering) = checked.playback_reusing(&self.reuse.take().unwrap_or_default());
        let (project, proof) = self.into_session(lowering, score.is_ok());
        Prepared {
            project,
            score,
            proof,
        }
    }
}

impl Project {
    fn checked_for_lowering(&self) -> Result<CheckedProject<'_>> {
        crate::version::resolve(self.version.as_deref())?;
        let last_id = self
            .checked_last_id()
            .map_err(|_| LowerError::InvalidProject)?;
        Ok(CheckedProject {
            document: self,
            last_id,
            validated: false,
        })
    }

    /// Project the active windows, independently of playback capabilities.
    /// Ordered controller intent survives even on hosts without a receiver.
    pub fn schedule(&self) -> Result<Schedule<'_>> {
        let mut schedule = self.checked_for_lowering()?.document.resolve_schedule(
            &Clock::new(&self.properties())?,
            None,
            None,
            None,
            None,
        )?;
        // Checked IDs and unique instrument names within each definition
        // make performance_key injective. Only public queries need this
        // index. Score projection pairs tracks with the ordered instances.
        schedule.names = schedule
            .instances
            .values()
            .map(|instance| (instance.name.clone(), instance.id))
            .collect();
        Ok(schedule)
    }

    /// Resolve a checked snapshot into timed instances and their presets.
    pub(super) fn resolve_schedule(
        &self,
        clock: &Clock,
        mut contributions: Option<&mut ContributionMap>,
        excluded_instruments: Option<&BTreeSet<InstrumentId>>,
        swing: Option<swing::Grid>,
        mut reuse: Option<&mut cache::Refill<'_>>,
    ) -> Result<Schedule<'_>> {
        let limits = crate::source_map::SourceLimits::default();
        let mut plan = Schedule {
            instances: BTreeMap::new(),
            names: BTreeMap::new(),
            occurrences: Vec::new(),
            horizon: Rational::zero(),
            placement_processing_gap: None,
            budget: Budget {
                work: limits.max_index_entries,
                payload: limits.document.max_decoded_bytes,
            },
            reused: BTreeMap::new(),
        };
        let mut clips = BTreeMap::new();
        let presets = self
            .presets
            .iter()
            .map(|p| (p.name.as_str(), p))
            .collect::<BTreeMap<_, _>>();
        for clip in &self.clips {
            clips.insert(clip.id, clip);
            cache::check_extent(clip, reuse.as_deref_mut())?;
        }
        let mut inline_slots = Vec::with_capacity(self.tracks.len());
        for row in &self.tracks {
            let previous = reuse.as_deref().and_then(|fill| fill.previous_row(row));
            let slots = if let Some(previous) = previous {
                previous.inline.clone()
            } else {
                cache::inline_slots(row).collect()
            };
            for &slot in slots.iter() {
                let PlacedContent::Inline(clip) = &row.placements[slot].content else {
                    unreachable!("inline slots come from this immutable row");
                };
                clips.insert(clip.id, clip);
                cache::check_extent(clip, reuse.as_deref_mut())?;
            }
            inline_slots.push(slots);
        }

        let mut retained = Vec::new();
        for (row, inline) in self.tracks.iter().zip(inline_slots) {
            if let Some(map) = contributions.as_deref_mut() {
                map.row(row);
            }
            let cached = reuse
                .as_deref()
                .and_then(|fill| fill.reuse_row(row, &clips));
            let mut next = match &cached {
                Some(prior) => prior.refreshed(&clips),
                None if reuse.is_some() => Some(cache::ScheduleRow::new(row, inline)),
                _ => None,
            };
            let count = cached
                .as_ref()
                .map_or(row.placements.len(), |prior| prior.row.active.len());
            for index in 0..count {
                let slot = cached
                    .as_ref()
                    .map_or(index, |prior| prior.row.active[index].slot);
                let p = &row.placements[slot];
                let clip = match &p.content {
                    PlacedContent::Inline(c) => c,
                    PlacedContent::Shared(r) => {
                        let clip =
                            r.id.and_then(|id| clips.get(&id).copied())
                                .ok_or(LowerError::MissingClip(p.id))?;
                        if cached.is_none()
                            && let Some(next) = &mut next
                        {
                            next.dependencies
                                .entry(clip.id)
                                .or_insert_with(|| clip.clone());
                        }
                        clip
                    }
                };
                let prepared = cached
                    .as_ref()
                    .and_then(|prior| prior.timing(index, p, clip));
                let timing = if let Some(prepared) = prepared {
                    prepared
                } else {
                    crate::probe::record(crate::probe::Stage::SchedulePlacement);
                    if let Some(map) = contributions.as_deref_mut() {
                        map.placement(row, p, clip);
                    }
                    if row.muted || p.muted {
                        continue;
                    }
                    cache::ScheduleTiming::resolve(clock, p, clip)?
                };
                if let Some(next) = &mut next {
                    next.active.push(cache::SchedulePlacement { slot, timing });
                }
                let cache::ScheduleTiming {
                    start,
                    period,
                    total,
                    end,
                    work,
                    pass_bytes,
                    quadratic_budget,
                    processing_gap,
                } = timing;
                let mut max_passes = plan.budget.work / work;
                if quadratic_budget {
                    // The score validator compares every pair of lanes for
                    // one target. Reject large repetitions before expansion.
                    max_passes = max_passes.min((plan.budget.work * 2).isqrt() + 1);
                }
                if let Some(limit) = plan.budget.payload.checked_div(pass_bytes) {
                    max_passes = max_passes.min(limit);
                }
                if total > period.checked_mul(Rational::from_i128(max_passes as i128))? {
                    return Err(LowerError::Limit);
                }
                plan.horizon = plan.horizon.max(end);
                if processing_gap {
                    plan.placement_processing_gap.get_or_insert(&clip.name);
                }
                let input = |instrument| PerformanceInput {
                    placement: p,
                    clip,
                    instrument,
                };
                let preset =
                    |entry: &InstrumentDefinition| presets.get(entry.preset.as_str()).copied();
                if let ClipContent::Instrument(content) = &clip.content
                    && let Some(fill) = reuse.as_deref().filter(|fill| fill.can_reuse())
                    && content.instruments.iter().all(|entry| {
                        let input = input(entry);
                        if let Some(preset) = preset(entry)
                            && let Some(fragment) = input.reuse(fill, preset)
                        {
                            retained.push((input, preset, fragment));
                            return true;
                        }
                        false
                    })
                    && let Some(passes) = retained.first().map(|(_, _, fragment)| fragment.passes)
                {
                    // The fragments share one placement from the previous
                    // schedule, so their completed pass count is the same.
                    plan.budget
                        .charge(work.checked_mul(passes).ok_or(LowerError::Limit)?)?;
                    for (input, preset, fragment) in retained.drain(..) {
                        plan.register(input, Some(preset), Some(fragment))?;
                    }
                    continue;
                }
                retained.clear();
                let mut at = start;
                let mut index = 0;
                while at < end {
                    plan.budget.charge(1)?;
                    plan.budget.payload(pass_bytes)?;
                    let stop = at.checked_add(period)?.min(end);
                    crate::probe::record(crate::probe::Stage::ScheduledPass);
                    let occurrence = Occurrence {
                        clip,
                        placement: p,
                        index,
                        window: Window {
                            start: at,
                            end: stop,
                            origin: clock.origin(at, p.offset)?,
                        },
                    };
                    if let ClipContent::Instrument(content) = &clip.content {
                        for entry in &content.instruments {
                            if excluded_instruments.is_some_and(|ids| ids.contains(&entry.id)) {
                                continue;
                            }
                            plan.budget.charge(1)?;
                            let input = input(entry);
                            let id = input.id();
                            if index == 0 {
                                let preset = preset(entry);
                                let retained =
                                    reuse.as_deref().and_then(|fill| input.reuse(fill, preset?));
                                plan.register(input, preset, retained)?;
                            }
                            if plan.reused.contains_key(&id) {
                                // The cached events were built under the same charge.
                                plan.budget.charge(entry.events.len())?;
                            } else {
                                plan.instances
                                    .get_mut(&id)
                                    .ok_or(LowerError::InvalidProject)?
                                    .append(
                                        clock,
                                        content.step,
                                        &occurrence,
                                        &mut plan.budget,
                                        swing,
                                    )?;
                            }
                        }
                    }
                    if let Some(map) = contributions.as_deref_mut() {
                        map.pass(&occurrence)?;
                    }
                    plan.occurrences.push(occurrence);
                    index += 1;
                    at = stop;
                }
            }
            if let Some(fill) = reuse.as_deref_mut()
                && let Some(snapshot) = next.map(Arc::new).or_else(|| cached.map(|prior| prior.row))
            {
                fill.rows.insert(row.id, snapshot);
            }
        }
        // On a hit the score is already ordered. Its cached note spans
        // suffice for any post-routing ownership checks still needed.
        for instance in plan.instances.values_mut() {
            // Stable ties preserve the source stream, including a selective
            // pedal written between two note-ons.
            instance.events.sort_by_key(|e| e.start);
        }
        Ok(plan)
    }
}

// Both scheduling and state chase must walk the same sequential cursor,
// including rests, fixed steps and events outside the retained window.
fn event_time(
    clock: &Clock,
    origin: Rational,
    step: StepMode,
    cursor: &mut Rational,
    event: &InstrumentEvent,
) -> Result<(Rational, Option<Rational>)> {
    let start = match &event.position {
        Some(pos) => clock.local(origin, pos)?,
        None => *cursor,
    };
    let end = event.duration().map(|q| start.checked_add(q)).transpose()?;
    *cursor = super::resolve::advance(step, start, end.unwrap_or(start))?;
    Ok((start, end))
}

impl<'a> Instance<'a> {
    fn append(
        &mut self,
        clock: &Clock,
        step: StepMode,
        pass: &Occurrence<'a>,
        budget: &mut Budget,
        swing: Option<swing::Grid>,
    ) -> Result<()> {
        let w = pass.window;
        budget.charge(self.instrument.events.len())?;
        let controller_ordered = swing.is_some()
            && self
                .instrument
                .events
                .iter()
                .any(|event| matches!(event.kind, EventKind::Controller(_)));
        if swing.is_some() && w.start != w.origin {
            // Slipping can discard an attack or release that swing would
            // move back into the playable range.
            return Err(gap(self.label(), PlaybackGap::SwingWindow));
        }
        let mut cursor = w.origin;
        for (index, event) in self.instrument.events.iter().enumerate() {
            let (start, end) = event_time(clock, w.origin, step, &mut cursor, event)?;
            if matches!(event.kind, EventKind::Rest { .. })
                || start >= w.end
                || end.map_or(start < w.start, |q| q <= w.start)
            {
                continue;
            }
            let (start, end) = match swing {
                Some(grid) => grid.shift(self, event, start, end, w, controller_ordered)?,
                None => (start, end),
            };
            self.events.push(ScheduledEvent {
                placement: pass.placement.id,
                pass: pass.index,
                index,
                window_end: w.end,
                event,
                start: start.max(w.start),
                end: end.map(|q| q.min(w.end)),
                channel: event
                    .channel
                    .or(self.instrument.midi_channel)
                    .map_or(crate::midi::DEFAULT_CHANNEL, MidiChannel::get),
            });
        }
        Ok(())
    }
}

mod cache;
pub use cache::LoweringCache;
mod delta;
pub use delta::ScoreDelta;
pub mod contributions;
mod ownership;
mod patch;
mod projection;
mod score_adapter;
pub use projection::{PreviewLowerError, ResolvedPreview};
mod sustain;
pub(super) mod swing;

mod mixer;
/// Project an authored insert with the same attributes as the playback graph.
pub fn insert_for_inspection(effect: &Effect) -> Result<score::Effect> {
    let limits = crate::source_map::SourceLimits::default();
    let mut budget = Budget {
        work: limits.max_index_entries,
        payload: limits.document.max_decoded_bytes,
    };
    mixer::effects(std::slice::from_ref(effect), &mut budget)?
        .pop()
        .ok_or(LowerError::InvalidProject)
}

mod lanes;

mod media;
mod vocal;
