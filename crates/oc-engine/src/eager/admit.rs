//! Bound score expansion and preparation before invoking the range renderer.

use std::collections::HashMap;
use std::fmt::Write;

use oc_dsl::ast::{
    Effect, EffectType, LaneMode, NoteEvent, ParamValue, PatternDef, PresetDef, Project,
};

use super::{EagerInput, EagerTarget};
use crate::render_cache::RangeRenderRequest;
use crate::render_memory::{MetadataBudget, PcmBudget};

pub(super) const PCM_BYTES: usize = 96 * 1024 * 1024;
const MAX_PROJECT_BYTES: usize = 4 * 1024 * 1024;
// Playback IR includes source tracks and per-row buses that the authored
// project does not expose as mixer channels.
const MAX_TRACKS: usize = 128;
const MAX_LANES: usize = 192;
const MAX_BUSES: usize = 128;
const MAX_PRESETS: usize = 96;
const MAX_PATTERNS: usize = 96;
const MAX_EVENTS: usize = 8192;
const MAX_ROUTES: usize = 512;
const MAX_INSERTS: usize = 96;
const MAX_SOURCE_INSERTS: usize = 128;
const MAX_AUTOMATION_POINTS: usize = 4096;
const MAX_AUDIO_CLIPS: usize = 128;
const MAX_CLIP_STREAM_LANES: usize = 8;
const MAX_CLIP_STREAM_PRESETS: usize = 8;
const MAX_CLIP_STREAM_BUSES: usize = 8;
// Clip placement, source horizons and graph admission use the same timing map.
// Bound their aggregate clock construction before any of those passes run.
const MAX_CLOCK_POINTS: usize = 256;
const PREPARATION_BYTES: usize = 64 * 1024 * 1024;
const CURSOR_BEFORE_MILLIS: u64 = 250;
const CURSOR_AFTER_MILLIS: u64 = 750;
const MAX_WINDOW_SECONDS: u64 = 4;
const MAX_CURSOR_SECONDS: u64 = 20 * 60;

pub(super) fn window(sample_rate: u32, target: EagerTarget) -> Option<RangeRenderRequest> {
    if !(8_000..=48_000).contains(&sample_rate) {
        return None;
    }
    let rate = u64::from(sample_rate);
    let latest_start = rate * MAX_CURSOR_SECONDS;
    let (start_sample, end_sample) = match target {
        EagerTarget::Cursor(cursor) if cursor <= latest_start => (
            cursor.saturating_sub(rate * CURSOR_BEFORE_MILLIS / 1000),
            cursor + rate * CURSOR_AFTER_MILLIS / 1000,
        ),
        EagerTarget::Range {
            start_sample,
            end_sample,
        } if start_sample <= latest_start => {
            let length = end_sample.checked_sub(start_sample)?;
            if length == 0 || length > rate * MAX_WINDOW_SECONDS {
                return None;
            }
            (start_sample, end_sample)
        }
        _ => return None,
    };
    Some(RangeRenderRequest {
        start_sample,
        end_sample,
        tracks: None,
        stems: false,
    })
}

pub(super) fn can_read(input: &EagerInput, request: &RangeRenderRequest) -> bool {
    !request.stems
        && request.tracks.is_none()
        && request
            .end_sample
            .checked_sub(request.start_sample)
            .is_some_and(|frames| {
                frames > 0 && frames <= u64::from(input.sample_rate) * MAX_WINDOW_SECONDS
            })
}

fn parameters(params: &[(String, ParamValue)], kit: bool) -> bool {
    params.iter().all(|(key, value)| match value {
        ParamValue::String(text) => {
            kit && text.len() <= 4096
                && ((key.starts_with("layer.") && key.ends_with(".sample"))
                    || (key.starts_with("pad.") && key.ends_with(".voice")))
        }
        ParamValue::Array(values) => values.len() <= 128 && values.iter().all(|v| v.is_finite()),
        value => value.as_f64().is_none_or(f64::is_finite),
    })
}

