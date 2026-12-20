//! Construction of one source lane: its instrument and its lane effect chain.
//!
//! A full load, a hot-added lane and a lane loaded in the background all build
//! a lane the same way, so they share this one constructor.

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use oc_dsl::ast::{EffectType, ParamValue, PresetDef, Project, Track};
use oc_engine::block_source::{
    BlockSource, PerformanceSourcePreparation, SmartSource, StreamingSourceAssets,
};
use oc_engine::graph::EffectChain;
use oc_engine::interpret::{MidiEvent, MidiMessage};
use oc_engine::render_parallel::RenderWorkerOptions;
use oc_engine::soundfont::SoundFontScoreScope;
use oc_synth::performance::ScheduledCommand;

use super::LaneSpec;

/// Only an independent score source can move ahead of ordered host work.
pub(super) fn can_stage_sf3(track: &Track, preset: Option<&PresetDef>, fallback: &Path) -> bool {
    track.performance.is_none()
        && oc_engine::soundfont::can_stage_streaming_sf3(preset, fallback)
        && !track
            .effects
            .iter()
            .chain(preset.into_iter().flat_map(|preset| &preset.effects))
            .any(|effect| matches!(effect.effect_type, EffectType::Plugin(_)))
}

/// What one lane is built from.
pub(crate) struct LaneInput<'a> {
    pub assets: &'a mut StreamingSourceAssets,
    /// The resolved project the lane belongs to.
    pub project: &'a Project,
    pub preset_definitions: &'a [PresetDef],
    /// The lane's own track, with its mix neutralised for source rendering.
    pub track: &'a Track,
    pub preset: Option<&'a PresetDef>,
    pub soundfont_path: &'a Path,
    pub sample_rate: u32,
    pub root: Option<&'a Path>,
    /// The lane's score, in time order.
    pub events: &'a [&'a MidiMessage],
    /// The lane has audio clips or MIDI output and needs no instrument.
    pub silent: bool,
    pub score_scope: SoundFontScoreScope,
    /// Scheduled commands when the lane is a live performance.
    pub performance: Option<&'a [ScheduledCommand]>,
    pub workers: RenderWorkerOptions,
    pub instantiations: &'a AtomicU64,
}

/// Score setup must be at the origin to remain valid through seek and loop chase.
pub(super) fn setup_is_at_origin<'a>(mut events: impl Iterator<Item = &'a MidiEvent>) -> bool {
    events.all(|event| {
        event.time_samples == 0
            || !matches!(
                event.event,
                MidiMessage::ProgramChange { .. }
                    | MidiMessage::ControlChange {
                        controller: 0 | 32,
                        ..
                    }
            )
    })
}

/// A lane ready to render.
pub(crate) struct Lane {
    pub source: SmartSource,
    pub chain: EffectChain,
    pub spec: LaneSpec,
}

/// A source prepared while the native trim workers are active. Defer its
/// admission, including its error, until the ordered lane build.
pub(super) struct PreparedInstrument {
    params: Vec<(String, ParamValue)>,
    source: Result<BlockSource, String>,
}

/// Build one lane's effect chain and instrument.
pub(crate) fn build_lane(input: LaneInput<'_>) -> Result<Lane, String> {
    build_lane_with_instrument(input, None)
}

pub(super) fn prepare_instrument(input: LaneInput<'_>) -> PreparedInstrument {
    let params = effective_params(&input);
    let source = create_source(input, &params);
    PreparedInstrument { params, source }
}

fn effective_params(input: &LaneInput<'_>) -> Vec<(String, ParamValue)> {
    oc_engine::preset::builtin_track_params_at(input.project, input.preset, input.track, input.root)
}

pub(super) fn build_lane_with_instrument(
    input: LaneInput<'_>,
    prepared: Option<PreparedInstrument>,
) -> Result<Lane, String> {
    let LaneInput {
        project,
        track,
        preset,
        sample_rate,
        root,
        performance,
        silent,
        instantiations,
        ..
    } = input;
    let (params, prepared) = match prepared {
        Some(prepared) => (prepared.params, Some(prepared.source)),
        None => (effective_params(&input), None),
    };
    let mut chain =
        oc_engine::source_lanes::effect_chain_with_resources(project, track, sample_rate, root)?;
    // Lane effects run on the streaming path, so their hosted plugins
    // participate in the idle gate.
    chain.set_streaming_idle_gate(true);
    if !silent {
        instantiations.fetch_add(1, Ordering::Relaxed);
    }
    let mut source = prepared.unwrap_or_else(|| create_source(input, &params))?;
    // A lane is built at frame zero; one that joins later moves its clock
    // when it is admitted.
    source.install_hairpin_layers(preset, project, track, &project.properties, 0)?;
    Ok(Lane {
        source: SmartSource::new(source, sample_rate, track.mix.smart_disable),
        chain,
        spec: LaneSpec {
            preset: preset.cloned(),
            params,
            performance: performance.is_some(),
            smart_disable: track.mix.smart_disable,
        },
    })
}

