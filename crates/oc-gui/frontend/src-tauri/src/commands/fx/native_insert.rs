//! An insert's editor owns a separate native controller for parameter selection.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(target_os = "macos")]
use oc_audio::AudioEffect;
use oc_dsl::ast::{AutomationLane, AutomationPoint, Curve, ParamValue, TimeRange};
use oc_engine::dsp::HostedInsert;
use oc_host::params::ParamDescriptor;

use super::{UndoEdit, UndoScope, parse_target, resync_with_undo, snapshot};
use crate::commands::{
    clip_hosted_automation::{InsertTarget, authored_insert, publish_insert},
    clip_reply::EditReply,
    clip_scoped::Base,
    plugin_host::{NativeControl, NativePluginTouch, listed_automation_parameters, on_main},
};
use crate::state::AppStateInner;

#[derive(serde::Serialize)]
pub struct InsertControl {
    id: u32,
    title: String,
}

#[derive(serde::Serialize)]
pub struct InsertControls {
    session: u64,
    #[serde(serialize_with = "serialize_controls")]
    controls: Arc<[InsertControl]>,
    editor_open: bool,
    has_editor: bool,
}

fn serialize_controls<S: serde::Serializer>(
    controls: &Arc<[InsertControl]>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serde::Serialize::serialize(controls.as_ref(), serializer)
}

#[derive(serde::Serialize)]
pub struct InsertEditorStatus {
    editor_open: bool,
    touch: Option<NativePluginTouch>,
}

pub(crate) struct InsertEditorSession {
    owner: InsertOwner,
    plugin: String,
    instance: HostedInsert,
    controls: Arc<[InsertControl]>,
    editor_open: bool,
    vst3_touch: Option<Arc<oc_host::param_edit::ParamEditBus>>,
}

#[derive(Clone)]
enum InsertOwner {
    Score {
        base: Base,
        channel: String,
        index: usize,
    },
    Authored(InsertTarget),
}

impl InsertOwner {
    fn base(&self) -> Base {
        match self {
            Self::Score { base, .. } => *base,
            Self::Authored(target) => target.base(),
        }
    }
}

impl InsertEditorSession {
    fn select(&mut self) -> Option<NativePluginTouch> {
        if !self.editor_open {
            return None;
        }
        match &mut self.instance {
            HostedInsert::Vst3(_) => self.vst3_touch.as_ref()?.native_touch().map(Into::into),
            HostedInsert::Clap(instance) => {
                if instance.needs_flush() {
                    instance.flush_params();
                }
                instance.native_touch().map(Into::into)
            }
            _ => None,
        }
    }

    fn status(&mut self) -> InsertEditorStatus {
        self.editor_open = self.editor_open
            && match &self.instance {
                #[cfg(target_os = "macos")]
                HostedInsert::Vst3(instance) => {
                    instance.gui_handle().is_some_and(|gui| gui.is_open())
                }
                HostedInsert::Clap(instance) => !instance.was_gui_closed(),
                _ => false,
            };
        InsertEditorStatus {
            editor_open: self.editor_open,
            touch: self.select(),
        }
    }
}

static NEXT_SESSION: AtomicU64 = AtomicU64::new(1);