fn native_preset(preset: &PresetDef) -> bool {
    matches!(
        (preset.source.as_deref(), preset.plugin.as_deref()),
        (None | Some("soundfont"), None)
            | (
                Some("builtin"),
                Some(
                    oc_synth::synth::PLUGIN_ID | oc_synth::drumkit::PLUGIN_ID | "builtin.test_tone"
                )
            )
    ) && preset.file.is_none()
        && preset.state.is_none()
        && preset.patch.is_none()
        && preset.create_from.is_none()
        && preset.extends.is_none()
        && parameters(
            &preset.params,
            preset.plugin.as_deref() == Some(oc_synth::drumkit::PLUGIN_ID),
        )
}

fn bounded_notes(events: &[NoteEvent]) -> bool {
    // Per-note modulation or discrete glissandi may generate more work than
    // the number of written notes. Leave those programs on the ordinary path.
    events.iter().all(|note| {
        note.vibrato.is_none()
            && note.expression.is_none()
            && note.pitch_bend.is_none()
            && note.modifiers.iter().all(|(key, _)| key == "rest")
    })
}

fn pattern_events(pattern: &PatternDef) -> usize {
    pattern.events.len()
        + pattern.hits.len() * 4
        + (pattern.pedals.len() + pattern.controllers.len()) * 16
        + pattern.hairpins.len()
}

#[derive(Default)]
struct GraphScratch {
    state_frames: usize,
    latency_frames: usize,
    keyed: usize,
}

impl GraphScratch {
    fn charge(&mut self, effect: &Effect, rate: usize, automated: bool) {
        // Reserve device and routing state independently of the render buffers.
        // Stereo-equivalent frames include both networks of the FDN reverb.
        self.state_frames += match effect.effect_type {
            EffectType::ReverbFdn => rate * 8,
            EffectType::Delay | EffectType::Reverb => rate * 2 + 512,
            EffectType::Chorus => rate / 4 + 512,
            _ => rate / 16 + 512,
        };
        self.latency_frames += match effect.effect_type {
            EffectType::Compression
                if automated || effect.params.iter().any(|(key, _)| key == "lookahead") =>
            {
                rate / 32 + 128
            }
            EffectType::Limiter => rate / 32 + 128,
            EffectType::Saturator => 64,
            _ => 0,
        };
        self.keyed += usize::from(effect.sidechain_source.is_some());
    }

    fn fits(&self, paths: usize) -> bool {
        let mut budget = PcmBudget::with_limit(PREPARATION_BYTES);
        budget.stereo(self.state_frames, 2).is_ok()
            && budget
                .stereo(self.latency_frames, paths + self.keyed * 2)
                .is_ok()
    }
}

/// Bound structural comparisons against a retained audition before indexing or
/// serializing the new score. The debug writer stops as soon as it exceeds the cap.
pub(crate) fn bounded_score_witness(project: &Project) -> bool {
    !project.tracks.is_empty()
        && project.tracks.len() <= MAX_TRACKS
        && project.buses.len() <= MAX_BUSES
        && project.presets.len() <= MAX_PRESETS
        && project.patterns.len() <= MAX_PATTERNS
        && project
            .properties
            .tempo_map
            .len()
            .saturating_add(project.properties.time_sig_map.len())
            <= MAX_CLOCK_POINTS
        && write!(MetadataBudget(MAX_PROJECT_BYTES), "{project:?}").is_ok()
}

pub(super) fn project(input: &EagerInput) -> bool {
    input.pre_roll_seconds == 0.0
        && input.soundfont.as_os_str().len() <= 4096
        && input
            .resource_root
            .as_ref()
            .is_none_or(|path| path.as_os_str().len() <= 4096)
        && score(&input.project, input.sample_rate, MAX_LANES)
}

