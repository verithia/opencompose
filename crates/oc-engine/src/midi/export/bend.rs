//! RPN 0 and pitch wheel state are shared by every track on an SMF channel.

use super::*;
use oc_dsl::automation::{TimeCurve, TimePoint, stationary_phases};
use oc_dsl::controller::BendInterval;

pub(super) struct ChannelBends {
    owner: usize,
    range: f64,
    points: Vec<(u64, usize, BendInterval)>,
}

const MAX_SMF_BEND_EVENTS: usize = 262_144;
const MAX_SMF_BEND_CANDIDATES: usize = 4_194_304;

struct SmfPitchBudget {
    candidates_used: usize,
    events_used: usize,
}

impl SmfPitchBudget {
    fn new() -> Self {
        Self {
            candidates_used: 0,
            events_used: 0,
        }
    }

    #[inline]
    fn charge_candidate(&mut self, track_name: &str) -> Result<(), MidiError> {
        if self.candidates_used >= MAX_SMF_BEND_CANDIDATES {
            return Err(MidiError::InvalidExport {
                message: format!("{track_name} pitch bend lane exceeds SMF candidate budget"),
            });
        }
        self.candidates_used += 1;
        Ok(())
    }

    #[inline]
    fn charge_event(&mut self, track_name: &str) -> Result<(), MidiError> {
        if self.events_used >= MAX_SMF_BEND_EVENTS {
            return Err(MidiError::InvalidExport {
                message: format!("{track_name} pitch bend lane exceeds SMF event budget"),
            });
        }
        self.events_used += 1;
        Ok(())
    }
}

#[inline]
fn snap_to_grid(raw_mid: u64, a: u64, b: u64, grid: u64) -> u64 {
    if grid <= 1 {
        return raw_mid;
    }
    let snapped = raw_mid.saturating_add(grid / 2) / grid * grid;
    if snapped > a && snapped < b {
        snapped
    } else {
        raw_mid
    }
}

