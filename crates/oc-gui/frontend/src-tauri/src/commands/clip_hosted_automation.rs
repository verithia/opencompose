//! Capture a live hosted control and insert one source-preserving authored edit.
use super::{
    clip_reply::EditReply,
    clip_scoped::{Base, Ids, publication},
    plugin_host::{
        NativePluginTouch, load_plugin_for_preset_blocking, on_main, read_native_control,
    },
    shared::run_blocking,
};
use crate::state::{
    AppState, AppStateInner,
    clip_document::{
        Candidate, Issue,
        splice::{append_definitions, append_placement},
    },
    lock_vst3_preview,
};
use oc_dsl::{
    address::{Address, ParameterIdentity},
    ast::{Curve, TimeRange},
    authored::{
        AutomationClip, AutomationPoint, BoundaryFades, ClipContent, ClipDefinition, ClipId,
        ClipReference, HostedReceiver, InstrumentId, PlacedContent, Placement, PlacementId,
        PointId, Project, ProjectRange, StepMode, TrackId, TrackRow, Value,
        lowering::performance_key,
    },
    position::Position,
    units::Rational,
};
use serde::{Deserialize, Serialize};

mod insert;
mod listed;
pub(crate) use insert::{InsertTarget, authored_insert, publish_insert};

#[derive(Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ControlTarget {
    base: Base,
    placement_id: PlacementId,
    clip_id: ClipId,
    instrument_id: InstrumentId,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CaptureRequest {
    target: ControlTarget,
    parameter_id: u32,
    expected_label: Option<String>,
    touch: Option<NativePluginTouch>,
    range: TimeRange,
}

#[derive(Clone, Serialize)]
pub(crate) struct Control {
    id: u32,
    label: String,
}

#[derive(Serialize)]
pub(crate) struct Catalogue {
    preset: String,
    listed: bool,
    controls: Vec<Control>,
}

struct Capture {
    control: Control,
    value: f64,
    stepped: bool,
}

#[derive(Debug, PartialEq)]
struct Receiver {
    placement: PlacementId,
    clip: String,
    instrument: String,
    class: InstrumentBinding,
}

#[derive(Debug, PartialEq)]
enum InstrumentBinding {
    Native(HostedReceiver),
    Listed(String),
}

impl Receiver {
    fn score_name(&self) -> String {
        performance_key(&self.clip, &self.instrument, self.placement)
    }
}

fn unavailable() -> Issue {
    Issue::refusal(
        "clip.hosted_control",
        "Choose an automatable control on the selected plug-in instrument.",
    )
}

fn instrument(
    project: &Project,
    request: ControlTarget,
) -> Result<
    (
        &ClipDefinition,
        &oc_dsl::authored::InstrumentDefinition,
        &oc_dsl::authored::PresetDefinition,
    ),
    Issue,
> {
    let placement = project
        .tracks
        .iter()
        .flat_map(|row| &row.placements)
        .find(|p| p.id == request.placement_id && !p.muted)
        .ok_or_else(unavailable)?;
    let definition = match &placement.content {
        PlacedContent::Inline(definition) => definition.as_ref(),
        PlacedContent::Shared(reference) => project
            .clips
            .iter()
            .find(|definition| Some(definition.id) == reference.id)
            .ok_or_else(unavailable)?,
    };
    let ClipContent::Instrument(score) = &definition.content else {
        return Err(unavailable());
    };
    if definition.id != request.clip_id {
        return Err(unavailable());
    }
    let instrument = score
        .instruments
        .iter()
        .find(|part| part.id == request.instrument_id)
        .ok_or_else(unavailable)?;
    let preset = project
        .presets
        .iter()
        .find(|preset| preset.name == instrument.preset)
        .ok_or_else(unavailable)?;
    Ok((definition, instrument, preset))
}

