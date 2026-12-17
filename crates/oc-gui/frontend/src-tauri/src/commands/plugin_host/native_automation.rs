use super::{lock_vst3_preview, on_main, plugin_automation_lane_name, resync_with_undo, snapshot};
use std::collections::HashMap;
use std::sync::Arc;

use crate::commands::ProjectSnapshot;
use crate::state::{AppStateInner, UndoEdit, UndoScope};
use oc_dsl::ast::{AutomationLane, AutomationPoint, Curve, ParamValue, TimeRange};
use oc_dsl::automation::normalize_param_name;
use oc_host::params::ParamDescriptor;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct NativePluginTouch {
    pub generation: u32,
    pub parameter_id: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub editor_session: Option<u64>,
}

impl From<(u32, u32)> for NativePluginTouch {
    fn from((generation, parameter_id): (u32, u32)) -> Self {
        Self {
            generation,
            parameter_id,
            editor_session: None,
        }
    }
}

pub(super) fn vst3_native_touch(
    inner: &AppStateInner,
    preset: &str,
    id: u64,
) -> Option<NativePluginTouch> {
    let session = inner.vst3_editor_session(preset, id)?;
    let (generation, parameter_id) = session.touches.bus(preset)?.native_touch()?;
    session
        .touches
        .after_open((generation, parameter_id))
        .then_some(NativePluginTouch {
            generation,
            parameter_id,
            editor_session: Some(id),
        })
}

fn vst3_touch_bus(
    inner: &AppStateInner,
    preset: &str,
    touch: NativePluginTouch,
) -> Option<Arc<oc_host::param_edit::ParamEditBus>> {
    let session = inner.vst3_editor_session(preset, touch.editor_session?)?;
    if !session
        .touches
        .after_open((touch.generation, touch.parameter_id))
    {
        return None;
    }
    session.touches.bus(preset)
}

#[derive(Debug, serde::Deserialize)]
pub struct NativeAutomationClipRequest {
    pub preset: String,
    pub track: usize,
    pub touch: NativePluginTouch,
    pub range: TimeRange,
    pub revision: u64,
}

#[derive(Debug, serde::Deserialize)]
pub struct ListedAutomationClipRequest {
    preset: String,
    track: usize,
    parameter_index: u32,
    expected_label: String,
    range: TimeRange,
    revision: u64,
}

/// A name-based lane needs a unique target even among controls it cannot write.
pub(crate) fn listed_automation_parameters(
    controls: &[ParamDescriptor],
    selected: Option<u32>,
) -> impl Iterator<Item = &ParamDescriptor> {
    let mut names = HashMap::new();
    let mut indices = HashMap::new();
    for row in controls {
        *indices.entry(row.index).or_insert(0usize) += 1;
        *names
            .entry(normalize_param_name(&row.name))
            .or_insert(0usize) += 1;
    }
    controls.iter().filter(move |row| {
        row.automatable
            && selected.is_none_or(|index| index == row.index)
            && indices.get(&row.index) == Some(&1)
            && row.current.is_finite()
            && (0.0..=1.0).contains(&row.normalized)
            && !row.name.trim().is_empty()
            && !row.name.chars().any(char::is_control)
            && names.get(&normalize_param_name(&row.name)) == Some(&1)
    })
}

crate::commands::score_ipc::score_command! {[]
/// Create the same scoped lane from a host-readable parameter panel.
pub async fn create_listed_plugin_automation_clip(
    request: ListedAutomationClipRequest,
    app: tauri::AppHandle,
) -> Result<ProjectSnapshot, String> {
    on_main(&app, move |state| {
        state.lock_inner().check_revision(Some(request.revision))?;
        let panel = super::plugin_panel(state, &request.preset)?;
        create_listed_clip(state, request, panel.surface.parameters())
    })
}
}

fn create_listed_clip(
    state: &crate::state::AppState,
    request: ListedAutomationClipRequest,
    controls: &[ParamDescriptor],
) -> Result<ProjectSnapshot, String> {
    let control = listed_automation_parameters(controls, Some(request.parameter_index))
        .find(|control| control.name == request.expected_label)
        .ok_or("The plug-in cannot automate the selected control.")?;
    let target = NativeAutomationClipRequest {
        preset: request.preset,
        track: request.track,
        range: request.range,
        revision: request.revision,
        touch: (0, request.parameter_index).into(),
    };
    let mut inner = state.lock_inner();
    create_clip(
        &mut inner,
        &target,
        &control.name,
        control.steps.is_some_and(|steps| steps > 1),
        control.normalized,
    )?;
    Ok(snapshot(&inner))
}

