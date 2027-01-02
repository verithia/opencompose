//! Bounded continuous pitch-bend lanes for direct MIDI and MPE playback.

use super::{
    AutomationLane, Curve, InterpretSettings, MidiEvent, MidiMessage, automation_quarter,
    lane_points,
};
use oc_dsl::automation::stationary_phases;
use oc_dsl::controller::BendInterval;
use oc_dsl::timing::ProjectClock;

const STEP_SAMPLES: u64 = 64;
const MIN_FAST_STEP_SAMPLES: u64 = 16;
const MAX_LANE_POINTS: usize = 262_144;
pub(in crate::interpret) const MAX_REQUEST_EVENTS: usize = 262_144;
pub(in crate::interpret) const MAX_REQUEST_CANDIDATES: usize = 4_194_304;

/// Shared request-wide budget bounding candidate evaluations and emitted
/// pitch-bend wire events separately across all lanes and MPE members.
#[derive(Debug, Clone)]
pub(in crate::interpret) struct PitchBudget {
    pub candidates_used: usize,
    pub events_used: usize,
    pub max_candidates: usize,
    pub max_events: usize,
}

impl Default for PitchBudget {
    fn default() -> Self {
        Self {
            candidates_used: 0,
            events_used: 0,
            max_candidates: MAX_REQUEST_CANDIDATES,
            max_events: MAX_REQUEST_EVENTS,
        }
    }
}

impl PitchBudget {
    #[inline]
    pub(in crate::interpret) fn charge_candidate(&mut self) -> Result<(), String> {
        if self.candidates_used >= self.max_candidates {
            return Err("pitch bend lane exceeds its candidate budget".into());
        }
        self.candidates_used += 1;
        Ok(())
    }

    #[inline]
    pub(in crate::interpret) fn charge_event(&mut self) -> Result<(), String> {
        if self.events_used >= self.max_events {
            return Err("pitch bend lane exceeds its event budget".into());
        }
        self.events_used += 1;
        Ok(())
    }
}

#[derive(Debug, Clone, Copy)]
struct SamplePoint {
    sample: u64,
    cents: f64,
    curve: Curve,
    tension: f64,
    curvature: f64,
}

#[inline]
fn eval_segment(from: &SamplePoint, to: &SamplePoint, sample: u64) -> f64 {
    if from.curve == Curve::Stairs || to.sample <= from.sample {
        return from.cents;
    }
    let span = to.sample - from.sample;
    let position = (sample.saturating_sub(from.sample) as f64 / span as f64).clamp(0.0, 1.0);
    from.cents
        + (to.cents - from.cents)
            * oc_dsl::automation::segment_shape(from.curve, from.tension, from.curvature, position)
}

#[inline]
pub(crate) fn snap_to_grid(raw_mid: u64, a: u64, b: u64, grid: u64) -> u64 {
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

/// Prepared continuous pitch-bend lane storing only its authored anchors and
/// tempo boundaries so arbitrary-length ramps require O(anchors) memory.
#[derive(Debug, Clone)]
pub(in crate::interpret) struct ContinuousPitchLane {
    pub start_sample: u64,
    pub end_sample: u64,
    points: Vec<SamplePoint>,
    tempo_boundaries: Vec<u64>,
}

impl ContinuousPitchLane {
    pub(in crate::interpret) fn cents_at_sample(&self, sample: u64) -> f64 {
        let Some(first) = self.points.first() else {
            return 0.0;
        };
        let index = self.points.partition_point(|point| point.sample <= sample);
        if index == 0 {
            return first.cents;
        }
        let from = &self.points[index - 1];
        let Some(to) = self.points.get(index) else {
            return from.cents;
        };
        eval_segment(from, to, sample)
    }

    /// Earliest sample in `[start, end)` where this lane produces a nonzero bend,
    /// computed analytically from authored anchors without expanding the curve.
    pub(in crate::interpret) fn first_nonzero_in(&self, start: u64, end: u64) -> Option<u64> {
        let lo = start.max(self.start_sample);
        let hi = end.min(self.end_sample);
        if lo >= hi || self.points.is_empty() {
            return None;
        }
        if self.cents_at_sample(lo) != 0.0 {
            return Some(lo);
        }
        let first_seg = self
            .points
            .partition_point(|p| p.sample <= lo)
            .saturating_sub(1);
        for pair in self.points[first_seg..].windows(2) {
            let (from, to) = (&pair[0], &pair[1]);
            if from.sample >= hi {
                break;
            }
            if to.sample <= lo {
                continue;
            }
            if from.sample >= lo && from.cents != 0.0 {
                return Some(from.sample);
            }
            if from.curve != Curve::Stairs && to.sample > from.sample && from.cents != to.cents {
                let seg_lo = from.sample.max(lo);
                if seg_lo < hi {
                    return Some(seg_lo);
                }
            }
        }
        if let Some(last) = self.points.last()
            && last.sample >= lo
            && last.sample < hi
            && last.cents != 0.0
        {
            return Some(last.sample);
        }
        None
    }

    /// Adaptively emit `(sample, wire)` updates across `[win_start, win_end)`,
    /// composing `offset_cents` before quantizing to the receiver's `range`.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::interpret) fn sample_window_into(
        &self,
        win_start: u64,
        win_end: u64,
        offset_cents: f64,
        range: f64,
        error_owner: &str,
        budget: &mut PitchBudget,
        emit: &mut impl FnMut(u64, i16, bool, &mut PitchBudget) -> Result<(), String>,
    ) -> Result<(), String> {
        let lo = win_start.max(self.start_sample);
        let hi = win_end.min(self.end_sample);
        if lo >= hi || self.points.is_empty() {
            return Ok(());
        }
        let to_wire = |cents: f64| -> Result<i16, String> {
            BendInterval::from_cents(cents + offset_cents)
                .to_wire(range)
                .map_err(|reason| format!("{error_owner} at ±{range}st: {reason}"))
        };
        let win_last = hi - 1;
        budget.charge_candidate()?;
        let start_wire = to_wire(self.cents_at_sample(lo))?;
        emit(lo, start_wire, true, budget)?;

        let first_seg = self
            .points
            .partition_point(|p| p.sample <= lo)
            .saturating_sub(1);
        let mut stack: Vec<(u64, i16, u64, i16)> = Vec::with_capacity(64);
        let mut splits: Vec<u64> = Vec::with_capacity(8);

        for pair in self.points[first_seg..].windows(2) {
            let (from, to) = (&pair[0], &pair[1]);
            if from.sample >= hi {
                break;
            }
            if to.sample <= from.sample || to.sample <= lo {
                continue;
            }
            let seg_start = from.sample.max(lo);
            let seg_end = to.sample.min(hi);
            if seg_start >= seg_end {
                continue;
            }
            let seg_last = seg_end - 1;
            if from.sample >= lo {
                budget.charge_candidate()?;
                emit(from.sample, to_wire(from.cents)?, false, budget)?;
            }
            if from.curve == Curve::Stairs || from.cents == to.cents {
                continue;
            }

            splits.clear();
            splits.push(seg_start);
            let full_span = (to.sample - from.sample) as f64;
            for phase in stationary_phases(from.curve, from.tension)
                .into_iter()
                .flatten()
            {
                let pos = from
                    .sample
                    .saturating_add((phase * full_span).round() as u64);
                if pos > seg_start && pos < seg_last {
                    splits.push(pos);
                }
            }
            let tb_start = self.tempo_boundaries.partition_point(|&s| s <= seg_start);
            for &tb in &self.tempo_boundaries[tb_start..] {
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
                budget.charge_candidate()?;
                let wa = to_wire(eval_segment(from, to, sub_a))?;
                budget.charge_candidate()?;
                let wb = to_wire(eval_segment(from, to, sub_b))?;
                emit(sub_a, wa, false, budget)?;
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
                    let wire_gap = (i32::from(wb) - i32::from(wa)).abs();
                    if span <= 1
                        || (span <= STEP_SAMPLES && wire_gap <= 1)
                        || span <= MIN_FAST_STEP_SAMPLES
                    {
                        emit(a, wa, false, budget)?;
                        emit(b, wb, false, budget)?;
                        continue;
                    }
                    let raw_mid = a + span / 2;
                    let mid = if span > STEP_SAMPLES {
                        snap_to_grid(raw_mid, a, b, STEP_SAMPLES)
                    } else {
                        raw_mid
                    };
                    budget.charge_candidate()?;
                    let wm = to_wire(eval_segment(from, to, mid))?;
                    if wm != wb {
                        stack.push((mid, wm, b, wb));
                    }
                    if wa != wm {
                        stack.push((a, wa, mid, wm));
                    } else {
                        emit(mid, wm, false, budget)?;
                    }
                }
            }
        }

        if let Some(last) = self.points.last()
            && last.sample >= lo
            && last.sample < hi
        {
            budget.charge_candidate()?;
            emit(last.sample, to_wire(last.cents)?, false, budget)?;
        }
        budget.charge_candidate()?;
        emit(
            win_last,
            to_wire(self.cents_at_sample(win_last))?,
            false,
            budget,
        )?;
        Ok(())
    }
}