fn target(project: &Project, request: ControlTarget) -> Result<Receiver, Issue> {
    let (definition, instrument, preset) = instrument(project, request)?;
    Ok(Receiver {
        placement: request.placement_id,
        clip: definition.name.clone(),
        instrument: instrument.name.clone(),
        class: HostedReceiver::for_source(&preset.source)
            .map(InstrumentBinding::Native)
            .or_else(|| {
                oc_dsl::authored::listed_instrument_selector(&preset.source)
                    .map(InstrumentBinding::Listed)
            })
            .ok_or_else(unavailable)?,
    })
}

fn resolve(inner: &AppStateInner, request: ControlTarget) -> Result<Receiver, Issue> {
    request.base.check(inner)?;
    let document = inner.authored.as_ref().ok_or_else(unavailable)?;
    let receiver = target(&document.project, request)?;
    let score_name = receiver.score_name();
    if inner
        .project
        .presets
        .iter()
        .any(|preset| preset.name == score_name)
    {
        return Ok(receiver);
    }
    Err(unavailable())
}

fn label(id: u32, raw: &str) -> String {
    let text = raw.trim();
    if text.is_empty() || text.chars().any(char::is_control) {
        format!("Control {id}")
    } else {
        text.to_owned()
    }
}

/// This runs on the editor owner before a native value can enter the document.
fn query(
    state: &AppState,
    request: ControlTarget,
    selected: Option<u32>,
) -> Result<(Receiver, Vec<Capture>), Issue> {
    let receiver = resolve(&state.lock_inner(), request)?;
    let score_name = receiver.score_name();
    if matches!(receiver.class, InstrumentBinding::Native(_)) {
        load_plugin_for_preset_blocking(state, &score_name).map_err(publication)?;
    }
    let inner = state.lock_inner();
    if resolve(&inner, request)? != receiver {
        return Err(unavailable());
    }
    let matches_choice = |id| selected.is_none_or(|choice| choice == id);
    let controls: Vec<_> = match &receiver.class {
        InstrumentBinding::Listed(_) => {
            drop(inner);
            let panel =
                super::plugin_host::plugin_panel(state, &score_name).map_err(publication)?;
            listed::instrument_controls(panel.surface.parameters(), selected)
        }
        InstrumentBinding::Native(class @ HostedReceiver::Vst3(_)) => {
            let preview = inner
                .vst3_plugin_instances
                .get(&score_name)
                .cloned()
                .ok_or_else(unavailable)?;
            drop(inner);
            let mut instance = lock_vst3_preview(&preview);
            instance.absorb_editor_edits();
            if instance.automation_key(0, "") != class.score_key(0, "") {
                return Err(unavailable());
            }
            instance
                .get_param_details()
                .into_iter()
                .filter(|row| row.can_automate && !row.hidden && matches_choice(row.id))
                .filter_map(|row| {
                    let value = if selected.is_some() {
                        instance.get_param_by_name(&class.score_key(row.id, ""))?
                    } else {
                        row.default_normalized
                    };
                    Some(Capture {
                        control: Control {
                            id: row.id,
                            label: label(row.id, &row.name),
                        },
                        value,
                        stepped: row.step_count > 0,
                    })
                })
                .collect()
        }
        InstrumentBinding::Native(HostedReceiver::Clap(plugin)) => {
            let instance = inner
                .plugin_instances
                .get(&score_name)
                .ok_or_else(unavailable)?;
            if instance.plugin_id() != plugin {
                return Err(unavailable());
            }
            let plan = instance.parameter_read_plan();
            drop(inner);
            let rows = plan.execute_on_main().map_err(publication)?;
            let inner = state.lock_inner();
            if !inner
                .plugin_instances
                .get(&score_name)
                .is_some_and(|instance| plan.is_for(instance))
            {
                return Err(unavailable());
            }
            drop(inner);
            rows.into_iter()
                .filter(|row| {
                    row.automatable()
                        && row.min.is_finite()
                        && row.max.is_finite()
                        && row.min < row.max
                        && matches_choice(row.id)
                })
                .filter(|row| row.min <= row.current && row.current <= row.max)
                .map(|row| Capture {
                    control: Control {
                        id: row.id,
                        label: label(row.id, &row.name),
                    },
                    value: oc_host::params::normalize(row.current, row.min, row.max),
                    stepped: row.stepped(),
                })
                .collect()
        }
    };
    if resolve(&state.lock_inner(), request)? != receiver {
        return Err(unavailable());
    }
    let mut ids = std::collections::HashSet::new();
    if controls
        .iter()
        .any(|capture| !ids.insert(capture.control.id))
    {
        return Err(unavailable());
    }
    Ok((receiver, controls))
}

