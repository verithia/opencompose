//! Owner-scoped synth mutations and automation, admitted under the document lock.

use super::*;
use crate::commands::shared::{
    DocumentBase, ProjectMedia, check_replacement_state, replacement_state_path,
};
use crate::state::{
    AppStateInner, AutomationGestureBaseline, ScoreAutomationEdit, UndoGestureToken,
};
use oc_dsl::diff::TrackAutomationEdit;

pub(super) struct PresetParameterBatch {
    pub(super) name: String,
    pub(super) params: Vec<(String, Option<String>)>,
    pub(super) replace_synth: bool,
    pub(super) effects: Option<Vec<ast::Effect>>,
    pub(super) patch_label: Option<String>,
    pub(super) ticket: Option<u64>,
}

fn require_owner(inner: &AppStateInner, token: &UndoGestureToken) -> Result<(), String> {
    if inner.undo.is_owned_gesture_active(token) {
        Ok(())
    } else {
        Err("Undo gesture is no longer active for this document".into())
    }
}

pub(super) fn apply_randomize_preset(
    inner: &mut AppStateInner,
    name: &str,
    seed: u64,
) -> Result<ProjectSnapshot, String> {
    let old_project = inner.project.clone();
    randomize_preset_in_project(&mut inner.project, name, seed)?;
    inner.audio.invalidate_live_synth(name);

    resync_with_undo(
        inner,
        old_project,
        UndoEdit::new("randomize patch", UndoScope::Preset),
    )?;
    Ok(snapshot(inner))
}

/// Stage macro learn off `AppState` so external state file reads never hold the
/// global app lock, then verify `DocumentBase` (and optional gesture owner)
/// before committing.
pub(super) fn apply_macro_learn_off_lock(
    state: &AppState,
    name: &str,
    macro_index: usize,
    control: &str,
    token: Option<&UndoGestureToken>,
) -> Result<MacroLearnResponse, String> {
    let (base, media, mut staged_project) = {
        let inner = state.lock_inner();
        if let Some(token) = token {
            require_mutation_owner(&inner, token)?;
        }
        (
            DocumentBase::capture(&inner),
            ProjectMedia::capture(&inner),
            inner.project.clone(),
        )
    };
    let result = macro_learn_inner(
        &mut staged_project,
        name,
        macro_index,
        control,
        media.root(),
    )?;
    let mut inner = state.lock_inner();
    if let Some(token) = token {
        require_mutation_owner(&inner, token)?;
    }
    if !base.matches(&inner) {
        return Err("The project changed during macro learn. Try again.".into());
    }
    if matches!(
        result.status,
        MacroLearnStatus::Bound | MacroLearnStatus::Unbound
    ) {
        let old_project = std::mem::replace(&mut inner.project, staged_project);
        inner.audio.invalidate_live_synth(name);
        resync_with_undo(
            &mut inner,
            old_project,
            UndoEdit::new("macro learn", UndoScope::Preset),
        )?;
    }
    Ok(MacroLearnResponse {
        snapshot: snapshot(&inner),
        result,
    })
}

crate::commands::score_ipc::score_command! {[]
/// Randomize a preset under an owned undo gesture.
pub fn randomize_preset_owned(
    name: String,
    seed: u64,
    token: UndoGestureToken,
    state: State<AppState>,
) -> Result<ProjectSnapshot, String> {
    let mut inner = state.lock_inner();
    randomize_preset_owned_inner(&mut inner, &name, seed, &token)
}
}

fn randomize_preset_owned_inner(
    inner: &mut AppStateInner,
    name: &str,
    seed: u64,
    token: &UndoGestureToken,
) -> Result<ProjectSnapshot, String> {
    require_mutation_owner(inner, token)?;
    apply_randomize_preset(inner, name, seed)
}

crate::commands::score_ipc::score_command! {[]
/// Assign a control to a synth macro under an owned gesture.
pub async fn synth_macro_learn_owned(
    name: String,
    macro_index: usize,
    control: String,
    token: UndoGestureToken,
    app: tauri::AppHandle,
) -> Result<MacroLearnResponse, String> {
    run_blocking(move || {
        let state = app.state::<AppState>();
        apply_macro_learn_off_lock(&state, &name, macro_index, &control, Some(&token))
    })
    .await
}
}

