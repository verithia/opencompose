//! Preset and project-state import mapped onto OpenSynth patch types.

pub mod foreign_preset;

pub use foreign_preset::ForeignPreset;

use oc_dsl::ast::ParamValue;
use oc_synth_core::sampler::decode_convolution_impulse;
use oc_synth_core::synth::{
    CustomWavetable, MpeConfig, MpeConfigError, SynthFxType, SynthPatch, document,
};
use std::sync::Arc;

pub use oc_device_schema::synth::{PROJECT_ASSET_KEYS, is_project_asset_key};

fn parse_fx_ir_slot(key: &str) -> Option<usize> {
    oc_device_schema::synth::parse_fx_key(key)
        .and_then(|(slot, field)| (field == "ir_file").then_some(slot - 1))
}

/// Resolve one preset asset against the project directory.
///
/// A relative asset needs the directory that holds the project; an absolute
/// path is used as written. The refusal names the resolved path, so a project
/// separated from its assets reports where the load looked.
fn resolve_asset_path(
    value: &ParamValue,
    root: Option<&std::path::Path>,
) -> Result<std::path::PathBuf, String> {
    let ParamValue::String(text) = value else {
        return Err("Invalid synth resource path".into());
    };
    let path = std::path::PathBuf::from(text);
    Ok(if path.is_absolute() {
        path
    } else {
        root.ok_or("Relative synth asset requires a saved project directory")?
            .join(path)
    })
}

fn asset_path(
    value: &ParamValue,
    root: Option<&std::path::Path>,
) -> Result<std::path::PathBuf, String> {
    let resolved = resolve_asset_path(value, root)?;
    if !resolved.is_file() {
        return Err(format!("Synth asset not found: {}", resolved.display()));
    }
    Ok(resolved)
}

/// Anchor the effective OpenSynth asset references before a preset leaves its
/// project.
pub fn anchor_project_patch_assets(
    params: &mut [(String, ParamValue)],
    root: Option<&std::path::Path>,
) -> Result<(), String> {
    let mut anchored = Vec::new();
    let mut targets: Vec<(usize, &str)> = Vec::new();
    let has_serum_file = params.iter().any(|(name, _)| name == "serum_file");
    for key in PROJECT_ASSET_KEYS {
        // Match `load_patch_assets`: ignore orphan `serum_root` when no
        // `serum_file` is present, and resolve `wavetable.file` /
        // `osc.a.wavetable_file` as one combined last-assignment slot.
        if matches!(key, "wavetable.file" | "osc.a.wavetable_file") {
            continue;
        }
        if key == "serum_root" && !has_serum_file {
            continue;
        }
        if let Some(index) = params.iter().rposition(|(name, _)| name == key) {
            targets.push((index, key));
        }
    }
    if let Some(index) = params
        .iter()
        .rposition(|(name, _)| matches!(name.as_str(), "wavetable.file" | "osc.a.wavetable_file"))
    {
        targets.push((index, "osc.a.wavetable_file"));
    }
    for slot in 0..oc_synth_core::synth::fx::MAX_SYNTH_FX {
        if let Some(index) = params
            .iter()
            .rposition(|(name, _)| parse_fx_ir_slot(name) == Some(slot))
        {
            targets.push((index, "ir_file"));
        }
    }
    for (index, key) in targets {
        let value = &params[index].1;
        let path = if key == "serum_root" {
            let path = resolve_asset_path(value, root)?;
            if !path.is_dir() {
                return Err(format!(
                    "Synth content directory not found: {}",
                    path.display()
                ));
            }
            path
        } else {
            asset_path(value, root)?
        };
        let absolute = std::path::absolute(&path)
            .map_err(|error| format!("Cannot resolve synth asset {}: {error}", path.display()))?;
        let text = absolute
            .to_str()
            .ok_or("Synth resource path is not UTF-8")?;
        anchored.push((index, ParamValue::String(text.to_owned())));
    }
    for (index, value) in anchored {
        params[index].1 = value;
    }
    Ok(())
}

/// A legacy library patch can lack the project directory for one of its paths.
pub fn has_relative_project_patch_assets(params: &[(String, ParamValue)]) -> bool {
    let has_serum_file = params.iter().any(|(name, _)| name == "serum_file");
    let is_relative = |value: &ParamValue| matches!(value, ParamValue::String(path) if std::path::Path::new(path).is_relative());
    let static_relative = PROJECT_ASSET_KEYS.into_iter().any(|key| {
        if matches!(key, "wavetable.file" | "osc.a.wavetable_file") {
            return false;
        }
        if key == "serum_root" && !has_serum_file {
            return false;
        }
        params
            .iter()
            .rev()
            .find(|(name, _)| name == key)
            .is_some_and(|(_, value)| is_relative(value))
    });
    if static_relative {
        return true;
    }
    if params
        .iter()
        .rev()
        .find(|(name, _)| matches!(name.as_str(), "wavetable.file" | "osc.a.wavetable_file"))
        .is_some_and(|(_, value)| is_relative(value))
    {
        return true;
    }
    (0..oc_synth_core::synth::fx::MAX_SYNTH_FX).any(|slot| {
        params
            .iter()
            .rev()
            .find(|(name, _)| parse_fx_ir_slot(name) == Some(slot))
            .is_some_and(|(_, value)| is_relative(value))
    })
}