pub(super) fn clip_stream(
    project: &mut Project,
    sample_rate: u32,
    mut ready_trim: impl FnMut(&PresetDef) -> Option<f64>,
) -> bool {
    if project.tracks.len() > MAX_CLIP_STREAM_LANES
        || project.presets.len() > MAX_CLIP_STREAM_PRESETS
        || project.buses.len() > MAX_CLIP_STREAM_BUSES
        || !project.sections.is_empty()
        || !score(project, sample_rate, MAX_CLIP_STREAM_LANES)
        || project
            .presets
            .iter()
            .any(|preset| preset.source.as_deref() != Some("builtin"))
        || oc_dsl::media::declarations(project)
            .iter()
            .any(|declaration| {
                !matches!(
                    declaration.subject.owner,
                    oc_dsl::source_map::SourceOwner::AudioClip(_)
                )
            })
    {
        return false;
    }

    let Ok(lanes) = crate::source_lanes::plan(project) else {
        return false;
    };
    let trim_param = crate::loudness::TRIM_PARAM;
    let mut needs_trim = [false; MAX_CLIP_STREAM_PRESETS];
    for (lane, &owner) in lanes.tracks().tracks.iter().zip(&lanes.targets) {
        if lane.preset.is_none()
            && crate::render_cache::is_direct_audio_clip_track(&project.tracks[owner])
        {
            continue;
        }
        let Some(index) = project
            .presets
            .iter()
            .position(|preset| Some(preset.name.as_str()) == lane.preset.as_deref())
        else {
            // A split lane can inherit an empty preset and open the GM bank.
            return false;
        };
        let preset = &project.presets[index];
        if preset.plugin.as_deref() == Some(oc_synth::synth::PLUGIN_ID)
            && !preset
                .params
                .iter()
                .chain(lane.engine_params.iter().flatten())
                .any(|(key, _)| key == trim_param)
        {
            needs_trim[index] = true;
        }
    }

    let mut trims = [None; MAX_CLIP_STREAM_PRESETS];
    for (index, preset) in project.presets.iter().enumerate() {
        if needs_trim[index] {
            let Some(trim) = ready_trim(preset) else {
                return false;
            };
            trims[index] = Some(trim);
        }
    }
    for (preset, trim) in project.presets.iter_mut().zip(trims) {
        if let Some(trim) = trim {
            // Pin even a unity trim so a later eviction cannot start a probe.
            preset
                .params
                .push((trim_param.into(), ParamValue::Number(trim)));
        }
    }
    true
}