fn create_source(
    input: LaneInput<'_>,
    params: &Vec<(String, ParamValue)>,
) -> Result<BlockSource, String> {
    let LaneInput {
        assets,
        project,
        preset_definitions,
        track,
        preset,
        soundfont_path,
        sample_rate,
        root,
        events,
        silent,
        score_scope,
        performance,
        workers,
        ..
    } = input;
    if silent {
        return Ok(BlockSource::Silent);
    }
    match performance {
        Some(commands)
            if let Some(preset) = preset
                && preset.source.as_deref() == Some("vst3") =>
        {
            BlockSource::new_streaming_vst3_performance(
                preset_definitions,
                preset,
                track,
                sample_rate,
                project.properties.tempo,
                commands,
                root,
            )
        }
        Some(commands) => BlockSource::new_performance(
            preset,
            params,
            soundfont_path,
            sample_rate,
            project.properties.tempo,
            PerformanceSourcePreparation {
                assets,
                commands,
                workers,
            },
            root,
        ),
        None if let Some(preset) = preset
            && (preset.source.as_deref() == Some("vst3")
                || (preset.source.as_deref() == Some("sample")
                    && preset.plugin.as_deref() == Some("sfizz"))) =>
        {
            BlockSource::new_streaming_vst3(
                preset_definitions,
                preset,
                Some(track),
                sample_rate,
                root,
            )
        }
        None => {
            let soundfont_scope = if score_scope == SoundFontScoreScope::Fixed
                && !oc_dsl::dynamics::track_has_hairpins(project, track)
            {
                SoundFontScoreScope::Fixed
            } else {
                SoundFontScoreScope::Open
            };
            BlockSource::new_streaming(
                preset,
                params,
                soundfont_path,
                sample_rate,
                project.properties.tempo,
                root,
                oc_engine::block_source::StreamingSourcePreparation {
                    events,
                    workers,
                    assets,
                }
                .with_soundfont_score_scope(soundfont_scope),
            )
        }
    }
    .map_err(|error| format!("Failed to create source for {}: {error}", track.name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use oc_dsl::ast::Effect;

    #[test]
    fn sf3_staging_excludes_hosted_source_inserts() {
        let mut project = oc_dsl::parse(
            "@project\n@preset tone\n  source: soundfont\n@track keys | preset: tone, instrument: piano/acoustic_grand\n",
        )
        .unwrap();
        let font = Path::new("fixture.sf3");
        assert!(can_stage_sf3(
            &project.tracks[0],
            Some(&project.presets[0]),
            font
        ));
        let hosted = Effect {
            label: None,
            effect_type: EffectType::Plugin("vst3.fixture".into()),
            params: Vec::new(),
            bypass: true,
            sidechain_source: None,
        };
        project.presets[0].effects.push(hosted.clone());
        assert!(!can_stage_sf3(
            &project.tracks[0],
            Some(&project.presets[0]),
            font
        ));
        project.presets[0].effects.clear();
        project.tracks[0].effects.push(hosted);
        assert!(!can_stage_sf3(
            &project.tracks[0],
            Some(&project.presets[0]),
            font
        ));
    }

    #[test]
    fn staged_soundfont_is_admitted_without_recreating_its_source() {
        let project =
            oc_dsl::parse("@project\n@track keys | instrument: piano/acoustic_grand\n").unwrap();
        let font = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../oc-engine/tests/fixtures/minimal-test.sf2");
        let root = tempfile::tempdir().unwrap();
        let missing = root.path().join("missing.sf3");
        let instantiations = AtomicU64::new(0);
        let lane_input = |assets, soundfont_path| LaneInput {
            assets,
            project: &project,
            preset_definitions: &[],
            track: &project.tracks[0],
            preset: None,
            soundfont_path,
            sample_rate: 48_000,
            root: None,
            events: &[],
            silent: false,
            score_scope: SoundFontScoreScope::Open,
            performance: None,
            workers: RenderWorkerOptions::default(),
            instantiations: &instantiations,
        };
        let mut preparation_assets = StreamingSourceAssets::default();
        let staged = prepare_instrument(lane_input(&mut preparation_assets, &font));
        assert_eq!(instantiations.load(Ordering::Relaxed), 0);
        let mut admission_assets = StreamingSourceAssets::default();
        let lane =
            build_lane_with_instrument(lane_input(&mut admission_assets, &missing), Some(staged))
                .expect("admission reuses the already prepared source");
        assert!(lane.source.prepares_score_regions());
        assert_eq!(instantiations.load(Ordering::Relaxed), 1);
    }
}
