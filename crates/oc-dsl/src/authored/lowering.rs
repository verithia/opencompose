//! Bounded preparation of authored placements. The event plan keeps source
//! ownership and exact musical time until the score adapter needs samples.
use super::window::{Clock, Window, WindowError};
use super::*;
use crate::{ast as score, error::PlaybackGap, units::UnitError};
use contributions::ContributionMap;
use std::collections::BTreeMap;

/// A disconnected audio output still owns its MIDI performance and can
/// still be requested explicitly as an isolated source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScorePurpose {
    Playback,
    FullPerformance,
}

#[derive(Debug, thiserror::Error)]
pub enum LowerError {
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

#[derive(Debug)]
pub struct ScheduledEvent<'a> {
    pub placement: PlacementId,
    pub pass: usize,
    pub event: &'a InstrumentEvent,
    pub start: Rational,
    /// Exclusive note end. Controllers are instantaneous.
    pub end: Option<Rational>,
    pub channel: u8,
    pub window_end: Rational,
}

#[derive(Debug)]
pub struct Instance<'a> {
    pub clip: &'a ClipDefinition,
    pub instrument: &'a InstrumentDefinition,
    pub preset: &'a PresetDefinition,
    pub events: Vec<ScheduledEvent<'a>>,
}

#[derive(Debug)]
struct Occurrence<'a> {
    clip: &'a ClipDefinition,
    placement: &'a Placement,
    index: usize,
    window: Window,
}

#[derive(Debug)]
pub struct Schedule<'a> {
    pub instances: BTreeMap<String, Instance<'a>>,
    occurrences: Vec<Occurrence<'a>>,
    budget: Budget,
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

impl Project {
    /// Project the active windows, independently of playback capabilities.
    /// Ordered controller intent survives even on hosts without a receiver.
    pub fn schedule(&self) -> Result<Schedule<'_>> {
        self.schedule_for(None)
    }

    fn schedule_for(&self, contributions: Option<&mut ContributionMap>) -> Result<Schedule<'_>> {
        self.check_session()
            .map_err(|_| LowerError::InvalidProject)?;
        self.resolve_schedule(contributions)
    }

    /// Resolve a checked snapshot into timed instances and their presets.
    pub(super) fn resolve_schedule(
        &self,
        mut contributions: Option<&mut ContributionMap>,
    ) -> Result<Schedule<'_>> {
        let clock = Clock::new(&self.properties())?;
        let limits = crate::source_map::SourceLimits::default();
        let mut plan = Schedule {
            instances: BTreeMap::new(),
            occurrences: Vec::new(),
            budget: Budget {
                work: limits.max_index_entries,
                payload: limits.document.max_decoded_bytes,
            },
        };
        let mut entries = BTreeMap::new();
        let mut clips = BTreeMap::new();
        let presets = self
            .presets
            .iter()
            .map(|p| (p.name.as_str(), p))
            .collect::<BTreeMap<_, _>>();
        for c in self.definitions() {
            clips.insert(c.id, c);
            if matches!(c.extent()?,Extent::Musical(q) if !q.is_positive()) {
                return Err(LowerError::Empty(c.id));
            }
        }
        for row in &self.tracks {
            if let Some(map) = contributions.as_deref_mut() {
                map.row(row);
            }
            for p in &row.placements {
                let clip = match &p.content {
                    PlacedContent::Inline(c) => c.as_ref(),
                    PlacedContent::Shared(r) => {
                        r.id.and_then(|id| clips.get(&id).copied())
                            .ok_or(LowerError::MissingClip(p.id))?
                    }
                };
                if let Some(map) = contributions.as_deref_mut() {
                    map.placement(row, p, clip);
                }
                if row.muted || p.muted {
                    continue;
                }
                let (start, period, total) = clock.span(p)?;
                let end = start.checked_add(total)?;
                let work = match &clip.content {
                    ClipContent::Instrument(c) => {
                        1 + c
                            .instruments
                            .iter()
                            .map(|e| 1 + e.events.len())
                            .sum::<usize>()
                    }
                    ClipContent::Automation(c) => 1 + c.points.len(),
                    ClipContent::Sample(_) => 1,
                };
                let mut max_passes = plan.budget.work / work;
                let pass_bytes = match &clip.content {
                    ClipContent::Sample(s) => {
                        s.sample.len()
                            + 2 * instance_key(&clip.name, "sample").len()
                            + p.take_group.as_ref().map_or(0, String::len)
                    }
                    ClipContent::Automation(c) if c.lfo.is_none() => {
                        // The score validator compares every pair of lanes for
                        // one target. Reject large repetitions before expansion.
                        max_passes = max_passes.min((plan.budget.work * 2).isqrt() + 1);
                        c.target.canonical_text().len()
                    }
                    _ => 0,
                };
                if let Some(limit) = plan.budget.payload.checked_div(pass_bytes) {
                    max_passes = max_passes.min(limit);
                }
                if total > period.checked_mul(Rational::from_i128(max_passes as i128))? {
                    return Err(LowerError::Limit);
                }
                let mut at = start;
                let mut index = 0;
                while at < end {
                    plan.budget.charge(1)?;
                    plan.budget.payload(pass_bytes)?;
                    let stop = at.checked_add(period)?.min(end);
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
                            plan.budget.charge(1)?;
                            let key = entries
                                .entry(entry.id)
                                .or_insert_with(|| instance_key(&clip.name, &entry.name));
                            plan.budget.payload(key.len())?;
                            let preset = *presets
                                .get(entry.preset.as_str())
                                .ok_or(LowerError::MissingPreset(entry.id))?;
                            let instance =
                                plan.instances
                                    .entry(key.clone())
                                    .or_insert_with(|| Instance {
                                        clip,
                                        instrument: entry,
                                        preset,
                                        events: Vec::new(),
                                    });
                            instance.append(&clock, content.step, &occurrence, &mut plan.budget)?;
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
        }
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
    ) -> Result<()> {
        let w = pass.window;
        let mut cursor = w.origin;
        budget.charge(self.instrument.events.len())?;
        for event in &self.instrument.events {
            let (start, end) = event_time(clock, w.origin, step, &mut cursor, event)?;
            if matches!(event.kind, EventKind::Rest { .. })
                || start >= w.end
                || end.map_or(start < w.start, |q| q <= w.start)
            {
                continue;
            }
            self.events.push(ScheduledEvent {
                placement: pass.placement.id,
                pass: pass.index,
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

pub mod contributions;
mod ownership;
mod patch;
mod score_adapter;
mod sustain;

mod mixer;

mod lanes;

mod media;
