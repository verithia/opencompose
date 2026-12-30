//! Ordered, bounded changes to a sequence selected on the checked source.

use super::*;

mod time;
use oc_dsl::source_map::SourceLimits;
use oc_engine::interpret::InterpretSettings;
use schemars::JsonSchema;
use std::collections::{BTreeMap, HashMap, hash_map::Entry};

#[derive(Clone, Debug, Deserialize, JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum EventTransform {
    /// Scale each matched note or hit event's base velocity, before articulation.
    ScaleVelocity {
        /// A finite positive multiplier. Round to the nearest integer, with ties up.
        factor: f64,
        /// Clamp to 1–127. The default refuses out-of-range results.
        #[serde(default)]
        clamp: bool,
    },
    /// Shift every written chord member by signed semitones. Skip drum hits.
    Transpose {
        semitones: i16,
        #[serde(default)]
        clamp: bool,
    },
    /// Reflect written pitches about a MIDI key. Skip drum hits.
    InvertPitch {
        #[schemars(range(max = 127))]
        axis: u8,
        #[serde(default)]
        clamp: bool,
    },
    /// Absolute velocities at first and last note/hit onsets, linear in clip time.
    /// A single onset takes the first value. Both endpoints must be in 1–127.
    VelocityRamp {
        #[schemars(range(min = 1, max = 127))]
        from: u8,
        #[schemars(range(min = 1, max = 127))]
        to: u8,
    },
    /// Remove explicit velocity. Retain dynamics and articulations.
    ResetVelocity {},
    /// Align attacks to a clip-time grid. At a tie choose the later grid line.
    Quantize {
        grid: String,
        #[schemars(range(max = 100))]
        strength_percent: u8,
    },
    /// End each event at the next distinct selected onset minus this musical gap.
    Legato { gap: String },
    /// Add a signed musical offset to attacks, such as -1/16q.
    ShiftTime { amount: String },
    /// Scale attacks about a clip-local anchor and scale gates by to/from.
    StretchTime {
        anchor: String,
        from: String,
        to: String,
    },
    /// Reflect each complete note interval inside the clip-local span.
    ReverseTime { start: String, end: String },
    /// Seeded per-event variation. Timing is a musical distance. Velocity is a maximum deviation.
    Humanize {
        seed: u32,
        timing: String,
        #[schemars(range(max = 127))]
        velocity: u8,
        #[serde(default)]
        clamp: bool,
    },
    /// Change one written pitch in an already matched event.
    SetPitch {
        /// Event identity from the checked read of this sequence.
        #[schemars(with = "u64")]
        event_id: EventId,
        /// Zero-based member slot within the written event.
        member: usize,
        /// Written pitch as a MIDI key, before transposition.
        #[schemars(range(max = 127))]
        pitch: u8,
    },
    /// Replace a matched event at its existing explicit clip position.
    ReplaceEvent {
        #[schemars(with = "u64")]
        event_id: EventId,
        /// One local DSL event line without comments.
        dsl: String,
    },
}

