//! OpenSynth presets and patches, drum pads, and preset import.

use std::sync::Mutex;

use serde::Serialize;
use tauri::{Manager, State};

use oc_dsl::ast;
use oc_synth::synth::{
    DEFAULT_PREVIEW_SAMPLES, MAX_MOD_ROUTES, MpeConfig, PREVIEW_SAMPLE_RATE, WaveformPreview,
    WaveformPreviewer,
};

use crate::state::AppState;
use crate::state::{UndoEdit, UndoScope};

mod owned_gestures;
pub use owned_gestures::*;

use super::plugin_host::{plugin_automation_lane_name, upsert_plugin_lane_point};
use super::shared::{
    DocumentBase, ProjectMedia, ProjectSnapshot, parse_param_value, resync_with_undo, run_blocking,
    snapshot,
};

/// Preview renders share one FX rack so a slider drag does not rebuild it.
static WAVEFORM_PREVIEWER: Mutex<Option<WaveformPreviewer>> = Mutex::new(None);

/// Parameters that only name a source file for a whole-preset load. The editor
/// keeps them for provenance; their mapped parameters are already in the patch.
pub(super) fn is_provenance_file(key: &str) -> bool {
    matches!(key, "serum_file" | "serum_root" | "open_synth_state_file")
}

/// One resolved slot of an OpenSynth preset's effective FX rack, including
/// modules inherited from an external state or patch file.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedSynthFxSlot {
    pub index: usize,
    pub kind: String,
    pub enabled: bool,
    pub params: Vec<(String, ast::ParamValue)>,
}

/// Inspect the base inherited OpenSynth FX rack for `preset_name` using the
/// same patch loader as playback, off the main thread and without holding
/// `AppState` across file I/O. Scalar `fx.N.<field>` overrides are overlaid
/// client-side so dragging FX sliders never stalls or re-reads external state.
#[tauri::command]
pub async fn inspect_synth_fx_rack(
    preset_name: String,
    state: State<'_, AppState>,
) -> Result<Vec<ResolvedSynthFxSlot>, String> {
    let (preset, media) = {
        let inner = state.lock_inner();
        let preset = resolve_audition_preset(&inner, &preset_name)?;
        if preset.plugin.as_deref() != Some(oc_synth::synth::PLUGIN_ID) {
            return Err(format!("Preset '{preset_name}' is not OpenSynth"));
        }
        (preset, ProjectMedia::capture(&inner))
    };
    run_blocking(move || inspect_synth_fx_rack_from_preset(&preset, media.root())).await
}

#[cfg(test)]
pub(crate) fn inspect_synth_fx_rack_inner(
    inner: &crate::state::AppStateInner,
    preset_name: &str,
) -> Result<Vec<ResolvedSynthFxSlot>, String> {
    let preset = resolve_audition_preset(inner, preset_name)?;
    if preset.plugin.as_deref() != Some(oc_synth::synth::PLUGIN_ID) {
        return Err(format!("Preset '{preset_name}' is not OpenSynth"));
    }
    let media = ProjectMedia::capture(inner);
    inspect_synth_fx_rack_from_preset(&preset, media.root())
}

fn inspect_synth_fx_rack_from_preset(
    preset: &ast::PresetDef,
    root: Option<&std::path::Path>,
) -> Result<Vec<ResolvedSynthFxSlot>, String> {
    // Load only external patch provenance plus structural rack keys (`fx.count`
    // and `fx.<slot>.type`) so inspection never decodes unrelated wavetables,
    // samples, or convolution IR WAVs and returns the pure base inherited rack
    // (allowing live scalar edits and undos to overlay cleanly without re-I/O).
    let structural_params: Vec<(String, ast::ParamValue)> = preset
        .params
        .iter()
        .filter(|(key, _)| {
            matches!(
                key.as_str(),
                "open_synth_state_file" | "serum_file" | "serum_root" | "fx.count"
            ) || matches!(
                oc_engine::dsp::schema::synth::parse_fx_key(key),
                Some((_, "type"))
            )
        })
        .cloned()
        .collect();
    let (patch, resolved_rack) =
        oc_synth::synth::load_project_patch_with_fx_rack(&structural_params, root)?;
    let slots: Vec<(usize, &oc_synth::synth::SynthFx)> = match &resolved_rack {
        Some(rack) => rack
            .slots
            .iter()
            .map(|slot| (slot.source_slot, &slot.module))
            .collect(),
        None => patch
            .fx
            .iter()
            .enumerate()
            .map(|(position, module)| (position + 1, module))
            .collect(),
    };
    Ok(slots
        .into_iter()
        .map(|(source_slot, module)| {
            let params: Vec<(String, ast::ParamValue)> = module
                .params
                .iter()
                .map(|(key, value)| (key.clone(), ast::ParamValue::Number(*value)))
                .collect();
            ResolvedSynthFxSlot {
                index: source_slot,
                kind: module.fx_type.label().to_owned(),
                enabled: module.enabled,
                params,
            }
        })
        .collect())
}

/// Render one oscillator's real waveform for the patch editor. Runs off the
/// main thread without holding `AppState` across file I/O or DSP rendering.
#[tauri::command]
pub async fn synth_waveform_preview(
    params: Vec<(String, Option<String>)>,
    oscillator: u8,
    samples: Option<usize>,
    state: State<'_, AppState>,
) -> Result<WaveformPreview, String> {
    if oscillator > 2 {
        return Err(format!("Oscillator {oscillator} out of range (0..=2)"));
    }
    let media = {
        let inner = state.lock_inner();
        ProjectMedia::capture(&inner)
    };
    run_blocking(move || {
        let mut parsed = Vec::with_capacity(params.len());
        for (name, value) in params {
            let key = name.trim();
            // The fixed-note trace isolates oscillator synthesis (WaveformPreviewer
            // clears FX immediately), so skip provenance files, MPE, and FX keys
            // whose inherited slots aren't loaded without the provenance state file.
            if key.is_empty()
                || is_provenance_file(key)
                || MpeConfig::is_parameter(key)
                || key == "fx.count"
                || key.starts_with("fx.")
                || key.starts_with("fxmod.")
            {
                continue;
            }
            if let Some(value) = value.filter(|value| !value.trim().is_empty()) {
                parsed.push((key.to_owned(), parse_param_value(&value)?));
            }
        }
        let patch = crate::live_synth::patch(&parsed, media.root())?;
        let mut renderer = WAVEFORM_PREVIEWER
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let renderer = renderer.get_or_insert_with(WaveformPreviewer::new);
        Ok(renderer.render(
            &patch,
            usize::from(oscillator),
            samples.unwrap_or(DEFAULT_PREVIEW_SAMPLES),
            PREVIEW_SAMPLE_RATE,
        ))
    })
    .await
}