#[tauri::command]
pub(crate) async fn open_insert_automation_controls(
    owner: Option<String>,
    index: Option<usize>,
    revision: Option<u64>,
    authored: Option<InsertTarget>,
    editor: bool,
    app: tauri::AppHandle,
) -> Result<InsertControls, String> {
    on_main(&app, move |state| {
        let serial = NEXT_SESSION.fetch_add(1, Ordering::Relaxed);
        let (owner, effect, sample_rate, root, previous) = {
            let mut inner = state.lock_inner();
            let (owner, effect) = match (owner, index, revision, authored) {
                (Some(channel), Some(index), Some(revision), None) => {
                    inner.require_score()?;
                    crate::commands::arrangement::guard_gui_clip_edit(&inner, Some(revision))?;
                    let effect =
                        super::find_channel_effect(&inner.project, &channel, index)?.clone();
                    (
                        InsertOwner::Score {
                            base: Base::capture(&inner),
                            channel,
                            index,
                        },
                        effect,
                    )
                }
                (None, None, None, Some(target)) => (
                    InsertOwner::Authored(target),
                    authored_insert(&inner, target).map_err(|issue| issue.message)?,
                ),
                _ => return Err("Select one insert owner.".into()),
            };
            inner.insert_editor_serial = Some(serial);
            let previous = inner.insert_editor.take();
            (
                owner,
                effect,
                inner.audio.sample_rate,
                super::super::shared::project_root(&inner),
                previous,
            )
        };
        // Native retirement and restoration never hold the document lock.
        drop(previous);
        let oc_dsl::ast::EffectType::Plugin(plugin) = &effect.effect_type else {
            return Err("The selected device is not a hosted insert.".into());
        };
        let mut instance =
            oc_engine::dsp::inspect_hosted_insert(&effect, sample_rate, root.as_deref())?;
        let has_editor = match &instance {
            HostedInsert::Vst3(_) => cfg!(target_os = "macos"),
            HostedInsert::Clap(instance) => instance.has_gui(),
            _ => false,
        };
        #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
        let mut vst3_touch = None;
        let controls: Vec<_> = match &mut instance {
            HostedInsert::Vst3(instance) => {
                if editor {
                    #[cfg(target_os = "macos")]
                    {
                        let gui = instance
                            .try_gui_handle()?
                            .ok_or("This plug-in does not expose an editor.")?;
                        vst3_touch = Some(instance.bind_local_edits());
                        gui.open(instance.name())?;
                        instance.close_editor_on_retirement();
                    }
                    #[cfg(not(target_os = "macos"))]
                    return Err("Use the parameter list to pick a control on this platform.".into());
                }
                instance
                    .get_param_details()
                    .into_iter()
                    .filter(|control| control.can_automate && !control.hidden)
                    .map(|control| InsertControl {
                        id: control.id,
                        title: control.name,
                    })
                    .collect()
            }
            HostedInsert::Clap(instance) => {
                if editor {
                    instance.clear_gui_closed();
                    instance
                        .gui_ptrs()
                        .ok_or("This plug-in does not expose an editor.")?
                        .open()?;
                }
                instance
                    .parameter_read_plan()
                    .execute_on_main()?
                    .into_iter()
                    .filter(|control| control.automatable())
                    .map(|control| InsertControl {
                        id: control.id,
                        title: control.name,
                    })
                    .collect()
            }
            other => {
                if editor {
                    return Err("Use the parameter list to pick a control for this format.".into());
                }
                let surface = other.named_parameter_surface()?;
                listed_automation_parameters(surface.parameters(), None)
                    .map(|control| InsertControl {
                        id: control.index,
                        title: control.name.clone(),
                    })
                    .collect()
            }
        };
        let controls: Arc<[_]> = controls.into();
        let session = InsertEditorSession {
            owner,
            plugin: plugin.clone(),
            instance,
            controls: Arc::clone(&controls),
            editor_open: editor,
            vst3_touch,
        };
        let mut inner = state.lock_inner();
        session
            .owner
            .base()
            .check(&inner)
            .map_err(|issue| issue.message)?;
        if sample_rate != inner.audio.sample_rate {
            return Err("The audio configuration changed while the editor opened.".into());
        }
        if inner.insert_editor_serial != Some(serial) {
            return Err("A newer editor request replaced this session.".into());
        }
        inner.insert_editor = Some(session);
        Ok(InsertControls {
            session: serial,
            controls,
            editor_open: editor,
            has_editor,
        })
    })
}

// A vendor callback can pump native events and even replace the document.
// Keep a cancellable serial in state while the controller is checked out.
fn with_editor<T>(
    state: &crate::state::AppState,
    serial: u64,
    read: impl FnOnce(&mut InsertEditorSession) -> Result<T, String>,
) -> Result<(InsertOwner, T), String> {
    let mut editor = {
        let mut inner = state.lock_inner();
        if inner.insert_editor_serial != Some(serial) {
            return Err("The plug-in editor is no longer available.".into());
        }
        inner
            .insert_editor
            .as_ref()
            .ok_or("The plug-in editor is busy.")?
            .owner
            .base()
            .check(&inner)
            .map_err(|issue| issue.message)?;
        inner
            .insert_editor
            .take()
            .ok_or("The plug-in editor is busy.")?
    };
    let owner = editor.owner.clone();
    let result = read(&mut editor);
    let mut inner = state.lock_inner();
    if inner.insert_editor_serial != Some(serial) {
        return Err("The plug-in editor was replaced.".into());
    }
    inner.insert_editor = Some(editor);
    owner.base().check(&inner).map_err(|issue| issue.message)?;
    Ok((owner, result?))
}