/// Validate MPE settings that are known without opening external preset files.
pub fn validate_project_mpe_params(params: &[(String, ParamValue)]) -> Result<(), MpeConfigError> {
    if params
        .iter()
        .any(|(key, _)| matches!(key.as_str(), "open_synth_state_file" | "serum_file"))
    {
        MpeConfig::validate_params_over_external_state(params)
    } else {
        MpeConfig::with_params(None, params).map(|_| ())
    }
}

/// Effective static and dynamic (`fx.<1..=16>.ir_file`) project asset paths.
#[derive(Debug, Clone, Copy)]
pub struct ProjectPatchAssets<'a> {
    pub fixed: [Option<&'a ParamValue>; PROJECT_ASSET_KEYS.len()],
    pub fx_ir_files: [Option<&'a ParamValue>; oc_synth_core::synth::fx::MAX_SYNTH_FX],
}

impl<'a> ProjectPatchAssets<'a> {
    pub fn any(&self) -> bool {
        self.fixed.iter().any(Option::is_some) || self.fx_ir_files.iter().any(Option::is_some)
    }

    /// True when only `open_synth_state_file` is present (eligible for portable file attestation).
    pub fn is_native_state_only(&self) -> bool {
        self.fixed[0].is_some()
            && self.fixed[1..].iter().all(Option::is_none)
            && self.fx_ir_files.iter().all(Option::is_none)
    }
}

/// Resolve all effective project asset references (last assignment wins per key).
/// Coalesces Osc A's `wavetable.file` and `osc.a.wavetable_file` aliases into
/// `fixed[4]` (`osc.a.wavetable_file`) so cache keys and loaders agree on one
/// winning assignment.
pub fn project_patch_assets(params: &[(String, ParamValue)]) -> ProjectPatchAssets<'_> {
    let mut fixed = PROJECT_ASSET_KEYS.map(|key| {
        params
            .iter()
            .rev()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value)
    });
    fixed[2] = fixed[1].and(fixed[2].filter(|value| matches!(value, ParamValue::String(_))));
    fixed[3] = None;
    fixed[4] = params
        .iter()
        .rev()
        .find(|(name, _)| oc_device_schema::synth::is_osc_a_wavetable_key(name))
        .map(|(_, value)| value);
    let fx_ir_files = std::array::from_fn(|slot| {
        params
            .iter()
            .rev()
            .find(|(name, _)| parse_fx_ir_slot(name) == Some(slot))
            .map(|(_, value)| value)
    });
    ProjectPatchAssets { fixed, fx_ir_files }
}

/// Effective project asset references in PROJECT_ASSET_KEYS order. The
/// importer and request-local preparations use the same last assignments.
pub fn project_patch_asset_paths(
    params: &[(String, ParamValue)],
) -> [Option<&ParamValue>; PROJECT_ASSET_KEYS.len()] {
    project_patch_assets(params).fixed
}

/// Build a patch from preset parameters, including an external state or preset file.
pub fn load_project_patch(
    params: &[(String, ParamValue)],
    root: Option<&std::path::Path>,
) -> Result<SynthPatch, String> {
    apply_project_patch_params(load_project_patch_assets(params, root)?, params)
}

/// Build a patch and also return the resolved FX rack (including pre-compaction
/// 1-based source slots) in a single authoritative resolution pass so GUI
/// inspection, capture and playback match 1:1.
pub fn load_project_patch_with_fx_rack(
    params: &[(String, ParamValue)],
    root: Option<&std::path::Path>,
) -> Result<(SynthPatch, Option<oc_synth_core::synth::ResolvedFxRack>), String> {
    let mut patch = load_project_patch_assets(params, root)?;
    let overrides: Vec<_> = params
        .iter()
        .filter(|(key, _)| !PROJECT_ASSET_KEYS.contains(&key.as_str()))
        .cloned()
        .collect();
    let rack = patch.try_apply_project_params_with_fx_rack(&overrides)?;
    Ok((patch, rack))
}

/// Resolve a patch's asset layer once so multiple lanes can share its media.
pub fn load_project_patch_assets(
    params: &[(String, ParamValue)],
    root: Option<&std::path::Path>,
) -> Result<SynthPatch, String> {
    load_patch_assets(params, root, None)
}