pub(in crate::interpret) enum PreparedPitchLane {
    Discrete(Vec<(u64, BendInterval)>),
    Continuous(ContinuousPitchLane),
}

/// Prepare one pitch-bend lane without expanding continuous segments into
/// intermediate sample arrays.
pub(in crate::interpret) fn prepare_lane(
    lane: &AutomationLane,
    clock: &ProjectClock,
    sample_rate: u32,
) -> Result<PreparedPitchLane, String> {
    if lane.muted {
        return Ok(PreparedPitchLane::Discrete(Vec::new()));
    }
    if lane.points.len() > MAX_LANE_POINTS {
        return Err("pitch bend lane exceeds its point budget".into());
    }
    let Some(time_range) = lane
        .continuous_pitch
        .then_some(lane.time_range.as_ref())
        .flatten()
    else {
        let anchors = lane_points(lane, clock, sample_rate)?;
        let mut out = Vec::with_capacity(anchors.len());
        for (sample, point) in anchors {
            let interval =
                BendInterval::from_point(&point.value).map_err(|error| error.to_string())?;
            out.push((sample, interval));
        }
        return Ok(PreparedPitchLane::Discrete(out));
    };
    let start_q = automation_quarter(clock, lane, &time_range.start)?;
    let end_q = automation_quarter(clock, lane, &time_range.end)?;
    if end_q <= start_q {
        return Err(format!(
            "automation lane '{}' must end after its start",
            lane.param
        ));
    }
    let start_sample = clock.sample_at_quarter(start_q, sample_rate)?;
    let end_sample = clock.sample_at_quarter(end_q, sample_rate)?;
    if end_sample <= start_sample {
        // A valid clip shorter than half a sample at low sample rate has an
        // empty half-open sample window; emit nothing rather than failing or
        // writing past the exclusive end.
        return Ok(PreparedPitchLane::Discrete(Vec::new()));
    }
    let mut points = Vec::with_capacity(lane.points.len());
    for point in &lane.points {
        let interval = BendInterval::from_point(&point.value).map_err(|error| error.to_string())?;
        let cents = interval.semitones() * 100.0;
        if !cents.is_finite() {
            return Err(format!("non-finite pitch bend value in '{}'", lane.param));
        }
        points.push(SamplePoint {
            sample: clock.sample_at_quarter(
                automation_quarter(clock, lane, &point.position)?,
                sample_rate,
            )?,
            cents,
            curve: point.curve,
            tension: point.tension.unwrap_or(1.0),
            curvature: point.curvature.unwrap_or(0.0),
        });
    }
    points.sort_by_key(|point| point.sample);
    let mut tempo_boundaries = Vec::new();
    for quarter in clock.tempo_change_quarters() {
        let sample = clock.sample_at_quarter(quarter, sample_rate)?;
        if sample > start_sample && sample < end_sample {
            tempo_boundaries.push(sample);
        }
    }
    tempo_boundaries.sort_unstable();
    tempo_boundaries.dedup();
    Ok(PreparedPitchLane::Continuous(ContinuousPitchLane {
        start_sample,
        end_sample,
        points,
        tempo_boundaries,
    }))
}

pub(super) struct PitchContext<'a> {
    pub track_name: &'a str,
    pub channel: u8,
    pub track_index: usize,
    pub clock: &'a ProjectClock,
    pub settings: &'a InterpretSettings,
}