crate::commands::score_ipc::score_command! {[]
pub async fn create_native_plugin_automation_clip(
    request: NativeAutomationClipRequest,
    app: tauri::AppHandle,
) -> Result<ProjectSnapshot, String> {
    on_main(&app, move |state| {
        let control = read_native_control(state, &request.preset, request.revision, request.touch)?;
        let mut inner = state.lock_inner();
        create_clip(
            &mut inner,
            &request,
            &control.key,
            control.stepped,
            control.value,
        )?;
        Ok(snapshot(&inner))
    })
}
}

pub(crate) struct NativeControl {
    pub(crate) key: String,
    pub(crate) label: String,
    pub(crate) stepped: bool,
    pub(crate) value: f64,
}

/// Recheck both the editor receipt and its owning instance after all foreign
/// calls. The caller also checks the source revision at publication.
pub(crate) fn read_native_control(
    state: &crate::state::AppState,
    preset: &str,
    revision: u64,
    touch: NativePluginTouch,
) -> Result<NativeControl, String> {
    let (plan, preview) = {
        let inner = state.lock_inner();
        inner.check_revision(Some(revision))?;
        let plan = inner
            .plugin_instances
            .get(preset)
            .filter(|_| inner.open_clap_editors.contains(preset))
            .map(|instance| instance.parameter_read_plan());
        (plan, inner.vst3_plugin_instances.get(preset).cloned())
    };
    if let Some(plan) = plan {
        if touch.editor_session.is_some() {
            return Err("The plug-in editor is no longer available.".into());
        }
        let param = plan
            .execute_on_main()?
            .into_iter()
            .find(|param| param.id == touch.parameter_id && param.automatable())
            .ok_or("The plug-in cannot automate the selected control.")?;
        let inner = state.lock_inner();
        inner.check_revision(Some(revision))?;
        let instance = inner
            .plugin_instances
            .get(preset)
            .filter(|instance| plan.is_for(instance) && inner.open_clap_editors.contains(preset))
            .ok_or("The plug-in editor is no longer available.")?;
        let recorded = instance
            .native_touch_value((touch.generation, touch.parameter_id))
            .ok_or("The last touched plug-in control changed. Select it again.")?;
        let key = instance.automation_key(param.id, &param.name);
        let value = oc_host::params::normalize(recorded, param.min, param.max);
        return Ok(NativeControl {
            key,
            stepped: param.stepped(),
            label: param.name,
            value,
        });
    }
    let preview = preview.ok_or("The plug-in editor is no longer available.")?;
    if super::plugin_gui_closed(state, preset)? {
        return Err("The plug-in editor is no longer available.".into());
    }
    let bus = vst3_touch_bus(&state.lock_inner(), preset, touch)
        .ok_or("The plug-in editor is no longer available.")?;
    let mut instance = lock_vst3_preview(&preview);
    instance.absorb_editor_edits();
    let details = instance.get_param_details();
    let parameter = details
        .iter()
        .find(|param| param.id == touch.parameter_id && param.can_automate && !param.hidden)
        .ok_or("The plug-in cannot automate the selected control.")?;
    let parameter_key = instance.automation_key(parameter.id, &parameter.name);
    drop(instance);
    if super::plugin_gui_closed(state, preset)? {
        return Err("The plug-in editor is no longer available.".into());
    }
    let inner = state.lock_inner();
    inner.check_revision(Some(revision))?;
    if !inner
        .vst3_plugin_instances
        .get(preset)
        .is_some_and(|current| Arc::ptr_eq(current, &preview))
        || !vst3_touch_bus(&inner, preset, touch).is_some_and(|current| Arc::ptr_eq(&current, &bus))
    {
        return Err("The last touched plug-in control changed. Select it again.".into());
    }
    let value = bus
        .native_touch_value((touch.generation, touch.parameter_id))
        .ok_or("The last touched plug-in control changed. Select it again.")?;
    Ok(NativeControl {
        key: parameter_key,
        label: parameter.name.clone(),
        stepped: parameter.step_count > 0,
        value,
    })
}