crate::commands::score_ipc::score_command! {[]
/// Set a track's preset reference. The resync runs on the blocking pool so the
/// webview thread keeps painting while the audio graph is rebuilt.
pub async fn set_track_preset(
    track_index: usize,
    preset_name: Option<String>,
    app: tauri::AppHandle,
) -> Result<ProjectSnapshot, String> {
    run_blocking(move || {
        let state = app.state::<AppState>();
        set_track_preset_blocking(&state, track_index, preset_name)
    })
    .await
}
}

/// The track-preset mutation without the Tauri wrapper. Shared with tests.
pub(crate) fn set_track_preset_blocking(
    state: &AppState,
    track_index: usize,
    preset_name: Option<String>,
) -> Result<ProjectSnapshot, String> {
    let mut inner = state.lock_inner();
    let old_project = inner.project.clone();
    let track = inner
        .project
        .tracks
        .get_mut(track_index)
        .ok_or_else(|| format!("Track {} out of range", track_index))?;
    track.preset = preset_name;
    resync_with_undo(
        &mut inner,
        old_project,
        UndoEdit::new("track preset", UndoScope::Preset),
    )?;
    Ok(snapshot(&inner))
}

crate::commands::score_ipc::score_command! {[]
/// Set a pattern's preset reference. Every clip of that pattern plays it
/// instead of its hosting track's preset. The resync runs on the blocking pool
/// so the webview thread keeps painting while the audio graph is rebuilt.
pub async fn set_pattern_preset(
    pattern_name: String,
    preset: Option<String>,
    app: tauri::AppHandle,
) -> Result<ProjectSnapshot, String> {
    run_blocking(move || {
        let state = app.state::<AppState>();
        set_pattern_preset_blocking(&state, pattern_name, preset)
    })
    .await
}
}

/// The pattern-preset mutation without the Tauri wrapper. Shared with tests.
///
/// Clearing leaves `None`, so the pattern follows its hosting track again;
/// the resync may then inject the family default the editor shows for a bare
/// pattern, which is not an override.
pub(crate) fn set_pattern_preset_blocking(
    state: &AppState,
    pattern_name: String,
    preset: Option<String>,
) -> Result<ProjectSnapshot, String> {
    let mut inner = state.lock_inner();
    let old_project = inner.project.clone();
    let pattern = inner
        .project
        .patterns
        .iter_mut()
        .find(|p| p.name == pattern_name)
        .ok_or_else(|| format!("Pattern '{}' not found", pattern_name))?;
    pattern.preset = preset.filter(|name| !name.trim().is_empty());
    resync_with_undo(
        &mut inner,
        old_project,
        UndoEdit::new("pattern preset", UndoScope::Preset),
    )?;
    Ok(snapshot(&inner))
}

crate::commands::score_ipc::score_command! {[]
/// Add a new preset definition to the project
pub fn add_preset(
    name: String,
    source: String,
    program: Option<u8>,
    plugin: Option<String>,
    patch: Option<String>,
    file: Option<String>,
    state: State<AppState>,
) -> Result<ProjectSnapshot, String> {
    add_preset_inner(
        &mut state.lock_inner(),
        name,
        source,
        program,
        plugin,
        patch,
        file,
    )
}
}

/// The preset-add path without the Tauri wrapper. Shared with tests.
pub fn add_preset_inner(
    inner: &mut crate::state::AppStateInner,
    name: String,
    source: String,
    program: Option<u8>,
    plugin: Option<String>,
    patch: Option<String>,
    file: Option<String>,
) -> Result<ProjectSnapshot, String> {
    let old_project = inner.project.clone();
    if inner.project.presets.iter().any(|p| p.name == name) {
        return Err(format!("Preset '{}' already exists", name));
    }
    inner.project.presets.push(ast::PresetDef {
        create_from: None,
        state: None,
        name,
        source: Some(source),
        plugin,
        program,
        patch,
        file,
        root_note: None,
        params: vec![],
        effects: vec![],
        extends: None,
        bend_range: None,
    });
    resync_with_undo(
        inner,
        old_project,
        UndoEdit::new("preset add", UndoScope::Preset),
    )?;
    Ok(snapshot(inner))
}

crate::commands::score_ipc::score_command! {[]
/// Remove a preset definition
pub fn remove_preset(name: String, state: State<AppState>) -> Result<ProjectSnapshot, String> {
    let mut inner = state.lock_inner();
    let old_project = inner.project.clone();
    inner.project.presets.retain(|p| p.name != name);
    inner.project.properties.control_links.retain(|link| {
        !matches!(&link.source, ast::ControlLinkSource::PresetMacro { preset, .. } if preset == &name)
    });
    // Clear preset ref from any tracks using it
    for track in &mut inner.project.tracks {
        if track.preset.as_deref() == Some(&name) {
            track.preset = None;
        }
    }
    let mut edit = UndoEdit::new("preset remove", UndoScope::Preset);
    if old_project.properties.control_links != inner.project.properties.control_links {
        edit = edit.with_scope(UndoScope::Automation);
    }
    resync_with_undo(&mut inner, old_project, edit)?;
    Ok(snapshot(&inner))
}
}

crate::commands::score_ipc::score_command! {[]
/// Update the GM program for an existing SoundFont preset without changing track assignments.
///
/// The resync may open the audio device and prepare a SoundFont bank, so it runs
/// on the blocking pool: the webview thread must keep painting the panel that
/// asked for the change.
pub async fn set_preset_program(
    name: String,
    program: u8,
    app: tauri::AppHandle,
) -> Result<ProjectSnapshot, String> {
    run_blocking(move || {
        let state = app.state::<AppState>();
        set_preset_program_blocking(&state, name, program)
    })
    .await
}
}