#[cfg(test)]
fn macro_learn_owned_inner(
    inner: &mut AppStateInner,
    name: &str,
    macro_index: usize,
    control: &str,
    token: &UndoGestureToken,
) -> Result<MacroLearnResponse, String> {
    require_mutation_owner(inner, token)?;
    let old_project = inner.project.clone();
    let media = ProjectMedia::capture(inner);
    let result = macro_learn_inner(&mut inner.project, name, macro_index, control, media.root())?;
    if matches!(
        result.status,
        MacroLearnStatus::Bound | MacroLearnStatus::Unbound
    ) {
        inner.audio.invalidate_live_synth(name);
        resync_with_undo(
            inner,
            old_project,
            UndoEdit::new("macro learn", UndoScope::Preset),
        )?;
    }
    Ok(MacroLearnResponse {
        snapshot: snapshot(inner),
        result,
    })
}

pub(super) fn apply_single_parameter(
    inner: &mut AppStateInner,
    name: String,
    param_name: String,
    param_value: Option<String>,
) -> Result<ProjectSnapshot, String> {
    let old_project = inner.project.clone();
    let key = param_name.trim();
    apply_preset_params(
        &mut inner.project,
        &name,
        vec![(key.to_owned(), param_value)],
    )?;
    let preset = inner
        .project
        .presets
        .iter()
        .find(|p| p.name == name)
        .ok_or_else(|| format!("Preset '{name}' not found"))?;

    let numeric = preset
        .params
        .iter()
        .find(|(param, _)| param == key)
        .and_then(|(_, value)| {
            value.as_f64().or_else(|| match value {
                ast::ParamValue::String(text) => text.parse().ok(),
                _ => None,
            })
        });
    super::super::shared::resync_preset_parameter_with_undo(
        inner,
        old_project,
        UndoEdit::new("preset parameter", UndoScope::Preset),
        &name,
        key,
    )?;
    if let Some(value) = numeric {
        inner.audio.update_live_synth(&name, key, value);
    } else {
        inner.audio.invalidate_live_synth(&name);
    }
    Ok(snapshot(inner))
}

pub(super) fn apply_parameter_batch(
    state: &AppState,
    request: PresetParameterBatch,
    owner: Option<&UndoGestureToken>,
) -> Result<ProjectSnapshot, String> {
    let PresetParameterBatch {
        name,
        params,
        replace_synth,
        effects,
        patch_label,
        ticket,
    } = request;
    let _timer = oc_diag::perf_counter("cmd.set_preset_params.ms").map(oc_diag::Timer::start);
    oc_diag::diag_info!(
        "cmd: set_preset_params preset={name:?} params={} replace_synth={replace_synth} effects={}",
        params.len(),
        effects.as_ref().map_or(0, Vec::len)
    );
    let current = |inner: &AppStateInner| -> Result<bool, String> {
        if let Some(token) = owner {
            require_mutation_owner(inner, token)?;
        }
        Ok(!ticket.is_some_and(|ticket| state.patch_load.superseded(ticket)))
    };
    let mut inner = state.lock_inner();
    if !current(&inner)? {
        return Ok(snapshot(&inner));
    }
    if replace_synth && let Some(path) = replacement_state_path(&params) {
        let base = DocumentBase::capture(&inner);
        let media = ProjectMedia::capture(&inner);
        drop(inner);
        let checked = check_replacement_state(path, media.root());
        inner = state.lock_inner();
        if !current(&inner)? {
            return Ok(snapshot(&inner));
        }
        if !base.matches(&inner) {
            return Err("The project changed while loading the preset. Select it again.".into());
        }
        checked?;
    }
    let old_project = inner.project.clone();
    let label_to_record = if replace_synth {
        load_synth_patch_into_project(
            &mut inner.project,
            &name,
            patch_label.as_deref(),
            params,
            effects,
        )?;
        patch_label.clone()
    } else {
        apply_preset_params(&mut inner.project, &name, params)?;
        None
    };
    inner.audio.invalidate_live_synth(&name);

    resync_with_undo(
        &mut inner,
        old_project,
        UndoEdit::new("preset parameters", UndoScope::Preset),
    )?;
    let snap = snapshot(&inner);
    drop(inner);
    // Record "recently used" off-lock and only after resync succeeds so a failed
    // load never writes disk state and disk I/O never stalls `AppState`.
    if let Some(label) = label_to_record.as_deref() {
        super::super::patch::record_patch_use(label);
    }
    Ok(snap)
}