#[tauri::command]
pub(crate) async fn clip_hosted_automation_controls(
    target: ControlTarget,
    app: tauri::AppHandle,
) -> Result<Catalogue, Issue> {
    on_main(&app, move |state| {
        Ok(
            query(state, target, None).map(|(receiver, rows)| Catalogue {
                preset: receiver.score_name(),
                listed: matches!(receiver.class, InstrumentBinding::Listed(_)),
                controls: rows.into_iter().map(|row| row.control).collect(),
            }),
        )
    })
    .map_err(publication)?
}

fn capture_touch(
    state: &AppState,
    owner: ControlTarget,
    parameter: u32,
    touch: NativePluginTouch,
) -> Result<(Receiver, Capture), Issue> {
    if parameter != touch.parameter_id {
        return Err(unavailable());
    }
    let receiver = resolve(&state.lock_inner(), owner)?;
    let InstrumentBinding::Native(class) = &receiver.class else {
        return Err(unavailable());
    };
    let control = read_native_control(state, &receiver.score_name(), owner.base.revision, touch)
        .map_err(publication)?;
    if control.key != class.score_key(parameter, &control.label)
        || resolve(&state.lock_inner(), owner)? != receiver
    {
        return Err(unavailable());
    }
    Ok((
        receiver,
        Capture {
            control: Control {
                id: parameter,
                label: label(parameter, &control.label),
            },
            value: control.value,
            stepped: control.stepped,
        },
    ))
}