/// The preset-program mutation without the Tauri wrapper. Shared with tests.
pub(crate) fn set_preset_program_blocking(
    state: &AppState,
    name: String,
    program: u8,
) -> Result<ProjectSnapshot, String> {
    let mut inner = state.lock_inner();
    let old_project = inner.project.clone();
    let preset = inner
        .project
        .presets
        .iter_mut()
        .find(|p| p.name == name)
        .ok_or_else(|| format!("Preset '{}' not found", name))?;
    if preset.source.as_deref() != Some("soundfont") {
        return Err(format!("Preset '{}' is not a SoundFont preset", name));
    }
    preset.program = Some(program);
    resync_with_undo(
        &mut inner,
        old_project,
        UndoEdit::new("preset program", UndoScope::Preset),
    )?;
    Ok(snapshot(&inner))
}

crate::commands::score_ipc::score_command! {[]
/// Add, update, or remove a preset parameter. Preset params are used for
/// plugin state, profile manifests, CC mappings, drum maps, and render hints.
pub fn set_preset_param(
    name: String,
    param_name: String,
    param_value: Option<String>,
    state: State<AppState>,
) -> Result<ProjectSnapshot, String> {
    let mut inner = state.lock_inner();
    owned_gestures::apply_single_parameter(&mut inner, name, param_name, param_value)
}
}

crate::commands::score_ipc::score_command! {[]
/// Add, update, or remove multiple preset parameters as one undoable mutation.
/// A whole-patch load runs on the blocking pool: it clones the project, resolves
/// every preset inherit and re-serialises the DSL, which must not hold the UI.
pub async fn set_preset_params(
    name: String,
    params: Vec<(String, Option<String>)>,
    replace_synth: Option<bool>,
    effects: Option<Vec<ast::Effect>>,
    patch_label: Option<String>,
    app: tauri::AppHandle,
) -> Result<ProjectSnapshot, String> {
    let replace_synth = replace_synth.unwrap_or(false);
    // Claimed at arrival, not inside the task: the blocking pool may start the
    // newer click first, and the ticket is what remembers the click order.
    let ticket = replace_synth.then(|| app.state::<AppState>().patch_load.begin());
    run_blocking(move || {
        let state = app.state::<AppState>();
        set_preset_params_blocking(
            &state,
            name,
            params,
            replace_synth,
            effects,
            patch_label,
            ticket,
        )
    })
    .await
}
}

/// The preset-batch mutation without the Tauri wrapper. Shared with tests.
pub(crate) fn set_preset_params_blocking(
    state: &AppState,
    name: String,
    params: Vec<(String, Option<String>)>,
    replace_synth: bool,
    effects: impl Into<Option<Vec<ast::Effect>>>,
    patch_label: Option<String>,
    ticket: Option<u64>,
) -> Result<ProjectSnapshot, String> {
    owned_gestures::apply_parameter_batch(
        state,
        owned_gestures::PresetParameterBatch {
            name,
            params,
            replace_synth,
            effects: effects.into(),
            patch_label,
            ticket,
        },
        None,
    )
}

crate::commands::score_ipc::score_command! {[]
/// Replace the preset's parameters with a seeded, safety-bounded variation.
/// The patch label records the seed so a variation can be reproduced from the CLI.
pub fn randomize_preset(
    name: String,
    seed: u64,
    state: State<AppState>,
) -> Result<ProjectSnapshot, String> {
    let mut inner = state.lock_inner();
    owned_gestures::apply_randomize_preset(&mut inner, &name, seed)
}
}

/// Detach the resolved patch and swap in a seeded variation. Shared with tests.
pub(crate) fn randomize_preset_in_project(
    project: &mut ast::Project,
    name: &str,
    seed: u64,
) -> Result<(), String> {
    let resolved = oc_dsl::preset::resolve(project)?;
    let source = resolved
        .presets
        .iter()
        .find(|preset| preset.name == name)
        .ok_or_else(|| format!("Preset '{name}' not found"))?;
    if source.plugin.as_deref() != Some(oc_synth::synth::PLUGIN_ID) {
        return Err("Randomisation requires an OpenSynth preset".into());
    }
    let mut replacement = source.clone();
    replacement.params = oc_synth::synth::random::randomize_params(&source.params, seed);
    replacement.extends = None;
    replacement.patch = Some(format!("Random {seed}"));
    let index = project
        .presets
        .iter()
        .position(|preset| preset.name == name)
        .ok_or_else(|| format!("Preset '{name}' not found"))?;
    project.presets[index] = replacement;
    Ok(())
}

/// What a macro learn did to the preset's matrix.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MacroLearnStatus {
    /// A free slot now holds `macro → control destination`.
    Bound,
    /// The existing `macro → control destination` route was cleared.
    Unbound,
    /// The control has no matrix destination; nothing was written.
    Unsupported,
    /// All 64 slots are in use; nothing was written.
    Full,
}

