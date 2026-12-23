//! RPN 0 and pitch wheel state are shared by every track on an SMF channel.

use super::*;
use oc_dsl::controller::BendInterval;

pub(super) struct ChannelBends {
    owner: usize,
    range: f64,
    points: Vec<(u64, usize, BendInterval)>,
}

const MAX_SMF_BEND_EVENTS: usize = 262_144;

struct TickPoint {
    tick: u64,
    cents: f64,
    curve: Curve,
    tension: f64,
    curvature: f64,
}

fn tick_value_at(points: &[TickPoint], tick: u64) -> f64 {
    let index = points.partition_point(|p| p.tick <= tick);
    if index == 0 {
        return points[0].cents;
    }
    let from = &points[index - 1];
    let Some(to) = points.get(index) else {
        return from.cents;
    };
    if from.curve == Curve::Stairs || to.tick <= from.tick {
        return from.cents;
    }
    let position = (tick - from.tick) as f64 / (to.tick - from.tick) as f64;
    from.cents
        + (to.cents - from.cents)
            * oc_dsl::automation::segment_shape(from.curve, from.tension, from.curvature, position)
}

fn sampled_lane_ticks(
    clock: &ProjectClock,
    lane: &AutomationLane,
    ppq: u16,
    track_name: &str,
    range: f64,
) -> Result<Vec<(u64, BendInterval)>, MidiError> {
    if lane.muted {
        return Ok(Vec::new());
    }
    let Some(time_range) = lane
        .continuous_pitch
        .then_some(lane.time_range.as_ref())
        .flatten()
    else {
        let mut out = Vec::new();
        for (tick, point) in lane_ticks(clock, lane, ppq)? {
            let interval = BendInterval::from_point(&point.value)
                .and_then(|interval| interval.validate(range).map(|()| interval))
                .map_err(|reason| MidiError::InvalidExport {
                    message: format!("{track_name} pitch bend at ±{range}st: {reason}"),
                })?;
            out.push((tick, interval));
        }
        return Ok(out);
    };
    let to_tick = |position: &BarBeat| -> Result<u64, MidiError> {
        let quarter = oc_dsl::automation::lane_quarter(clock, lane, position)
            .map_err(|message| MidiError::InvalidExport { message })?;
        if !quarter.is_finite() || quarter < 0.0 {
            return Err(MidiError::InvalidExport {
                message: format!("invalid pitch bend tick position in '{}'", lane.param),
            });
        }
        Ok((quarter * f64::from(ppq)).round().max(0.0) as u64)
    };
    let start = to_tick(&time_range.start)?;
    let end = to_tick(&time_range.end)?;
    if end <= start {
        return Err(MidiError::InvalidExport {
            message: format!("automation lane '{}' must end after its start", lane.param),
        });
    }
    let mut points = Vec::with_capacity(lane.points.len());
    for point in &lane.points {
        let interval = BendInterval::from_point(&point.value)
            .and_then(|interval| interval.validate(range).map(|()| interval))
            .map_err(|reason| MidiError::InvalidExport {
                message: format!("{track_name} pitch bend at ±{range}st: {reason}"),
            })?;
        points.push(TickPoint {
            tick: to_tick(&point.position)?,
            cents: interval.semitones() * 100.0,
            curve: point.curve,
            tension: point.tension.unwrap_or(1.0),
            curvature: point.curvature.unwrap_or(0.0),
        });
    }
    points.sort_by_key(|p| p.tick);
    let Some(last) = points.last() else {
        return Ok(Vec::new());
    };
    let step_ticks = (u64::from(ppq) / 16).max(1);
    let mut out: Vec<(u64, BendInterval)> = Vec::new();
    let mut append = |tick: u64, cents: f64, dedup_same: bool| -> Result<(), MidiError> {
        if tick < start || tick >= end {
            return Ok(());
        }
        let interval = BendInterval::from_cents(cents);
        if let Some(prev) = out.last_mut() {
            if prev.0 == tick {
                prev.1 = interval;
                return Ok(());
            }
            if dedup_same && prev.1 == interval {
                return Ok(());
            }
        }
        if out.len() >= MAX_SMF_BEND_EVENTS {
            return Err(MidiError::InvalidExport {
                message: format!("{track_name} pitch bend lane exceeds SMF event budget"),
            });
        }
        out.push((tick, interval));
        Ok(())
    };
    append(start, tick_value_at(&points, start), false)?;
    for pair in points.windows(2) {
        let (from, to) = (&pair[0], &pair[1]);
        if to.tick <= from.tick || to.tick <= start || from.tick >= end {
            continue;
        }
        if from.curve == Curve::Stairs || from.cents == to.cents {
            append(from.tick, from.cents, false)?;
            continue;
        }
        let active_start = from.tick.max(start);
        let active_end = to.tick.min(end);
        let span = active_end - active_start;
        let steps = span.div_ceil(step_ticks).max(1);
        if steps > MAX_SMF_BEND_EVENTS as u64 {
            return Err(MidiError::InvalidExport {
                message: format!("{track_name} pitch bend lane exceeds SMF event budget"),
            });
        }
        for step in 0..steps {
            let offset = (u128::from(span) * u128::from(step) / u128::from(steps)) as u64;
            let tick = active_start + offset;
            if tick < start || tick >= end {
                continue;
            }
            append(tick, tick_value_at(&points, tick), step > 0)?;
        }
    }
    append(last.tick, last.cents, false)?;
    let end_value = tick_value_at(&points, end - 1);
    append(end - 1, end_value, true)?;
    Ok(out)
}

