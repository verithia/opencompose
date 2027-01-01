//! Preset and project-state import mapped onto OpenSynth patch types.

pub mod foreign_preset;

pub use foreign_preset::ForeignPreset;

use oc_dsl::ast::ParamValue;
use oc_synth_core::synth::{CustomWavetable, MpeConfig, MpeConfigError, SynthPatch, document};

/// Patch parameter names that hold project-relative asset paths.
pub const PROJECT_ASSET_KEYS: [&str; 4] = [
    "open_synth_state_file",
    "serum_file",
    "serum_root",
    "wavetable.file",
];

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
    for key in PROJECT_ASSET_KEYS {
        let Some(index) = params.iter().rposition(|(name, _)| name == key) else {
            continue;
        };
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
    PROJECT_ASSET_KEYS.into_iter().any(|key| {
        params.iter().rev().find(|(name, _)| name == key).is_some_and(|(_, value)| {
            matches!(value, ParamValue::String(path) if std::path::Path::new(path).is_relative())
        })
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

/// Effective project asset references in PROJECT_ASSET_KEYS order. The
/// importer and request-local preparations use the same last assignments.
pub fn project_patch_asset_paths(
    params: &[(String, ParamValue)],
) -> [Option<&ParamValue>; PROJECT_ASSET_KEYS.len()] {
    let [native, foreign, root, wavetable] = PROJECT_ASSET_KEYS.map(|key| {
        params
            .iter()
            .rev()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value)
    });
    [
        native,
        foreign,
        foreign.and(root.filter(|value| matches!(value, ParamValue::String(_)))),
        wavetable,
    ]
}

/// Build a patch from preset parameters, including an external state or preset file.
pub fn load_project_patch(
    params: &[(String, ParamValue)],
    root: Option<&std::path::Path>,
) -> Result<SynthPatch, String> {
    apply_project_patch_params(load_project_patch_assets(params, root)?, params)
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
    let [native, foreign, content_root, wavetable] = project_patch_asset_paths(params);
    let mut patch = SynthPatch::default();
    if let Some(value) = native {
        let path = path(value)?;
        patch = match observed {
            Some(observed) if foreign.is_none() && wavetable.is_none() => {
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
    if let Some(value) = wavetable {
        let file = path(value)?;
        patch.custom_wavetable = Some(CustomWavetable::load(
            file.to_str().ok_or("Synth resource path is not UTF-8")?,
        )?);
    }
    Ok(patch)
}

/// Apply the exact lane overrides on top of the resolved asset layer.
pub fn apply_project_patch_params(
    mut patch: SynthPatch,
    params: &[(String, ParamValue)],
) -> Result<SynthPatch, String> {
    let numeric: Vec<_> = params
        .iter()
        .filter(|(key, _)| key != "wavetable.file")
        .cloned()
        .collect();
    patch
        .try_apply_params(&numeric)
        .map_err(|error| error.to_string())?;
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
}