/// One learn outcome plus the ids the editor needs to name the route.
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MacroLearnResult {
    pub status: MacroLearnStatus,
    /// 1-based matrix slot that changed; absent when nothing was written.
    pub slot: Option<usize>,
    /// Numeric `mod.N.destination` the control drives, when it has one.
    pub destination: Option<usize>,
    /// Numeric `mod.N.source` written on a bind.
    pub source: Option<usize>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
/// Result of a macro learn edit.
pub struct MacroLearnResponse<S = ProjectSnapshot> {
    pub snapshot: S,
    pub result: MacroLearnResult,
}

crate::commands::score_ipc::desktop_score_envelope!(MacroLearnResponse { snapshot, result });

crate::commands::score_ipc::score_command! {[]
/// Learn (or unlearn) a macro route from a control click, as one undo step.
pub async fn synth_macro_learn(
    name: String,
    macro_index: usize,
    control: String,
    app: tauri::AppHandle,
) -> Result<MacroLearnResponse, String> {
    run_blocking(move || {
        let state = app.state::<AppState>();
        owned_gestures::apply_macro_learn_off_lock(&state, &name, macro_index, &control, None)
    })
    .await
}
}

/// Filter preset parameters to only state provenance plus modulation keys so
/// macro-learn inspection never decodes unrelated wavetables, samples, or IRs.
pub(crate) fn mod_route_inspection_params(
    params: &[(String, ast::ParamValue)],
) -> Vec<(String, ast::ParamValue)> {
    params
        .iter()
        .filter(|(key, _)| {
            matches!(
                key.as_str(),
                "open_synth_state_file" | "serum_file" | "serum_root"
            ) || key.starts_with("mod.")
        })
        .cloned()
        .collect()
}

/// Toggle one macro route for `control`: an existing route from the same macro
/// to the control's destination is cleared, otherwise the first free slot gets
/// `source = macro`, `destination = control default`, `amount = 0.5`.
///
/// A control without a default destination is reported as unsupported; no
/// route is written and no destination is guessed.
pub(crate) fn macro_learn_inner(
    project: &mut ast::Project,
    name: &str,
    macro_index: usize,
    control: &str,
    root: Option<&std::path::Path>,
) -> Result<MacroLearnResult, String> {
    if !(1..=8).contains(&macro_index) {
        return Err(format!("Macro {macro_index} out of range (1..=8)"));
    }
    let Some(destination) = oc_engine::dsp::schema::synth::learn_destination(control) else {
        return Ok(MacroLearnResult {
            status: MacroLearnStatus::Unsupported,
            slot: None,
            destination: None,
            source: None,
        });
    };
    let source = oc_synth::synth::macro_mod_source(macro_index - 1)
        .ok_or_else(|| format!("Macro {macro_index} out of range (1..=8)"))?;
    let source_id = usize::from(oc_synth::synth::mod_source_value(source));
    let destination_route = oc_synth::synth::mod_destination_from_value(destination as f64);

    // Resolve inherited routes first: an inherited route is learned/unlearned
    // the same way an explicit one is. Strip unrelated media assets (wavetables,
    // samples, convolution IRs) so macro learn never decodes audio files.
    let resolved = oc_dsl::preset::resolve(project)?;
    let preset = resolved
        .presets
        .iter()
        .find(|preset| preset.name == name)
        .ok_or_else(|| format!("Preset '{name}' not found"))?;
    let route_params = mod_route_inspection_params(&preset.params);
    let patch = crate::live_synth::patch(&route_params, root)?;

    let mut cleared = Vec::new();
    for (index, route) in patch.mod_routes.iter().enumerate() {
        if route.source == source
            && route.destination == destination_route
            && route.amount.abs() >= 0.0001
        {
            cleared.push(index + 1);
        }
    }
    if !cleared.is_empty() {
        let params: Vec<(String, Option<String>)> = cleared
            .iter()
            .map(|slot| (format!("mod.{slot}.amount"), Some("0".to_string())))
            .collect();
        apply_preset_params(project, name, params)?;
        return Ok(MacroLearnResult {
            status: MacroLearnStatus::Unbound,
            slot: cleared.first().copied(),
            destination: Some(destination),
            source: Some(source_id),
        });
    }

    let mut slot = None;
    for index in 0..MAX_MOD_ROUTES {
        let free = patch
            .mod_routes
            .get(index)
            .is_none_or(|route| route.amount.abs() < 0.0001);
        if free {
            slot = Some(index + 1);
            break;
        }
    }
    let Some(slot) = slot else {
        return Ok(MacroLearnResult {
            status: MacroLearnStatus::Full,
            slot: None,
            destination: Some(destination),
            source: Some(source_id),
        });
    };
    apply_preset_params(
        project,
        name,
        vec![
            (format!("mod.{slot}.source"), Some(source_id.to_string())),
            (
                format!("mod.{slot}.destination"),
                Some(destination.to_string()),
            ),
            (format!("mod.{slot}.amount"), Some("0.5".to_string())),
        ],
    )?;
    Ok(MacroLearnResult {
        status: MacroLearnStatus::Bound,
        slot: Some(slot),
        destination: Some(destination),
        source: Some(source_id),
    })
}

/// Replace a preset's parameters and provenance in one undoable step.
/// A caller may also supply a replacement host effect chain.
pub(crate) fn load_synth_patch_into_project(
    project: &mut ast::Project,
    name: &str,
    patch_label: Option<&str>,
    params: Vec<(String, Option<String>)>,
    effects: impl Into<Option<Vec<ast::Effect>>>,
) -> Result<(), String> {
    replace_synth_patch(project, name, params)?;
    let label = patch_label
        .map(str::trim)
        .filter(|label| !label.is_empty())
        .map(str::to_string);
    let preset = project
        .presets
        .iter_mut()
        .find(|preset| preset.name == name)
        .ok_or_else(|| format!("Preset '{name}' not found"))?;
    if let Some(effects) = effects.into() {
        preset.effects = effects;
    }
    preset.patch = label;
    Ok(())
}

pub(crate) fn replace_synth_patch(
    project: &mut ast::Project,
    name: &str,
    params: Vec<(String, Option<String>)>,
) -> Result<(), String> {
    let unknown = unknown_synth_params(&params);
    if !unknown.is_empty() {
        return Err(format!(
            "Unknown OpenSynth parameter(s): {}",
            unknown.join(", ")
        ));
    }
    let index = project
        .presets
        .iter()
        .position(|p| p.name == name)
        .ok_or_else(|| format!("Preset '{name}' not found"))?;
    let mut replacement = oc_dsl::preset::resolve_preset(&project.presets, name)?;
    if replacement.plugin.as_deref() != Some(oc_synth::synth::PLUGIN_ID) {
        return Err("Factory patch replacement requires an OpenSynth preset".into());
    }
    // Materialize inherited effects before detaching; synth parameters are replaced,
    // not merged. Parent presets and track routing remain untouched.
    let replaces_mpe = replacement
        .params
        .iter()
        .any(|(key, _)| MpeConfig::is_parameter(key) || is_provenance_file(key));
    replacement.extends = None;
    replacement.params.clear();
    replacement.file = None;
    replacement.patch = None;
    replacement.program = None;
    replacement.state = None;
    replacement.create_from = None;
    let previous = std::mem::replace(&mut project.presets[index], replacement);
    if let Err(error) = apply_preset_params_with_mpe_check(project, name, params, replaces_mpe) {
        project.presets[index] = previous;
        return Err(error);
    }
    Ok(())
}

pub(crate) use crate::device_catalog::unknown_synth_params;

pub(crate) fn apply_preset_params(
    project: &mut ast::Project,
    name: &str,
    params: Vec<(String, Option<String>)>,
) -> Result<(), String> {
    apply_preset_params_with_mpe_check(project, name, params, false)
}

fn apply_preset_params_with_mpe_check(
    project: &mut ast::Project,
    name: &str,
    params: Vec<(String, Option<String>)>,
    replaces_mpe: bool,
) -> Result<(), String> {
    let mut parsed_params = Vec::with_capacity(params.len());
    for (param_name, param_value) in params {
        let key = param_name.trim();
        if key.is_empty() {
            return Err("Preset parameter name cannot be empty".to_string());
        }

        let parsed = match param_value {
            Some(value) if !value.trim().is_empty() => Some(parse_param_value(&value)?),
            _ => None,
        };
        if parsed.is_some() && !oc_dsl::parser::is_parameter_key(key) {
            return Err(format!(
                "Invalid preset parameter key {key:?}: use an unquoted DSL identifier such as amp.attack or mod.1.source"
            ));
        }
        parsed_params.push((key.to_string(), parsed));
    }

    // Follow this preset's inheritance without making an unrelated broken
    // preset prevent repairing the requested one. Check each parameter before staging the edit.
    let open_synth = crate::device_catalog::is_open_synth_preset(project, name);
    if open_synth {
        let mut staged = oc_dsl::preset::resolve_preset(&project.presets, name)
            .map(|preset| preset.params)
            .unwrap_or_default();
        for (key, parsed) in &parsed_params {
            match parsed {
                Some(value) => {
                    if let Some(idx) = staged.iter().rposition(|(k, _)| k == key) {
                        staged[idx].1 = value.clone();
                        let mut i = 0;
                        staged.retain(|(k, _)| {
                            let keep = k != key || i == idx;
                            i += 1;
                            keep
                        });
                    } else {
                        staged.push((key.clone(), value.clone()));
                    }
                }
                None => staged.retain(|(k, _)| k != key),
            }
        }
        for (key, value) in &parsed_params {
            if let Some(value) = value {
                crate::device_catalog::validate_synth_value_in_context(key, value, &staged)?;
            }
        }
    }

    let index = project
        .presets
        .iter()
        .position(|p| p.name == name)
        .ok_or_else(|| format!("Preset '{}' not found", name))?;

    let preset = &mut project.presets[index];
    let check_mpe = replaces_mpe
        || parsed_params.iter().any(|(key, _)| {
            MpeConfig::is_parameter(key) || (open_synth && is_provenance_file(key))
        });
    let previous = check_mpe.then(|| preset.params.clone());
    for (key, parsed) in parsed_params {
        apply_preset_param(preset, key, parsed);
    }
    if let Some(previous) = previous
        && let Err(error) = oc_engine::mpe::validate_preset_mpe_edit(project, name)
    {
        project.presets[index].params = previous;
        return Err(error);
    }
    Ok(())
}

fn apply_preset_param(preset: &mut ast::PresetDef, key: String, parsed: Option<ast::ParamValue>) {
    match parsed {
        Some(parsed) => {
            // Retain only the last matching entry so duplicate keys in legacy
            // files cannot shadow the updated value on reload.
            if let Some(idx) = preset.params.iter().rposition(|(k, _)| k == &key) {
                preset.params[idx] = (key.clone(), parsed);
                let mut i = 0;
                preset.params.retain(|(k, _)| {
                    let keep = k != &key || i == idx;
                    i += 1;
                    keep
                });
            } else {
                preset.params.push((key, parsed));
            }
        }
        None => preset.params.retain(|(k, _)| k != &key),
    }
}

/// Resolve a preset for live keyboard or preset audition. In authored clip
/// projects, read the authored `@preset` directly so unplaced presets,
/// symbolic/unit-bearing parameters, and main-port inserts match playback.
pub(crate) fn resolve_audition_preset(
    inner: &crate::state::AppStateInner,
    preset_name: &str,
) -> Result<ast::PresetDef, String> {
    if let Some(doc) = inner.authored.as_ref()
        && let Some(def) = doc.project.presets.iter().find(|p| p.name == preset_name)
    {
        return authored_preset_to_audition_def(def);
    }
    oc_dsl::preset::resolve_preset(&inner.project.presets, preset_name)
}

fn authored_preset_to_audition_def(
    def: &oc_dsl::authored::PresetDefinition,
) -> Result<ast::PresetDef, String> {
    let mut params = def
        .playback_parameters()
        .map_err(|error| format!("Preset '{}' cannot be auditioned: {error}", def.name))?;
    let (source, plugin, program, file, root_note) = match &def.source {
        oc_dsl::authored::PresetSource::Device {
            kind,
            plugin,
            program,
            file,
            root_note,
        } => {
            let kind_str = match kind {
                oc_dsl::authored::DeviceKind::Builtin => "builtin",
                oc_dsl::authored::DeviceKind::Soundfont => "soundfont",
                oc_dsl::authored::DeviceKind::Sample => "sample",
                oc_dsl::authored::DeviceKind::Clap => "clap",
                oc_dsl::authored::DeviceKind::Vst3 => "vst3",
                oc_dsl::authored::DeviceKind::Vst2 => "vst2",
                oc_dsl::authored::DeviceKind::Au => "au",
                oc_dsl::authored::DeviceKind::Lv2 => "lv2",
            };
            let resolved_plugin = plugin.clone().or_else(|| {
                (kind == &oc_dsl::authored::DeviceKind::Builtin)
                    .then(|| oc_synth::synth::PLUGIN_ID.to_owned())
            });
            (
                Some(kind_str.to_owned()),
                resolved_plugin,
                *program,
                file.clone(),
                *root_note,
            )
        }
        oc_dsl::authored::PresetSource::Kit {
            max_voices,
            pads,
            layers,
        } => {
            if let Some(voices) = max_voices {
                params.push((
                    "kit.max_voices".into(),
                    ast::ParamValue::Number(f64::from(*voices)),
                ));
            }
            for pad in pads {
                if let Some(midi) = pad.note.checked_to_midi() {
                    params.push((
                        format!("pad.{}.note", pad.name),
                        ast::ParamValue::Number(f64::from(midi)),
                    ));
                }
                match pad.gain {
                    Some(oc_dsl::authored::Level::Db(db)) => {
                        params.push((format!("pad.{}.gain", pad.name), ast::ParamValue::Db(db)));
                    }
                    Some(oc_dsl::authored::Level::Percent(pct)) => {
                        let db = if pct > 0.0 {
                            20.0 * (pct / 100.0).log10()
                        } else {
                            -120.0
                        };
                        params.push((format!("pad.{}.gain", pad.name), ast::ParamValue::Db(db)));
                    }
                    Some(oc_dsl::authored::Level::Silence) => {
                        params.push((
                            format!("pad.{}.gain", pad.name),
                            ast::ParamValue::Db(-120.0),
                        ));
                    }
                    None => {}
                }
                if let Some(decay) = pad.decay {
                    params.push((
                        format!("pad.{}.decay", pad.name),
                        ast::ParamValue::Time(decay.to_f64()),
                    ));
                }
                if let Some(one_shot) = pad.one_shot {
                    params.push((
                        format!("pad.{}.one_shot", pad.name),
                        ast::ParamValue::Bool(one_shot),
                    ));
                }
                if let Some(choke) = pad.choke {
                    params.push((
                        format!("pad.{}.choke", pad.name),
                        ast::ParamValue::Number(f64::from(choke)),
                    ));
                }
            }
            let mut pad_counts: std::collections::HashMap<&str, usize> =
                std::collections::HashMap::new();
            for layer in layers {
                let idx = pad_counts.entry(&layer.pad).or_insert(0);
                let n = *idx;
                *idx += 1;
                params.push((
                    format!("layer.{}.{n}.sample", layer.pad),
                    ast::ParamValue::String(layer.sample.clone()),
                ));
                params.push((
                    format!("layer.{}.{n}.low", layer.pad),
                    ast::ParamValue::Number(f64::from(layer.low)),
                ));
                params.push((
                    format!("layer.{}.{n}.high", layer.pad),
                    ast::ParamValue::Number(f64::from(layer.high)),
                ));
            }
            (
                Some("builtin".to_owned()),
                Some(oc_synth::drumkit::PLUGIN_ID.to_owned()),
                None,
                None,
                None,
            )
        }
    };
    let mut effects = Vec::new();
    if let Some(main_group) = def
        .effects
        .iter()
        .find(|group| group.selector.is_main_port())
    {
        for effect in &main_group.chain {
            effects.push(
                effect
                    .playback_definition()
                    .map_err(|error| format!("Preset '{}' insert error: {error}", def.name))?,
            );
        }
    }
    Ok(ast::PresetDef {
        name: def.name.clone(),
        source,
        plugin,
        program,
        bend_range: def.bend_range,
        patch: None,
        file,
        root_note,
        params,
        effects,
        extends: None,
        create_from: def.create_from.clone(),
        state: def.state.clone(),
    })
}

fn resolve_keyboard_preset(
    inner: &crate::state::AppStateInner,
    preset_name: &str,
) -> Result<ast::PresetDef, String> {
    let mut preset = resolve_audition_preset(inner, preset_name)?;
    if preset.plugin.as_deref() == Some(oc_synth::synth::PLUGIN_ID) {
        preset
            .params
            .extend(oc_engine::mpe::patch_params(&inner.project));
    }
    Ok(preset)
}

/// Prepare the selected patch without claiming the audio device.
#[tauri::command]
pub async fn warm_open_synth_keyboard(
    preset_name: String,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let preset = {
        let inner = state.lock_inner();
        resolve_keyboard_preset(&inner, &preset_name)?
    };
    crate::live_synth::warm_keyboard_trim(preset).await;
    Ok(())
}

/// Play a note on an OpenSynth preset without starting the transport.
/// Cold patch loading and audio-device opening run off the main thread without
/// holding `AppState` across file I/O or DSP preparation.
#[tauri::command]
pub async fn open_synth_note_on(
    preset_name: String,
    note: u8,
    velocity: u8,
    app: tauri::AppHandle,
) -> Result<Option<crate::audio::TransportSnapshot>, String> {
    run_blocking(move || {
        let state = app.state::<AppState>();
        let (preset, media, base) = {
            let mut inner = state.lock_inner();
            inner
                .audio
                .refuse_during_take("starting a synth audition")?;
            let preset = resolve_keyboard_preset(&inner, &preset_name)?;
            if preset.plugin.as_deref() != Some(oc_synth::synth::PLUGIN_ID) {
                // A hosted VST3 preset is audible through the instance its editor owns.
                if preset.source.as_deref() == Some("vst3") {
                    let keepalive =
                        inner
                            .vst3_editor_keepalives
                            .get(&preset_name)
                            .ok_or_else(|| {
                                "Open the plugin editor to audition this preset".to_string()
                            })?;
                    if !keepalive.note_on(note, velocity) {
                        return Err("Plugin preview queue is full".into());
                    }
                    return Ok(None);
                }
                return Err("Selected preset is not OpenSynth".into());
            }
            // Fast path: live synth is already warm for this preset; push immediately.
            if inner.audio.live_synth_active_for(&preset_name) {
                let tempo = inner.project.properties.tempo;
                inner.audio.live_synth_note_on(
                    &preset_name,
                    || unreachable!("warm live synth must not reload"),
                    tempo,
                    note,
                    velocity,
                )?;
                return Ok(None);
            }
            (
                preset,
                ProjectMedia::capture(&inner),
                DocumentBase::capture(&inner),
            )
        };
        // Cold path: load files & prepare DSP off `AppState`.
        let prepared = crate::live_synth::prepare_keyboard_patch(&preset, media.root())?;
        let mut prepared = Some(prepared);
        let mut inner = state.lock_inner();
        inner
            .audio
            .refuse_during_take("starting a synth audition")?;
        if !base.matches(&inner) {
            return Err(
                "The project changed while preparing the preset. Play the note again.".into(),
            );
        }
        let clock = oc_dsl::timing::ProjectClock::new(&inner.project.properties)?;
        let tempo = inner.project.properties.tempo;
        let opened = inner.audio.live_synth_note_on(
            &preset_name,
            || Ok(prepared.take().expect("prepared keyboard patch")),
            tempo,
            note,
            velocity,
        )?;
        if opened {
            state.audition.cancel_all();
            Ok(Some(inner.audio.transport_snapshot(&clock)?))
        } else {
            Ok(None)
        }
    })
    .await
}

/// Release a note on an open synth.
#[tauri::command]
pub fn open_synth_note_off(
    preset_name: String,
    note: u8,
    state: State<AppState>,
) -> Result<(), String> {
    let mut inner = state.lock_inner();
    if let Some(keepalive) = inner.vst3_editor_keepalives.get(&preset_name) {
        keepalive.note_off(note);
        return Ok(());
    }
    inner.audio.live_synth_note_off(&preset_name, note)
}

/// Prepare the pad off the app lock, then publish only the latest strike.
#[tauri::command]
pub async fn preview_drum_pad(
    preset_name: String,
    note: u8,
    velocity: Option<u8>,
    start_paused: Option<bool>,
    app: tauri::AppHandle,
) -> Result<(), String> {
    super::transport::with_native_start(app, move |state| {
        preview_drum_pad_inner(
            preset_name,
            note,
            velocity,
            start_paused.unwrap_or(false),
            state,
        )
    })
    .await
}

fn preview_drum_pad_inner(
    preset_name: String,
    note: u8,
    velocity: Option<u8>,
    start_paused: bool,
    state: &AppState,
) -> Result<(), String> {
    let started = std::time::Instant::now();
    let started_ns = crate::first_block::now_ns();
    let (generation, params, root, io, spec) = {
        let mut inner = state.lock_inner();
        let preset = resolve_audition_preset(&inner, &preset_name)?;
        if preset.plugin.as_deref() != Some(oc_synth::drumkit::PLUGIN_ID) {
            return Err(format!("Preset '{preset_name}' is not a drum kit"));
        }
        let params = preset.params;
        let root = inner
            .file_path
            .as_deref()
            .and_then(std::path::Path::parent)
            .map(std::path::Path::to_path_buf);
        inner.audio.replace_private_audition(start_paused)?;
        let generation = state.audition.begin(&preset_name);
        let io = inner.audio.audio_io.clone();
        let spec = io.spec();
        (generation, params, root, io, spec)
    };
    let result: Result<(), String> = (|| {
        if !state.audition.is_current(generation) {
            return Ok(());
        }
        #[cfg(test)]
        let simulated = state.audio_simulated();
        #[cfg(not(test))]
        let simulated = false;
        let stream = crate::audio::AudioState::open_drum_pad_preview(
            &io,
            &spec,
            simulated,
            started_ns,
            crate::audio::DrumPadPreview {
                params: &params,
                root: root.as_deref(),
                note,
                velocity: velocity.unwrap_or(110),
            },
        )?;
        let mut inner = state.lock_inner();
        if state.audition.is_current(generation) {
            inner.audio.install_audition_render(stream)?;
            state.audition.complete(generation, started);
        }
        Ok(())
    })();
    if let Err(error) = &result {
        state.audition.fail(generation, error.clone());
    }
    result
}

/// One imported external preset: the whole patch as project params plus the
/// provenance the header shows.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ExternalPresetImport {
    /// File name, shown as the preset's provenance label.
    pub label: String,
    /// Name and author declared inside the file, for the status line.
    pub name: String,
    pub author: String,
    /// Whole-patch batch: `serum_file` plus every numeric value the file
    /// declares. Keys absent here are reset by the load.
    pub params: Vec<(String, Option<String>)>,
    /// Bounded mapping review shown before changing the current preset.
    pub diagnostics: oc_synth::synth::foreign_preset::ImportDiagnostics,
}

