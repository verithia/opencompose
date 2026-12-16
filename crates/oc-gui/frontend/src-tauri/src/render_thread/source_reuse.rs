//! Reuse of prepared instruments across edits and track auditions.

use super::{
    Effect, InstrumentPath, ParamValue, Path, PresetDef, Project, RenderState, SmartSource,
};

pub(super) enum SourceReuse {
    Fresh,
    All,
    Dormant { lanes: Vec<bool>, swapped: bool },
}

impl SourceReuse {
    pub(super) fn keeps_dormant(&self, lane: usize) -> bool {
        matches!(self, Self::Dormant { lanes, .. } if lanes[lane])
    }

    pub(super) fn swap_dormant(&mut self, state: &mut RenderState, previous: &mut RenderState) {
        if let Self::Dormant { lanes, swapped } = self {
            for (lane, &keep) in lanes.iter().enumerate() {
                if keep {
                    std::mem::swap(&mut state.renderers[lane], &mut previous.renderers[lane]);
                    std::mem::swap(
                        &mut state.source_chains[lane],
                        &mut previous.source_chains[lane],
                    );
                }
            }
            *swapped = !*swapped;
        }
    }

    pub(super) fn rollback(&mut self, state: &mut RenderState, previous: &mut RenderState) {
        match self {
            Self::Fresh | Self::Dormant { swapped: false, .. } => {}
            Self::Dormant { swapped: true, .. } => self.swap_dormant(state, previous),
            Self::All => {
                previous.renderers = std::mem::take(&mut state.renderers);
                previous.source_chains = std::mem::take(&mut state.source_chains);
                previous.source_specs = std::mem::take(&mut state.source_specs);
                previous.deferred = state.deferred.take();
            }
        }
    }

    pub(super) fn restart(&self, state: &mut RenderState) {
        if matches!(self, Self::All) && !state.dsp_pristine {
            for source in &mut state.renderers {
                let reset = source.rewind();
                debug_assert!(reset, "engine-owned source declined its prepared restart");
            }
            for chain in &mut state.source_chains {
                chain.reset();
            }
            state.dsp_pristine = true;
        }
    }
}

/// Construction inputs in resolved lane order, including lane-specific presets.
#[derive(serde::Serialize)]
struct SourceSignature<'a> {
    presets: &'a [PresetDef],
    soundfont: &'a Path,
    resource_root: Option<&'a Path>,
    properties: &'a oc_dsl::ast::ProjectProperties,
    tracks: Vec<TrackSignature<'a>>,
    soundfont_patterns: Option<&'a [oc_dsl::ast::PatternDef]>,
}

#[derive(serde::Serialize)]
struct TrackSignature<'a> {
    name: &'a str,
    instrument: &'a InstrumentPath,
    preset: &'a Option<String>,
    engine: &'a Option<String>,
    engine_params: &'a Option<Vec<(String, ParamValue)>>,
    effects: &'a [Effect],
    performance: Option<&'a oc_dsl::performance::PerformanceTimeline>,
    gain_automation: &'a [oc_dsl::ast::GainAutomation],
    smart_disable: bool,
    silent: bool,
    soundfont_score: Option<&'a oc_dsl::ast::Track>,
}

fn source_signature(
    project: &Project,
    soundfont: &Path,
    resource_root: Option<&Path>,
    silent_lanes: &[bool],
) -> Option<Vec<u8>> {
    let project = oc_engine::block_source::prepare_project(project, resource_root).ok()?;
    let tracks: Vec<_> = project
        .tracks
        .iter()
        .zip(silent_lanes)
        .map(|(track, &silent)| {
            let preset = track
                .preset
                .as_ref()
                .and_then(|name| project.presets.iter().find(|preset| &preset.name == name));
            let uses_soundfont = !silent
                && preset.is_none_or(|preset| {
                    preset.plugin.is_none()
                        && preset
                            .source
                            .as_deref()
                            .is_none_or(|source| source == "soundfont")
                });
            TrackSignature {
                name: &track.name,
                instrument: &track.instrument,
                preset: &track.preset,
                engine: &track.engine,
                engine_params: &track.engine_params,
                effects: &track.effects,
                performance: track.performance.as_ref(),
                gain_automation: &track.gain_automation,
                smart_disable: track.mix.smart_disable,
                silent,
                soundfont_score: uses_soundfont.then_some(track),
            }
        })
        .collect();
    serde_json::to_vec(&SourceSignature {
        presets: &project.presets,
        soundfont,
        resource_root,
        properties: &project.properties,
        soundfont_patterns: tracks
            .iter()
            .any(|track| track.soundfont_score.is_some())
            .then_some(&project.patterns),
        tracks,
    })
    .ok()
}

impl RenderState {
    pub(super) fn plan_source_reuse(
        &mut self,
        project: &Project,
        source_project: &Project,
        silent_lanes: &[bool],
        previous: &mut Self,
    ) -> SourceReuse {
        self.source_signature = source_signature(
            source_project,
            &self.soundfont_path,
            self.root.as_deref(),
            silent_lanes,
        );
        let layout_matches = self.source_signature.is_some()
            && self.source_signature == previous.source_signature
            && self.source_tracks == previous.source_tracks
            && self.performance_events == previous.performance_events
            && previous.renderers.len() == source_project.tracks.len()
            && previous.pending_sources.is_empty()
            && !previous.processing_failed();
        if !layout_matches {
            return SourceReuse::Fresh;
        }
        let same_prepared_score = !previous
            .renderers
            .iter()
            .any(SmartSource::prepares_score_regions)
            || self.events == previous.events;
        let restartable = previous.deferred.is_none()
            && previous
                .renderers
                .iter()
                .all(SmartSource::can_restart_without_host)
            && source_project.tracks.iter().all(|track| {
                oc_engine::source_lanes::effects(project, track)
                    .iter()
                    .all(|effect| effect.effect_type.device_id().is_some())
            });
        if same_prepared_score && (previous.dsp_pristine || restartable) {
            self.renderers = std::mem::take(&mut previous.renderers);
            self.source_chains = std::mem::take(&mut previous.source_chains);
            self.source_specs = std::mem::take(&mut previous.source_specs);
            self.deferred = previous.deferred.take();
            self.dsp_pristine = previous.dsp_pristine;
            return SourceReuse::All;
        }
        if self.preview_timing.is_none()
            && previous.preview_timing.is_some()
            && !previous.playing
            && previous.deferred.is_none()
            && self.events == previous.events
        {
            let lanes: Vec<_> = (0..previous.renderers.len())
                .map(|lane| !previous.preview_keeps_lane(lane))
                .collect();
            if lanes.contains(&true) {
                return SourceReuse::Dormant {
                    lanes,
                    swapped: false,
                };
            }
        }
        SourceReuse::Fresh
    }
}