#[tauri::command]
pub async fn poll_insert_automation_editor(
    session: u64,
    app: tauri::AppHandle,
) -> Result<InsertEditorStatus, String> {
    on_main(&app, move |state| {
        with_editor(state, session, |editor| Ok(editor.status())).map(|(_, status)| status)
    })
}

#[tauri::command]
pub async fn close_insert_automation_editor(
    session: u64,
    app: tauri::AppHandle,
) -> Result<(), String> {
    on_main(&app, move |state| {
        let closed = {
            let mut inner = state.lock_inner();
            if inner.insert_editor_serial == Some(session) {
                inner.insert_editor_serial = None;
                inner.insert_editor.take()
            } else {
                None
            }
        };
        drop(closed);
        Ok(())
    })
}

#[derive(serde::Deserialize)]
pub struct InsertClipRequest {
    session: u64,
    parameter: u32,
    touch: Option<NativePluginTouch>,
    range: TimeRange,
}

fn named_control<'a>(
    offered: &[InsertControl],
    current: &'a [ParamDescriptor],
    parameter: u32,
) -> Result<&'a ParamDescriptor, String> {
    let stale = || "The listed plug-in control changed. Select it again.".to_owned();
    let mut offered = offered.iter().filter(|row| row.id == parameter);
    let expected = offered.next().ok_or_else(stale)?;
    if offered.next().is_some() {
        return Err(stale());
    }
    listed_automation_parameters(current, Some(parameter))
        .find(|row| row.name == expected.title)
        .ok_or_else(stale)
}

fn read_control(
    editor: &mut InsertEditorSession,
    parameter: u32,
    touch: Option<NativePluginTouch>,
) -> Result<NativeControl, String> {
    let stale = || "The last touched plug-in control changed. Select it again.".to_owned();
    if let Some(touch) = touch
        && (touch.parameter_id != parameter || editor.status().touch != Some(touch))
    {
        return Err(stale());
    }
    let (key, label, stepped, value) = match &mut editor.instance {
        HostedInsert::Vst3(instance) => {
            let descriptor = instance
                .get_param_details()
                .into_iter()
                .find(|row| row.id == parameter && row.can_automate && !row.hidden)
                .ok_or("The plug-in cannot automate the selected control.")?;
            let value = if let Some(touch) = touch {
                editor
                    .vst3_touch
                    .as_ref()
                    .and_then(|bus| bus.native_touch_value((touch.generation, touch.parameter_id)))
            } else {
                instance.param_values(&[parameter]).first().copied()
            };
            (
                instance.automation_key(parameter, &descriptor.name),
                descriptor.name,
                descriptor.step_count > 0,
                value,
            )
        }
        HostedInsert::Clap(instance) => {
            let descriptor = instance
                .parameter_read_plan()
                .execute_on_main()?
                .into_iter()
                .find(|row| row.id == parameter && row.automatable())
                .ok_or("The plug-in cannot automate the selected control.")?;
            let raw = match touch {
                Some(touch) => instance
                    .native_touch_value((touch.generation, touch.parameter_id))
                    .ok_or_else(stale)?,
                None => descriptor.current,
            };
            let value = oc_host::params::normalize(raw, descriptor.min, descriptor.max);
            (
                instance.automation_key(parameter, &descriptor.name),
                descriptor.name.clone(),
                descriptor.stepped(),
                Some(value),
            )
        }
        other => {
            let surface = other.named_parameter_surface()?;
            let descriptor = named_control(&editor.controls, surface.parameters(), parameter)?;
            (
                oc_dsl::automation::named_insert_automation_key(&editor.plugin, &descriptor.name),
                descriptor.name.clone(),
                descriptor.steps.is_some_and(|steps| steps > 1),
                Some(descriptor.current),
            )
        }
    };
    if let Some(touch) = touch
        && editor.status().touch != Some(touch)
    {
        return Err(stale());
    }
    let value = value
        .filter(|value| value.is_finite())
        .ok_or("The control did not provide a usable value.")?;
    Ok(NativeControl {
        key,
        label,
        stepped,
        value,
    })
}

