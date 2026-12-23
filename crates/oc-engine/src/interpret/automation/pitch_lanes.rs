//! Bounded continuous pitch-bend lanes for direct MIDI and MPE playback.

use super::{
    AutomationLane, Curve, InterpretSettings, MidiEvent, MidiMessage, automation_quarter,
    lane_points, lane_span,
};
use oc_dsl::controller::BendInterval;
use oc_dsl::timing::ProjectClock;

const STEP_SAMPLES: u64 = 64;
const MAX_LANE_EVENTS: usize = 262_144;

struct Point {
    sample: u64,
    cents: f64,
    curve: Curve,
    tension: f64,
    curvature: f64,
}

fn value_at(points: &[Point], sample: u64) -> f64 {
    let index = points.partition_point(|point| point.sample <= sample);
    if index == 0 {
        return points[0].cents;
    }
    let from = &points[index - 1];
    let Some(to) = points.get(index) else {
        return from.cents;
    };
    if from.curve == Curve::Stairs || to.sample <= from.sample {
        return from.cents;
    }
    let position = (sample - from.sample) as f64 / (to.sample - from.sample) as f64;
    from.cents
        + (to.cents - from.cents)
            * oc_dsl::automation::segment_shape(from.curve, from.tension, from.curvature, position)
}

/// Sample one pitch-bend lane into chronologically ordered `(sample, BendInterval)`
/// updates. Legacy whole-timeline lanes (`time_range: None`) retain discrete
/// anchor events so SMF import/export round-trips remain exact; scoped lanes
/// evaluate continuous curve segments at bounded sample intervals.
pub(in crate::interpret) fn sample_lane(
    lane: &AutomationLane,
    clock: &ProjectClock,
    sample_rate: u32,
) -> Result<Vec<(u64, BendInterval)>, String> {
    if lane.muted {
        return Ok(Vec::new());
    }
    if lane.points.len() > MAX_LANE_EVENTS {
        return Err("pitch bend lane exceeds its point budget".into());
    }
    let Some((start, end)) = lane
        .continuous_pitch
        .then(|| lane_span(lane, clock, sample_rate))
        .transpose()?
        .flatten()
    else {
        let anchors = lane_points(lane, clock, sample_rate)?;
        let mut out = Vec::with_capacity(anchors.len());
        for (sample, point) in anchors {
            let interval =
                BendInterval::from_point(&point.value).map_err(|error| error.to_string())?;
            out.push((sample, interval));
        }
        return Ok(out);
    };
    let mut points = Vec::with_capacity(lane.points.len());
    for point in &lane.points {
        let interval = BendInterval::from_point(&point.value).map_err(|error| error.to_string())?;
        points.push(Point {
            sample: clock.sample_at_quarter(
                automation_quarter(clock, lane, &point.position)?,
                sample_rate,
            )?,
            cents: interval.semitones() * 100.0,
            curve: point.curve,
            tension: point.tension.unwrap_or(1.0),
            curvature: point.curvature.unwrap_or(0.0),
        });
    }
    points.sort_by_key(|point| point.sample);
    let Some(last) = points.last() else {
        return Ok(Vec::new());
    };
    let mut prepared: Vec<(u64, BendInterval)> = Vec::new();
    let mut append = |sample: u64, cents: f64, dedup_same_value: bool| -> Result<(), String> {
        if sample < start || sample >= end {
            return Ok(());
        }
        let interval = BendInterval::from_cents(cents);
        if let Some(previous) = prepared.last_mut() {
            if previous.0 == sample {
                previous.1 = interval;
                return Ok(());
            }
            if dedup_same_value && previous.1 == interval {
                return Ok(());
            }
        }
        if prepared.len() >= MAX_LANE_EVENTS {
            return Err("pitch bend lane exceeds its event budget".into());
        }
        prepared.push((sample, interval));
        Ok(())
    };
    append(start, value_at(&points, start), false)?;
    for pair in points.windows(2) {
        let from = &pair[0];
        let to = &pair[1];
        if to.sample <= from.sample || to.sample <= start || from.sample >= end {
            continue;
        }
        if from.curve == Curve::Stairs || from.cents == to.cents {
            append(from.sample, from.cents, false)?;
            continue;
        }
        let active_start = from.sample.max(start);
        let active_end = to.sample.min(end);
        let span = active_end - active_start;
        let steps = span.div_ceil(STEP_SAMPLES).max(1);
        if steps > MAX_LANE_EVENTS as u64 {
            return Err("pitch bend lane exceeds its event budget".into());
        }
        for step in 0..steps {
            let offset = (u128::from(span) * u128::from(step) / u128::from(steps)) as u64;
            let sample = active_start + offset;
            if sample < start || sample >= end {
                continue;
            }
            append(sample, value_at(&points, sample), step > 0)?;
        }
    }
    append(last.sample, last.cents, false)?;
    // Reach the final continuous curve value before the half-open window ends
    // without emitting redundant events on flat or staircase segments.
    let end_value = value_at(&points, end - 1);
    append(end - 1, end_value, true)?;
    Ok(prepared)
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
    events: &mut Vec<MidiEvent>,
) -> Result<(), String> {
    let sampled = sample_lane(lane, context.clock, context.settings.sample_rate)?;
    let continuous = lane.continuous_pitch && lane.time_range.is_some();
    let mut staged = Vec::with_capacity(sampled.len());
    let mut prev_wire: Option<i16> = None;
    for (index, (time_samples, interval)) in sampled.into_iter().enumerate() {
        let value = interval
            .to_wire(context.settings.pitch_bend_range)
            .map_err(|reason| {
                format!(
                    "{} pitch bend at ±{}st: {reason}",
                    context.track_name, context.settings.pitch_bend_range
                )
            })?;
        if continuous && index > 0 && prev_wire == Some(value) {
            continue;
        }
        prev_wire = Some(value);
        staged.push(MidiEvent {
            time_samples,
            event: MidiMessage::PitchBend {
                channel: context.channel,
                value,
            },
            track_index: context.track_index,
        });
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
  params: {synth_version: 2, osc.a.waveform: 0, osc.a.level: 0.6}

@track Lead
  @clip Line [0 - 12]
    - Voice | preset: Tone, vol: -22dB
      @0 B5 12q v=108

@track Control
  @clip Bend [0 - 12] | automation: clip(Line).Voice.pitch_bend
    @0 -18ct curve=linear
    @12 499ct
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
@track Lead
  @clip Line [0 - 8]
    - Voice | preset: Tone
      @0 C4 8q
@track Control
  @clip Bend [0 - 4] | automation: clip(Line).Voice.pitch_bend
    @0 0ct curve=linear
    @4 400ct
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
  params: {synth_version: 2, osc.a.waveform: 0, osc.a.unison: 1, osc.a.detune: 0, osc.a.level: 0.8, osc.b.level: 0, osc.c.level: 0, filter.cutoff: 12000Hz, amp.attack: 0.002s, amp.sustain: 1, amp.release: 0.02s, output.loudness_trim_db: 0}
@track Lead
  @clip Line [0 - 4]
    - Voice | preset: Tone
      @0 A4 4q v=100
@track Control
  @clip Bend [0 - 4] | automation: clip(Line).Voice.pitch_bend
    @0 0ct curve=linear
    @4 1200ct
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
@track Lead
  @clip Line [0 - 4]
    - Voice | preset: Tone
      @0 C4 h bend=100ct
      @2 E4 h bend=-50ct
@track Control
  @clip Bend [0 - 4] | automation: clip(Line).Voice.pitch_bend
    @0 0ct curve=linear
    @4 400ct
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
@track Lead
  @clip Line [0 - 4]
    - Voice | preset: Tone
      @0 C4 w
@track Control
  @clip Bend [0 - 4] | automation: clip(Line).Voice.pitch_bend
    @0 0ct curve=linear
    @4 400ct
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
}
