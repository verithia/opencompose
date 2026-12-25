//! MPE project settings and their mapping to OpenSynth patch params.
//!
//! Zones live in the project document so offline render and streaming playback
//! resolve the same channel layout. Live input settings are applied separately.

use std::collections::{HashMap, HashSet};

use oc_dsl::ast::{MpeConfig, MpeMemberRange, ParamValue, Project, Track};
use oc_synth::synth::{MpeConfig as SynthMpeConfig, PLUGIN_ID, validate_project_mpe_params};

/// The receiver's wheel sensitivity can differ from the authored interval
/// limit. OpenSynth uses one sensitivity for the entire patch, zones or not.
pub(crate) fn playback_receiver(
    project: &Project,
    track: &Track,
) -> Result<(f64, Option<MpeConfig>), String> {
    let preset = track
        .preset
        .as_deref()
        .and_then(|name| oc_dsl::preset::resolve_preset(&project.presets, name).ok());
    if preset.as_ref().is_some_and(|p| {
        p.source.as_deref() == Some("soundfont")
            || p.plugin.as_deref() == Some(oc_synth::sampler::PLUGIN_ID)
    }) {
        return Ok((oc_dsl::midi::DEFAULT_BEND_RANGE_SEMITONES, None));
    }
    // An engine override can follow the project zones in the parameter
    // list. Let OpenSynth apply the same ordered MPE settings as the patch,
    // without opening assets or measuring loudness during interpretation.
    let has_override = preset
        .iter()
        .flat_map(|p| &p.params)
        .chain(track.engine_params.iter().flatten())
        .any(|(key, _)| SynthMpeConfig::is_parameter(key));
    if has_override && oc_dsl::automation::track_uses_builtin_synth(project, track).unwrap_or(false)
    {
        let params = crate::preset::builtin_track_params_untrimmed(project, preset.as_ref(), track);
        if let Ok(config) = SynthMpeConfig::with_params(None, &params) {
            let zones = config.map(|config| MpeConfig {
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
            return Ok((
                zones.map_or(oc_dsl::midi::DEFAULT_BEND_RANGE_SEMITONES, |config| {
                    config.bend_range_semitones()
                }),
                zones,
            ));
        }
        validate_project_mpe_params(&params)
            .map_err(|error| format!("Track '{}': {error}", track.name))?;
    }
    let range = project.properties.mpe.map_or_else(
        || oc_dsl::preset::resolved_bend_range_semitones(preset.as_ref()),
        |config| config.bend_range_semitones(),
    );
    Ok((range, project.properties.mpe))
}

/// Validate affected OpenSynth presets and their track overrides before an edit
/// publishes. External state is checked at load where its endpoints are known.
pub fn validate_preset_mpe_edit(project: &Project, edited: &str) -> Result<(), String> {
    let mut children = HashMap::<&str, Vec<&str>>::new();
    let mut first_by_name = HashSet::with_capacity(project.presets.len());
    for definition in &project.presets {
        // Inheritance resolves a name through its first declaration.
        if first_by_name.insert(definition.name.as_str())
            && let Some(parent) = definition.extends.as_deref()
        {
            children.entry(parent).or_default().push(&definition.name);
        }
    }
    if !first_by_name.contains(edited) {
        return Ok(());
    }

    let mut affected_names = first_by_name;
    affected_names.clear();
    let mut affected = Vec::new();
    let mut pending = vec![edited];
    while let Some(name) = pending.pop() {
        if !affected_names.insert(name) {
            continue;
        }
        affected.push(name);
        if let Some(descendants) = children.remove(name) {
            pending.extend(descendants.into_iter().rev());
        }
    }

    let mut tracks_by_preset = HashMap::<&str, Vec<&Track>>::new();
    for track in &project.tracks {
        if let Some(name) = track.preset.as_deref()
            && affected_names.contains(name)
        {
            tracks_by_preset.entry(name).or_default().push(track);
        }
    }

    let project_mpe = patch_params(project);
    for name in affected {
        let preset = oc_dsl::preset::resolve_preset(&project.presets, name)?;
        if preset.plugin.as_deref() != Some(PLUGIN_ID) {
            continue;
        }
        let mut keyboard_params = preset.params.clone();
        keyboard_params.extend_from_slice(&project_mpe);
        validate_project_mpe_params(&keyboard_params)
            .map_err(|error| format!("Preset '{}': {error}", preset.name))?;
        for track in tracks_by_preset.remove(name).into_iter().flatten() {
            let params =
                crate::preset::builtin_track_params_untrimmed(project, Some(&preset), track);
            validate_project_mpe_params(&params)
                .map_err(|error| format!("Track '{}': {error}", track.name))?;
        }
    }
    Ok(())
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