pub(super) fn push(
    lane: &AutomationLane,
    context: PitchContext<'_>,
    budget: &mut PitchBudget,
    events: &mut Vec<MidiEvent>,
) -> Result<(), String> {
    let prepared = prepare_lane(lane, context.clock, context.settings.sample_rate)?;
    let mut staged = Vec::new();
    match prepared {
        PreparedPitchLane::Discrete(anchors) => {
            staged.reserve(anchors.len());
            for (time_samples, interval) in anchors {
                budget.charge_candidate()?;
                let value = interval
                    .to_wire(context.settings.pitch_bend_range)
                    .map_err(|reason| {
                        format!(
                            "{} pitch bend at ±{}st: {reason}",
                            context.track_name, context.settings.pitch_bend_range
                        )
                    })?;
                budget.charge_event()?;
                staged.push(MidiEvent {
                    time_samples,
                    event: MidiMessage::PitchBend {
                        channel: context.channel,
                        value,
                    },
                    track_index: context.track_index,
                });
            }
        }
        PreparedPitchLane::Continuous(continuous) => {
            let error_owner = format!("{} pitch bend", context.track_name);
            let mut last: Option<(u64, i16)> = None;
            let mut emit = |time_samples: u64,
                            value: i16,
                            force: bool,
                            budget: &mut PitchBudget|
             -> Result<(), String> {
                if let Some((prev_time, prev_value)) = last {
                    if time_samples == prev_time {
                        if let Some(entry) = staged.last_mut() {
                            entry.event = MidiMessage::PitchBend {
                                channel: context.channel,
                                value,
                            };
                        }
                        last = Some((time_samples, value));
                        return Ok(());
                    }
                    if !force && prev_value == value {
                        return Ok(());
                    }
                }
                budget.charge_event()?;
                staged.push(MidiEvent {
                    time_samples,
                    event: MidiMessage::PitchBend {
                        channel: context.channel,
                        value,
                    },
                    track_index: context.track_index,
                });
                last = Some((time_samples, value));
                Ok(())
            };
            continuous.sample_window_into(
                continuous.start_sample,
                continuous.end_sample,
                0.0,
                context.settings.pitch_bend_range,
                &error_owner,
                budget,
                &mut emit,
            )?;
        }
    }
    events
        .try_reserve(staged.len())
        .map_err(|_| "could not reserve pitch bend events".to_string())?;
    events.extend(staged);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn continuous_pitch_lane_ramps_smoothly_and_resets_at_clip_end() {
        let authored = oc_dsl::authored::parse(
            r#"@project "Continuous bend check"
  tempo: 180

@preset Tone | source: builtin, plugin: "builtin.open_synth", bend_range: 12
  params: {osc.a.waveform: 0, osc.a.level: 0.6}

@clip Line
  - Voice | preset: Tone, vol: -22dB
    @0 B5 12q v=108

@clip Bend | automation: clip(Line).Voice.pitch_bend
  @0 -18ct curve=linear
  @12 499ct

@track Lead
  clip: Line [0 - 12]

@track Control
  clip: Bend [0 - 12]
"#,
        )
        .unwrap();
        let project = authored.lower().unwrap();
        let events = crate::interpret::try_interpret(
            &project,
            &InterpretSettings {
                sample_rate: 8_000,
                ..Default::default()
            },
        )
        .unwrap();
        let bends: Vec<(u64, i16)> = events
            .iter()
            .filter_map(|e| match e.event {
                MidiMessage::PitchBend { value, .. } => Some((e.time_samples, value)),
                _ => None,
            })
            .collect();
        assert!(
            bends.len() > 50,
            "expected dense smooth ramp, got {}",
            bends.len()
        );
        assert_eq!(bends.first().unwrap().0, 0);
        // -18ct at ±12st -> -0.18 / 12 * 8192 ≈ -123
        assert!((bends.first().unwrap().1 - (-123)).abs() <= 2);
        // +499ct at ±12st -> +4.99 / 12 * 8192 ≈ +3406
        assert!((bends.last().unwrap().1 - 3406).abs() <= 10);
        assert!(
            bends
                .windows(2)
                .all(|w| w[1].0 > w[0].0 && w[1].1 >= w[0].1),
            "linear upward ramp must be strictly advancing in time and non-decreasing in pitch"
        );
    }

    #[test]
    fn non_hold_continuous_pitch_lane_resets_to_center_after_clip() {
        let authored = oc_dsl::authored::parse(
            r#"@project "Bend reset"
  tempo: 120
@preset Tone | source: builtin, plugin: "builtin.open_synth", bend_range: 12
@clip Line
  - Voice | preset: Tone
    @0 C4 8q

@clip Bend | automation: clip(Line).Voice.pitch_bend
  @0 0ct curve=linear
  @4 400ct

@track Lead
  clip: Line [0 - 8]
@track Control
  clip: Bend [0 - 4]
"#,
        )
        .unwrap();
        let project = authored.lower().unwrap();
        let events = crate::interpret::try_interpret(
            &project,
            &InterpretSettings {
                sample_rate: 8_000,
                ..Default::default()
            },
        )
        .unwrap();
        let bends: Vec<(u64, i16)> = events
            .iter()
            .filter_map(|e| match e.event {
                MidiMessage::PitchBend { value, .. } => Some((e.time_samples, value)),
                _ => None,
            })
            .collect();
        // 4 quarters at 120 BPM = 2.0s = 16_000 samples.
        assert_eq!(bends.last(), Some(&(16_000, 0)));
        assert!(
            bends
                .iter()
                .any(|&(t, v)| t > 15_000 && t < 16_000 && v > 2_500)
        );
    }

    #[test]
    fn continuous_pitch_ramp_sweeps_rendered_synth_audio_and_matches_mid_ramp_window() {
        let authored = oc_dsl::authored::parse(
            r#"@project "Continuous bend audio"
  tempo: 120
@preset Tone | source: builtin, plugin: "builtin.open_synth", bend_range: 12
  params: {osc.a.waveform: 0, osc.a.unison: 1, osc.a.detune: 0, osc.a.level: 0.8, osc.b.level: 0, osc.c.level: 0, filter.cutoff: 12000Hz, amp.attack: 0.002s, amp.sustain: 1, amp.release: 0.02s, output.loudness_trim_db: 0}
@clip Line
  - Voice | preset: Tone
    @0 A4 4q v=100

@clip Bend | automation: clip(Line).Voice.pitch_bend
  @0 0ct curve=linear
  @4 1200ct

@track Lead
  clip: Line [0 - 4]
@track Control
  clip: Bend [0 - 4]
"#,
        )
        .unwrap();
        let project = authored.lower().unwrap();
        let rate = 16_000u32;
        let full = crate::render_cache::RenderCache::new()
            .render_full(
                &project,
                std::path::Path::new("unused.sf2"),
                rate,
                &mut std::collections::HashMap::new(),
            )
            .unwrap();
        // Measure upward zero-crossing rate in early (0.1s..0.4s) vs late (1.5s..1.8s)
        // windows of the held A4 (440 Hz -> 880 Hz octave sweep over 2 seconds).
        let crossings = |start_frame: usize, end_frame: usize| -> usize {
            (start_frame + 1..end_frame)
                .filter(|&i| full[(i - 1) * 2] <= 0.0 && full[i * 2] > 0.0)
                .count()
        };
        let early_hz = crossings(1_600, 6_400) as f64 / 0.3;
        let late_hz = crossings(24_000, 28_800) as f64 / 0.3;
        assert!(
            early_hz > 430.0 && early_hz < 560.0,
            "expected early pitch near A4..C5, got {early_hz:.1} Hz"
        );
        assert!(
            late_hz > 720.0 && late_hz < 920.0,
            "expected late pitch near F#5..A5, got {late_hz:.1} Hz"
        );
        assert!(late_hz > early_hz * 1.45, "pitch must sweep upward cleanly");

        // Mid-ramp range render (0.8s..1.4s) must match full render sample-for-sample.
        let start = u64::from(rate) * 8 / 10;
        let end = u64::from(rate) * 14 / 10;
        let window = crate::render_cache::RenderCache::new()
            .render_range(
                &project,
                std::path::Path::new("unused.sf2"),
                rate,
                &mut std::collections::HashMap::new(),
                crate::render_cache::RangeRenderRequest {
                    start_sample: start,
                    end_sample: end,
                    tracks: None,
                    stems: false,
                },
            )
            .unwrap();
        assert_eq!(window.audio, full[start as usize * 2..end as usize * 2]);
    }

    #[test]
    fn continuous_pitch_ramp_combines_with_mpe_member_notes() {
        let authored = oc_dsl::authored::parse(
            r#"@project "MPE continuous bend"
  tempo: 120
@preset Tone | source: builtin, plugin: "builtin.open_synth", bend_range: 12
@clip Line
  - Voice | preset: Tone
    @0 C4 h bend=100ct
    @2 E4 h bend=-50ct

@clip Bend | automation: clip(Line).Voice.pitch_bend
  @0 0ct curve=linear
  @4 400ct

@track Lead
  clip: Line [0 - 4]
@track Control
  clip: Bend [0 - 4]
"#,
        )
        .unwrap();
        let mpe = oc_dsl::ast::MpeConfig {
            lower: Some(oc_dsl::ast::MpeMemberRange { first: 2, last: 5 }),
            upper: None,
            bend_range: Some(12.0),
        };
        let project = authored.lower_with_mpe(Some(mpe)).unwrap();
        let events = crate::interpret::try_interpret(
            &project,
            &InterpretSettings {
                sample_rate: 8_000,
                mpe: Some(mpe),
                pitch_bend_range: 12.0,
                ..Default::default()
            },
        )
        .unwrap();
        // Member channels 1 (wire ch 1 = public ch 2) and 2 (wire ch 2 = public ch 3)
        // receive combined ramp + static note bend values.
        let ch1: Vec<(u64, i16)> = events
            .iter()
            .filter_map(|e| match e.event {
                MidiMessage::PitchBend { channel: 1, value } => Some((e.time_samples, value)),
                _ => None,
            })
            .collect();
        let ch2: Vec<(u64, i16)> = events
            .iter()
            .filter_map(|e| match e.event {
                MidiMessage::PitchBend { channel: 2, value } => Some((e.time_samples, value)),
                _ => None,
            })
            .collect();
        assert!(ch1.len() > 20, "member 1 must receive smooth ramp updates");
        assert!(ch2.len() > 20, "member 2 must receive smooth ramp updates");
        // At t=0: lane=0ct + note1=100ct = +100ct -> ~683 wire.
        assert!((ch1[0].1 - 683).abs() <= 5);
        // At t=8_000 (2q): lane=200ct + note2=-50ct = +150ct -> ~1024 wire.
        let ch2_start = ch2.iter().find(|&&(t, _)| t == 8_000).unwrap().1;
        assert!((ch2_start - 1024).abs() <= 15);
    }

    #[test]
    fn smf_export_emits_smooth_wheel_ramp_for_continuous_pitch_lane() {
        let authored = oc_dsl::authored::parse(
            r#"@project "SMF bend ramp"
  tempo: 120
@preset Tone | source: builtin, plugin: "builtin.open_synth", bend_range: 12
@clip Line
  - Voice | preset: Tone
    @0 C4 w

@clip Bend | automation: clip(Line).Voice.pitch_bend
  @0 0ct curve=linear
  @4 400ct

@track Lead
  clip: Line [0 - 4]
@track Control
  clip: Bend [0 - 4]
"#,
        )
        .unwrap();
        let project = authored.lower().unwrap();
        let exported =
            crate::midi::export_smf(&project, &crate::midi::ExportOptions::default()).unwrap();
        let smf = midly::Smf::parse(&exported.bytes).unwrap();
        let bends: Vec<i16> = smf
            .tracks
            .iter()
            .flat_map(|t| t.iter())
            .filter_map(|e| match e.kind {
                midly::TrackEventKind::Midi {
                    message: midly::MidiMessage::PitchBend { bend },
                    ..
                } => Some(bend.as_int()),
                _ => None,
            })
            .collect();
        assert!(
            bends.len() > 20,
            "expected smooth SMF ramp, got {}",
            bends.len()
        );
        assert_eq!(*bends.first().unwrap(), 0);
        assert!(*bends.last().unwrap() > 2_500);
        assert!(bends.windows(2).all(|w| w[1] >= w[0]));
    }

    fn last_wire_at_or_before(events: &[(u64, i16)], at: u64) -> Option<i16> {
        events
            .iter()
            .rev()
            .find(|&&(time, _)| time <= at)
            .map(|&(_, value)| value)
    }

    fn wire_to_cents(wire: i16, range_semitones: f64) -> f64 {
        f64::from(wire) * range_semitones * 100.0 / 8192.0
    }

    fn smf_channel_bends(smf: &midly::Smf<'_>, channel: u8) -> Vec<(u64, i16)> {
        let mut out = Vec::new();
        for track in &smf.tracks {
            let mut tick = 0u64;
            for event in track {
                tick += u64::from(event.delta.as_int());
                if let midly::TrackEventKind::Midi {
                    channel: ch,
                    message: midly::MidiMessage::PitchBend { bend },
                } = event.kind
                    && ch.as_int() == channel
                {
                    out.push((tick, bend.as_int()));
                }
            }
        }
        out.sort_by_key(|&(t, _)| t);
        out
    }

    fn smf_tempos(smf: &midly::Smf<'_>) -> Vec<(u64, u32)> {
        let mut out = Vec::new();
        for track in &smf.tracks {
            let mut tick = 0u64;
            for event in track {
                tick += u64::from(event.delta.as_int());
                if let midly::TrackEventKind::Meta(midly::MetaMessage::Tempo(us_per_q)) = event.kind
                {
                    out.push((tick, us_per_q.as_int()));
                }
            }
        }
        out
    }

    fn smf_rpn_bend_range_semitones(smf: &midly::Smf<'_>, channel: u8) -> Option<f64> {
        for track in &smf.tracks {
            let mut rpn_msb = None;
            let mut rpn_lsb = None;
            let mut coarse = None;
            let mut fine = 0u8;
            for event in track {
                if let midly::TrackEventKind::Midi {
                    channel: ch,
                    message: midly::MidiMessage::Controller { controller, value },
                } = event.kind
                    && ch.as_int() == channel
                {
                    match controller.as_int() {
                        101 => rpn_msb = Some(value.as_int()),
                        100 => rpn_lsb = Some(value.as_int()),
                        6 if rpn_msb == Some(0) && rpn_lsb == Some(0) => {
                            coarse = Some(value.as_int())
                        }
                        38 if rpn_msb == Some(0) && rpn_lsb == Some(0) => fine = value.as_int(),
                        _ => {}
                    }
                }
            }
            if let Some(c) = coarse {
                return Some(f64::from(c) + f64::from(fine) / 100.0);
            }
        }
        None
    }

    fn dsl_pitch_at(project: &oc_dsl::ast::Project, quarter: f64, rate: u32) -> f64 {
        let clock = ProjectClock::new(&project.properties).unwrap();
        let lane = project
            .tracks
            .iter()
            .flat_map(|t| t.automation())
            .find(|l| oc_dsl::automation::is_pitch_bend_lane(&l.param) && l.continuous_pitch)
            .expect("continuous pitch lane");
        oc_dsl::automation::value_at(lane, &clock, rate, quarter, |v| {
            BendInterval::from_point(v)
                .map(|b| b.semitones() * 100.0)
                .map_err(|e| e.to_string())
        })
        .unwrap()
        .expect("value inside lane span")
    }

    #[test]
    fn b1_1_tempo_map_parity_forward_and_reverse() {
        let one_step_cents = 1200.0 / 8192.0;
        for (tempo_block, expected_fwd, expected_rev, expect_tempos) in [
            ("  tempo: 120\n", 300.0, 300.0, 1usize),
            ("  tempo: 120\n    @2 60\n", 200.0, 400.0, 2usize),
            ("  tempo: 60\n    @2 120\n", 400.0, 200.0, 2usize),
        ] {
            for (start_ct, end_ct, expected_ct) in [(0, 600, expected_fwd), (600, 0, expected_rev)]
            {
                let source = format!(
                    "@project \"Pitch\"\n{tempo_block}\
                     @preset Tone | source: builtin, plugin: \"builtin.open_synth\", bend_range: 12\n\
                     @clip Line\n  - Voice | preset: Tone\n    @0 C4 4q\n@track Lead\n  clip: Line [0 - 4]\n\
                     @clip Bend | automation: clip(Line).Voice.pitch_bend\n  @0 {start_ct}ct curve=linear\n  @4 {end_ct}ct\n@track Control\n  clip: Bend [0 - 4]\n"
                );
                let authored = oc_dsl::authored::parse(&source).unwrap();
                let project = authored.lower().unwrap();
                let rate = 48_000u32;
                let clock = ProjectClock::new(&project.properties).unwrap();
                let sample_2q = clock.sample_at_quarter(2.0, rate).unwrap();

                let settings = InterpretSettings {
                    sample_rate: rate,
                    ..Default::default()
                };
                let direct = crate::interpret::try_interpret(&project, &settings).unwrap();
                let native =
                    crate::interpret::try_interpret_render_at(&project, &settings, None).unwrap();
                let note_ch = direct
                    .iter()
                    .find_map(|e| match e.event {
                        MidiMessage::NoteOn { channel, .. } => Some(channel),
                        _ => None,
                    })
                    .unwrap();
                let direct_bends: Vec<(u64, i16)> = direct
                    .iter()
                    .filter_map(|e| match e.event {
                        MidiMessage::PitchBend { channel, value } if channel == note_ch => {
                            Some((e.time_samples, value))
                        }
                        _ => None,
                    })
                    .collect();
                let native_bends: Vec<(u64, i16)> = native
                    .iter()
                    .filter_map(|e| match e.event {
                        MidiMessage::PitchBend { channel, value } if channel == note_ch => {
                            Some((e.time_samples, value))
                        }
                        _ => None,
                    })
                    .collect();

                let direct_ct = wire_to_cents(
                    last_wire_at_or_before(&direct_bends, sample_2q).unwrap(),
                    12.0,
                );
                let native_ct = wire_to_cents(
                    last_wire_at_or_before(&native_bends, sample_2q).unwrap(),
                    12.0,
                );
                let dsl_ct = dsl_pitch_at(&project, 2.0, rate);

                let exported =
                    crate::midi::export_smf(&project, &crate::midi::ExportOptions::default())
                        .unwrap();
                let smf = midly::Smf::parse(&exported.bytes).unwrap();
                assert_eq!(smf_tempos(&smf).len(), expect_tempos);
                assert_eq!(smf_rpn_bend_range_semitones(&smf, note_ch), Some(12.0));
                let smf_bends = smf_channel_bends(&smf, note_ch);
                let smf_ct = wire_to_cents(last_wire_at_or_before(&smf_bends, 960).unwrap(), 12.0);

                assert!(
                    (dsl_ct - expected_ct).abs() < 1e-6,
                    "dsl={dsl_ct} expected={expected_ct}"
                );
                assert!(
                    (direct_ct - expected_ct).abs() <= one_step_cents + 1e-6,
                    "direct={direct_ct} expected={expected_ct}"
                );
                assert!(
                    (native_ct - expected_ct).abs() <= one_step_cents + 1e-6,
                    "native={native_ct} expected={expected_ct}"
                );
                assert!(
                    (smf_ct - expected_ct).abs() <= one_step_cents + 1e-6,
                    "smf={smf_ct} expected={expected_ct}"
                );
            }
        }
    }

    #[test]
    fn b1_2_multi_tempo_changes_and_boundary_positions() {
        // Tempo changes before (@1), at anchor (@2), and twice inside the ramp
        // (@4 and @6), then after (@8).
        let source = r#"@project "MultiTempo"
  tempo: 120
    @1 90
    @2 180
    @4 60
    @6 120
    @8 150
@preset Tone | source: builtin, plugin: "builtin.open_synth", bend_range: 12
@clip Line
  - Voice | preset: Tone
    @0 C4 10q

@clip Bend | automation: clip(Line).Voice.pitch_bend
  @0 0ct curve=linear
  @6 600ct

@track Lead
  clip: Line [0 - 10]
@track Control
  clip: Bend [2 - 8]
"#;
        let project = oc_dsl::authored::parse(source).unwrap().lower().unwrap();
        let rate = 48_000u32;
        let clock = ProjectClock::new(&project.properties).unwrap();
        let events = crate::interpret::try_interpret(
            &project,
            &InterpretSettings {
                sample_rate: rate,
                ..Default::default()
            },
        )
        .unwrap();
        let bends: Vec<(u64, i16)> = events
            .iter()
            .filter_map(|e| match e.event {
                MidiMessage::PitchBend { value, .. } => Some((e.time_samples, value)),
                _ => None,
            })
            .collect();
        let exported =
            crate::midi::export_smf(&project, &crate::midi::ExportOptions::default()).unwrap();
        let smf = midly::Smf::parse(&exported.bytes).unwrap();
        let smf_bends = smf_channel_bends(&smf, 0);

        // Ramp spans [2q, 8q]. Check before, at, and after each tempo change
        // plus interior fractional beats.
        let mut prev_dsl = -1.0f64;
        for q in [2.0, 2.5, 3.5, 4.0, 4.5, 5.5, 6.0, 6.5, 7.5] {
            let sample = clock.sample_at_quarter(q, rate).unwrap();
            let tick = (q * 480.0).round() as u64;
            let dsl_ct = dsl_pitch_at(&project, q, rate);
            let pb_ct = wire_to_cents(last_wire_at_or_before(&bends, sample).unwrap(), 12.0);
            let smf_ct = wire_to_cents(last_wire_at_or_before(&smf_bends, tick).unwrap(), 12.0);
            assert!(
                dsl_ct > prev_dsl,
                "ramp must increase monotonically across tempo boundaries at q={q}: {dsl_ct} <= {prev_dsl}"
            );
            prev_dsl = dsl_ct;
            assert!(
                (pb_ct - dsl_ct).abs() <= 0.5,
                "q={q}: playback={pb_ct} vs dsl={dsl_ct}"
            );
            assert!(
                (smf_ct - dsl_ct).abs() <= 1.5,
                "q={q}: smf={smf_ct} vs dsl={dsl_ct}"
            );
        }
    }

    #[test]
    fn b1_3_curves_stairs_flat_and_curvature_signs() {
        let build = |body: &str| {
            let source = format!(
                "@project \"Curves\"\n  tempo: 120\n    @2 60\n\
                 @preset Tone | source: builtin, plugin: \"builtin.open_synth\", bend_range: 12\n\
                 @clip Line\n  - Voice | preset: Tone\n    @0 C4 4q\n@track Lead\n  clip: Line [0 - 4]\n\
                 @clip Bend | automation: clip(Line).Voice.pitch_bend\n{body}@track Control\n  clip: Bend [0 - 4]\n"
            );
            oc_dsl::authored::parse(&source).unwrap().lower().unwrap()
        };

        // Positive vs negative exponential curvature must bow in opposite
        // directions relative to linear while playback, DSL, and SMF agree.
        let exp_pos = build("  @0 0ct curve=exponential curvature=6\n  @4 600ct\n");
        let exp_neg = build("  @0 0ct curve=exponential curvature=-6\n  @4 600ct\n");
        let smooth = build("  @0 0ct curve=smooth tension=0.8\n  @4 600ct\n");
        let half_sine = build("  @0 0ct curve=half_sine\n  @4 600ct\n");
        let bezier_hook = build("  @0 0ct curve=bezier(0.2, 1.0, 0.8, 0.0)\n  @4 600ct\n");

        let pos_2q = dsl_pitch_at(&exp_pos, 2.0, 48_000);
        let neg_2q = dsl_pitch_at(&exp_neg, 2.0, 48_000);
        assert!(
            pos_2q < 200.0 && neg_2q > 200.0,
            "pos={pos_2q} neg={neg_2q}"
        );

        for (label, project) in [
            ("exp_pos", &exp_pos),
            ("exp_neg", &exp_neg),
            ("smooth", &smooth),
            ("half_sine", &half_sine),
            ("bezier_hook", &bezier_hook),
        ] {
            let clock = ProjectClock::new(&project.properties).unwrap();
            let events = crate::interpret::try_interpret(
                project,
                &InterpretSettings {
                    sample_rate: 48_000,
                    ..Default::default()
                },
            )
            .unwrap();
            let bends: Vec<(u64, i16)> = events
                .iter()
                .filter_map(|e| match e.event {
                    MidiMessage::PitchBend { value, .. } => Some((e.time_samples, value)),
                    _ => None,
                })
                .collect();
            let exported =
                crate::midi::export_smf(project, &crate::midi::ExportOptions::default()).unwrap();
            let smf = midly::Smf::parse(&exported.bytes).unwrap();
            let smf_bends = smf_channel_bends(&smf, 0);
            for q in [0.5, 1.0, 2.0, 3.0, 3.5] {
                let sample = clock.sample_at_quarter(q, 48_000).unwrap();
                let tick = (q * 480.0).round() as u64;
                let dsl_ct = dsl_pitch_at(project, q, 48_000);
                let pb_ct = wire_to_cents(last_wire_at_or_before(&bends, sample).unwrap(), 12.0);
                let smf_ct = wire_to_cents(last_wire_at_or_before(&smf_bends, tick).unwrap(), 12.0);
                assert!(
                    (pb_ct - dsl_ct).abs() <= 1.0,
                    "{label} q={q}: playback={pb_ct} vs dsl={dsl_ct}"
                );
                assert!(
                    (smf_ct - dsl_ct).abs() <= 3.5,
                    "{label} q={q}: smf={smf_ct} vs dsl={dsl_ct}"
                );
            }
        }

        // Stairs holds until the anchor; flat segment produces no false sweep.
        let stairs = build("    @0 100ct curve=stairs\n    @2 500ct curve=stairs\n    @4 600ct\n");
        let stairs_events = crate::interpret::try_interpret(
            &stairs,
            &InterpretSettings {
                sample_rate: 48_000,
                ..Default::default()
            },
        )
        .unwrap();
        let stairs_bends: Vec<(u64, i16)> = stairs_events
            .iter()
            .filter_map(|e| match e.event {
                MidiMessage::PitchBend { value, .. } => Some((e.time_samples, value)),
                _ => None,
            })
            .collect();
        assert_eq!(
            stairs_bends.len(),
            2,
            "stairs should emit only anchor jumps: {stairs_bends:?}"
        );
        assert!((wire_to_cents(stairs_bends[0].1, 12.0) - 100.0).abs() <= 0.2);
        assert_eq!(stairs_bends[1].0, 48_000);
        assert!((wire_to_cents(stairs_bends[1].1, 12.0) - 500.0).abs() <= 0.2);

        let flat = build("    @0 250ct curve=linear\n    @4 250ct\n");
        let flat_events = crate::interpret::try_interpret(
            &flat,
            &InterpretSettings {
                sample_rate: 48_000,
                ..Default::default()
            },
        )
        .unwrap();
        let flat_bends: Vec<(u64, i16)> = flat_events
            .iter()
            .filter_map(|e| match e.event {
                MidiMessage::PitchBend { value, .. } => Some((e.time_samples, value)),
                _ => None,
            })
            .collect();
        assert_eq!(
            flat_bends.len(),
            1,
            "flat segment must produce no false sweep: {flat_bends:?}"
        );
    }

    #[test]
    fn b1_4_late_start_trimmed_seek_and_audition_audio_parity() {
        // Placement starts late at [2 - 6] with offset: 1q trimmed from the
        // front, crossing a tempo change at @4.
        let source = r#"@project "LateTrimmed"
  tempo: 120
    @4 60
@preset Tone | source: builtin, plugin: "builtin.open_synth", bend_range: 12
  params: {osc.a.waveform: 0, osc.a.unison: 1, osc.a.detune: 0, osc.a.level: 0.7, osc.b.level: 0, osc.c.level: 0, filter.cutoff: 10000Hz, amp.attack: 0.002s, amp.sustain: 1, amp.release: 0.02s, output.loudness_trim_db: 0}
@clip Ramp | automation: clip(Line).Voice.pitch_bend
  @0 0ct curve=linear
  @5 1000ct
@clip Line
  - Voice | preset: Tone
    @0 A4 8q v=100

@track Lead
  clip: Line [0 - 8]
@track Control
  clip: Ramp [2 - 6], offset: 1q
"#;
        let project = oc_dsl::authored::parse(source).unwrap().lower().unwrap();
        let rate = 16_000u32;
        let full = crate::render_cache::RenderCache::new()
            .render_full(
                &project,
                std::path::Path::new("unused.sf2"),
                rate,
                &mut std::collections::HashMap::new(),
            )
            .unwrap();
        // Seek into the middle of the trimmed ramp across the tempo change
        // (from 1.5s to 2.5s = 3q..4.5q).
        let start = u64::from(rate) * 15 / 10;
        let end = u64::from(rate) * 25 / 10;
        let window = crate::render_cache::RenderCache::new()
            .render_range(
                &project,
                std::path::Path::new("unused.sf2"),
                rate,
                &mut std::collections::HashMap::new(),
                crate::render_cache::RangeRenderRequest {
                    start_sample: start,
                    end_sample: end,
                    tracks: None,
                    stems: false,
                },
            )
            .unwrap();
        assert_eq!(window.audio, full[start as usize * 2..end as usize * 2]);
    }

    #[test]
    fn b1_5_hold_non_hold_mute_adjacent_takeover_and_repeated_placement() {
        let interpret_bends = |source: &str| -> Vec<(u64, i16)> {
            let project = oc_dsl::authored::parse(source).unwrap().lower().unwrap();
            let events = crate::interpret::try_interpret(
                &project,
                &InterpretSettings {
                    sample_rate: 8_000,
                    ..Default::default()
                },
            )
            .unwrap();
            events
                .into_iter()
                .filter_map(|e| match e.event {
                    MidiMessage::PitchBend { value, .. } => Some((e.time_samples, value)),
                    _ => None,
                })
                .collect()
        };

        // Hold keeps the last value across [4 - 8] without resetting to 0.
        let held = interpret_bends(
            r#"@project "Hold"
  tempo: 120
@preset Tone | source: builtin, plugin: "builtin.open_synth", bend_range: 12
@clip Line
  - Voice | preset: Tone
    @0 C4 8q

@clip Bend | automation: clip(Line).Voice.pitch_bend, hold
  @0 0ct curve=linear
  @4 400ct

@track Lead
  clip: Line [0 - 8]
@track Control
  clip: Bend [0 - 4]
"#,
        );
        assert!(
            held.last().unwrap().1 > 2_600,
            "hold must not reset: {held:?}"
        );

        // Muted automation emits nothing.
        let muted = interpret_bends(
            r#"@project "Muted"
  tempo: 120
@preset Tone | source: builtin, plugin: "builtin.open_synth", bend_range: 12
@clip Line
  - Voice | preset: Tone
    @0 C4 8q

@clip Bend | automation: clip(Line).Voice.pitch_bend
  @0 0ct curve=linear
  @4 400ct

@track Lead
  clip: Line [0 - 8]
@track Control
  clip: Bend [0 - 4], mute
"#,
        );
        assert!(
            muted.is_empty(),
            "muted automation must emit nothing: {muted:?}"
        );

        // Adjacent takeover has no spurious one-sample center pulse at @4 (16_000).
        let adjacent = interpret_bends(
            r#"@project "Takeover"
  tempo: 120
@preset Tone | source: builtin, plugin: "builtin.open_synth", bend_range: 12
@clip Line
  - Voice | preset: Tone
    @0 C4 8q

@clip First | automation: clip(Line).Voice.pitch_bend
  @0 0ct curve=linear
  @4 400ct

@clip Second | automation: clip(Line).Voice.pitch_bend
  @0 400ct curve=linear
  @4 800ct

@track Lead
  clip: Line [0 - 8]
@track Control
  clip: First [0 - 4]
  clip: Second [4 - 8]
"#,
        );
        let at_seam: Vec<_> = adjacent
            .iter()
            .filter(|&&(t, _)| (15_950..=16_050).contains(&t))
            .copied()
            .collect();
        assert!(
            !at_seam.is_empty() && at_seam.iter().all(|&(_, v)| v > 2_500),
            "adjacent takeover must have no spurious center pulse: {at_seam:?}"
        );

        // Repeated placement sweeps both passes cleanly.
        let repeated = interpret_bends(
            r#"@project "Repeated"
  tempo: 120
@preset Tone | source: builtin, plugin: "builtin.open_synth", bend_range: 12
@clip Line
  - Voice | preset: Tone
    @0 C4 8q

@clip Sweep | automation: clip(Line).Voice.pitch_bend
  @0 0ct curve=linear
  @4 400ct

@track Lead
  clip: Line [0 - 8]
@track Control
  clip: Sweep [0 - 4], loop: 8q
"#,
        );
        // Pass 1 reaches ~2731 before 16_000; Pass 2 restarts at 0 at 16_000
        // and reaches ~2731 before 32_000.
        assert!(repeated.iter().any(|&(t, v)| t == 16_000 && v == 0));
        assert!(
            repeated
                .iter()
                .any(|&(t, v)| t > 28_000 && t < 32_000 && v > 2_000)
        );
    }

    #[test]
    fn b1_6_mpe_members_consecutive_simultaneous_pedal_and_tempo_boundary() {
        let mpe = oc_dsl::ast::MpeConfig {
            lower: Some(oc_dsl::ast::MpeMemberRange { first: 2, last: 5 }),
            upper: None,
            bend_range: Some(12.0),
        };
        // Simultaneous chord + consecutive notes + explicit channel + channel
        // reuse across a 120->60 tempo change at @2, plus MPE master sustain
        // pedal holding C4/E4 past key-up (1q) until pedal release at 2q.
        let source = r#"@project "MPE tempo"
  tempo: 120
    @2 60
@preset Tone | source: builtin, plugin: "builtin.open_synth", bend_range: 12
@clip Line
  - Voice | preset: Tone
    @0 C4 q bend=100ct
    @0 E4 q bend=-50ct
    @2 G4 h bend=100ct
    @2 A4 q ch=7 bend=-100ct

@clip Bend | automation: clip(Line).Voice.pitch_bend
  @0 0ct curve=linear
  @4 600ct

@track Lead
  clip: Line [0 - 4]
@track Control
  clip: Bend [0 - 4]
"#;
        let mut project = oc_dsl::authored::parse(source)
            .unwrap()
            .lower_with_mpe(Some(mpe))
            .unwrap();
        // Apply MPE master channel (ch 1) sustain pedal from 0q to 2q so C4 and
        // E4 continue tracking the continuous pitch ramp past their 1q key-up.
        project.tracks[0].phrases[0].controllers.extend([
            oc_dsl::ast::ControllerEvent {
                start_beat: 0.0,
                position: Some(Box::new(oc_dsl::position::Position::from_quarters(
                    oc_dsl::units::Rational::zero(),
                ))),
                channel: Some(1),
                kind: oc_dsl::ast::ControllerKind::ControlChange {
                    controller: 64,
                    value: 127,
                },
            },
            oc_dsl::ast::ControllerEvent {
                start_beat: 2.0,
                position: Some(Box::new(oc_dsl::position::Position::from_quarters(
                    oc_dsl::units::Rational::from_i128(2),
                ))),
                channel: Some(1),
                kind: oc_dsl::ast::ControllerKind::ControlChange {
                    controller: 64,
                    value: 0,
                },
            },
        ]);
        let rate = 8_000u32;
        let events = crate::interpret::try_interpret(
            &project,
            &InterpretSettings {
                sample_rate: rate,
                mpe: Some(mpe),
                pitch_bend_range: 12.0,
                ..Default::default()
            },
        )
        .unwrap();
        let ch_bends = |ch: u8| -> Vec<(u64, i16)> {
            events
                .iter()
                .filter_map(|e| match e.event {
                    MidiMessage::PitchBend { channel, value } if channel == ch => {
                        Some((e.time_samples, value))
                    }
                    _ => None,
                })
                .collect()
        };
        // Member 2 (wire 1): C4 sustained by pedal until 2q (sample 8_000).
        // At 1q (4_000), elapsed = 0.5s / 3.0s => lane = 100ct + 100ct = 200ct.
        // At just before 2q (7_999), lane ≈ 200ct + 100ct = 300ct.
        let m1 = ch_bends(1);
        let m2 = ch_bends(2);
        let m3 = ch_bends(3);
        assert!(
            (wire_to_cents(last_wire_at_or_before(&m1, 4_000).unwrap(), 12.0) - 200.0).abs() <= 2.0
        );
        assert!(
            (wire_to_cents(last_wire_at_or_before(&m1, 7_999).unwrap(), 12.0) - 300.0).abs() <= 2.0
        );
        // Member 3 (wire 2): E4 (-50ct) sustained to 2q; at 1q => 100 - 50 = 50ct.
        assert!(
            (wire_to_cents(last_wire_at_or_before(&m2, 4_000).unwrap(), 12.0) - 50.0).abs() <= 2.0
        );
        // Member 4 (wire 3): G4 (+100ct) starts at 2q (8_000) where lane = 200ct => 300ct.
        assert!(
            (wire_to_cents(last_wire_at_or_before(&m3, 8_000).unwrap(), 12.0) - 300.0).abs() <= 2.0
        );
        // Explicit channel 7 (wire 6) keeps its own -100ct bend without lane composition.
        let explicit_ch = ch_bends(6);
        assert!(!explicit_ch.is_empty());
        assert!(
            (wire_to_cents(explicit_ch[0].1, 12.0) - (-100.0)).abs() <= 2.0,
            "explicit channel must preserve its own bend: {explicit_ch:?}"
        );

        // Ownership range check near tempo boundary uses elapsed-time clock:
        // Note on [2 - 2.25] has lane=200..250ct on 120->60 (max 1150 <= 1200)
        // vs lane=400..450ct on 60->120 (min 1300 > 1200 -> BendRange error).
        let tight_doc = |tempo_block: &str| {
            format!(
                r#"@project "TightBoundary"
{tempo_block}@preset Tone | source: builtin, plugin: "builtin.open_synth", bend_range: 12
@clip Line
  - Voice | preset: Tone
    @2 C4 16th bend=900ct

@clip Bend | automation: clip(Line).Voice.pitch_bend
  @0 0ct curve=linear
  @4 600ct

@track Lead
  clip: Line [0 - 4]
@track Control
  clip: Bend [0 - 4]
"#
            )
        };
        assert!(
            oc_dsl::authored::parse(&tight_doc("  tempo: 120\n    @2 60\n"))
                .unwrap()
                .lower_with_mpe(Some(mpe))
                .is_ok()
        );
        assert!(
            oc_dsl::authored::parse(&tight_doc("  tempo: 60\n    @2 120\n"))
                .unwrap()
                .lower_with_mpe(Some(mpe))
                .is_err()
        );
    }

    #[test]
    fn b1_7_short_segments_coincident_anchors_and_ppq_extremes() {
        // Coincident anchors at @2 (200ct -> 450ct step) and trailing coincident
        // anchors, plus very short clip at low and high PPQ.
        let source = r#"@project "EdgeAnchors"
  tempo: 120
@preset Tone | source: builtin, plugin: "builtin.open_synth", bend_range: 12
@clip Line
  - Voice | preset: Tone
    @0 C4 4q

@clip Bend | automation: clip(Line).Voice.pitch_bend
  @0 0ct curve=linear
  @2 200ct curve=linear
  @2 450ct curve=linear
  @4 600ct

@track Lead
  clip: Line [0 - 4]
@track Control
  clip: Bend [0 - 4]
"#;
        let project = oc_dsl::authored::parse(source).unwrap().lower().unwrap();
        let events = crate::interpret::try_interpret(
            &project,
            &InterpretSettings {
                sample_rate: 8_000,
                ..Default::default()
            },
        )
        .unwrap();
        let bends: Vec<(u64, i16)> = events
            .iter()
            .filter_map(|e| match e.event {
                MidiMessage::PitchBend { value, .. } => Some((e.time_samples, value)),
                _ => None,
            })
            .collect();
        // Strictly ascending timestamps, none >= exclusive end (16_000 for 4q @ 8kHz).
        assert!(bends.windows(2).all(|w| w[1].0 > w[0].0));
        assert!(bends.iter().all(|&(t, _)| t < 16_000));
        // Effective value at 2q (sample 8_000) must be the later coincident anchor (450ct).
        let at_2q = wire_to_cents(last_wire_at_or_before(&bends, 8_000).unwrap(), 12.0);
        assert!(
            (at_2q - 450.0).abs() <= 1.0,
            "expected 450ct at 2q, got {at_2q}"
        );

        // Low and high PPQ export must stay monotonic and preserve 450ct at 2q.
        for ppq in [24u16, 480, 9600] {
            let exported = crate::midi::export_smf(
                &project,
                &crate::midi::ExportOptions {
                    ppq,
                    ..Default::default()
                },
            )
            .unwrap();
            let smf = midly::Smf::parse(&exported.bytes).unwrap();
            let smf_bends = smf_channel_bends(&smf, 0);
            assert!(smf_bends.windows(2).all(|w| w[1].0 > w[0].0));
            assert!(smf_bends.iter().all(|&(t, _)| t < 4 * u64::from(ppq)));
            let at_mid = wire_to_cents(
                last_wire_at_or_before(&smf_bends, 2 * u64::from(ppq)).unwrap(),
                12.0,
            );
            assert!(
                (at_mid - 450.0).abs() <= 1.0,
                "ppq={ppq}: expected 450ct at 2q, got {at_mid}"
            );
        }

        // Very short segment (1/128q) that rounds to 0 or 1 tick at low PPQ.
        let tiny = r#"@project "Tiny"
  tempo: 120
@preset Tone | source: builtin, plugin: "builtin.open_synth", bend_range: 12
@clip Line
  - Voice | preset: Tone
    @0 C4 q

@clip Bend | automation: clip(Line).Voice.pitch_bend
  @0 0ct curve=linear
  @1/128q 300ct

@track Lead
  clip: Line [0 - 1]
@track Control
  clip: Bend [0 - 1/128q]
"#;
        let tiny_project = oc_dsl::authored::parse(tiny).unwrap().lower().unwrap();
        let tiny_events = crate::interpret::try_interpret(
            &tiny_project,
            &InterpretSettings {
                sample_rate: 8_000,
                ..Default::default()
            },
        )
        .unwrap();
        let tiny_bends: Vec<(u64, i16)> = tiny_events
            .iter()
            .filter_map(|e| match e.event {
                MidiMessage::PitchBend { value, .. } => Some((e.time_samples, value)),
                _ => None,
            })
            .collect();
        assert!(tiny_bends.windows(2).all(|w| w[1].0 >= w[0].0));
        for ppq in [24u16, 480, 9600] {
            let exported = crate::midi::export_smf(
                &tiny_project,
                &crate::midi::ExportOptions {
                    ppq,
                    ..Default::default()
                },
            )
            .unwrap();
            assert!(midly::Smf::parse(&exported.bytes).is_ok());
        }
    }

    #[test]
    fn b1_8_bend_range_rejection_and_positive_controls() {
        let doc = |bend_range_prop: &str, end_ct: i32| {
            format!(
                "@project \"RangeCheck\"\n  tempo: 120\n\
                 @preset Tone | source: builtin, plugin: \"builtin.open_synth\"{bend_range_prop}\n\
                 @clip Line\n  - Voice | preset: Tone\n    @0 C4 4q\n@track Lead\n  clip: Line [0 - 4]\n\
                 @clip Bend | automation: clip(Line).Voice.pitch_bend\n  @0 0ct curve=linear\n  @4 {end_ct}ct\n@track Control\n  clip: Bend [0 - 4]\n"
            )
        };
        // Default ±2st range rejects +499ct.
        let err = oc_dsl::authored::parse(&doc("", 499))
            .unwrap()
            .lower()
            .unwrap_err();
        assert!(
            format!("{err:?}").contains("BendRange"),
            "expected BendRange error, got {err:?}"
        );
        // Positive control 1: bend_range: 12 admits +499ct.
        let wide = oc_dsl::authored::parse(&doc(", bend_range: 12", 499))
            .unwrap()
            .lower()
            .unwrap();
        assert!(crate::interpret::try_interpret(&wide, &InterpretSettings::default()).is_ok());
        // Positive control 2: +199ct stays inside default ±2st range.
        let narrow = oc_dsl::authored::parse(&doc("", 199))
            .unwrap()
            .lower()
            .unwrap();
        assert!(crate::interpret::try_interpret(&narrow, &InterpretSettings::default()).is_ok());
    }

    #[test]
    fn b2_1_long_two_anchor_rate_matrix() {
        let make_project = |quarters: u32, held_quarters: u32| {
            let source = format!(
                "@project \"LongRamp\"\n  tempo: 60\n\
                 @preset Tone | source: builtin, plugin: \"builtin.open_synth\", bend_range: 12\n\
                 @clip Line\n  - Voice | preset: Tone\n    @0 C4 {held_quarters}q\n@track Lead\n  clip: Line [0 - {held_quarters}]\n\
                 @clip Bend | automation: clip(Line).Voice.pitch_bend\n  @0 0ct curve=linear\n  @{quarters} 600ct\n@track Control\n  clip: Bend [0 - {quarters}]\n"
            );
            oc_dsl::authored::parse(&source).unwrap().lower().unwrap()
        };

        for (rate, secs) in [
            (8_000u32, 480u32),
            (44_100, 380),
            (44_100, 381),
            (44_100, 480),
            (48_000, 349),
            (48_000, 350),
            (48_000, 480),
            (96_000, 174),
            (96_000, 175),
            (96_000, 480),
        ] {
            let held = secs + 4;
            let project = make_project(secs, held);
            let events = crate::interpret::try_interpret(
                &project,
                &InterpretSettings {
                    sample_rate: rate,
                    ..Default::default()
                },
            )
            .unwrap_or_else(|e| panic!("rate={rate} secs={secs} failed: {e}"));
            let bends: Vec<(u64, i16)> = events
                .iter()
                .filter_map(|e| match e.event {
                    MidiMessage::PitchBend { value, .. } => Some((e.time_samples, value)),
                    _ => None,
                })
                .collect();
            let total_frames = u64::from(rate) * u64::from(secs);
            // 4,097 wire steps + 1 center reset = 4,098 max.
            assert!(
                bends.len() <= 4_098 && bends.len() >= 4_090,
                "rate={rate} secs={secs}: unexpected count {}",
                bends.len()
            );
            assert!(bends.windows(2).all(|w| w[1].0 > w[0].0));
            // Check pitch at entry, 25%, 50%, 75%, and last in-window instant.
            for (frac, expected_ct) in [(0.0, 0.0), (0.25, 150.0), (0.5, 300.0), (0.75, 450.0)] {
                let s = (total_frames as f64 * frac).round() as u64;
                let ct = wire_to_cents(last_wire_at_or_before(&bends, s).unwrap(), 12.0);
                assert!(
                    (ct - expected_ct).abs() <= 0.3,
                    "rate={rate} secs={secs} frac={frac}: got {ct} expected {expected_ct}"
                );
            }
            let last_in_window = wire_to_cents(
                last_wire_at_or_before(&bends, total_frames - 1).unwrap(),
                12.0,
            );
            assert!((last_in_window - 600.0).abs() <= 0.3);
            // Center reset on the longer held note.
            assert_eq!(bends.last(), Some(&(total_frames, 0)));
        }

        // Verify SMF export also handles 480s smoothly within bounded events.
        let smf_project = make_project(480, 484);
        let exported =
            crate::midi::export_smf(&smf_project, &crate::midi::ExportOptions::default()).unwrap();
        let smf = midly::Smf::parse(&exported.bytes).unwrap();
        let smf_bends = smf_channel_bends(&smf, 0);
        assert!(smf_bends.len() <= 4_098 && smf_bends.len() >= 4_090);
        assert_eq!(smf_bends.last(), Some(&(480 * 480, 0)));
    }

    #[test]
    fn b2_2_exact_old_boundary_frames() {
        for frames in [16_777_215u64, 16_777_216, 16_777_217] {
            let lane = ContinuousPitchLane {
                start_sample: 0,
                end_sample: frames,
                points: vec![
                    SamplePoint {
                        sample: 0,
                        cents: 0.0,
                        curve: Curve::Linear,
                        tension: 1.0,
                        curvature: 0.0,
                    },
                    SamplePoint {
                        sample: frames,
                        cents: 600.0,
                        curve: Curve::Linear,
                        tension: 1.0,
                        curvature: 0.0,
                    },
                ],
                tempo_boundaries: Vec::new(),
            };
            let mut budget = PitchBudget::default();
            let mut out: Vec<(u64, i16)> = Vec::new();
            let mut emit =
                |t: u64, w: i16, force: bool, b: &mut PitchBudget| -> Result<(), String> {
                    if let Some(last) = out.last_mut() {
                        if last.0 == t {
                            last.1 = w;
                            return Ok(());
                        }
                        if !force && last.1 == w {
                            return Ok(());
                        }
                    }
                    b.charge_event()?;
                    out.push((t, w));
                    Ok(())
                };
            lane.sample_window_into(0, frames, 0.0, 12.0, "boundary", &mut budget, &mut emit)
                .unwrap();
            assert_eq!(out.first(), Some(&(0, 0)));
            assert!(out.last().unwrap().0 < frames);
            assert!((wire_to_cents(out.last().unwrap().1, 12.0) - 600.0).abs() <= 0.2);
            assert!(out.windows(2).all(|w| w[1].0 > w[0].0 && w[1].1 >= w[0].1));
            assert_eq!(budget.events_used, out.len());
            assert!(
                budget.candidates_used < 100_000,
                "frames={frames}: candidate work must stay O(K log N), got {}",
                budget.candidates_used
            );
        }
    }

    #[test]
    fn b2_3_same_duration_different_shapes_candidate_and_event_counts() {
        let frames = 48_000u64 * 480; // 23,040,000 frames (480s @ 48kHz)
        let run = |points: Vec<SamplePoint>| -> (Vec<(u64, i16)>, usize, usize) {
            let lane = ContinuousPitchLane {
                start_sample: 0,
                end_sample: frames,
                points,
                tempo_boundaries: Vec::new(),
            };
            let mut budget = PitchBudget::default();
            let mut out: Vec<(u64, i16)> = Vec::new();
            let mut emit =
                |t: u64, w: i16, force: bool, b: &mut PitchBudget| -> Result<(), String> {
                    if let Some(last) = out.last_mut() {
                        if last.0 == t {
                            last.1 = w;
                            return Ok(());
                        }
                        if !force && last.1 == w {
                            return Ok(());
                        }
                    }
                    b.charge_event()?;
                    out.push((t, w));
                    Ok(())
                };
            lane.sample_window_into(0, frames, 0.0, 12.0, "shape", &mut budget, &mut emit)
                .unwrap();
            (out, budget.candidates_used, budget.events_used)
        };
        let pt = |sample, cents, curve, curvature| SamplePoint {
            sample,
            cents,
            curve,
            tension: 1.0,
            curvature,
        };

        let (flat, flat_cand, flat_ev) = run(vec![
            pt(0, 200.0, Curve::Linear, 0.0),
            pt(frames, 200.0, Curve::Linear, 0.0),
        ]);
        assert_eq!(flat_ev, 1);
        assert!(flat_cand <= 10, "flat_cand={flat_cand}");
        assert!((wire_to_cents(flat[0].1, 12.0) - 200.0).abs() <= 0.2);

        let (stairs, stairs_cand, stairs_ev) = run(vec![
            pt(0, 0.0, Curve::Stairs, 0.0),
            pt(frames / 2, 600.0, Curve::Stairs, 0.0),
            pt(frames, 600.0, Curve::Stairs, 0.0),
        ]);
        assert_eq!(stairs_ev, 2);
        assert!(stairs_cand <= 16, "stairs_cand={stairs_cand}");
        assert_eq!(stairs[0].1, 0);
        assert_eq!(stairs[1].0, frames / 2);

        let (tiny, tiny_cand, tiny_ev) = run(vec![
            pt(0, 0.0, Curve::Linear, 0.0),
            pt(frames, 1.0, Curve::Linear, 0.0),
        ]);
        assert!((2..=12).contains(&tiny_ev), "tiny_ev={tiny_ev}");
        assert!(tiny_cand < 500, "tiny_cand={tiny_cand}");
        assert!(tiny.last().unwrap().1 > 0);

        let (desc, _, desc_ev) = run(vec![
            pt(0, 600.0, Curve::Linear, 0.0),
            pt(frames, 0.0, Curve::Linear, 0.0),
        ]);
        assert!(desc_ev <= 4_097 && desc.windows(2).all(|w| w[1].1 <= w[0].1));

        let (zero_cross, _, _) = run(vec![
            pt(0, 300.0, Curve::Linear, 0.0),
            pt(frames, -300.0, Curve::Linear, 0.0),
        ]);
        assert!(zero_cross.first().unwrap().1 > 0);
        assert!(zero_cross.last().unwrap().1 < 0);
        assert!(zero_cross.iter().any(|&(_, w)| w == 0));

        // Steep-start/flat-middle/steep-end Bezier preserves its nonlinear shape
        // across 480s without linearizing or dropping early inflection.
        let (bez, _, _) = run(vec![
            pt(
                0,
                0.0,
                Curve::Bezier(
                    oc_dsl::ast::AutomationBezier::try_from([0.0, 1.0, 1.0, 0.0]).unwrap(),
                ),
                0.0,
            ),
            pt(frames, 400.0, Curve::Linear, 0.0),
        ]);
        let bez_q1 = wire_to_cents(last_wire_at_or_before(&bez, frames / 4).unwrap(), 12.0);
        let bez_q3 = wire_to_cents(last_wire_at_or_before(&bez, frames * 3 / 4).unwrap(), 12.0);
        assert!(
            bez_q1 > 160.0 && bez_q3 < 240.0,
            "bezier inflection must differ from linear (100/300): q1={bez_q1} q3={bez_q3}"
        );
    }

    #[test]
    fn b2_4_aggregate_budget_pressure_and_atomic_refusal() {
        // Direct unit proof: tight budget refuses mid-lane without mutating
        // caller's event buffer.
        let authored = oc_dsl::authored::parse(
            r#"@project "Budget"
  tempo: 60
@preset Tone | source: builtin, plugin: "builtin.open_synth", bend_range: 12
@clip Line
  - Voice | preset: Tone
    @0 C4 10q

@clip Bend | automation: clip(Line).Voice.pitch_bend
  @0 0ct curve=linear
  @10 600ct

@track Lead
  clip: Line [0 - 10]
@track Control
  clip: Bend [0 - 10]
"#,
        )
        .unwrap();
        let project = authored.lower().unwrap();
        let clock = ProjectClock::new(&project.properties).unwrap();
        let lane = project.tracks[0]
            .automation()
            .find(|l| l.continuous_pitch)
            .unwrap();
        let mut events = vec![MidiEvent {
            time_samples: 0,
            event: MidiMessage::ProgramChange {
                channel: 0,
                program: 0,
            },
            track_index: 0,
        }];
        let mut tight = PitchBudget {
            candidates_used: 0,
            events_used: 0,
            max_candidates: 500,
            max_events: 500,
        };
        let err = push(
            lane,
            PitchContext {
                track_name: "Lead",
                channel: 0,
                track_index: 0,
                clock: &clock,
                settings: &InterpretSettings {
                    sample_rate: 48_000,
                    pitch_bend_range: 12.0,
                    ..Default::default()
                },
            },
            &mut tight,
            &mut events,
        )
        .unwrap_err();
        assert!(err.contains("budget"), "{err}");
        // Atomic refusal: existing events must remain untouched.
        assert_eq!(events.len(), 1);

        // Full request-level aggregate pressure: 20 oscillating 10s ±12st
        // full-range segments (each ~16,383 wire events; 20 * 16,383 > 262,144
        // aggregate cap) across multiple tracks must fail atomically before
        // emitting partial audio or MIDI.
        let mut source = String::from(
            "@project \"Overload\"\n  tempo: 60\n\
             @preset Tone | source: builtin, plugin: \"builtin.open_synth\", bend_range: 12\n",
        );
        for t in 0..4 {
            source.push_str(&format!(
                "@clip Line{t}\n  - Voice{t} | preset: Tone\n    @0 C4 5000q\n@track Lead{t}\n  clip: Line{t} [0 - 5000]\n\
                 @clip Bend{t} | automation: clip(Line{t}).Voice{t}.pitch_bend\n"
            ));
            for i in 0..=50 {
                let ct = if i % 2 == 0 { -1200 } else { 1200 };
                let q = i * 100;
                source.push_str(&format!("  @{q} {ct}ct curve=linear\n"));
            }
            source.push_str(&format!("@track Ctrl{t}\n  clip: Bend{t} [0 - 5000]\n"));
        }
        let overload = oc_dsl::authored::parse(&source).unwrap().lower().unwrap();
        let err = crate::interpret::try_interpret(
            &overload,
            &InterpretSettings {
                sample_rate: 48_000,
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(
            err.contains("budget"),
            "expected aggregate budget error, got {err}"
        );
        let smf_err = crate::midi::export_smf(
            &overload,
            &crate::midi::ExportOptions {
                ppq: 960,
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(
            smf_err.to_string().contains("budget"),
            "expected SMF aggregate budget error, got {smf_err}"
        );
    }

    #[test]
    fn b2_5_late_window_parity_across_tempo_change() {
        // Long ramp crossing a tempo change at @20 with a discontinuity at @30
        // and non-hold release at @40; late window must match full stream.
        let source = r#"@project "LateWindow"
  tempo: 120
    @20 60
@preset Tone | source: builtin, plugin: "builtin.open_synth", bend_range: 12
  params: {osc.a.waveform: 0, osc.a.unison: 1, osc.a.detune: 0, osc.a.level: 0.7, osc.b.level: 0, osc.c.level: 0, filter.cutoff: 10000Hz, amp.attack: 0.002s, amp.sustain: 1, amp.release: 0.02s, output.loudness_trim_db: 0}
@clip Line
  - Voice | preset: Tone
    @0 A4 44q v=100

@clip Bend | automation: clip(Line).Voice.pitch_bend
  @0 0ct curve=linear
  @30 300ct curve=linear
  @30 500ct curve=linear
  @40 600ct

@track Lead
  clip: Line [0 - 44]
@track Control
  clip: Bend [0 - 40]
"#;
        let project = oc_dsl::authored::parse(source).unwrap().lower().unwrap();
        let rate = 8_000u32;
        let clock = ProjectClock::new(&project.properties).unwrap();
        let full = crate::render_cache::RenderCache::new()
            .render_full(
                &project,
                std::path::Path::new("unused.sf2"),
                rate,
                &mut std::collections::HashMap::new(),
            )
            .unwrap();
        // Window spanning the discontinuity (@30 = 20s) and release (@40 = 30s):
        // check 19s..31s sample-for-sample!
        let start = clock.sample_at_quarter(29.0, rate).unwrap();
        let end = clock.sample_at_quarter(41.0, rate).unwrap();
        let window = crate::render_cache::RenderCache::new()
            .render_range(
                &project,
                std::path::Path::new("unused.sf2"),
                rate,
                &mut std::collections::HashMap::new(),
                crate::render_cache::RangeRenderRequest {
                    start_sample: start,
                    end_sample: end,
                    tracks: None,
                    stems: false,
                },
            )
            .unwrap();
        assert_eq!(window.audio, full[start as usize * 2..end as usize * 2]);
    }
}