/// Load the same assets and attest only a self-contained portable OpenSynth file.
pub fn load_project_patch_assets_with_evidence(
    params: &[(String, ParamValue)],
    root: Option<&std::path::Path>,
    observed: &mut Option<document::LoadedPatchState>,
) -> Result<SynthPatch, String> {
    load_patch_assets(params, root, Some(observed))
}

fn load_patch_assets(
    params: &[(String, ParamValue)],
    root: Option<&std::path::Path>,
    observed: Option<&mut Option<document::LoadedPatchState>>,
) -> Result<SynthPatch, String> {
    let path = |value: &ParamValue| asset_path(value, root);
    let assets = project_patch_assets(params);
    let [
        native,
        foreign,
        content_root,
        _wavetable_legacy,
        osc_a_wt,
        osc_b_wt,
        osc_c_wt,
        gran_a,
        gran_b,
        gran_c,
        spec_a,
        spec_b,
        spec_c,
    ] = assets.fixed;
    let mut patch = SynthPatch::default();
    if let Some(value) = native {
        let path = path(value)?;
        patch = match observed {
            Some(observed) if assets.is_native_state_only() => {
                document::PatchDocument::read_at_with_evidence(&path, observed)?
            }
            _ => document::PatchDocument::read_at(&path)?,
        };
    }
    if let Some(value) = foreign {
        let file = path(value)?;
        let content_root = if let Some(value) = content_root {
            let directory = resolve_asset_path(value, root)?;
            if !directory.is_dir() {
                return Err(format!(
                    "Synth content directory not found: {}",
                    directory.display()
                ));
            }
            Some(directory)
        } else {
            foreign_preset::infer_content_root(&file)
                .or_else(|| file.parent().map(std::path::Path::to_path_buf))
        };
        let preset = foreign_preset::ForeignPreset::load(&file)?;
        patch = preset
            .to_playable_synth_patch(content_root.as_deref())
            .map_err(|error| format!("Synth asset '{}': {error}", file.display()))?;
    }
    // Osc A wavetable: `project_patch_assets` already coalesced `wavetable.file`
    // and `osc.a.wavetable_file` into `osc_a_wt`.
    if let Some(value) = osc_a_wt {
        let file = path(value)?;
        patch.custom_wavetable = Some(CustomWavetable::load(
            file.to_str().ok_or("Synth resource path is not UTF-8")?,
        )?);
    }
    if let Some(value) = osc_b_wt {
        let file = path(value)?;
        patch.oscillator_b_wavetable = Some(CustomWavetable::load(
            file.to_str().ok_or("Synth resource path is not UTF-8")?,
        )?);
    }
    if let Some(value) = osc_c_wt {
        let file = path(value)?;
        patch.oscillator_c_wavetable = Some(CustomWavetable::load(
            file.to_str().ok_or("Synth resource path is not UTF-8")?,
        )?);
    }
    for (slot, value) in [gran_a, gran_b, gran_c].into_iter().enumerate() {
        if let Some(value) = value {
            let file = path(value)?;
            patch.granular[slot].get_or_insert_default().sample = file;
        }
    }
    for (slot, value) in [spec_a, spec_b, spec_c].into_iter().enumerate() {
        if let Some(value) = value {
            let file = path(value)?;
            patch.spectral[slot].get_or_insert_default().sample = file;
        }
    }
    for (slot, value) in assets.fx_ir_files.into_iter().enumerate() {
        if let Some(value) = value {
            let file = path(value)?;
            let decoded = decode_convolution_impulse(&file)
                .map_err(|error| format!("Synth IR '{}': {error}", file.display()))?;
            let impulse = Arc::new(decoded.impulse);
            if let Some(module) = patch
                .fx
                .get_mut(slot)
                .filter(|module| module.fx_type == SynthFxType::Conv)
            {
                module.impulse = Some(Arc::clone(&impulse));
            }
            patch.fx_slot_impulses[slot] = Some(impulse);
        }
    }
    Ok(patch)
}

/// Apply the exact lane overrides on top of the resolved asset layer.
/// Keeps `fx.<slot>.ir_file` entries so `resolve_fx_params` refuses impulse
/// files targeting non-Conv or unpopulated slots.
pub fn apply_project_patch_params(
    mut patch: SynthPatch,
    params: &[(String, ParamValue)],
) -> Result<SynthPatch, String> {
    let numeric: Vec<_> = params
        .iter()
        .filter(|(key, _)| !PROJECT_ASSET_KEYS.contains(&key.as_str()))
        .cloned()
        .collect();
    patch.try_apply_project_params(&numeric)?;
    Ok(patch)
}

#[cfg(test)]
mod tests {
    use super::{load_project_patch, validate_project_mpe_params};
    use oc_dsl::ast::ParamValue;
    use oc_synth_core::synth::{
        LfoShapeType, MpeConfig, MpeMemberRange, SynthPatch, document::PatchDocument,
    };
    use std::path::{Path, PathBuf};