#[tauri::command]
pub(crate) async fn create_clip_hosted_automation(
    request: CaptureRequest,
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<EditReply, Issue> {
    let owner = request.target;
    let parameter = request.parameter_id;
    let touch = request.touch;
    let (receiver, capture) = on_main(&app, move |state| {
        Ok(match touch {
            Some(touch) => capture_touch(state, owner, parameter, touch),
            None => query(state, owner, Some(parameter)).and_then(|(receiver, controls)| {
                Ok((
                    receiver,
                    controls.into_iter().next().ok_or_else(unavailable)?,
                ))
            }),
        })
    })
    .map_err(publication)??;
    if matches!(receiver.class, InstrumentBinding::Listed(_))
        && request.expected_label.as_deref() != Some(&capture.control.label)
    {
        return Err(unavailable());
    }
    let (project, source) = {
        let inner = state.lock_inner();
        if resolve(&inner, owner)? != receiver {
            return Err(unavailable());
        }
        (
            inner
                .authored
                .as_ref()
                .ok_or_else(unavailable)?
                .project
                .clone(),
            inner.dsl_source.clone(),
        )
    };
    let next = run_blocking(move || Ok(stage(project, &source, owner, request.range, capture)))
        .await
        .map_err(publication)??;
    owner.base.publish(
        &mut state.lock_inner(),
        Some(next),
        "create hosted automation clip",
    )
}

fn stage(
    project: Project,
    source: &str,
    request: ControlTarget,
    range: TimeRange,
    capture: Capture,
) -> Result<Candidate, Issue> {
    let receiver = target(&project, request)?;
    let (parameter, class) = match receiver.class {
        InstrumentBinding::Native(class) => (
            ParameterIdentity::Hosted {
                label: capture.control.label.clone(),
                id: capture.control.id,
            },
            Some(class),
        ),
        InstrumentBinding::Listed(selector) => {
            let key =
                oc_dsl::automation::named_insert_automation_key(&selector, &capture.control.label);
            (
                ParameterIdentity::SchemaPath(
                    oc_dsl::address::SchemaPath::new(vec![key]).map_err(|_| unavailable())?,
                ),
                None,
            )
        }
    };
    let binding = LaneTarget {
        name: receiver.instrument.clone(),
        receiver: class,
        address: Address::ClipParameter {
            clip: receiver.clip,
            instrument: receiver.instrument,
            parameter,
        },
    };
    stage_automation(project, source, binding, range, capture)
}

struct LaneTarget {
    name: String,
    receiver: Option<HostedReceiver>,
    address: Address,
}

fn stage_automation(
    mut project: Project,
    source: &str,
    binding: LaneTarget,
    range: TimeRange,
    capture: Capture,
) -> Result<Candidate, Issue> {
    if !capture.value.is_finite()
        || (binding.receiver.is_some() && !(0.0..=1.0).contains(&capture.value))
        || !range.start.is_legacy()
        || !range.end.is_legacy()
    {
        return Err(unavailable());
    }
    let properties = project.properties();
    let at = |position: &Position| {
        position
            .resolve_musical_exact(Some(&properties))
            .map_err(publication)
    };
    let start = at(&range.start)?;
    let length = at(&range.end)?
        .checked_sub(start)
        .map_err(|error| publication(error.to_string()))?;
    if start.is_negative() || !length.is_positive() {
        return Err(Issue::refusal(
            "clip.hosted_control_range",
            "Choose a positive automation range.",
        ));
    }
    let mut ids = Ids::for_project(&project, ClipId(0), None)?;
    let track = TrackId(ids.next()?);
    let placement = PlacementId(ids.next()?);
    let clip_id = ClipId(ids.next()?);
    let title = format!("{} — {}", binding.name, capture.control.label);
    let row_name = unique_name(&title, project.tracks.iter().map(|row| row.name.as_str()));
    let clip_name = unique_name(
        &title,
        project
            .definitions()
            .map(|definition| definition.name.as_str()),
    );
    let point = AutomationPoint {
        id: PointId(ids.next()?),
        position: Some(Position::from_quarters(Rational::zero())),
        value: Value::Number(capture.value),
        curve: capture.stepped.then_some(Curve::Stairs),
        curvature: None,
        tension: None,
        bezier: None,
    };
    let lane = AutomationClip {
        target: binding.address,
        receiver: binding.receiver,
        value_mapping: None,
        step: StepMode::Follow,
        smoothing: None,
        hold: true,
        mode: None,
        lfo: None,
        amount: None,
        points: vec![point],
    };
    let clips = project.clips.len();
    let presets = project.presets.len();
    let row = project.tracks.len();
    project
        .clips
        .push(oc_dsl::authored::Shared::new(ClipDefinition {
            id: clip_id,
            name: clip_name.clone(),
            color: None,
            authored_length: Some(length),
            content: ClipContent::Automation(Box::new(lane)),
        }));
    project.tracks.push(oc_dsl::authored::Shared::new(TrackRow {
        id: track,
        name: row_name,
        color: None,
        muted: false,
        placements: vec![Placement {
            id: placement,
            name: None,
            content: PlacedContent::Shared(ClipReference {
                id: Some(clip_id),
                name: clip_name,
            }),
            pass: ProjectRange {
                start: range.start,
                end: range.end,
            },
            offset: None,
            loop_length: None,
            fades: BoundaryFades {
                fade_in: None,
                fade_out: None,
                fade_in_curve: None,
                fade_out_curve: None,
                crossfade: None,
            },
            trim: None,
            take_group: None,
            take: None,
            stereo_offset: None,
            muted: false,
        }],
    }));
    Candidate::from_edit(project, |canonical| {
        let placed = append_placement(source, canonical, row)?;
        append_definitions(placed, canonical, presets, clips, false)
    })
}

fn unique_name<'a>(title: &str, names: impl Iterator<Item = &'a str>) -> String {
    let names: std::collections::HashSet<_> = names.collect();
    if !names.contains(title) {
        return title.to_owned();
    }
    (2..)
        .map(|n| format!("{title} {n}"))
        .find(|name| !names.contains(name.as_str()))
        .expect("a finite set leaves a free suffix")
}