crate::commands::score_ipc::score_command! {[]
/// Set one preset parameter under an owned gesture.
pub fn set_preset_param_owned(
    name: String,
    param_name: String,
    param_value: Option<String>,
    token: UndoGestureToken,
    state: State<AppState>,
) -> Result<ProjectSnapshot, String> {
    let mut inner = state.lock_inner();
    set_preset_param_owned_inner(&mut inner, name, param_name, param_value, &token)
}
}

fn set_preset_param_owned_inner(
    inner: &mut AppStateInner,
    name: String,
    param_name: String,
    param_value: Option<String>,
    token: &UndoGestureToken,
) -> Result<ProjectSnapshot, String> {
    require_mutation_owner(inner, token)?;
    apply_single_parameter(inner, name, param_name, param_value)
}

crate::commands::score_ipc::score_command! {[]
/// Set several preset parameters under one owned gesture.
pub async fn set_preset_params_owned(
    name: String,
    params: Vec<(String, Option<String>)>,
    replace_synth: Option<bool>,
    effects: Option<Vec<ast::Effect>>,
    patch_label: Option<String>,
    token: UndoGestureToken,
    app: tauri::AppHandle,
) -> Result<ProjectSnapshot, String> {
    let replace_synth = replace_synth.unwrap_or(false);
    // A stale request cannot supersede a current patch click while it waits
    // for the blocking pool. Both ticket admission and the eventual mutation
    // verify the same owner while holding the project mutex.
    let ticket = {
        let state = app.state::<AppState>();
        let inner = state.lock_inner();
        require_mutation_owner(&inner, &token)?;
        replace_synth.then(|| state.patch_load.begin())
    };
    let request = PresetParameterBatch {
        name,
        params,
        replace_synth,
        effects,
        patch_label,
        ticket,
    };
    run_blocking(move || {
        let state = app.state::<AppState>();
        apply_parameter_batch(&state, request, Some(&token))
    })
    .await
}
}

use crate::commands::score_ipc::ParameterGestureEnd as OwnedSynthGestureEnd;

fn require_mutation_owner(inner: &AppStateInner, token: &UndoGestureToken) -> Result<(), String> {
    require_owner(inner, token)?;
    inner.refuse_in_preview()?;
    Ok(())
}

#[tauri::command]
/// Begin an owned synth parameter gesture.
pub fn begin_owned_synth_param_gesture(
    preset_name: String,
    track_index: usize,
    param_key: String,
    state: State<AppState>,
) -> Result<UndoGestureToken, String> {
    begin_owned_synth_param_gesture_inner(
        &mut state.lock_inner(),
        &preset_name,
        track_index,
        &param_key,
    )
}

#[tauri::command]
/// Begin a synth gesture guarded by a parameter target stamp.
pub fn begin_guarded_synth_param_gesture(
    preset_name: String,
    track_index: usize,
    param_key: String,
    expected_stamp: crate::state::ParameterTargetStamp,
    state: State<AppState>,
) -> Result<UndoGestureToken, String> {
    let mut inner = state.lock_inner();
    super::super::shared::require_parameter_admission(&inner, &expected_stamp)?;
    begin_owned_synth_param_gesture_inner(&mut inner, &preset_name, track_index, &param_key)
}

fn begin_owned_synth_param_gesture_inner(
    inner: &mut AppStateInner,
    preset_name: &str,
    track_index: usize,
    param_key: &str,
) -> Result<UndoGestureToken, String> {
    begin_synth_recording(inner, preset_name, track_index, param_key, true)
}

