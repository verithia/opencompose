//! Prove channel ownership and collect the notes needing native voice IDs.
//! Pitch wheels remain channel-wide even with independently released keys.
use super::*;
use crate::{
    automation::{TimeCurve, TimePoint, is_pitch_bend_lane, stationary_phases},
    controller::BendInterval,
    midi,
    timing::ProjectClock,
};

#[derive(Default)]
struct Channel {
    keys: BTreeMap<u8, (Rational, usize)>,
    sounding: Option<Rational>,
    bent: bool,
    automatic: bool,
}

// The synth allocates a master note to a member chosen from live voices.
// Either ordering may collide with a direct or automatic member note.
fn may_share_member(zones: score::MpeConfig, a: u8, b: u8) -> bool {
    let is_member = |master, member| {
        let range = match master {
            midi::CHANNEL_MIN => zones.lower,
            midi::CHANNEL_MAX => zones.upper,
            _ => None,
        };
        range.is_some_and(|r| (r.first.min(r.last)..=r.first.max(r.last)).contains(&member))
    };
    is_member(a, b) || is_member(b, a)
}

/// One scheduled chord or drum hit in score order. Controllers do not
/// consume note ordinals. Keep only the timing needed after routing.
#[derive(Clone, Copy, Debug)]
pub(super) struct Span {
    count: usize,
    start: Rational,
    end: Option<Rational>,
    window_end: Rational,
}

impl Span {
    pub fn of(event: &ScheduledEvent<'_>) -> Option<Self> {
        let count = match &event.event.kind {
            EventKind::Notes { pitches, .. } => pitches.len(),
            EventKind::Hits { pads, .. } => pads.len(),
            _ => return None,
        };
        Some(Self {
            count,
            start: event.start,
            end: event.end,
            window_end: event.window_end,
        })
    }
}

fn release(e: &Span, note: &score::NoteEvent) -> Result<Rational> {
    let end = e.end.ok_or(LowerError::InvalidProject)?;
    if note.articulation != Some(score::Articulation::Legato) || end == e.window_end {
        return Ok(end);
    }
    let scale = Rational::from_f64_bounded(
        score::Articulation::LEGATO_GATE_RATIO,
        crate::units::MAX_PARSE_DENOMINATOR,
    )
    .ok_or(LowerError::InvalidProject)?;
    let gate = end.checked_sub(e.start)?.checked_mul(scale)?;
    Ok(e.start.checked_add(gate)?.min(e.window_end))
}

struct WheelLane {
    continuous: bool,
    start: Option<Rational>,
    end: Option<Rational>,
    /// Musical positions paired with elapsed-time curve anchors.
    quarters: Vec<Rational>,
    curve: TimeCurve,
}

impl WheelLane {
    fn value_at(&self, clock: &ProjectClock, at: Rational, open_right: bool) -> f64 {
        let Some(first) = self.curve.points().first() else {
            return 0.0;
        };
        if !self.continuous || self.start.is_none() {
            let index = if open_right {
                self.quarters.partition_point(|&q| q < at)
            } else {
                self.quarters.partition_point(|&q| q <= at)
            };
            if index == 0 {
                return first.value;
            }
            return self.curve.points()[index - 1].value;
        }
        let Ok(seconds) = clock.seconds_at_quarter(at.to_f64()) else {
            return first.value;
        };
        self.curve
            .value_at_seconds(seconds, open_right)
            .unwrap_or(0.0)
    }

    fn overlaps(&self, start: Rational, end: Rational) -> Option<(Rational, Rational)> {
        let lo = self.start.map_or(start, |s| start.max(s));
        let hi = self.end.map_or(end, |e| end.min(e));
        (lo < hi).then_some((lo, hi))
    }

    fn samples_in(&self, clock: &ProjectClock, lo: Rational, hi: Rational) -> Vec<f64> {
        let mut values = Vec::new();
        values.push(self.value_at(clock, lo, false));
        let points = self.curve.points();
        for (&q, p) in self.quarters.iter().zip(points.iter()) {
            if q > lo && q < hi {
                values.push(p.value);
            }
        }
        if self.continuous
            && self.start.is_some()
            && let (Ok(lo_sec), Ok(hi_sec)) = (
                clock.seconds_at_quarter(lo.to_f64()),
                clock.seconds_at_quarter(hi.to_f64()),
            )
        {
            for pair in points.windows(2) {
                let (from, to) = (&pair[0], &pair[1]);
                if to.seconds <= from.seconds || to.seconds <= lo_sec || from.seconds >= hi_sec {
                    continue;
                }
                for phase in stationary_phases(from.curve, from.tension)
                    .into_iter()
                    .flatten()
                {
                    let sec = from.seconds + phase * (to.seconds - from.seconds);
                    if sec > lo_sec && sec < hi_sec {
                        values.push(TimeCurve::eval_segment(from, to, sec));
                    }
                }
            }
        }
        values.push(self.value_at(clock, hi, true));
        values
    }
}