fn create_clip(
    inner: &mut AppStateInner,
    request: &NativeAutomationClipRequest,
    name: &str,
    stepped: bool,
    value: f64,
) -> Result<(), String> {
    super::super::arrangement::guard_gui_clip_edit(inner, Some(request.revision))?;
    let mut next = inner.project.clone();
    let track = next
        .tracks
        .get_mut(request.track)
        .filter(|track| track.preset.as_deref() == Some(request.preset.as_str()))
        .ok_or("The selected track no longer owns this plug-in.")?;
    track.push_automation(AutomationLane {
        param: plugin_automation_lane_name(name),
        time_range: Some(request.range.clone()),
        points: vec![AutomationPoint {
            position: request.range.start.clone(),
            value: ParamValue::Number(value),
            curve: if stepped {
                Curve::Stairs
            } else {
                Curve::Linear
            },
            tension: None,
            curvature: None,
        }],
        ..Default::default()
    });
    oc_dsl::validate(&next).map_err(|errors| format!("Cannot create automation: {errors:?}"))?;
    let old = std::mem::replace(&mut inner.project, next);
    resync_with_undo(
        inner,
        old,
        UndoEdit::new("create automation clip", UndoScope::Project),
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use oc_dsl::ast::BarBeat;

    #[test]
    fn listed_clip_requires_the_menu_index_and_exact_label() {
        let state = crate::state::AppState::new();
        let mut inner = state.lock_inner();
        crate::commands::open_project(
            &mut inner,
            "@project\n@preset Keys\n  source: vst2\n  plugin: \"vst2:fixture\"\n\
             @track keys | instrument: synth/lead, preset: Keys\n",
            None,
        )
        .unwrap();
        let revision = inner.revision;
        let request = || ListedAutomationClipRequest {
            preset: "Keys".into(),
            track: 0,
            parameter_index: 7,
            expected_label: "Filter Cutoff".into(),
            range: TimeRange {
                start: BarBeat::new(2, 1, 0),
                end: BarBeat::new(3, 1, 0),
            },
            revision,
        };
        let cutoff = ParamDescriptor {
            index: 7,
            name: "Filter Cutoff".into(),
            unit: String::new(),
            min: 0.0,
            max: 1.0,
            current: 0.65,
            display: String::new(),
            normalized: 0.65,
            default: None,
            steps: None,
            automatable: true,
            by_passing: false,
            group: None,
        };
        let reordered = [
            ParamDescriptor {
                name: "Resonance".into(),
                ..cutoff.clone()
            },
            ParamDescriptor {
                index: 8,
                ..cutoff.clone()
            },
        ];
        let renamed = [ParamDescriptor {
            name: "Filter-Cutoff".into(),
            ..cutoff.clone()
        }];
        let ambiguous = [
            cutoff.clone(),
            ParamDescriptor {
                index: 8,
                name: "Filter-Cutoff".into(),
                automatable: false,
                ..cutoff.clone()
            },
        ];
        let source = inner.dsl_source.clone();
        drop(inner);
        let duplicate_index = [cutoff.clone(), reordered[0].clone()];
        for controls in [
            &reordered[..],
            &renamed[..],
            &ambiguous[..],
            &duplicate_index[..],
        ] {
            assert!(create_listed_clip(&state, request(), controls).is_err());
            let inner = state.lock_inner();
            assert_eq!(inner.dsl_source, source);
            assert_eq!(inner.revision, revision);
            assert_eq!(inner.project.tracks[0].automation_count(), 0);
            assert!(inner.undo.undo_entries().is_empty());
        }

        create_listed_clip(&state, request(), &[cutoff]).unwrap();
        let inner = state.lock_inner();
        let lane = inner.project.tracks[0].automation().next().unwrap();
        assert_eq!(lane.param, plugin_automation_lane_name("Filter Cutoff"));
        assert_eq!(lane.points[0].value, ParamValue::Number(0.65));
        assert_eq!(inner.undo.undo_entries().len(), 1);
    }

    #[test]
    fn reused_vst3_preview_keeps_touch_receipts_with_the_original_window() {
        use crate::plugin_keepalive::EditorKeepAlive;
        use crate::state::{Vst3EditorSession, Vst3EditorTouches};
        use oc_host::vst3_instance::test_support::{
            FAKE_PARAM_ID, FakeControl, editor_perform_edit, fake_editor_instance,
        };

        let state = crate::state::AppState::new();
        let preset = "vst3-window-session-fixture";
        let controller = Arc::new(FakeControl::default());
        let mut instance = fake_editor_instance(&controller, 2, 512);
        let bus = instance.bind_local_edits();
        let preview = Arc::new(std::sync::Mutex::new(instance));
        let mut inner = state.lock_inner();
        inner
            .vst3_plugin_instances
            .insert(preset.into(), Arc::clone(&preview));
        inner
            .vst3_editor_keepalives
            .insert(preset.into(), EditorKeepAlive::for_test(false));
        let first = Vst3EditorSession::new(&preview, Vst3EditorTouches::preview(Some(bus.clone())));
        let first_id = first.id;
        inner.vst3_editor_sessions.insert(preset.into(), first);
        editor_perform_edit(&controller, FAKE_PARAM_ID, 0.25);
        let original = bus.native_touch().unwrap();
        assert!(
            inner
                .vst3_editor_session(preset, first_id)
                .unwrap()
                .touches
                .after_open(original)
        );

        // Closing from a second view leaves the same preview and edit bus available.
        inner.vst3_editor_keepalives.remove(preset);
        assert!(inner.vst3_editor_session(preset, first_id).is_none());

        let second =
            Vst3EditorSession::new(&preview, Vst3EditorTouches::preview(Some(bus.clone())));
        let second_id = second.id;
        inner.vst3_editor_sessions.insert(preset.into(), second);
        inner
            .vst3_editor_keepalives
            .insert(preset.into(), EditorKeepAlive::for_test(false));
        assert!(inner.vst3_editor_session(preset, first_id).is_none());
        let current = inner.vst3_editor_session(preset, second_id).unwrap();
        assert!(!current.touches.after_open(original));

        editor_perform_edit(&controller, FAKE_PARAM_ID, 0.75);
        let fresh = bus.native_touch().unwrap();
        assert!(current.touches.after_open(fresh));
        assert_eq!(bus.native_touch_value(fresh), Some(0.75));
        assert!(
            vst3_touch_bus(
                &inner,
                preset,
                NativePluginTouch {
                    generation: fresh.0,
                    parameter_id: fresh.1,
                    editor_session: Some(first_id),
                }
            )
            .is_none()
        );
    }

    #[test]
    fn creates_one_scoped_stepped_lane_on_the_selected_plugin_track() {
        let state = crate::state::AppState::new();
        let mut inner = state.lock_inner();
        crate::commands::open_project(
            &mut inner,
            "@project\n@preset Keys\n  source: vst3\n  plugin: \"fixture\"\n\
             @track a | instrument: synth/lead, preset: Keys\n\
             @track b | instrument: synth/lead, preset: Keys\n",
            None,
        )
        .unwrap();
        let request = NativeAutomationClipRequest {
            preset: "Keys".into(),
            track: 1,
            touch: (1, 7).into(),
            range: TimeRange {
                start: BarBeat::new(2, 1, 0),
                end: BarBeat::new(3, 1, 0),
            },
            revision: inner.revision,
        };
        create_clip(&mut inner, &request, "Mode", true, 0.75).unwrap();
        assert_eq!(inner.project.tracks[0].automation_count(), 0);
        let lane = inner.project.tracks[1].automation().next().unwrap();
        assert_eq!(lane.time_range, Some(request.range.clone()));
        assert_eq!(lane.points[0].curve, Curve::Stairs);
        assert_eq!(lane.points[0].value, ParamValue::Number(0.75));
        assert_eq!(inner.undo.undo_entries().len(), 1);
        let before = inner.dsl_source.clone();
        let conflicting = NativeAutomationClipRequest {
            revision: inner.revision,
            ..request
        };
        assert!(create_clip(&mut inner, &conflicting, "Mode", true, 0.5).is_err());
        assert_eq!(inner.dsl_source, before);
        assert_eq!(inner.undo.undo_entries().len(), 1);
    }
}