pub(super) fn begin_synth_recording(
    inner: &mut AppStateInner,
    preset_name: &str,
    track_index: usize,
    param_key: &str,
    expose_owner: bool,
) -> Result<UndoGestureToken, String> {
    inner.require_score()?;
    inner.refuse_in_preview()?;
    let preset_index = validate_synth_automation_track(inner, preset_name, track_index)?;
    let param_key = param_key.trim();
    if param_key.is_empty() {
        return Err("Synth parameter name cannot be empty".into());
    }
    let key = synth_gesture_key(preset_name, param_key);
    let stale = inner
        .plugin_automation_gestures
        .get(&key)
        .is_some_and(|gesture| !inner.undo.is_owned_gesture_active(&gesture.history_owner));
    if stale {
        inner.plugin_automation_gestures.remove(&key);
    }
    if inner.plugin_automation_gestures.contains_key(&key) {
        return Err(format!(
            "Automation gesture already active for '{param_key}'"
        ));
    }
    let token = inner
        .undo
        .begin_owned_gesture(UndoScope::Automation)
        .map_err(|error| error.to_string())?;
    let gesture = crate::state::PluginAutomationGesture {
        history_owner: token.clone(),
        owner: expose_owner.then(|| token.clone()),
        baseline: AutomationGestureBaseline::Synth {
            track_name: inner.project.tracks[track_index].name.clone(),
            preset_index,
            content_epoch: inner.content_epoch,
            inherited_audition: (!expose_owner)
                .then(|| inner.audio.capture_inherited_synth(&inner.project))
                .flatten()
                .map(Box::new),
        },
        track_index,
        lane_param: plugin_automation_lane_name(param_key),
    };
    inner.plugin_automation_gestures.insert(key, gesture);
    Ok(token)
}

fn synth_recording_session<'a>(
    inner: &'a AppStateInner,
    preset_name: &str,
    param_key: &str,
    owner: Option<&UndoGestureToken>,
) -> Result<&'a crate::state::PluginAutomationGesture, String> {
    inner.refuse_in_preview()?;
    if let Some(token) = owner {
        require_owner(inner, token)?;
    }
    let gesture = inner
        .plugin_automation_gestures
        .get(&synth_gesture_key(preset_name, param_key.trim()))
        .ok_or_else(|| format!("No active automation gesture for '{param_key}'"))?;
    if gesture.owner.as_ref() != owner {
        return Err("Owned automation gesture requires its token".into());
    }
    if !inner.undo.is_owned_gesture_active(&gesture.history_owner) {
        return Err("Automation gesture is no longer active for this document".into());
    }
    Ok(gesture)
}

crate::commands::score_ipc::score_command! {[]
/// Update the live synth parameter value.
pub fn update_owned_synth_param_gesture(
    preset_name: String,
    param_key: String,
    normalized: f64,
    physical: Option<f64>,
    position: ast::BarBeat,
    token: UndoGestureToken,
    state: State<AppState>,
) -> Result<crate::commands::clip_reply::EditReply, String> {
    let mut inner = state.lock_inner();
    update_owned_synth_param_gesture_inner(
        &mut inner,
        &preset_name,
        &param_key,
        OwnedSynthPoint {
            normalized,
            physical,
            position,
            token: &token,
        },
    )?;
    Ok(crate::commands::shared::score_automation_reply(&inner))
}
}

struct OwnedSynthPoint<'a> {
    normalized: f64,
    physical: Option<f64>,
    position: ast::BarBeat,
    token: &'a UndoGestureToken,
}