pub(super) type IdentifiedNotes = score::EventList<bool>;

pub(super) fn check(
    track: &score::Track,
    preset: &score::PresetDef,
    instance: &Instance,
    mpe: Option<score::MpeConfig>,
    fragment: Option<&cache::Fragment>,
    clock: &ProjectClock,
    purpose: ScorePurpose,
) -> Result<IdentifiedNotes> {
    let fail = |form| gap(instance.label(), form);
    let pitch_lanes: Vec<_> = track
        .automation()
        .filter(|lane| !lane.muted && is_pitch_bend_lane(&lane.param))
        .collect();
    let has_lane = !pitch_lanes.is_empty();
    let phrase = &track.phrases[0];
    // Only ordinary playback can supply a fragment. Mixer pruning clears
    // all notes. A pruned check cannot prove a later audible performance.
    let mode_automation = track.automation().any(|lane| {
        !lane.muted
            && crate::automation::decode_plugin_automation_param(&lane.param).as_deref()
                == Some("voice.mono")
    });
    let proof = fragment.filter(|f| {
        !mode_automation
            && purpose == ScorePurpose::Playback
            && mpe.is_none()
            && !has_lane
            && phrase.events.len() == f.track.phrases[0].events.len()
    });
    if let Some(keys) = proof.and_then(|f| f.checked_without_lane.get()) {
        return Ok(keys.clone());
    }
    crate::probe::record(crate::probe::Stage::Ownership);
    let has_pitch = has_lane || phrase.events.iter().any(|n| n.pitch_bend.is_some());
    let patch_mpe = preset
        .params
        .iter()
        .any(|(key, _)| key.starts_with("mpe.") || key.starts_with("mpe_"));
    if has_pitch && patch_mpe {
        // A native patch override can replace both the prepared zone and
        // receiver range. The authored adapter has no patch interpreter.
        return Err(fail(PlaybackGap::ParameterValue));
    }
    let fixed_range = preset.source.as_deref() == Some("soundfont")
        || preset.plugin.as_deref() == Some("builtin.sampler");
    let range = if fixed_range {
        midi::DEFAULT_BEND_RANGE_SEMITONES
    } else {
        mpe.map_or_else(
            || crate::preset::resolved_bend_range_semitones(Some(preset)),
            |config| config.bend_range_semitones(),
        )
    };
    let validate = |interval: BendInterval| {
        interval
            .validate(range)
            .map_err(|_| fail(PlaybackGap::BendRange))
    };
    let mut wheel_lanes = Vec::with_capacity(pitch_lanes.len());
    for lane in &pitch_lanes {
        let (start, end) = match &lane.time_range {
            Some(range) => (
                Some(
                    range
                        .start
                        .exact()
                        .ok_or(LowerError::InvalidProject)?
                        .musical,
                ),
                Some(range.end.exact().ok_or(LowerError::InvalidProject)?.musical),
            ),
            None => (None, None),
        };
        let mut anchored = Vec::with_capacity(lane.points.len());
        for point in &lane.points {
            let at = point
                .position
                .exact()
                .ok_or(LowerError::InvalidProject)?
                .musical;
            let seconds = clock
                .seconds_at_quarter(at.to_f64())
                .map_err(|_| LowerError::InvalidProject)?;
            let interval = BendInterval::from_point(&point.value)
                .map_err(|_| fail(PlaybackGap::ParameterValue))?;
            validate(interval)?;
            anchored.push((
                at,
                TimePoint {
                    seconds,
                    value: interval.semitones(),
                    curve: point.curve,
                    tension: point.tension.unwrap_or(1.0),
                    curvature: point.curvature.unwrap_or(0.0),
                },
            ));
        }
        anchored.sort_by_key(|(at, _)| *at);
        let (quarters, points): (Vec<_>, Vec<_>) = anchored.into_iter().unzip();
        wheel_lanes.push(WheelLane {
            continuous: lane.continuous_pitch,
            start,
            end,
            quarters,
            curve: TimeCurve::new(points),
        });
    }
    let zones = mpe.filter(|z| {
        z.enabled() && preset.plugin.as_deref() == Some(oc_device_schema::synth::SYNTH_PLUGIN_ID)
    });
    // A native On bypasses MPE member allocation. Never use it to
    // disambiguate a collision caused by the receiver's channel remap.
    let can_identify = purpose != ScorePurpose::Midi
        && zones.is_none()
        && !patch_mpe
        && !mode_automation
        && preset.source.as_deref() == Some("builtin")
        && preset.state.is_none()
        && preset.create_from.is_none()
        && !preset.params.iter().any(|(key, value)| match key.as_str() {
            "open_synth_state_file" | "serum_file" => true,
            "voice.mono" => {
                matches!(value, score::ParamValue::Bool(true))
                    || value.as_f64().is_some_and(|v| v >= 0.5)
            }
            _ => false,
        })
        && preset.plugin.as_deref() == Some(oc_device_schema::synth::SYNTH_PLUGIN_ID);
    let mut identified = Vec::new();
    let mut channels = BTreeMap::<u8, Channel>::new();
    let default = track.channel.ok_or(LowerError::InvalidProject)?;
    // Phrase expansion uses a single ordinal for each chord member and
    // explicit override, in the same order as the projected score.
    let cached = fragment.into_iter().flat_map(|f| f.spans.iter().copied());
    let fresh = fragment
        .is_none()
        .then_some(&instance.events)
        .into_iter()
        .flatten()
        .filter_map(Span::of);
    let mut spans = cached
        .chain(fresh)
        .flat_map(|span| std::iter::repeat_n(span, span.count));
    for (ordinal, note) in phrase.events.iter().enumerate() {
        let span = spans.next().ok_or(LowerError::InvalidProject)?;
        let member = mpe
            .and_then(|m| m.channel_for_note(ordinal))
            .and_then(midi::wire_to_channel);
        let automatic = member.is_some() && note.channel.is_none();
        let channel = note.channel.or(member).unwrap_or(default);
        let key = note
            .pitch
            .checked_to_midi()
            .ok_or_else(|| fail(PlaybackGap::ClipExpression))?;
        let start = span.start;
        let end = release(&span, note)?;
        let mut compatible = |active: &Channel| {
            if let Some(&(off, previous)) = active.keys.get(&key)
                && off > start
            {
                if !can_identify {
                    return Err(fail(PlaybackGap::OverlappingKey));
                }
                // Only the connected overlap needs tokens. Other attacks
                // on that key keep the normal release-tail retrigger policy.
                if identified.is_empty() {
                    identified.resize(phrase.events.len(), false);
                }
                identified[previous] = true;
                identified[ordinal] = true;
            }
            if active.sounding.is_some_and(|off| off > start)
                && (active.bent
                    || note.pitch_bend.is_some()
                    || (has_lane && active.automatic != automatic))
            {
                return Err(fail(PlaybackGap::WheelOwnership));
            }
            Ok(())
        };
        if let Some(zones) = zones {
            for (&other, active) in &channels {
                if may_share_member(zones, channel, other) {
                    compatible(active)?;
                }
            }
        }
        let active = channels.entry(channel).or_default();
        compatible(active)?;
        active
            .keys
            .entry(key)
            .and_modify(|latest| {
                if end > latest.0 {
                    *latest = (end, ordinal);
                }
            })
            .or_insert((end, ordinal));
        if let Some(off) = active.sounding
            && off > start
        {
            active.sounding = Some(off.max(end));
        } else {
            active.sounding = Some(end);
            active.bent = note.pitch_bend.is_some();
            active.automatic = automatic;
        }
        let Some(cents) = note.pitch_bend else {
            continue;
        };
        let offset = BendInterval::from_cents(cents);
        // A note on a zone master can be reassigned to an idle member
        // by the receiver. Its direct wheel stays on the master.
        if note.channel.is_some()
            && mpe.is_some_and(|zones| {
                (zones.lower.is_some() && channel == midi::CHANNEL_MIN)
                    || (zones.upper.is_some() && channel == midi::CHANNEL_MAX)
            })
        {
            return Err(fail(PlaybackGap::WheelOwnership));
        }
        if automatic && has_lane {
            // Only disjoint note offsets can reach this point on one wheel.
            // Check the chased interval, every interior anchor, and the right
            // limit of each overlapping segment (curves stay within [0, 1]).
            validate(offset)?;
            for lane in &wheel_lanes {
                if let Some((lo, hi)) = lane.overlaps(start, end) {
                    for value in lane.samples_in(clock, lo, hi) {
                        validate(BendInterval::from_semitones(value + offset.semitones()))?;
                    }
                }
            }
        } else {
            validate(offset)?;
            if member.is_none()
                && channel == default
                && wheel_lanes.iter().any(|lane| {
                    lane.start == Some(start)
                        || lane
                            .quarters
                            .iter()
                            .any(|&at| lane.start.is_none() && at == start)
                        || lane.overlaps(start, end).is_some_and(|(lo, hi)| {
                            lane.samples_in(clock, lo, hi).into_iter().any(|v| v != 0.0)
                        })
                })
            {
                return Err(fail(PlaybackGap::WheelOwnership));
            }
        }
    }
    let identified = IdentifiedNotes::from(identified);
    if let Some(f) = proof {
        f.checked_without_lane.get_or_init(|| identified.clone());
    }
    Ok(identified)
}