    /// The engine's per-patch trim is a runtime gain: it leaves the documented
    /// `output.gain` untouched and does not change the patch's own field.
    #[test]
    fn a_loudness_trim_is_applied_as_a_separate_gain() {
        let patch = load_project_patch(
            &[
                ("output.gain".into(), ParamValue::Number(0.5)),
                ("output.loudness_trim_db".into(), ParamValue::Number(-6.0)),
            ],
            None,
        )
        .expect("the patch loads");
        assert_eq!(patch.gain, 0.5, "the trim rewrote output.gain");
        assert!(
            (patch.loudness_gain - 10.0_f64.powf(-6.0 / 20.0)).abs() < 1e-12,
            "the trim did not reach the runtime gain: {}",
            patch.loudness_gain
        );
    }

    /// Fresh directory for one case; the caller removes it.
    fn temp_dir(tag: &str) -> PathBuf {
        oc_test_support::temp_dir("opencompose-synth-asset", tag)
    }

    #[test]
    fn mpe_preflight_only_refuses_proven_conflicts_over_external_state() {
        let state = (
            "open_synth_state_file".into(),
            ParamValue::String("external.json".into()),
        );
        let lower = ("mpe.lower_first".into(), ParamValue::Number(2.0));
        let upper = ("mpe.upper_first".into(), ParamValue::Number(9.0));
        let partial = [state.clone(), lower.clone(), upper.clone()];
        assert!(validate_project_mpe_params(&partial).is_ok());
        assert!(validate_project_mpe_params(&[lower.clone(), upper.clone()]).is_err());
        let conflict = ("mpe.upper_first".into(), ParamValue::Number(1.0));
        assert!(validate_project_mpe_params(&[state.clone(), lower.clone(), conflict]).is_err());
        let disabled = ("mpe.enabled".into(), ParamValue::Bool(false));
        assert!(validate_project_mpe_params(&[state, disabled, lower, upper]).is_err());
    }

    #[test]
    fn project_mpe_params_validate_the_final_native_and_numeric_merge() {
        let numeric = |key: &str, value| (key.to_owned(), ParamValue::Number(value));
        let root = temp_dir("mpe-merge");
        let document = PatchDocument {
            version: PatchDocument::PORTABLE_VERSION,
            name: "MPE fixture".into(),
            author: "Test".into(),
            category: "Test".into(),
            use_policy: "Test".into(),
            patch: SynthPatch {
                mpe: Some(MpeConfig {
                    lower: Some(MpeMemberRange::new(2, 8)),
                    ..MpeConfig::default()
                }),
                ..SynthPatch::default()
            },
        };
        std::fs::write(root.join("patch.json"), document.to_json().unwrap()).unwrap();
        let mut params = vec![
            (
                "open_synth_state_file".into(),
                ParamValue::String("patch.json".into()),
            ),
            numeric("mpe.upper_last", 15.0),
            numeric("mpe.upper_first", 9.0),
        ];
        assert_eq!(
            load_project_patch(&params, Some(&root)).unwrap().mpe,
            Some(MpeConfig {
                lower: Some(MpeMemberRange::new(2, 8)),
                upper: Some(MpeMemberRange::new(9, 15)),
                bend_range: None,
            })
        );
        params.push(numeric("mpe_last_channel", 16.0));
        assert!(
            load_project_patch(&params, Some(&root))
                .unwrap_err()
                .contains("MPE lower and upper zones")
        );
        std::fs::remove_dir_all(root).unwrap();

        let params = [
            numeric("mpe.lower_first", 2.0),
            numeric("mpe.lower_last", 16.0),
            numeric("mpe.upper_first", 1.0),
            numeric("mpe.upper_last", 15.0),
        ];
        assert!(
            load_project_patch(&params, None)
                .unwrap_err()
                .contains("MPE lower and upper zones")
        );
    }

    /// One 2048-sample frame the wavetable loader accepts.
    fn write_wavetable(path: &Path) {
        let mut writer = hound::WavWriter::create(
            path,
            hound::WavSpec {
                channels: 1,
                sample_rate: 48_000,
                bits_per_sample: 32,
                sample_format: hound::SampleFormat::Float,
            },
        )
        .unwrap();
        for frame in 0..2048 {
            writer
                .write_sample((std::f32::consts::TAU * frame as f32 / 2048.0).sin())
                .unwrap();
        }
        writer.finalize().unwrap();
    }

    fn wavetable_params(file: &str) -> Vec<(String, ParamValue)> {
        vec![(
            "wavetable.file".to_string(),
            ParamValue::String(file.to_string()),
        )]
    }