/// Put a channel's setup and wheel writes in one SMF track so the setup
/// precedes even a tick-zero wheel in a parallel file.
pub(super) fn plan(
    project: &Project,
    channels: &BTreeMap<usize, u8>,
    clock: &ProjectClock,
    ppq: u16,
    wheel_users: &mut BTreeMap<u8, BTreeSet<usize>>,
) -> Result<BTreeMap<usize, ChannelBends>, MidiError> {
    let mut streams = BTreeMap::new();
    for (&index, &channel) in channels {
        let track = &project.tracks[index];
        let range = oc_dsl::preset::bend_range_semitones(&project.presets, track.preset.as_deref());
        for lane in track
            .automation()
            .filter(|lane| gm::is_pitch_bend_lane(&lane.param))
        {
            for (tick, interval) in sampled_lane_ticks(clock, lane, ppq, &track.name, range)? {
                let stream = streams.entry(channel).or_insert_with(|| ChannelBends {
                    owner: index,
                    range,
                    points: Vec::new(),
                });
                wheel_users.entry(channel).or_default().insert(index);
                stream.range = stream.range.max(range);
                stream.points.push((tick, index, interval));
            }
        }
    }
    let mut by_track = BTreeMap::new();
    for (channel, mut stream) in streams {
        if wheel_users[&channel].len() > 1 {
            stream.points.sort_by_key(|&(tick, _, _)| tick);
            for group in stream.points.chunk_by(|a, b| a.0 == b.0) {
                let (tick, first, value) = group[0];
                if group.iter().any(|point| point.1 != first)
                    && group.iter().any(|point| point.2 != value)
                {
                    return Err(MidiError::InvalidExport {
                        message: format!(
                            "Conflicting pitch bends on channel {channel} at tick {tick}. Choose separate channels."
                        ),
                    });
                }
            }
        }
        by_track.insert(stream.owner, stream);
    }
    Ok(by_track)
}

impl ChannelBends {
    pub(super) fn write(
        self,
        events: &mut Vec<PayloadEvent>,
        sequence: &mut usize,
        channel: u8,
    ) -> Result<usize, MidiError> {
        let range = RpnSensitivity::new(self.range);
        if range.semitones() != oc_dsl::midi::DEFAULT_BEND_RANGE_SEMITONES {
            push_rpn_range(events, sequence, channel, range);
        }
        let count = self.points.len();
        for (tick, _, interval) in self.points {
            let wheel =
                interval
                    .to_wire(range.semitones())
                    .map_err(|reason| MidiError::InvalidExport {
                        message: format!("Channel {channel} pitch bend: {reason}"),
                    })?;
            events.push(PayloadEvent::new(
                tick,
                RANK_CONTROL,
                sequence,
                channel,
                EventKind::Bend(wheel),
            ));
        }
        Ok(count)
    }
}

/// RPN 0 has cent resolution. Round the range outwards so every admitted
/// interval still fits, then encode the wheel against the announced range.
#[derive(Clone, Copy)]
struct RpnSensitivity(u16);

impl RpnSensitivity {
    fn new(range: f64) -> Self {
        let cents = range * 100.0;
        let rounded = cents.round();
        // Summing coarse and fine components can land one ULP above a whole cent.
        let representable = if rounded / 100.0 >= range.next_down() {
            rounded
        } else {
            cents.ceil()
        };
        Self((representable as u16).max(1))
    }

    fn semitones(self) -> f64 {
        f64::from(self.0) / 100.0
    }
}

fn push_rpn_range(
    events: &mut Vec<PayloadEvent>,
    sequence: &mut usize,
    channel: u8,
    range: RpnSensitivity,
) {
    let coarse = (range.0 / 100) as u8;
    let fine = (range.0 % 100) as u8;
    for (controller, value) in [
        (101, 0),
        (100, 0),
        (6, coarse),
        (38, fine),
        (101, 127),
        (100, 127),
    ] {
        events.push(PayloadEvent::new(
            0,
            RANK_CONTROL,
            sequence,
            channel,
            EventKind::Cc { controller, value },
        ));
    }
}