/// Exercise authored capture with a known control, without opening a host.
#[cfg(test)]
pub(crate) fn publish_fixture_hosted_instrument_lane(
    state: &AppState,
    target: ControlTarget,
    range: TimeRange,
    (parameter_id, label): (u32, &str),
    value: f64,
) -> Result<EditReply, Issue> {
    let (project, source) = {
        let inner = state.lock_inner();
        resolve(&inner, target)?;
        let document = inner.authored.as_ref().ok_or_else(unavailable)?;
        (document.project.clone(), inner.dsl_source.clone())
    };
    let next = stage(
        project,
        &source,
        target,
        range,
        Capture {
            control: Control {
                id: parameter_id,
                label: label.to_owned(),
            },
            value,
            stepped: false,
        },
    )?;
    target.base.publish(
        &mut state.lock_inner(),
        Some(next),
        "create hosted automation clip",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const SONG: &str = r#"// Keep this comment
@preset keys | source: clap, plugin: "org.opencompose.fixture"
@clip intro
  - upper | preset: keys
    @0 C4 q
@clip repeat
  - upper | preset: keys
    @0 E4 q
@track music
  clip: intro [1:1 - 2:1]
  clip: repeat [2:1 - 3:1]
"#;

    fn install(state: &AppState, file: &std::path::Path, source: String) {
        let mut inner = state.lock_inner();
        inner.audio.set_automatic_preload(false);
        inner.audio.soundfont_path = None;
        crate::commands::install_clip_project(
            &mut inner,
            file.to_path_buf(),
            Candidate::parse(source).unwrap(),
            true,
        )
        .unwrap();
    }

    fn request(inner: &AppStateInner) -> ControlTarget {
        let project = &inner.authored.as_ref().unwrap().project;
        let clip = &project.clips[1];
        let ClipContent::Instrument(definition) = &clip.content else {
            panic!()
        };
        ControlTarget {
            base: Base::capture(inner),
            placement_id: project.tracks[0].placements[1].id,
            clip_id: clip.id,
            instrument_id: definition.instruments[0].id,
        }
    }

    fn capture() -> Capture {
        Capture {
            control: Control {
                id: 7,
                label: "Cutoff".into(),
            },
            value: 0.75,
            stepped: true,
        }
    }

    fn range() -> TimeRange {
        TimeRange {
            start: Position::new(2, 1, 0),
            end: Position::new(3, 1, 0),
        }
    }

    #[test]
    fn listed_instruments_reopen_by_name_and_go_dormant_on_replacement() {
        for format in ["vst2", "lv2", "au"] {
            let state = AppState::new();
            let folder = tempfile::tempdir().unwrap();
            let source = SONG.replace("source: clap", &format!("source: {format}"));
            install(&state, &folder.path().join("song.ocp"), source.clone());
            let inner = state.lock_inner();
            let owner = request(&inner);
            let project = inner.authored.as_ref().unwrap().project.clone();
            let mut choice = capture();
            choice.control.label = "Output Level".into();
            let next = stage(project, &source, owner, range(), choice).unwrap();
            let lane = next.prepared_score().tracks[1].automation().next().unwrap();
            assert_eq!(
                oc_dsl::automation::decode_plugin_automation_param(&lane.param).as_deref(),
                Some("Output Level")
            );
            let swapped = next.source.replace("org.opencompose.fixture", "other");
            let score = oc_dsl::authored::parse(&swapped).unwrap().lower().unwrap();
            assert_eq!(score.tracks[1].automation().count(), 0);
        }
    }

    #[test]
    fn hosted_capture_preserves_source_and_owns_one_native_receiver_and_undo() {
        let state = AppState::new();
        let folder = tempfile::tempdir().unwrap();
        let source = SONG.replace('\n', "\r\n");
        install(&state, &folder.path().join("song.ocp"), source.clone());
        let mut inner = state.lock_inner();
        let owner = request(&inner);
        let instrument = resolve(&inner, owner).unwrap();
        assert_eq!(
            instrument.score_name(),
            performance_key("repeat", "upper", owner.placement_id)
        );
        let project = &inner.authored.as_ref().unwrap().project;
        let next = stage(project.clone(), &source, owner, range(), capture()).unwrap();
        assert!(next.source.starts_with(&source));
        assert!(!next.source.replace("\r\n", "").contains('\n'));
        assert!(next.source.contains("clip(repeat).upper.\"Cutoff\"#7"));
        assert!(
            next.source
                .contains("receiver: \"clap:org.opencompose.fixture\"")
        );
        assert!(next.source.contains("hold"));
        let saved = oc_dsl::authored::parse(&next.source).unwrap();
        let definition = saved.clips.last().unwrap();
        let PlacedContent::Shared(reference) = &saved.tracks[1].placements[0].content else {
            panic!("expected a reference to the captured automation definition");
        };
        assert_eq!(reference.id, Some(definition.id));
        let ClipContent::Automation(lane) = &definition.content else {
            panic!("expected a captured automation clip");
        };
        assert_eq!(
            lane.points[0].position,
            Some(Position::from_quarters(Rational::zero()))
        );
        assert_eq!(next.prepared_score().tracks[0].automation().count(), 0);
        assert_eq!(next.prepared_score().tracks[1].automation().count(), 1);
        let reply = owner
            .base
            .publish(&mut inner, Some(next), "create hosted automation clip")
            .unwrap();
        assert_eq!(inner.undo.applied_level(), 1);
        assert_eq!(inner.authored.as_ref().unwrap().project.tracks.len(), 2);
        assert_eq!(
            serde_json::to_value(reply).unwrap()["edit_patch"]["authored"]["tracks"]["length"],
            2
        );
        inner.undo_step().unwrap();
        assert_eq!(inner.dsl_source, source);
        assert_eq!(owner.base.check(&inner).unwrap_err().code, "clip.stale");
        assert_eq!(inner.authored.as_ref().unwrap().project.tracks.len(), 1);
    }

    #[test]
    fn hosted_controls_resolve_the_selected_performance_of_one_clip() {
        let state = AppState::new();
        let folder = tempfile::tempdir().unwrap();
        let source = format!("{SONG}  clip: repeat [3:1 - 4:1]\n");
        install(&state, &folder.path().join("song.ocp"), source);
        let inner = state.lock_inner();
        let first = request(&inner);
        let second = ControlTarget {
            placement_id: inner.authored.as_ref().unwrap().project.tracks[0].placements[2].id,
            ..first
        };
        let first_receiver = resolve(&inner, first).unwrap();
        let second_receiver = resolve(&inner, second).unwrap();
        assert_eq!(
            first_receiver.score_name(),
            performance_key("repeat", "upper", first.placement_id)
        );
        assert_eq!(
            second_receiver.score_name(),
            performance_key("repeat", "upper", second.placement_id)
        );
        assert_ne!(first_receiver, second_receiver);
    }

    #[test]
    fn hosted_capture_refuses_an_unrelated_occurrence_or_empty_range() {
        let state = AppState::new();
        let folder = tempfile::tempdir().unwrap();
        install(&state, &folder.path().join("song.ocp"), SONG.into());
        let inner = state.lock_inner();
        let request = request(&inner);
        let project = &inner.authored.as_ref().unwrap().project;
        let wrong = ControlTarget {
            placement_id: project.tracks[0].placements[0].id,
            ..request
        };
        assert!(stage(project.clone(), SONG, wrong, range(), capture()).is_err());
        let empty = TimeRange {
            start: range().end,
            end: range().end,
        };
        assert!(stage(project.clone(), SONG, request, empty, capture()).is_err());
        assert_eq!(inner.undo.applied_level(), 0);
        assert_eq!(inner.dsl_source, SONG);
    }
}