#[tauri::command]
pub async fn create_insert_automation_clip(
    request: InsertClipRequest,
    app: tauri::AppHandle,
    state: tauri::State<'_, crate::state::AppState>,
) -> Result<EditReply, String> {
    let InsertClipRequest {
        session,
        parameter,
        touch,
        range,
    } = request;
    let (owner, control) = on_main(&app, move |state| {
        with_editor(state, session, |editor| {
            read_control(editor, parameter, touch)
        })
    })?;
    match owner {
        InsertOwner::Score {
            base,
            channel,
            index,
        } => {
            let mut inner = state.lock_inner();
            inner.require_score()?;
            base.check(&inner).map_err(|issue| issue.message)?;
            if inner.insert_editor_serial != Some(session) {
                return Err("The plug-in editor was replaced.".into());
            }
            let curve = if control.stepped {
                Curve::Stairs
            } else {
                Curve::Linear
            };
            insert_clip(
                &mut inner,
                &channel,
                index,
                &control.key,
                range,
                curve,
                control.value,
            )?;
            let base = Base::capture(&inner);
            if let Some(editor) = inner.insert_editor.as_mut() {
                editor.owner = InsertOwner::Score {
                    base,
                    channel,
                    index,
                };
            }
            Ok(snapshot(&inner).into())
        }
        InsertOwner::Authored(target) => {
            let result = publish_insert(&state, target, session, range, parameter, control)
                .await
                .map_err(|issue| issue.message)?;
            if let Err(error) = close_insert_automation_editor(session, app).await {
                log::warn!("Could not close the hosted insert editor after capture: {error}");
            }
            Ok(result.into())
        }
    }
}

