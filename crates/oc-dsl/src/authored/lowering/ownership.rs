//! The score receiver releases by channel and MIDI key. A wheel also belongs
//! to a channel, even when a note in the authored document owns the interval.
use super::*;
use crate::{automation::is_pitch_bend_lane, controller::BendInterval, midi};

#[derive(Default)]
struct Channel {
    keys: BTreeMap<u8, Rational>,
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

pub(super) fn check(
    track: &score::Track,
    preset: &score::PresetDef,
    instance: &Instance,
    mpe: Option<score::MpeConfig>,
    fragment: Option<&cache::Fragment>,
) -> Result<()> {
    let fail = |form| gap(instance.label(), form);
    let lane = track
        .automation()
        .find(|lane| is_pitch_bend_lane(&lane.param));
    let phrase = &track.phrases[0];
    // Only ordinary playback can supply a fragment. Mixer pruning clears
    // all notes. A pruned check cannot prove a later audible performance.
    let proof = fragment.filter(|f| {
        mpe.is_none() && lane.is_none() && phrase.events.len() == f.track.phrases[0].events.len()
    });
    if proof.is_some_and(|f| f.checked_without_lane.get().is_some()) {
        return Ok(());
    }
    crate::probe::record(crate::probe::Stage::Ownership);
    let has_pitch = lane.is_some() || phrase.events.iter().any(|n| n.pitch_bend.is_some());
    if has_pitch
        && preset
            .params
            .iter()
            .any(|(key, _)| key.starts_with("mpe.") || key.starts_with("mpe_"))
    {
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
    let mut wheel = Vec::new();
    if let Some(lane) = lane {
        for point in &lane.points {
            let at = point
                .position
                .exact()
                .ok_or(LowerError::InvalidProject)?
                .musical;
            let interval = BendInterval::from_point(&point.value)
                .map_err(|_| fail(PlaybackGap::ParameterValue))?;
            validate(interval)?;
            wheel.push((at, interval.semitones()));
        }
    }
    let zones = mpe.filter(|z| {
        z.enabled() && preset.plugin.as_deref() == Some(oc_device_schema::synth::SYNTH_PLUGIN_ID)
    });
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
        let compatible = |active: &Channel| {
            if active.keys.get(&key).is_some_and(|&off| off > start) {
                return Err(fail(PlaybackGap::OverlappingKey));
            }
            if active.sounding.is_some_and(|off| off > start)
                && (active.bent
                    || note.pitch_bend.is_some()
                    || (lane.is_some() && active.automatic != automatic))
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
        active.keys.insert(key, end);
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
        let first = wheel.partition_point(|&(at, _)| at <= start);
        let held = wheel[..first].last().map_or(0., |p| p.1);
        if automatic && lane.is_some() {
            // Only disjoint note offsets can reach this point on one wheel.
            // Check the chased interval and every change during the note.
            for value in std::iter::once(held)
                .chain(wheel[first..].iter().take_while(|p| p.0 < end).map(|p| p.1))
            {
                validate(BendInterval::from_semitones(value + offset.semitones()))?;
            }
        } else {
            validate(offset)?;
            if member.is_none()
                && channel == default
                && (held != 0.
                    || wheel.get(first).is_some_and(|p| p.0 < end)
                    || wheel[..first].last().is_some_and(|p| p.0 == start))
            {
                return Err(fail(PlaybackGap::WheelOwnership));
            }
        }
    }
    if let Some(f) = proof {
        f.checked_without_lane.get_or_init(|| ());
    }
    Ok(())
}