impl EventTransform {
    pub(in crate::commands) fn uses_clock(&self) -> bool {
        match self {
            Self::VelocityRamp { from, to } => from != to,
            Self::Quantize { .. }
            | Self::Legato { .. }
            | Self::StretchTime { .. }
            | Self::ReverseTime { .. }
            | Self::ShiftTime { .. }
            | Self::Humanize { .. } => true,
            Self::SetPitch { .. }
            | Self::Transpose { .. }
            | Self::InvertPitch { .. }
            | Self::ResetVelocity {}
            | Self::ScaleVelocity { .. }
            | Self::ReplaceEvent { .. } => false,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub(crate) struct TransformStats {
    pub changed_events: usize,
    pub clamped_events: usize,
}

/// Event slots survive a scoped copy even when every declaration ID changes.
#[derive(Debug)]
pub(in crate::commands) struct PreparedTransform {
    clip: ClipId,
    instrument: InstrumentId,
    part: usize,
    edits: Vec<EventEdit>,
    stats: TransformStats,
}

#[derive(Debug, Default)]
struct EventEdit {
    slot: usize,
    replacement: Option<Box<InstrumentEvent>>,
    pitches: BTreeMap<usize, Pitch>,
    velocity: VelocityEdit,
    start: Option<Rational>,
    duration: Option<Rational>,
}

#[derive(Debug, Default, PartialEq)]
enum VelocityEdit {
    #[default]
    Keep,
    Set(u8),
    Reset,
}

struct StagedEvent<'a> {
    original: &'a InstrumentEvent,
    original_onset: Rational,
    onset: Rational,
    edit: EventEdit,
    clamped: bool,
}

impl StagedEvent<'_> {
    fn kind(&self) -> &EventKind {
        &self
            .edit
            .replacement
            .as_deref()
            .unwrap_or(self.original)
            .kind
    }

    fn performance(&self) -> Option<&Performance> {
        match self.kind() {
            EventKind::Notes { performance, .. } | EventKind::Hits { performance, .. } => {
                Some(performance)
            }
            _ => None,
        }
    }

    fn set_velocity(&mut self, next: Option<u8>) {
        if let Some(performance) = self.performance() {
            self.edit.velocity = match next {
                _ if next == performance.velocity => VelocityEdit::Keep,
                Some(value) => VelocityEdit::Set(value),
                None => VelocityEdit::Reset,
            };
        }
    }

    fn velocities(&self, default_velocity: u8) -> Option<(u8, u8)> {
        let performance = self.performance()?;
        let inherited = performance
            .dynamics
            .map(|dynamic| dynamic.to_velocity())
            .unwrap_or(default_velocity);
        let base = performance.velocity.unwrap_or(inherited);
        let current = match self.edit.velocity {
            VelocityEdit::Keep => base,
            VelocityEdit::Reset => inherited,
            VelocityEdit::Set(value) => value,
        };
        Some((base, current))
    }

    fn scale(&mut self, factor: f64, clamp: bool, default_velocity: u8) -> Result<(), Issue> {
        let Some((base, current)) = self.velocities(default_velocity) else {
            return Ok(());
        };
        let rounded = (f64::from(current) * factor).round();
        let bounds = 1.0..=f64::from(midi::SEVEN_BIT_MAX);
        let outside = !bounds.contains(&rounded);
        if outside && !clamp {
            return Err(Issue::refusal(
                "clip.velocity",
                format!(
                    "Scaling velocity on event {} exceeds 1–127. Choose a different factor or enable clamping.",
                    self.original.id.0
                ),
            ));
        }
        self.clamped |= outside;
        let next = rounded.clamp(*bounds.start(), *bounds.end()) as u8;
        // Restoring the original level also restores the original inheritance.
        if next != current {
            if next == base {
                self.edit.velocity = VelocityEdit::Keep;
            } else {
                self.set_velocity(Some(next));
            }
        }
        Ok(())
    }

    fn map_pitches(
        &mut self,
        transform: impl Fn(i32) -> i32,
        clamp: bool,
        budget: &mut usize,
    ) -> Result<(), Issue> {
        let EventKind::Notes { pitches, .. } = &self
            .edit
            .replacement
            .as_deref()
            .unwrap_or(self.original)
            .kind
        else {
            return Ok(());
        };
        charge(budget, pitches.len())?;
        for (member, &original) in pitches.iter().enumerate() {
            let current = self
                .edit
                .pitches
                .get(&member)
                .unwrap_or(&original)
                .checked_to_midi()
                .ok_or_else(target)?;
            let next = transform(i32::from(current));
            let key = next.clamp(0, i32::from(midi::SEVEN_BIT_MAX));
            if next != key && !clamp {
                return Err(Issue::refusal(
                    "clip.pitch",
                    format!(
                        "Event {} would exceed MIDI keys 0–127. Change the transform or enable clamping.",
                        self.original.id.0
                    ),
                ));
            }
            self.clamped |= next != key;
            Self::stage_pitch(&mut self.edit.pitches, member, original, key as u8)?;
        }
        Ok(())
    }

    fn set_pitch(&mut self, member: usize, pitch: u8) -> Result<(), Issue> {
        let EventKind::Notes { pitches, .. } = self.kind() else {
            return Err(target());
        };
        let original = *pitches.get(member).ok_or_else(target)?;
        Self::stage_pitch(&mut self.edit.pitches, member, original, pitch)
    }

    fn stage_pitch(
        edits: &mut BTreeMap<usize, Pitch>,
        member: usize,
        original: Pitch,
        pitch: u8,
    ) -> Result<(), Issue> {
        let mut next = original;
        change_pitch(&mut next, pitch)?;
        if original == next {
            edits.remove(&member);
        } else {
            edits.insert(member, next);
        }
        Ok(())
    }
}

fn charge(remaining: &mut usize, cost: usize) -> Result<(), Issue> {
    *remaining = remaining
        .checked_sub(cost)
        .ok_or_else(|| Issue::refusal("clip.limit", "Too many clip event changes."))?;
    Ok(())
}

fn ramp(events: &mut [StagedEvent<'_>], from: u8, to: u8) -> Result<(), Issue> {
    checked_velocity(from)?;
    checked_velocity(to)?;
    let mut starts = events
        .iter()
        .filter(|event| event.performance().is_some())
        .map(|event| event.onset);
    let Some(first) = starts.next() else {
        return Ok(());
    };
    let (first, last) = starts.fold((first, first), |(a, b), t| (a.min(t), b.max(t)));
    let invalid = |_| {
        Issue::refusal(
            "clip.position",
            "The velocity ramp exceeds the supported time precision.",
        )
    };
    let span = last.checked_sub(first).map_err(invalid)?;
    for event in events
        .iter_mut()
        .filter(|event| event.performance().is_some())
    {
        let velocity = if span.is_zero() {
            from
        } else {
            let level = event
                .onset
                .checked_sub(first)
                .and_then(|t| t.checked_div(span))
                .and_then(|t| t.checked_mul(Rational::from_i128(i128::from(to) - i128::from(from))))
                .and_then(|v| v.checked_add(Rational::from_i128(i128::from(from))))
                .map_err(invalid)?;
            // Round once, including half ties on descending fractional ramps.
            time::nearest(level) as u8
        };
        event.set_velocity(Some(velocity));
    }
    Ok(())
}

pub(in crate::commands) fn prepare_transform(
    definition: &ClipDefinition,
    instrument: InstrumentId,
    matched: &[(usize, Rational)],
    operations: &[EventTransform],
) -> Result<PreparedTransform, Issue> {
    let ClipContent::Instrument(body) = &definition.content else {
        return Err(target());
    };
    let part = instrument_part(body, instrument)?;
    let events = &body.instruments[part].events;
    let mut budget = SourceLimits::default().max_index_entries;
    charge(&mut budget, matched.len())?;
    charge(&mut budget, operations.len())?;
    let mut by_id = HashMap::new();
    let mut staged = Vec::new();
    for &(slot, onset) in matched {
        let original = events.get(slot).ok_or_else(target)?;
        if let Entry::Vacant(entry) = by_id.entry(original.id) {
            entry.insert(staged.len());
            staged.push(StagedEvent {
                original,
                original_onset: onset,
                onset,
                edit: EventEdit {
                    slot,
                    ..EventEdit::default()
                },
                clamped: false,
            });
        }
    }

    let default_velocity = InterpretSettings::default().default_velocity;
    for operation in operations {
        if !matches!(
            operation,
            EventTransform::SetPitch { .. } | EventTransform::ReplaceEvent { .. }
        ) {
            charge(&mut budget, staged.len())?;
        }
        match operation {
            EventTransform::Quantize {
                grid,
                strength_percent,
            } => time::quantize(&mut staged, grid, *strength_percent)?,
            EventTransform::ShiftTime { amount } => time::shift(&mut staged, amount)?,
            EventTransform::Legato { gap } => time::legato(&mut staged, gap)?,
            EventTransform::StretchTime { anchor, from, to } => {
                time::stretch(&mut staged, anchor, from, to)?
            }
            EventTransform::ReverseTime { start, end } => time::reverse(&mut staged, start, end)?,
            EventTransform::Humanize {
                seed,
                timing,
                velocity,
                clamp,
            } => time::humanize(
                &mut staged,
                *seed,
                timing,
                *velocity,
                *clamp,
                default_velocity,
            )?,
            EventTransform::Transpose { semitones, clamp } => {
                for event in &mut staged {
                    event.map_pitches(|key| key + i32::from(*semitones), *clamp, &mut budget)?;
                }
            }
            EventTransform::InvertPitch { axis, clamp } => {
                if *axis > midi::SEVEN_BIT_MAX {
                    return Err(Issue::refusal(
                        "clip.pitch",
                        "The reflection axis must be a MIDI key in 0–127.",
                    ));
                }
                for event in &mut staged {
                    event.map_pitches(|key| 2 * i32::from(*axis) - key, *clamp, &mut budget)?;
                }
            }
            EventTransform::VelocityRamp { from, to } => ramp(&mut staged, *from, *to)?,
            EventTransform::ResetVelocity {} => {
                for event in &mut staged {
                    event.set_velocity(None);
                }
            }
            EventTransform::ScaleVelocity { factor, clamp } => {
                if !factor.is_finite() || *factor <= 0.0 {
                    return Err(Issue::refusal(
                        "clip.velocity_factor",
                        "Velocity scaling requires a finite positive factor.",
                    ));
                }
                for event in &mut staged {
                    event.scale(*factor, *clamp, default_velocity)?;
                }
            }
            EventTransform::SetPitch {
                event_id,
                member,
                pitch,
            } => {
                let index = *by_id.get(event_id).ok_or_else(target)?;
                staged[index].set_pitch(*member, *pitch)?;
            }
            EventTransform::ReplaceEvent { event_id, dsl } => {
                let index = *by_id.get(event_id).ok_or_else(target)?;
                let entry = &mut staged[index];
                let next = oc_dsl::authored::parse_event_line(dsl, *event_id)
                    .map_err(|e| Issue::from(e).located(dsl.trim()))?;
                if next.position.is_none() || next.position != entry.original.position {
                    return Err(Issue::refusal(
                        "clip.position",
                        "Preserve the explicit clip position in the replacement line.",
                    ));
                }
                entry.edit.replacement = (next != *entry.original).then(|| Box::new(next));
                entry.edit.pitches.clear();
                entry.edit.velocity = VelocityEdit::Keep;
                entry.onset = entry.original_onset;
                entry.edit.duration = None;
                entry.clamped = false;
            }
        }
    }

    let mut stats = TransformStats::default();
    let mut edits = Vec::new();
    for mut event in staged {
        event.edit.start = (event.onset != event.original_onset).then_some(event.onset);
        stats.clamped_events += usize::from(event.clamped);
        if event.edit.start.is_some()
            || event.edit.duration.is_some()
            || event.edit.replacement.is_some()
            || event.edit.velocity != VelocityEdit::Keep
            || !event.edit.pitches.is_empty()
        {
            edits.push(event.edit);
        }
    }
    stats.changed_events = edits.len();
    Ok(PreparedTransform {
        clip: definition.id,
        instrument,
        part,
        edits,
        stats,
    })
}

impl PreparedTransform {
    pub(in crate::commands) fn changed_attacks(&self) -> impl Iterator<Item = Rational> + '_ {
        self.edits.iter().filter_map(|edit| edit.start)
    }

    pub(in crate::commands) fn stats(&self) -> TransformStats {
        self.stats
    }

    pub(in crate::commands) fn apply(
        self,
        project: &mut Project,
        selected: ClipId,
        ids: &mut Ids,
    ) -> Result<(), Issue> {
        let original = ids.original_definition(project)?;
        let ClipContent::Instrument(body) = &original.content else {
            return Err(target());
        };
        if original.id != self.clip
            || body.instruments.get(self.part).map(|part| part.id) != Some(self.instrument)
        {
            return Err(target());
        }
        if self.edits.is_empty() {
            return Ok(());
        }
        let ClipContent::Instrument(body) =
            &mut ids.selected_definition_mut(project, selected)?.content
        else {
            return Err(target());
        };
        let part = body.instruments.get_mut(self.part).ok_or_else(target)?;
        for edit in self.edits {
            let event = part.events.get_mut(edit.slot).ok_or_else(target)?;
            if let Some(start) = edit.start {
                event.position = Some(Position::from_quarters(start));
            }
            if let Some(next) = edit.replacement {
                // A split allocates fresh identities. Keep the destination ID.
                event.channel = next.channel;
                event.kind = next.kind;
                if edit.duration.is_none()
                    && edit.pitches.is_empty()
                    && edit.velocity == VelocityEdit::Keep
                {
                    continue;
                }
            }
            let performance = match &mut event.kind {
                EventKind::Notes {
                    pitches,
                    performance,
                } => {
                    for (member, pitch) in edit.pitches {
                        *pitches.get_mut(member).ok_or_else(target)? = pitch;
                    }
                    performance
                }
                EventKind::Hits { performance, .. } if edit.pitches.is_empty() => performance,
                _ => return Err(target()),
            };
            if let Some(duration) = edit.duration {
                performance.duration = Some(duration);
            }
            match edit.velocity {
                VelocityEdit::Keep => {}
                VelocityEdit::Set(value) => performance.velocity = Some(value),
                VelocityEdit::Reset => performance.velocity = None,
            }
        }
        Ok(())
    }
}