fn insert_clip(
    inner: &mut AppStateInner,
    owner: &str,
    index: usize,
    key: &str,
    range: TimeRange,
    curve: Curve,
    value: f64,
) -> Result<(), String> {
    let mut next = inner.project.clone();
    let target = parse_target(owner)?;
    super::find_channel_effect(&next, owner, index)?;
    let lane = AutomationLane {
        param: format!("fx{}.{key}", index + 1),
        time_range: Some(range.clone()),
        points: vec![AutomationPoint {
            position: range.start,
            value: ParamValue::Number(value),
            curve,
            tension: None,
            curvature: None,
        }],
        ..Default::default()
    };
    match target {
        super::Target::Track(track) => next.tracks[track].push_automation(lane),
        super::Target::Bus(bus) => next
            .buses
            .iter_mut()
            .find(|candidate| candidate.name == bus)
            .unwrap()
            .automation
            .push(lane),
        super::Target::Master => next.master.as_mut().unwrap().automation.push(lane),
    }
    oc_dsl::validate(&next).map_err(|errors| format!("Cannot create automation: {errors:?}"))?;
    let previous = std::mem::replace(&mut inner.project, next);
    resync_with_undo(
        inner,
        previous,
        UndoEdit::new("create insert automation clip", UndoScope::Project),
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use oc_dsl::ast::BarBeat;

    #[cfg(target_os = "macos")]
    #[test]
    fn native_insert_rejects_a_vst3_touch_after_the_window_closes_between_polls() {
        use oc_host::vst3_instance::{
            PreparedVst3Instance,
            test_support::{
                FAKE_PARAM_ID, FakeControl, editor_perform_edit, fake_editor_instance,
                install_plug_frame,
            },
        };

        let controller = Arc::new(FakeControl::default());
        let mut instance = fake_editor_instance(&controller, 2, 512);
        install_plug_frame(&mut instance);
        let bus = instance.bind_local_edits();
        editor_perform_edit(&controller, FAKE_PARAM_ID, 0.75);
        let touch = bus.native_touch().unwrap();
        assert_eq!(bus.native_touch_value(touch), Some(0.75));

        let state = crate::state::AppState::new();
        let mut editor = InsertEditorSession {
            owner: InsertOwner::Score {
                base: Base::capture(&state.lock_inner()),
                channel: "master".into(),
                index: 0,
            },
            plugin: "vst3.fixture".into(),
            instance: HostedInsert::Vst3(Box::new(PreparedVst3Instance::from_fixture(instance))),
            controls: Vec::new().into(),
            // The fake never opens a native window, but the prior poll's
            // cached open flag and the exact edit receipt are still present.
            editor_open: true,
            vst3_touch: Some(bus),
        };
        let result = read_control(&mut editor, FAKE_PARAM_ID, Some(touch.into()));
        assert!(matches!(result, Err(error) if error.contains("last touched")));
        assert!(!editor.editor_open);
    }

    #[test]
    fn named_insert_capture_requires_the_original_title_at_an_unambiguous_index() {
        let offered = [InsertControl {
            id: 1,
            title: "Input Gain".into(),
        }];
        let descriptor = |index, name: &str| ParamDescriptor {
            index,
            name: name.into(),
            unit: "dB".into(),
            min: -24.0,
            max: 24.0,
            current: 6.0,
            display: "6 dB".into(),
            normalized: 0.625,
            default: None,
            steps: None,
            automatable: true,
            by_passing: false,
            group: None,
        };
        let current = [descriptor(1, "Input Gain"), descriptor(2, "Output Gain")];
        assert_eq!(named_control(&offered, &current, 1).unwrap().current, 6.0);
        assert!(named_control(&offered, &current, 2).is_err());

        let reordered = [descriptor(1, "Output Gain"), descriptor(2, "Input Gain")];
        assert!(named_control(&offered, &reordered, 1).is_err());
        let duplicate_index = [descriptor(1, "Input Gain"), descriptor(1, "Output Gain")];
        assert!(named_control(&offered, &duplicate_index, 1).is_err());
        let duplicate_name = [descriptor(1, "Input Gain"), descriptor(2, "Input Gain")];
        assert!(named_control(&offered, &duplicate_name, 1).is_err());
    }

    #[test]
    fn native_insert_automation_follows_its_slot_through_a_move_and_round_trip() {
        let state = crate::state::AppState::new();
        let mut inner = state.lock_inner();
        crate::commands::open_project(&mut inner,
            "@project\n@bus Mix\n  effects:\n    - plugin(\"vst3.fixture\")\n    - plugin(\"vst3.fixture\")\n",
            None,
        ).unwrap();
        let range = TimeRange {
            start: BarBeat::new(1, 1, 0),
            end: BarBeat::new(2, 1, 0),
        };
        let key = oc_dsl::automation::vst3_automation_key([9; 16], 32, "Cutoff");
        insert_clip(
            &mut inner,
            "bus:Mix",
            1,
            &key,
            range.clone(),
            Curve::Linear,
            0.75,
        )
        .unwrap();
        assert_eq!(
            inner.project.buses[0].automation[0].param,
            format!("fx2.{key}")
        );
        let renamed = oc_dsl::automation::vst3_automation_key([9; 16], 32, "Filter");
        assert!(
            insert_clip(
                &mut inner,
                "bus:Mix",
                1,
                &renamed,
                range,
                Curve::Linear,
                0.2
            )
            .is_err()
        );
        crate::commands::fx::move_effect_inner(&mut inner, "bus:Mix", 1, 0).unwrap();
        let reopened = oc_dsl::parse(&inner.dsl_source).unwrap();
        oc_dsl::validate(&reopened).unwrap();
        assert_eq!(reopened.buses[0].automation[0].param, format!("fx1.{key}"));
        assert_eq!(
            reopened.buses[0].automation[0].points[0].value,
            ParamValue::Number(0.75)
        );
        crate::commands::fx::remove_effect_inner(&mut inner, "bus:Mix", 0).unwrap();
        let reopened = oc_dsl::parse(&inner.dsl_source).unwrap();
        oc_dsl::validate(&reopened).unwrap();
        let lane = &reopened.buses[0].automation[0];
        assert!(lane.muted && oc_dsl::automation::is_detached_effect_lane(&lane.param));
        assert_eq!(lane.points[0].value, ParamValue::Number(0.75));
    }
}