fn sampled_lane_ticks(
    clock: &ProjectClock,
    lane: &AutomationLane,
    ppq: u16,
    track_name: &str,
    range: f64,
    budget: &mut SmfPitchBudget,
) -> Result<Vec<(u64, BendInterval)>, MidiError> {
    if lane.muted {
        return Ok(Vec::new());
    }
    if lane.points.len() > MAX_SMF_BEND_EVENTS {
        return Err(MidiError::InvalidExport {
            message: format!("{track_name} pitch bend lane exceeds SMF point budget"),
        });
    }
    let Some(time_range) = lane
        .continuous_pitch
        .then_some(lane.time_range.as_ref())
        .flatten()
    else {
        let mut out = Vec::new();
        for (tick, point) in lane_ticks(clock, lane, ppq)? {
            budget.charge_candidate(track_name)?;
            let interval = BendInterval::from_point(&point.value)
                .and_then(|interval| interval.validate(range).map(|()| interval))
                .map_err(|reason| MidiError::InvalidExport {
                    message: format!("{track_name} pitch bend at ±{range}st: {reason}"),
                })?;
            budget.charge_event(track_name)?;
            out.push((tick, interval));
        }
        return Ok(out);
    };
    let quarter_of = |position: &BarBeat| -> Result<f64, MidiError> {
        let quarter = oc_dsl::automation::lane_quarter(clock, lane, position)
            .map_err(|message| MidiError::InvalidExport { message })?;
        if !quarter.is_finite() || quarter < 0.0 {
            return Err(MidiError::InvalidExport {
                message: format!("invalid pitch bend tick position in '{}'", lane.param),
            });
        }
        Ok(quarter)
    };
    let quarter_to_tick =
        |quarter: f64| -> u64 { (quarter * f64::from(ppq)).round().max(0.0) as u64 };
    let tick_to_seconds = |tick: u64| -> Result<f64, MidiError> {
        clock
            .seconds_at_quarter(tick as f64 / f64::from(ppq))
            .map_err(|message| MidiError::InvalidExport { message })
    };

    let start_q = quarter_of(&time_range.start)?;
    let end_q = quarter_of(&time_range.end)?;
    if end_q <= start_q {
        return Err(MidiError::InvalidExport {
            message: format!("automation lane '{}' must end after its start", lane.param),
        });
    }
    let start = quarter_to_tick(start_q);
    let end = quarter_to_tick(end_q);
    if end <= start {
        // A valid tiny clip shorter than half a MIDI tick at low PPQ has an
        // empty half-open tick window; emit nothing past the exclusive end.
        return Ok(Vec::new());
    }

    let mut anchored = Vec::with_capacity(lane.points.len());
    for point in &lane.points {
        let interval = BendInterval::from_point(&point.value)
            .and_then(|interval| interval.validate(range).map(|()| interval))
            .map_err(|reason| MidiError::InvalidExport {
                message: format!("{track_name} pitch bend at ±{range}st: {reason}"),
            })?;
        let quarter = quarter_of(&point.position)?;
        let seconds = clock
            .seconds_at_quarter(quarter)
            .map_err(|message| MidiError::InvalidExport { message })?;
        anchored.push((
            quarter_to_tick(quarter),
            TimePoint {
                seconds,
                value: interval.semitones() * 100.0,
                curve: point.curve,
                tension: point.tension.unwrap_or(1.0),
                curvature: point.curvature.unwrap_or(0.0),
            },
        ));
    }
    anchored.sort_by(|a, b| a.1.seconds.total_cmp(&b.1.seconds));
    let (point_ticks, time_points): (Vec<u64>, Vec<TimePoint>) = anchored.into_iter().unzip();
    let curve = TimeCurve::new(time_points);
    let points = curve.points();
    if points.is_empty() {
        return Ok(Vec::new());
    }

    let mut tempo_ticks = Vec::new();
    for quarter in clock.tempo_change_quarters() {
        let tick = quarter_to_tick(quarter);
        if tick > start && tick < end {
            tempo_ticks.push(tick);
        }
    }
    tempo_ticks.sort_unstable();
    tempo_ticks.dedup();

    let rpn_range = RpnSensitivity::new(range).semitones();
    let step_ticks = (u64::from(ppq) / 16).max(1);
    let mut out: Vec<(u64, BendInterval)> = Vec::new();
    let mut last_wire: Option<(u64, i16)> = None;
    let to_wire = |cents: f64| -> Result<(BendInterval, i16), MidiError> {
        let interval = BendInterval::from_cents(cents);
        let wire = interval
            .to_wire(rpn_range)
            .map_err(|reason| MidiError::InvalidExport {
                message: format!("{track_name} pitch bend at ±{range}st: {reason}"),
            })?;
        Ok((interval, wire))
    };
    let mut append = |tick: u64,
                      cents: f64,
                      force: bool,
                      budget: &mut SmfPitchBudget|
     -> Result<i16, MidiError> {
        let (interval, wire) = to_wire(cents)?;
        if tick < start || tick >= end {
            return Ok(wire);
        }
        if let Some((prev_tick, prev_wire)) = last_wire {
            if prev_tick == tick {
                if let Some(entry) = out.last_mut() {
                    entry.1 = interval;
                }
                last_wire = Some((tick, wire));
                return Ok(wire);
            }
            if !force && prev_wire == wire {
                return Ok(wire);
            }
        }
        budget.charge_event(track_name)?;
        out.push((tick, interval));
        last_wire = Some((tick, wire));
        Ok(wire)
    };

    budget.charge_candidate(track_name)?;
    let start_sec = tick_to_seconds(start)?;
    let start_cents = curve.value_at_seconds(start_sec, false).unwrap_or(0.0);
    append(start, start_cents, true, budget)?;

    let mut stack: Vec<(u64, i16, u64, i16)> = Vec::with_capacity(64);
    let mut splits: Vec<u64> = Vec::with_capacity(8);
    for seg in 0..points.len().saturating_sub(1) {
        let from = &points[seg];
        let to = &points[seg + 1];
        let from_tick = point_ticks[seg];
        let to_tick = point_ticks[seg + 1];
        if to.seconds <= from.seconds
            || to_tick <= from_tick
            || to_tick <= start
            || from_tick >= end
        {
            continue;
        }
        let seg_start = from_tick.max(start);
        let seg_end = to_tick.min(end);
        if seg_start >= seg_end {
            continue;
        }
        let seg_last = seg_end - 1;
        if from_tick >= start {
            budget.charge_candidate(track_name)?;
            append(from_tick, from.value, false, budget)?;
        }
        if from.curve == Curve::Stairs || from.value == to.value {
            continue;
        }

        splits.clear();
        splits.push(seg_start);
        for phase in stationary_phases(from.curve, from.tension)
            .into_iter()
            .flatten()
        {
            let sec = from.seconds + phase * (to.seconds - from.seconds);
            if let Ok(q) = clock.quarter_at_seconds(sec) {
                let tick = quarter_to_tick(q);
                if tick > seg_start && tick < seg_last {
                    splits.push(tick);
                }
            }
        }
        let tb_start = tempo_ticks.partition_point(|&t| t <= seg_start);
        for &tb in &tempo_ticks[tb_start..] {
            if tb >= seg_last {
                break;
            }
            splits.push(tb);
        }
        splits.push(seg_last);
        splits.sort_unstable();
        splits.dedup();

        for sub in splits.windows(2) {
            let (sub_a, sub_b) = (sub[0], sub[1]);
            budget.charge_candidate(track_name)?;
            let ca = TimeCurve::eval_segment(from, to, tick_to_seconds(sub_a)?);
            let wa = to_wire(ca)?.1;
            budget.charge_candidate(track_name)?;
            let cb = TimeCurve::eval_segment(from, to, tick_to_seconds(sub_b)?);
            let wb = to_wire(cb)?.1;
            append(sub_a, ca, false, budget)?;
            if wa == wb {
                continue;
            }
            stack.clear();
            stack.push((sub_a, wa, sub_b, wb));
            while let Some((a, wa, b, wb)) = stack.pop() {
                if wa == wb {
                    continue;
                }
                let span = b - a;
                if span <= 1 || span <= step_ticks {
                    let ca = TimeCurve::eval_segment(from, to, tick_to_seconds(a)?);
                    let cb = TimeCurve::eval_segment(from, to, tick_to_seconds(b)?);
                    append(a, ca, false, budget)?;
                    append(b, cb, false, budget)?;
                    continue;
                }
                let raw_mid = a + span / 2;
                let mid = snap_to_grid(raw_mid, a, b, step_ticks);
                budget.charge_candidate(track_name)?;
                let cm = TimeCurve::eval_segment(from, to, tick_to_seconds(mid)?);
                let wm = to_wire(cm)?.1;
                if wm != wb {
                    stack.push((mid, wm, b, wb));
                }
                if wa != wm {
                    stack.push((a, wa, mid, wm));
                } else {
                    append(mid, cm, false, budget)?;
                }
            }
        }
    }

    if let (Some(&last_tick), Some(last_point)) = (point_ticks.last(), points.last())
        && last_tick >= start
        && last_tick < end
    {
        budget.charge_candidate(track_name)?;
        append(last_tick, last_point.value, false, budget)?;
    }
    budget.charge_candidate(track_name)?;
    let end_sec = tick_to_seconds(end - 1)?;
    let end_cents = curve.value_at_seconds(end_sec, false).unwrap_or(0.0);
    append(end - 1, end_cents, false, budget)?;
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
    let mut budget = SmfPitchBudget::new();
    for (&index, &channel) in channels {
        let track = &project.tracks[index];
        let range = oc_dsl::preset::bend_range_semitones(&project.presets, track.preset.as_deref());
        for lane in track
            .automation()
            .filter(|lane| gm::is_pitch_bend_lane(&lane.param))
        {
            for (tick, interval) in
                sampled_lane_ticks(clock, lane, ppq, &track.name, range, &mut budget)?
            {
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