/// External preset formats the importer crate reads.
pub(crate) const EXTERNAL_PRESET_FORMATS: &str = ".SerumPreset";

/// Parse an external preset file into a whole-patch batch, off the webview
/// thread: a preset file carries its own wavetables and mapping tables.
#[tauri::command]
pub async fn import_external_preset(path: String) -> Result<ExternalPresetImport, String> {
    run_blocking(move || import_external_preset_at(std::path::Path::new(&path))).await
}

pub(crate) fn import_external_preset_at(
    path: &std::path::Path,
) -> Result<ExternalPresetImport, String> {
    let text = path
        .to_str()
        .ok_or_else(|| format!("Preset path is not UTF-8: {}", path.display()))?;
    let label = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| format!("Invalid preset path: {text}"))?
        .to_string();
    let supported = path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("SerumPreset"));
    if !supported {
        return Err(format!(
            "Unsupported preset file '{label}'. LOAD imports {EXTERNAL_PRESET_FORMATS} files; \
             factory and user-library presets are in the preset list."
        ));
    }
    let preset = oc_synth::synth::foreign_preset::ForeignPreset::load(path)
        .map_err(|error| format!("{label}: {error}"))?;
    let metadata = preset.metadata_summary();
    let mut diagnostics = oc_synth::synth::foreign_preset::ImportDiagnostics::default();
    let patch = preset.to_synth_patch_diagnosed(
        oc_synth::synth::foreign_preset::infer_content_root(path).as_deref(),
        &mut diagnostics,
    );
    let name = if metadata.name.trim().is_empty() {
        &label
    } else {
        &metadata.name
    };
    if [name, &metadata.author].into_iter().any(|field| {
        !field.trim().is_empty() && field.len() > oc_synth::synth::document::MAX_METADATA_BYTES
    }) {
        return Err(format!("{label}: invalid preset metadata"));
    }
    let mut params: Vec<(String, Option<String>)> = patch
        .to_project_params()
        .map_err(|error| format!("{label}: {error}"))?
        .iter()
        .map(|(key, value)| (key.clone(), Some(param_text(value))))
        .collect();
    // Provenance plus the single-file asset slots the load must not inherit.
    params.push(("serum_file".into(), Some(text.to_string())));
    for key in [
        "wavetable.file",
        "open_synth_state_file",
        "osc.a.wavetable_file",
        "osc.b.wavetable_file",
        "osc.c.wavetable_file",
        "osc.a.granular.sample",
        "osc.b.granular.sample",
        "osc.c.granular.sample",
        "osc.a.spectral.sample",
        "osc.b.spectral.sample",
        "osc.c.spectral.sample",
    ] {
        params.push((key.into(), None));
    }
    Ok(ExternalPresetImport {
        label,
        name: metadata.name,
        author: metadata.author,
        params,
        diagnostics,
    })
}

