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
    let project = &input.project;
    let properties = &project.properties;
    if !(8_000..=48_000).contains(&input.sample_rate)
        || input.pre_roll_seconds != 0.0
        || input.soundfont.as_os_str().len() > 4096
        || input
            .resource_root
            .as_ref()
            .is_some_and(|path| path.as_os_str().len() > 4096)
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
    let rate = input.sample_rate as usize;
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
            || track.mix.latency_offset.unsigned_abs() > input.sample_rate / 10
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
            lanes <= MAX_LANES && events <= MAX_EVENTS && bounded_notes(&pattern.events)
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
        && lanes <= MAX_LANES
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