fn update_owned_synth_param_gesture_inner(
    inner: &mut AppStateInner,
    preset_name: &str,
    param_key: &str,
    point: OwnedSynthPoint<'_>,
) -> Result<(), String> {
    require_mutation_owner(inner, point.token)?;
    publish_synth_recording_point(
        inner,
        preset_name,
        param_key,
        SynthRecordingPoint {
            normalized: point.normalized,
            physical: point.physical,
            position: point.position,
            owner: Some(point.token),
        },
    )
}
pub(super) struct SynthRecordingPoint<'a> {
    pub normalized: f64,
    pub physical: Option<f64>,
    pub position: ast::BarBeat,
    pub owner: Option<&'a UndoGestureToken>,
}
pub(super) fn publish_synth_recording_point(
    inner: &mut AppStateInner,
    preset_name: &str,
    param_key: &str,
    point: SynthRecordingPoint<'_>,
) -> Result<(), String> {
    let gesture = synth_recording_session(inner, preset_name, param_key, point.owner)?;
    let history_owner = gesture.history_owner.clone();
    let track_index = gesture.track_index;
    let AutomationGestureBaseline::Synth {
        track_name,
        preset_index,
        ..
    } = &gesture.baseline
    else {
        return Err("Automation gesture target changed".into());
    };
    let track = inner
        .project
        .tracks
        .get(track_index)
        .filter(|track| track.name == *track_name && track.preset.as_deref() == Some(preset_name))
        .ok_or("Automation gesture target changed")?;
    let preset = inner
        .project
        .presets
        .get(*preset_index)
        .filter(|preset| {
            preset.name == preset_name && preset.plugin.as_deref() == Some("builtin.open_synth")
        })
        .ok_or("Automation gesture target changed")?;
    if !point.normalized.is_finite() {
        return Err("Automation value is not finite".into());
    }
    if point.physical.is_some_and(|physical| !physical.is_finite()) {
        return Err("Parameter value is not finite".into());
    }
    oc_dsl::timing::ProjectClock::new(&inner.project.properties)?
        .quarter_notes_at(&point.position)?;
    let param_key = param_key.trim();
    let updated_preset = if let Some(physical) = point.physical {
        if !oc_dsl::parser::is_parameter_key(param_key) {
            return Err(format!("Invalid preset parameter key {param_key:?}"));
        }
        let value = parse_param_value(&physical.to_string())?;
        crate::device_catalog::validate_synth_value(param_key, &value)?;
        let mut updated = preset.clone();
        apply_preset_param(&mut updated, param_key.to_owned(), Some(value));
        (updated != *preset).then_some((*preset_index, updated))
    } else {
        None
    };
    let lane_param = &gesture.lane_param;
    let slot = TrackAutomationEdit::lane_slot(track, lane_param);
    let previous_lane = slot.and_then(|slot| track.clips[slot].as_automation());
    let mut lane = previous_lane
        .cloned()
        .unwrap_or_else(|| ast::AutomationLane {
            param: lane_param.clone(),
            ..Default::default()
        });
    upsert_plugin_lane_point(&mut lane, point.position, point.normalized);
    let edit = ScoreAutomationEdit {
        track_index,
        lane_slot: slot,
        lane,
        preset: updated_preset,
    };
    inner.publish_scoped_score_automation(
        &history_owner,
        edit,
        UndoEdit::new("synth parameter automation", UndoScope::Automation)
            .with_scope(UndoScope::Preset),
    )?;
    if let Some(physical) = point.physical {
        inner
            .audio
            .update_live_synth(preset_name, param_key, physical);
    }

    Ok(())
}

#[tauri::command]
/// End the gesture and close its undo entry.
pub fn end_owned_synth_param_gesture(
    preset_name: String,
    param_key: String,
    token: UndoGestureToken,
    state: State<AppState>,
) -> Result<OwnedSynthGestureEnd, String> {
    end_owned_synth_param_gesture_inner(&mut state.lock_inner(), &preset_name, &param_key, &token)
}

fn end_owned_synth_param_gesture_inner(
    inner: &mut AppStateInner,
    preset_name: &str,
    param_key: &str,
    token: &UndoGestureToken,
) -> Result<OwnedSynthGestureEnd, String> {
    let closed = finish_synth_recording(inner, preset_name, param_key, Some(token))?;
    Ok(OwnedSynthGestureEnd {
        closed,
        snapshot: crate::commands::shared::score_automation_close(inner),
    })
}
pub(super) fn finish_synth_recording(
    inner: &mut AppStateInner,
    preset_name: &str,
    param_key: &str,
    owner: Option<&UndoGestureToken>,
) -> Result<bool, String> {
    let key = synth_gesture_key(preset_name, param_key.trim());
    let Some(session) = inner.plugin_automation_gestures.get(&key) else {
        return if owner.is_some() {
            Ok(false)
        } else {
            Err(format!("No active automation gesture for '{param_key}'"))
        };
    };
    if session.owner.as_ref() != owner {
        return if owner.is_some() {
            Ok(false)
        } else {
            Err("Owned automation gesture requires its token".into())
        };
    }
    if !inner.undo.is_owned_gesture_active(&session.history_owner) {
        return Ok(false);
    }
    let session = inner
        .plugin_automation_gestures
        .remove(&key)
        .expect("the exact session was checked under this lock");
    let AutomationGestureBaseline::Synth {
        content_epoch,
        inherited_audition,
        ..
    } = session.baseline
    else {
        unreachable!("the gesture key selects a synth session");
    };
    if owner.is_none() && content_epoch != inner.content_epoch {
        if let Some(before) = inherited_audition {
            inner
                .audio
                .invalidate_changed_synth_inheritance(*before, &inner.project);
        }
        inner.audio.mark_dirty();
        inner.audio.preload_project(&inner.project);
    }
    inner.undo.end_owned_gesture(&session.history_owner);
    Ok(true)
}

#[cfg(test)]
mod tests;