/// Batch text that `parse_param_value` reads back to the same value.
pub(super) fn param_text(value: &ast::ParamValue) -> String {
    match value {
        ast::ParamValue::Number(number) => number.to_string(),
        ast::ParamValue::Db(number) => format!("{number}dB"),
        ast::ParamValue::Percentage(number) => format!("{number}%"),
        ast::ParamValue::Frequency(number) => format!("{number}Hz"),
        ast::ParamValue::Cents(number) => format!("{number}ct"),
        ast::ParamValue::Time(number) => format!("{number}s"),
        ast::ParamValue::String(text) => serde_json::to_string(text).expect("JSON string"),
        ast::ParamValue::Bool(flag) => flag.to_string(),
        ast::ParamValue::Array(values) => format!(
            "[{}]",
            values
                .iter()
                .map(|value| value.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

// ============================================================================
// Built-in synth parameter automation
// ============================================================================

/// One transaction key per preset parameter; separate from the hosted-plugin
/// namespace so an OpenSynth preset and a plugin preset cannot collide.
fn synth_gesture_key(preset_name: &str, param_key: &str) -> String {
    format!("synth\0{preset_name}\0{param_key}")
}

fn validate_synth_automation_track(
    inner: &crate::state::AppStateInner,
    preset_name: &str,
    track_index: usize,
) -> Result<usize, String> {
    let track = inner
        .project
        .tracks
        .get(track_index)
        .ok_or_else(|| format!("Track index {track_index} out of range"))?;
    if track.preset.as_deref() != Some(preset_name) {
        return Err(format!(
            "Track {track_index} does not use preset '{preset_name}'"
        ));
    }
    let (preset_index, preset) = inner
        .project
        .presets
        .iter()
        .enumerate()
        .find(|(_, preset)| preset.name == preset_name)
        .ok_or_else(|| format!("Preset '{preset_name}' not found"))?;
    if preset.plugin.as_deref() != Some("builtin.open_synth") {
        return Err(format!("Preset '{preset_name}' is not an OpenSynth preset"));
    }
    Ok(preset_index)
}

/// Begin one built-in synth automation transaction. Intermediate points update
/// the preset and the live parameter, but only `end` commits one undo entry.
#[tauri::command]
pub fn begin_synth_param_gesture(
    preset_name: String,
    track_index: usize,
    param_key: String,
    state: State<AppState>,
) -> Result<(), String> {
    let mut inner = state.lock_inner();
    begin_synth_param_gesture_inner(&mut inner, &preset_name, track_index, &param_key)
}

pub(crate) fn begin_synth_param_gesture_inner(
    inner: &mut crate::state::AppStateInner,
    preset_name: &str,
    track_index: usize,
    param_key: &str,
) -> Result<(), String> {
    owned_gestures::begin_synth_recording(inner, preset_name, track_index, param_key, false)
        .map(|_| ())
}

crate::commands::score_ipc::score_command! {[]
/// Append/replace a point in the active gesture at `position`. `normalized` is
/// the lane value; `physical` also updates the preset and the live parameter so
/// a drag is audible while it writes.
pub fn update_synth_param_gesture(
    preset_name: String,
    param_key: String,
    normalized: f64,
    physical: Option<f64>,
    position: ast::BarBeat,
    state: State<AppState>,
) -> Result<crate::commands::clip_reply::EditReply, String> {
    let mut inner = state.lock_inner();
    update_synth_param_gesture_inner(
        &mut inner,
        &preset_name,
        &param_key,
        normalized,
        physical,
        position,
    )?;
    Ok(super::shared::score_automation_reply(&inner))
}
}

pub(crate) fn update_synth_param_gesture_inner(
    inner: &mut crate::state::AppStateInner,
    preset_name: &str,
    param_key: &str,
    normalized: f64,
    physical: Option<f64>,
    position: ast::BarBeat,
) -> Result<(), String> {
    owned_gestures::publish_synth_recording_point(
        inner,
        preset_name,
        param_key,
        owned_gestures::SynthRecordingPoint {
            normalized,
            physical,
            position,
            owner: None,
        },
    )
}

#[tauri::command]
pub fn end_synth_param_gesture(
    preset_name: String,
    param_key: String,
    state: State<AppState>,
) -> Result<crate::commands::clip_reply::EditReply, String> {
    let mut inner = state.lock_inner();
    end_synth_param_gesture_inner(&mut inner, &preset_name, &param_key)?;
    Ok(super::shared::score_automation_close(&inner))
}

pub(crate) fn end_synth_param_gesture_inner(
    inner: &mut crate::state::AppStateInner,
    preset_name: &str,
    param_key: &str,
) -> Result<(), String> {
    owned_gestures::finish_synth_recording(inner, preset_name, param_key, None).map(|_| ())
}

crate::commands::score_ipc::score_command! {[]
/// Drop the built-in automation lane that targets `param_key`, as one undo entry.
pub fn remove_synth_param_automation(
    track_index: usize,
    param_key: String,
    state: State<AppState>,
) -> Result<ProjectSnapshot, String> {
    let mut inner = state.lock_inner();
    remove_synth_param_automation_inner(&mut inner, track_index, &param_key)?;
    Ok(snapshot(&inner))
}
}

pub(crate) fn remove_synth_param_automation_inner(
    inner: &mut crate::state::AppStateInner,
    track_index: usize,
    param_key: &str,
) -> Result<(), String> {
    let param_key = param_key.trim();
    if param_key.is_empty() {
        return Err("Synth parameter name cannot be empty".into());
    }
    let lane_param = plugin_automation_lane_name(param_key);
    let track = inner
        .project
        .tracks
        .get_mut(track_index)
        .ok_or_else(|| format!("Track index {track_index} out of range"))?;
    if !track.automation().any(|lane| lane.param == lane_param) {
        return Err(format!("No automation lane for '{param_key}'"));
    }
    let old_project = inner.project.clone();
    let kept: Vec<ast::AutomationLane> = inner.project.tracks[track_index]
        .automation()
        .filter(|lane| lane.param != lane_param)
        .cloned()
        .collect();
    inner.project.tracks[track_index].set_automation_lanes(kept);
    resync_with_undo(
        inner,
        old_project,
        UndoEdit::new("automation remove", UndoScope::Automation),
    )?;
    Ok(())
}
