//! Check the built-in media used by the lowered playback lanes.

use std::{
    collections::{HashMap, HashSet},
    path::Path,
};

use oc_dsl::ast::Project;
use oc_synth::{
    sampler::{self, SamplePool, Sampler},
    synth::{self, PreparedSynthPatch},
};

/// A lane reports the preset that owns the failed media in the lowered score.
pub struct InstrumentMediaError {
    pub preset: Option<String>,
    pub cause: String,
}

/// Prepare instrument sources without rendering or starting an audio device.
/// Export and transport perform their own preparation and keep that PCM.
pub fn validate_instrument_media(
    score: &Project,
    root: Option<&Path>,
) -> Result<(), InstrumentMediaError> {
    let lanes = crate::source_lanes::plan(score).map_err(|cause| InstrumentMediaError {
        preset: None,
        cause,
    })?;
    let presets: HashMap<_, _> = score
        .presets
        .iter()
        .map(|preset| (&preset.name, preset))
        .collect();
    let mut checked = HashSet::new();
    let mut pool = SamplePool::default();
    let mut synth_assets = super::source_horizon::SynthAssets::default();
    for track in &lanes.tracks().tracks {
        let Some(preset) = track.preset.as_ref().and_then(|name| presets.get(name)) else {
            continue;
        };
        if track.engine_params.as_ref().is_none_or(Vec::is_empty) && !checked.insert(&preset.name) {
            continue;
        }
        let mut validate = || -> Result<(), String> {
            super::validate_builtin_preset(preset)?;
            match preset.plugin.as_deref() {
                Some(sampler::PLUGIN_ID) => {
                    let params =
                        crate::preset::builtin_track_params_untrimmed(score, Some(preset), track);
                    let patch = sampler::patch_from_params(&params, root)?;
                    let result = Sampler::from_patch_in(&patch, &mut pool);
                    super::builtin::finish_sample_preparation(&mut pool);
                    result?;
                }
                Some(synth::PLUGIN_ID) => {
                    let params =
                        crate::preset::builtin_track_params_untrimmed(score, Some(preset), track);
                    let patch = synth_assets.timing_patch(&params, &params, root, false)?;
                    let result = PreparedSynthPatch::try_new_in(patch, &mut pool);
                    super::builtin::finish_sample_preparation(&mut pool);
                    result.map_err(|error| error.to_string())?;
                }
                _ => {}
            }
            Ok(())
        };
        validate().map_err(|cause| InstrumentMediaError {
            preset: Some(preset.name.clone()),
            cause,
        })?;
    }
    Ok(())
}