    #[test]
    fn anchoring_preserves_external_asset_locations_and_reports_missing_paths() {
        let root = temp_dir("anchored");
        std::fs::create_dir(root.join("content")).unwrap();
        std::fs::write(root.join("state.json"), b"test").unwrap();
        std::fs::write(root.join("source.preset"), b"test").unwrap();
        let mut params = vec![
            (
                "open_synth_state_file".into(),
                ParamValue::String("state.json".into()),
            ),
            (
                "serum_file".into(),
                ParamValue::String("source.preset".into()),
            ),
            ("serum_root".into(), ParamValue::String("content".into())),
        ];
        let error = super::anchor_project_patch_assets(&mut params, None).unwrap_err();
        assert!(error.contains("saved project directory"));
        super::anchor_project_patch_assets(&mut params, Some(&root)).unwrap();
        for ((_, value), file) in params
            .iter()
            .zip(["state.json", "source.preset", "content"])
        {
            assert_eq!(
                value,
                &ParamValue::String(root.join(file).to_str().unwrap().into())
            );
        }
        let mut missing = wavetable_params("missing.wav");
        let error = super::anchor_project_patch_assets(&mut missing, Some(&root)).unwrap_err();
        assert!(error.contains("missing.wav"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_relative_wavetable_resolves_against_the_project_directory() {
        let root = temp_dir("relative");
        std::fs::create_dir_all(root.join("media/tables")).unwrap();
        write_wavetable(&root.join("media/tables/square.wav"));
        let patch =
            load_project_patch(&wavetable_params("media/tables/square.wav"), Some(&root)).unwrap();
        assert!(patch.custom_wavetable.is_some());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_absolute_wavetable_loads_without_a_project_directory() {
        let root = temp_dir("absolute");
        let file = root.join("table.wav");
        write_wavetable(&file);
        let patch =
            load_project_patch(&wavetable_params(&file.display().to_string()), None).unwrap();
        assert!(patch.custom_wavetable.is_some());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_missing_wavetable_names_the_resolved_path() {
        let root = temp_dir("missing");
        let error = load_project_patch(&wavetable_params("media/tables/gone.wav"), Some(&root))
            .unwrap_err();
        let tried = root.join("media/tables/gone.wav");
        assert!(error.contains(&tried.display().to_string()), "{error}");
        assert!(error.contains("not found"), "{error}");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_relative_wavetable_without_a_project_directory_is_refused() {
        let error =
            load_project_patch(&wavetable_params("media/tables/square.wav"), None).unwrap_err();
        assert!(
            error.contains("Relative synth asset requires a saved project directory"),
            "{error}"
        );
    }

    #[test]
    fn shape_arrays_import_from_dsl_preset_params() {
        let project = oc_dsl::parse(
            "@project\n@preset p\n  source: builtin\n  plugin: \"builtin.open_synth\"\n  params: { lfo.shape: 1, lfo.shape.points: 4, lfo.shape.x: [0, 0.25, 0.5, 1], lfo.shape.y: [0.1, 1, 0.2, 0.9], lfo.shape.curve: [0.5, 0.3, 0.7, 0.5], lfo.phase: 45 }\n",
        )
        .unwrap();
        let patch = load_project_patch(&project.presets[0].params, None).unwrap();
        assert_eq!(patch.lfo_shape_type, LfoShapeType::Path);
        assert_eq!(patch.lfo_shape.points, 4);
        assert_eq!(patch.lfo_shape.x[..4], [0.0, 0.25, 0.5, 1.0]);
        assert_eq!(patch.lfo_shape.y[..4], [0.1, 1.0, 0.2, 0.9]);
        assert_eq!(patch.lfo_shape.curve[..4], [0.5, 0.3, 0.7, 0.5]);
        assert_eq!(patch.lfo_phase, 45.0);
        // The same params survive a text round-trip with arrays intact.
        let text = oc_dsl::serialize(&project);
        let reopened = oc_dsl::parse(&text).unwrap();
        assert_eq!(project.presets[0].params, reopened.presets[0].params);
    }

    #[test]
    fn native_ocp_authoring_loads_per_osc_wavetables_granular_spectral_and_custom_conv_ir() {
        use oc_synth_core::synth::{
            OpenSynth, SynthFxType,
            granular::{GrainWindow, SourceChannelMode},
            spectral::SpectralWarp,
        };
        let root = temp_dir("native-authoring");
        let wt_a = root.join("wt_a.wav");
        let wt_b = root.join("wt_b.wav");
        let wt_c = root.join("wt_c.wav");
        write_wavetable(&wt_a);
        write_wavetable(&wt_b);
        write_wavetable(&wt_c);

        // Write a short stereo audio sample for granular/spectral oscillators.
        let sample_path = root.join("pad.wav");
        {
            let mut writer = hound::WavWriter::create(
                &sample_path,
                hound::WavSpec {
                    channels: 2,
                    sample_rate: 48_000,
                    bits_per_sample: 32,
                    sample_format: hound::SampleFormat::Float,
                },
            )
            .unwrap();
            for i in 0..4_800 {
                let s = (std::f32::consts::TAU * 220.0 * i as f32 / 48_000.0).sin() * 0.4;
                writer.write_sample(s).unwrap();
                writer.write_sample(s * 0.8).unwrap();
            }
            writer.finalize().unwrap();
        }
        // Write a custom stereo IR for Conv.
        let ir_path = root.join("room.wav");
        {
            let mut writer = hound::WavWriter::create(
                &ir_path,
                hound::WavSpec {
                    channels: 2,
                    sample_rate: 48_000,
                    bits_per_sample: 32,
                    sample_format: hound::SampleFormat::Float,
                },
            )
            .unwrap();
            for i in 0..64 {
                let tap = if i == 0 {
                    0.8
                } else if i == 16 {
                    0.3
                } else {
                    0.0
                };
                writer.write_sample(tap).unwrap();
                writer.write_sample(tap * 0.5).unwrap();
            }
            writer.finalize().unwrap();
        }

        let source = r#"@project "Native"
  tempo: 120
@preset hybrid
  source: builtin
  plugin: "builtin.open_synth"
  params: {
    osc.a.waveform: 4,
    osc.a.level: 0.4,
    osc.a.wavetable_file: "wt_a.wav",
    osc.b.wavetable_file: "wt_b.wav",
    osc.c.wavetable_file: "wt_c.wav",
    osc.b.waveform: 5,
    osc.b.level: 0.5,
    osc.b.granular.sample: "pad.wav",
    osc.b.granular.density: 32,
    osc.b.granular.grain_length: 0.08,
    osc.b.granular.window: 5,
    osc.b.granular.channel_mode: 1,
    osc.c.waveform: 6,
    osc.c.level: 0.5,
    osc.c.spectral.sample: "pad.wav",
    osc.c.spectral.warp: 13,
    osc.c.spectral.morph: 0.5,
    osc.c.spectral.filter_mix: 0.7,
    fx.count: 1,
    fx.1.type: conv,
    fx.1.ir_file: "room.wav",
    fx.1.mix: 1.0,
    fx.1.predelay: 0
  }
"#;
        let project = oc_dsl::parse(source).unwrap();
        let params = &project.presets[0].params;
        assert!(super::has_relative_project_patch_assets(params));
        let patch = load_project_patch(params, Some(&root)).unwrap();
        assert!(patch.custom_wavetable.is_some());
        assert!(patch.oscillator_b_wavetable.is_some());
        assert!(patch.oscillator_c_wavetable.is_some());
        let gran = patch.granular[1].as_ref().expect("osc B granular");
        assert_eq!(gran.sample, sample_path);
        assert_eq!(gran.density, 32.0);
        assert_eq!(gran.grain_length, 0.08);
        assert_eq!(gran.window, GrainWindow::Hann);
        assert_eq!(gran.channel_mode, SourceChannelMode::Stereo);
        let spec = patch.spectral[2].as_ref().expect("osc C spectral");
        assert_eq!(spec.sample, sample_path);
        assert_eq!(spec.warp, SpectralWarp::FilterLpf);
        assert_eq!(spec.morph, 0.5);
        assert_eq!(spec.filter_mix, 0.7);
        assert_eq!(patch.fx.len(), 1);
        assert_eq!(patch.fx[0].fx_type, SynthFxType::Conv);
        assert!(patch.fx[0].impulse.is_some());
        assert!(
            patch.embedded_asset_samples() > patch.embedded_wavetable_samples(),
            "decoded IR samples must be counted in embedded_asset_samples"
        );

        let mut synth =
            OpenSynth::try_new_with_tempo(patch, 120.0).expect("native hybrid synth builds");
        synth.note_on(0, 60, 110);
        let mut peak = 0.0_f32;
        for _ in 0..2_048 {
            let [l, r] = synth.next_stereo(48_000);
            assert!(l.is_finite() && r.is_finite());
            peak = peak.max(l.abs()).max(r.abs());
        }
        assert!(peak > 1e-3, "native hybrid synth must render audio");

        // Attestation invariant: combining open_synth_state_file with fx.1.ir_file
        // or osc.a.granular.sample must NOT yield single-file evidence.
        let doc = PatchDocument {
            version: PatchDocument::PORTABLE_VERSION,
            name: "Base".into(),
            author: "Test".into(),
            category: "Test".into(),
            use_policy: "Test".into(),
            patch: SynthPatch::default(),
        };
        std::fs::write(root.join("base.json"), doc.to_json().unwrap()).unwrap();
        let combined = vec![
            (
                "open_synth_state_file".into(),
                ParamValue::String("base.json".into()),
            ),
            ("fx.1.ir_file".into(), ParamValue::String("room.wav".into())),
        ];
        let mut observed = None;
        super::load_project_patch_assets_with_evidence(&combined, Some(&root), &mut observed)
            .unwrap();
        assert!(
            observed.is_none(),
            "combined asset keys must not attest a single-file portable snapshot"
        );

        // Anchoring resolves all static + dynamic asset paths and clears relative status.
        let mut anchored = params.clone();
        super::anchor_project_patch_assets(&mut anchored, Some(&root)).unwrap();
        assert!(!super::has_relative_project_patch_assets(&anchored));

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn file_backed_fx_overrides_resolve_seconds_and_millis_against_concrete_slot_schema() {
        let root = temp_dir("fx-file-units");
        std::fs::create_dir_all(&root).unwrap();

        let write_state = |file: &str, params: &[(String, ParamValue)]| {
            let patch = load_project_patch(params, Some(&root)).unwrap();
            let doc = PatchDocument {
                version: PatchDocument::PORTABLE_VERSION,
                name: file.into(),
                author: "Test".into(),
                category: "Test".into(),
                use_policy: "Test".into(),
                patch,
            };
            std::fs::write(root.join(file), doc.to_json().unwrap()).unwrap();
        };

        write_state(
            "delay.json",
            &[
                ("fx.count".into(), ParamValue::Number(1.0)),
                ("fx.1.type".into(), ParamValue::String("delay".into())),
                ("fx.1.time".into(), ParamValue::Number(0.25)),
                ("fx.1.feedback".into(), ParamValue::Number(0.45)),
                ("fx.1.mix".into(), ParamValue::Number(0.35)),
            ],
        );
        write_state(
            "comp.json",
            &[
                ("fx.count".into(), ParamValue::Number(1.0)),
                ("fx.1.type".into(), ParamValue::String("compressor".into())),
                ("fx.1.attack".into(), ParamValue::Number(5.0)),
                ("fx.1.ratio".into(), ParamValue::Number(4.0)),
            ],
        );

        let lower_and_load = |params: &str| {
            let source = format!(
                r#"@ocp "0.1.0"
@project "File-backed FX units"
  tempo: 120
@preset Tone | source: builtin, plugin: "builtin.open_synth"
  params: {{{params}}}
@clip Note
  - tone | preset: Tone
    @0 C4 q mf
@track Synth
  clip: Note [1:1 - 2:1]
"#
            );
            let parsed = oc_dsl::authored::parse_document(&source).unwrap();
            let findings = oc_dsl::authored::validate(&parsed);
            assert!(findings.is_empty(), "unexpected findings: {findings:?}");
            let checked = oc_dsl::authored::lowering::Checked::new(parsed.project).unwrap();
            let (_, playback) = checked.prepare_playback();
            let score = playback.expect("file-backed authored preset must lower");
            load_project_patch(&score.presets[0].params, Some(&root))
        };

        // Delay slot (Seconds): 0.375, 0.375s, and 375ms all preserve the inherited module
        // and resolve to 0.375 seconds.
        for literal in ["0.375", "0.375s", "375ms"] {
            let patch = lower_and_load(&format!(
                "open_synth_state_file: \"delay.json\", fx.1.time: {literal}"
            ))
            .expect("delay override must load");
            assert_eq!(patch.fx.len(), 1);
            assert_eq!(patch.fx[0].fx_type, super::SynthFxType::Delay);
            assert_eq!(patch.fx[0].param("time"), Some(0.375));
            assert_eq!(patch.fx[0].param("feedback"), Some(0.45));
        }

        // Compressor slot (Ms): 10, 10ms, and 0.01s all preserve the inherited module
        // and resolve to 10.0 ms.
        for literal in ["10", "10ms", "0.01s"] {
            let patch = lower_and_load(&format!(
                "open_synth_state_file: \"comp.json\", fx.1.attack: {literal}"
            ))
            .expect("compressor override must load");
            assert_eq!(patch.fx.len(), 1);
            assert_eq!(patch.fx[0].fx_type, super::SynthFxType::Compressor);
            assert!((patch.fx[0].param("attack").unwrap() - 10.0).abs() < 1e-9);
            assert_eq!(patch.fx[0].param("ratio"), Some(4.0));
        }

        // Concrete schema mismatches are refused cleanly when loading against the state file.
        assert!(
            lower_and_load("open_synth_state_file: \"comp.json\", fx.1.time: 0.375s").is_err(),
            "delay-only time override on a compressor slot must be refused"
        );
        assert!(
            lower_and_load("open_synth_state_file: \"comp.json\", fx.1.time: 0.375").is_err(),
            "bare wrong-module field on an inherited slot must be refused"
        );
        assert!(
            lower_and_load("open_synth_state_file: \"delay.json\", fx.2.time: 0.375s").is_err(),
            "dimensioned override targeting an unpopulated slot must be refused"
        );
        assert!(
            lower_and_load("open_synth_state_file: \"delay.json\", fx.2.time: 0.375").is_err(),
            "bare override targeting an unpopulated slot must be refused"
        );
        assert!(
            lower_and_load("open_synth_state_file: \"delay.json\", fx.2.enabled: false").is_err(),
            "enabled override targeting an unpopulated slot must be refused"
        );

        // Explicit `fx.count: 1` without `fx.1.type` preserves the inherited slot rather than
        // dropping it, while `fx.count: 0` clears the inherited rack.
        let kept_with_count =
            lower_and_load("open_synth_state_file: \"delay.json\", fx.count: 1, fx.1.time: 375ms")
                .expect("fx.count matching inherited slot must preserve delay");
        assert_eq!(kept_with_count.fx.len(), 1);
        assert_eq!(kept_with_count.fx[0].fx_type, super::SynthFxType::Delay);
        assert_eq!(kept_with_count.fx[0].param("time"), Some(0.375));
        assert_eq!(kept_with_count.fx[0].param("feedback"), Some(0.45));

        let cleared = lower_and_load("open_synth_state_file: \"delay.json\", fx.count: 0")
            .expect("fx.count: 0 must clear inherited rack");
        assert!(cleared.fx.is_empty());

        // Overriding slot 1 type on a 2-slot inherited rack preserves slot 2.
        write_state(
            "two.json",
            &[
                ("fx.count".into(), ParamValue::Number(2.0)),
                ("fx.1.type".into(), ParamValue::String("delay".into())),
                ("fx.1.time".into(), ParamValue::Number(0.25)),
                ("fx.2.type".into(), ParamValue::String("compressor".into())),
                ("fx.2.ratio".into(), ParamValue::Number(4.0)),
            ],
        );
        let swapped = lower_and_load("open_synth_state_file: \"two.json\", fx.1.type: reverb")
            .expect("replacing slot 1 type must keep slot 2");
        assert_eq!(swapped.fx.len(), 2);
        assert_eq!(swapped.fx[0].fx_type, super::SynthFxType::Reverb);
        assert_eq!(swapped.fx[1].fx_type, super::SynthFxType::Compressor);

        // Custom LFO contour arrays take precedence over a competing `lfo*.waveform`
        // scalar when no explicit `lfo*.shape` overrides them, and infer point count.
        let contour = lower_and_load(
            "lfo.waveform: 2, lfo.shape.x: [0, 0.2, 0.5, 0.8, 1], lfo.shape.y: [0, 1, 0.15, 0.85, 0], lfo.shape.curve: [0.5, 0.5, 0.5, 0.5, 0.5], lfo2.waveform: 2, lfo2.shape.x: [0, 0.4, 1], lfo2.shape.y: [0, 1, 0], lfo2.shape.curve: [0.5, 0.5, 0.5]",
        )
        .expect("custom contour with competing waveform must load");
        assert_eq!(
            contour.lfo_shape_type,
            oc_synth_core::synth::LfoShapeType::Curve
        );
        assert_eq!(contour.lfo_shape.points, 5);
        assert_eq!(&contour.lfo_shape.x[..5], &[0.0, 0.2, 0.5, 0.8, 1.0]);
        assert_eq!(
            contour.extra_lfos[0].shape_type,
            oc_synth_core::synth::LfoShapeType::Curve
        );
        assert_eq!(contour.extra_lfos[0].shape.points, 3);

        // Cents on a semitone parameter converts via / 100.
        let mut cents_patch = super::SynthPatch::default();
        cents_patch
            .try_apply_project_params(&[("osc.a.semitones".into(), ParamValue::Cents(50.0))])
            .expect("cents on semitones must apply");
        assert!((cents_patch.oscillator_a_semitones - 0.5).abs() < 1e-9);

        // Osc A wavetable aliases coalesce into one canonical fixed slot so
        // cache keys cannot distinguish `wavetable.file` from `osc.a.wavetable_file`.
        let legacy_params = [
            (
                "wavetable.file".into(),
                ParamValue::String("old.wav".into()),
            ),
            (
                "osc.a.wavetable_file".into(),
                ParamValue::String("new.wav".into()),
            ),
        ];
        let canonical_params = [(
            "osc.a.wavetable_file".into(),
            ParamValue::String("new.wav".into()),
        )];
        let legacy_then_canonical = super::project_patch_assets(&legacy_params);
        let canonical_only = super::project_patch_assets(&canonical_params);
        assert_eq!(legacy_then_canonical.fixed, canonical_only.fixed);
        assert_eq!(
            legacy_then_canonical.fixed[4],
            Some(&ParamValue::String("new.wav".into()))
        );
        assert_eq!(legacy_then_canonical.fixed[3], None);

        let _ = std::fs::remove_dir_all(&root);
    }
}
