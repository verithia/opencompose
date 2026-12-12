//! MPE project settings and their mapping to OpenSynth patch params.
//!
//! Zones live in the project document so offline render and streaming playback
//! resolve the same channel layout. Live input settings are applied separately.

use oc_dsl::ast::{MpeConfig, MpeMemberRange, ParamValue, Project, Track};

/// The receiver's wheel sensitivity can differ from the authored interval
/// limit. OpenSynth uses one sensitivity for the entire patch, zones or not.
pub(crate) fn playback_receiver(project: &Project, track: &Track) -> (f64, Option<MpeConfig>) {
    let preset = track
        .preset
        .as_deref()
        .and_then(|name| oc_dsl::preset::resolve_preset(&project.presets, name).ok());
    if preset.as_ref().is_some_and(|p| {
        p.source.as_deref() == Some("soundfont")
            || p.plugin.as_deref() == Some(oc_synth::sampler::PLUGIN_ID)
    }) {
        return (oc_dsl::midi::DEFAULT_BEND_RANGE_SEMITONES, None);
    }
    // An engine override can follow the project zones in the parameter
    // list. Let OpenSynth apply the same ordered MPE settings as the patch,
    // without opening assets or measuring loudness during interpretation.
    let mpe_param = |name: &str| name.starts_with("mpe.") || name.starts_with("mpe_");
    let has_override = preset
        .iter()
        .flat_map(|p| &p.params)
        .chain(track.engine_params.iter().flatten())
        .any(|(key, _)| mpe_param(key));
    if has_override && oc_dsl::automation::track_uses_builtin_synth(project, track).unwrap_or(false)
    {
        let mut params =
            crate::preset::builtin_track_params_untrimmed(project, preset.as_ref(), track);
        params.retain(|(key, _)| mpe_param(key));
        let mut patch = oc_synth::synth::SynthPatch::default();
        patch.apply_params(Some(&params));
        let zones = patch.mpe.map(|config| MpeConfig {
            lower: config.lower.map(|r| MpeMemberRange {
                first: r.first,
                last: r.last,
            }),
            upper: config.upper.map(|r| MpeMemberRange {
                first: r.first,
                last: r.last,
            }),
            bend_range: config.bend_range,
        });
        return (
            zones.map_or(oc_dsl::midi::DEFAULT_BEND_RANGE_SEMITONES, |config| {
                config.bend_range_semitones()
            }),
            zones,
        );
    }
    let range = project.properties.mpe.map_or_else(
        || oc_dsl::preset::resolved_bend_range_semitones(preset.as_ref()),
        |config| config.bend_range_semitones(),
    );
    (range, project.properties.mpe)
}

/// Patch params shared by every OpenSynth instance built from a project.
pub fn patch_params(project: &Project) -> Vec<(String, ParamValue)> {
    let Some(config) = project.properties.mpe else {
        return Vec::new();
    };
    let mut params = Vec::with_capacity(5);
    if let Some(range) = config.lower {
        params.push((
            "mpe.lower_first".to_string(),
            ParamValue::Number(range.first as f64),
        ));
        params.push((
            "mpe.lower_last".to_string(),
            ParamValue::Number(range.last as f64),
        ));
    }
    if let Some(range) = config.upper {
        params.push((
            "mpe.upper_first".to_string(),
            ParamValue::Number(range.first as f64),
        ));
        params.push((
            "mpe.upper_last".to_string(),
            ParamValue::Number(range.last as f64),
        ));
    }
    params.push((
        "mpe.bend_range".to_string(),
        ParamValue::Number(config.bend_range_semitones()),
    ));
    params
}