fn score(project: &Project, sample_rate: u32, max_lanes: usize) -> bool {
    let properties = &project.properties;
    if !(8_000..=48_000).contains(&sample_rate)
        || project.sections.len() > 8
        || project
            .sections
            .iter()
            .any(|section| section.repeat.is_some_and(|repeat| repeat > 1))
        || !properties.vocal_tunes.is_empty()
        || !properties.vocal_harmonies.is_empty()
        || !properties.control_sources.is_empty()
        || !properties.control_links.is_empty()
        || !bounded_score_witness(project)
        || !project.presets.iter().all(native_preset)
    {
        return false;
    }

    if !oc_dsl::media::inserts(project)
        .enumerate()
        .all(|(index, effect)| {
            // These processors have bounded state at the admitted sample rate.
            // Their actual history and graph allocation are gated by the pass.
            index < MAX_INSERTS
                && matches!(
                    effect.effect_type,
                    EffectType::Gain
                        | EffectType::Eq
                        | EffectType::Compression
                        | EffectType::Delay
                        | EffectType::Reverb
                        | EffectType::ReverbFdn
                        | EffectType::Chorus
                        | EffectType::Phaser
                        | EffectType::Limiter
                        | EffectType::Saturator
                        | EffectType::StereoWidth
                        | EffectType::StereoMatrix
                )
                && parameters(&effect.params, false)
        })
    {
        return false;
    }

    let presets: HashMap<_, _> = project
        .presets
        .iter()
        .map(|p| (p.name.as_str(), p))
        .collect();
    let patterns: HashMap<_, _> = project
        .patterns
        .iter()
        .map(|p| (p.name.as_str(), p))
        .collect();
    if presets.len() != project.presets.len() || patterns.len() != project.patterns.len() {
        return false;
    }
    let mut routes = 0;
    let mut lanes = 0;
    let mut events = 0;
    let mut source_inserts = 0;
    let mut automation = 0;
    let mut gain_points = 0;
    let mut audio_clips = 0;
    let rate = sample_rate as usize;
    let automated = project.tracks.iter().any(|track| {
        track
            .clips
            .automation_lanes()
            .any(|lane| lane.effect_lane().is_some())
    }) || project.buses.iter().any(|bus| !bus.automation.is_empty())
        || project
            .master
            .as_ref()
            .is_some_and(|master| !master.automation.is_empty());
    let mut scratch = GraphScratch::default();
    for effect in oc_dsl::media::inserts(project) {
        scratch.charge(effect, rate, automated);
    }

    let mut add_automation = |lane: &oc_dsl::ast::AutomationLane| {
        automation += lane.points.len();
        lane.mode == LaneMode::Envelope && !lane.continuous_pitch
    };
    for track in &project.tracks {
        let preset = match track.preset.as_deref() {
            Some(name) => match presets.get(name) {
                Some(preset) => Some(*preset),
                None => return false,
            },
            None => None,
        };
        let kit = preset.is_some_and(|p| p.plugin.as_deref() == Some(oc_synth::drumkit::PLUGIN_ID));
        let clip_count = track.audio_clips().count();
        audio_clips += clip_count;
        if track.performance.is_some()
            || audio_clips > MAX_AUDIO_CLIPS
            || (clip_count != 0 && !crate::render_cache::is_direct_audio_clip_track(track))
            || track
                .audio_clips()
                .any(|clip| clip.track != track.name || clip.file.len() > 4096)
            || track.output_port.is_some()
            || track.output_pair.is_some()
            || track.mix.sends.iter().any(|send| send.source.is_some())
            || track.mix.latency_offset.unsigned_abs() > sample_rate / 10
            || track
                .engine_params
                .as_ref()
                .is_some_and(|params| !parameters(params, kit))
            || !track.clips.automation_lanes().all(&mut add_automation)
        {
            return false;
        }

        routes += track.mix.sends.len() + track.input_routes.len();
        gain_points += track
            .gain_automation
            .iter()
            .map(|lane| lane.points.len())
            .sum::<usize>();
        gain_points += track
            .audio_clips()
            .map(|clip| clip.gain_envelope.len())
            .sum::<usize>();
        lanes += 1;
        if let Some(preset) = preset {
            source_inserts += preset.effects.len();
            for effect in &preset.effects {
                scratch.charge(effect, rate, automated);
            }
        }
        for phrase in &track.phrases {
            if !bounded_notes(&phrase.events) {
                return false;
            }
            events += phrase.events.len()
                + (phrase.pedals.len() + phrase.controllers.len()) * 16
                + phrase.hairpins.len();
        }
        for pattern in &track.patterns {
            events += (pattern.hits.len() * 4 + pattern.controllers.len() * 16)
                .saturating_mul(pattern.repeat as usize);
            if pattern.repeat > 8 || events > MAX_EVENTS {
                return false;
            }
        }
        let mut add_pattern = |pattern: &PatternDef| {
            let source = pattern
                .preset
                .as_deref()
                .and_then(|name| presets.get(name).copied())
                .or(preset);
            lanes += 1;
            events += pattern_events(pattern);
            let source_effects = source.map_or(&[][..], |preset| preset.effects.as_slice());
            source_inserts += source_effects.len() + pattern.effects.len();
            for effect in source_effects.iter().chain(&pattern.effects) {
                scratch.charge(effect, rate, automated);
            }
            lanes <= max_lanes && events <= MAX_EVENTS && bounded_notes(&pattern.events)
        };
        if !track.inline_patterns.iter().all(&mut add_pattern)
            || !track.pattern_clips().all(|clip| {
                clip.loop_quarters == 0.0
                    && patterns
                        .get(clip.pattern.as_str())
                        .is_some_and(|pattern| add_pattern(pattern))
            })
        {
            return false;
        }
    }

    for bus in &project.buses {
        routes += bus.route_entries.len() + bus.input_routes.len();
        gain_points += bus
            .gain_automation
            .iter()
            .map(|lane| lane.points.len())
            .sum::<usize>();
        if !bus.automation.iter().all(&mut add_automation) {
            return false;
        }
    }
    if let Some(master) = &project.master {
        routes += master.input_routes.len();
        gain_points += master
            .gain_automation
            .iter()
            .map(|lane| lane.points.len())
            .sum::<usize>();
        if !master.automation.iter().all(&mut add_automation) {
            return false;
        }
    }

    routes <= MAX_ROUTES
        && lanes <= max_lanes
        && events <= MAX_EVENTS
        && source_inserts <= MAX_SOURCE_INSERTS
        && automation + gain_points <= MAX_AUTOMATION_POINTS
        && scratch.fits(routes + project.tracks.len() + project.buses.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use oc_dsl::ast::{BarBeat, TempoPoint, TimeSigPoint};

    #[test]
    fn clip_stream_requires_native_sources_after_lane_splitting() {
        let mut project = oc_dsl::parse(
            r#"@project
@preset tone | source: builtin, plugin: "builtin.test_tone"
@pattern notes | preset: tone
  events:
    C4 q
@track t | instrument: synth/lead
  clip: notes [1:1 - 2:1]
"#,
        )
        .unwrap();
        project.tracks[0].preset = None;
        assert!(clip_stream(
            &mut project,
            8_000,
            crate::loudness::ready_native_trim
        ));

        let mut implicit = project.clone();
        implicit.patterns[0].preset = None;
        assert!(!clip_stream(
            &mut implicit,
            8_000,
            crate::loudness::ready_native_trim
        ));

        let placement = project.tracks[0].pattern_clips().next().unwrap().clone();
        for _ in 0..MAX_CLIP_STREAM_LANES {
            project.tracks[0].push_pattern_clip(placement.clone());
        }
        assert!(!clip_stream(
            &mut project,
            8_000,
            crate::loudness::ready_native_trim
        ));
    }

    #[test]
    fn clip_stream_refuses_kit_sample_media() {
        let mut project = oc_dsl::parse(
            r#"@project
@kit hits
  pad kick | note: C2, voice: kick
@track drums | preset: hits, instrument: drums/drumkit
  @phrase p [1:1 - 2:1]
    C2 q
"#,
        )
        .unwrap();
        assert!(clip_stream(
            &mut project,
            8_000,
            crate::loudness::ready_native_trim
        ));
        project.presets[0].params.push((
            "layer.kick.0.sample".into(),
            ParamValue::String("kick.wav".into()),
        ));
        assert!(!clip_stream(
            &mut project,
            8_000,
            crate::loudness::ready_native_trim
        ));
    }

    #[test]
    fn clip_stream_pins_only_ready_trims_and_preserves_overrides() {
        let mut project = oc_dsl::parse(
            r#"@project
@preset first | source: builtin, plugin: "builtin.open_synth"
@preset second | source: builtin, plugin: "builtin.open_synth"
@track a | preset: first, instrument: synth/lead
  @phrase p [1:1 - 2:1]
    C4 q
@track b | preset: second, instrument: synth/lead
  @phrase p [1:1 - 2:1]
    E4 q
"#,
        )
        .unwrap();
        let original = project.clone();
        let ready_trim = |preset: &PresetDef| (preset.name == "first").then_some(-3.0);
        assert!(!clip_stream(&mut project, 8_000, ready_trim));
        assert_eq!(project, original);

        let trim_param = crate::loudness::TRIM_PARAM;
        project.tracks[1].engine_params = Some(vec![(trim_param.into(), ParamValue::Number(2.0))]);
        assert!(clip_stream(&mut project, 8_000, ready_trim));
        assert!(clip_stream(
            &mut project,
            8_000,
            crate::loudness::ready_native_trim
        ));
        assert_eq!(project.presets[1].params, original.presets[1].params);
        for (index, expected_trim) in [(0, -3.0_f64), (1, 2.0_f64)] {
            let params = crate::preset::builtin_track_params_at(
                &project,
                Some(&project.presets[index]),
                &project.tracks[index],
                None,
            );
            let patch = oc_synth::synth::load_project_patch(&params, None).unwrap();
            assert_eq!(patch.loudness_gain, 10.0_f64.powf(expected_trim / 20.0));
        }
    }

    #[test]
    fn score_admission_bounds_the_combined_timing_maps() {
        let mut project =
            oc_dsl::parse("@project\n@track lead | instrument: synth/lead_square\n").unwrap();
        let tempo = |bar| TempoPoint {
            position: BarBeat::new(bar, 1, 0),
            offset_quarters: 0.0,
            bpm: 100.0,
        };
        project.properties.tempo_map = (2..=129).map(tempo).collect();
        project.properties.time_sig_map = (2..=129)
            .map(|bar| TimeSigPoint {
                position: BarBeat::new(bar, 1, 0),
                numerator: 3,
                denominator: 4,
            })
            .collect();
        assert!(bounded_score_witness(&project));
        project.properties.tempo_map.push(tempo(130));
        assert!(!bounded_score_witness(&project));
    }
}
