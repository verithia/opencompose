//! One authored output or send per operation. Route indices belong to the
//! exact base revision, including when cloning expands a detector send.
use super::{
    clip_scoped::{self, Base, Ids, Scope, publication, target},
    shared::run_blocking,
};
use crate::state::{
    AppState,
    clip_document::{ClipSession, Issue, RouteFactsRead},
};
use oc_device_schema::clip_controls::{ControlRange, OUTPUT_GAIN_DB, SEND_LEVEL_DB};
use oc_dsl::{
    address::{OutputSelector, RouteDestination, RouteScope, SidechainOwner},
    authored::{
        AuthoredRoutes, Bus, BusId, ClipContent, ClipId, EffectId, InstrumentClip, InstrumentId,
        Level, OutputConfigurationId, OutputMix, PlacementId, PresetId, Project, Route,
        validation::{
            BusRouteEditError, Capabilities, DetectorRouteReceiver, OutputRouteOptions, Severity,
        },
    },
};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;

mod detector;
mod effects;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OutputEdit {
    base: Base,
    scope: Scope,
    placement_id: Option<PlacementId>,
    clip_id: ClipId,
    #[serde(default)]
    instrument_id: Option<InstrumentId>,
    output_id: Option<OutputConfigurationId>,
    action: Action,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    Add {
        to: To,
    },
    Retarget {
        index: usize,
        to: To,
    },
    Remove {
        index: usize,
    },
    Level {
        index: usize,
        db: f64,
    },
    Gain {
        db: f64,
    },
    Effect {
        preset_id: PresetId,
        effect_id: EffectId,
        setting: effects::Setting,
        #[serde(default)]
        copy_automation: bool,
    },
    AppendEffect {
        preset_id: PresetId,
        device: effects::Builtin,
        #[serde(default)]
        copy_automation: bool,
    },
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum To {
    Master {},
    Bus {
        bus_id: BusId,
    },
    NewBus {
        name: String,
    },
    Detector {
        receiver: detector::Receiver,
        input: u32,
        port_label: Option<String>,
    },
}

impl To {
    fn resolve(
        self,
        project: &mut Project,
        ids: &mut Ids,
        ports: Option<&detector::Ports>,
        caps: &Capabilities,
    ) -> Result<RouteDestination, Issue> {
        let bus = |id| project.buses.iter().find(|b| b.id == id).ok_or_else(target);
        Ok(match self {
            To::Master {} => RouteDestination::Master,
            To::Bus { bus_id } => RouteDestination::Bus(bus(bus_id)?.name.clone()),
            To::Detector {
                receiver,
                input,
                port_label,
            } => {
                detector::destination(project, receiver, input, port_label.as_deref(), ports, caps)?
            }
            To::NewBus { name } => {
                // The playback mixer reserves lowercase master for the final
                // sink. Bus names otherwise belong to their own namespace.
                if name.is_empty()
                    || name.trim() != name
                    || name.chars().any(char::is_control)
                    || name == "master"
                {
                    return Err(Issue::refusal("clip.bus_name", "Choose a valid bus name."));
                }
                if project.buses.iter().any(|bus| bus.name == name) {
                    return Err(Issue::refusal(
                        "clip.duplicate",
                        "Choose an unused bus name.",
                    ));
                }
                project.buses.push(oc_dsl::authored::Shared::new(Bus {
                    id: BusId(ids.next()?),
                    name: name.clone(),
                    muted: false,
                    mix: OutputMix::default(),
                    effects: Vec::new(),
                }));
                RouteDestination::Bus(name)
            }
        })
    }
}

fn route(destination: RouteDestination) -> Route {
    Route {
        destination,
        level: None,
        pan: None,
        tap: None,
        scope: None,
        layout: None,
        name: None,
    }
}

// MakeClipUnique appends a second receiver for each definition-wide key into
// the isolated clip, in source order. When both ends belong to that clip, a
// single pre-edit send now has two destinations on the isolated output.
// Resolve the companion before touching a route or creating a bus.
fn companion(
    project: &Project,
    original: ClipId,
    selected: ClipId,
    routes: &[Route],
    index: Option<usize>,
) -> Result<Option<usize>, Issue> {
    let Some(index) = index.filter(|_| original != selected) else {
        return Ok(None);
    };
    let name = |id| {
        project
            .clips
            .iter()
            .find(|c| c.id == id)
            .map(|c| &c.name)
            .ok_or_else(target)
    };
    let old = name(original)?;
    let new = name(selected)?;
    let receives = |route: &Route, owner: &str| {
        !matches!(route.scope, Some(RouteScope::Placement(_)))
            && matches!(&route.destination, RouteDestination::Sidechain {
                owner: SidechainOwner::Clip { clip, .. }, ..
            } if clip == owner)
    };
    // A fresh clip name cannot exist in any base send. Reject a request
    // addressing the generated suffix, even if it guesses a valid index.
    let split = routes
        .iter()
        .position(|r| receives(r, new))
        .unwrap_or(routes.len());
    let send = routes[..split].get(index).ok_or_else(target)?;
    if !receives(send, old) {
        return Ok(None);
    }
    let ordinal = routes[..index].iter().filter(|r| receives(r, old)).count();
    let other = split + ordinal;
    let refuse = || {
        Issue::refusal(
            "clip.detector",
            "Cannot match the isolated sidechain receiver. Make the clip unique and edit its sends separately.",
        )
    };
    let copy = routes.get(other).ok_or_else(refuse)?;
    let mut expected = send.clone();
    if let RouteDestination::Sidechain {
        owner: SidechainOwner::Clip { clip, .. },
        ..
    } = &mut expected.destination
    {
        clip.clone_from(new);
    }
    // The DSL allocates a fresh name for a named send. Identity here is
    // the declaration ordinal, even for two sends to the same effect.
    if expected.name.is_some() && copy.name.is_some() {
        expected.name.clone_from(&copy.name);
    }
    if &expected != copy {
        return Err(refuse());
    }
    Ok(Some(other))
}

fn change(
    mix: &mut OutputMix,
    action: Action,
    project: &mut Project,
    ids: &mut Ids,
    selected: ClipId,
    ports: Option<&detector::Ports>,
    caps: &Capabilities,
) -> Result<(), Issue> {
    if let Action::Gain { db } = action {
        return set_db(&mut mix.gain, db, &OUTPUT_GAIN_DB);
    }
    let mut routes = mix.routes.effective().to_vec();
    // The companion is always later, so the submitted index stays valid.
    let index = match action {
        Action::Retarget { index, .. } | Action::Remove { index } | Action::Level { index, .. } => {
            Some(index)
        }
        Action::Add { .. } | Action::Gain { .. } => None,
        Action::Effect { .. } | Action::AppendEffect { .. } => return Err(target()),
    };
    let companion = companion(project, ids.original, selected, &routes, index)?;
    match action {
        Action::Add { to } => routes.push(route(to.resolve(project, ids, ports, caps)?)),
        Action::Retarget { index, to } => {
            if let Some(at) = companion {
                routes.remove(at);
            }
            let send = routes.get_mut(index).ok_or_else(target)?;
            if matches!(send.scope, Some(RouteScope::Placement(_))) {
                return Err(target());
            }
            let to = to.resolve(project, ids, ports, caps)?;
            if send.destination == to {
                return Ok(());
            }
            send.destination = to;
        }
        Action::Remove { index } if index < routes.len() => {
            if let Some(at) = companion {
                routes.remove(at);
            }
            routes.remove(index);
        }
        Action::Remove { .. } => return Err(target()),
        Action::Level { index, db } => {
            // Isolation can split one definition-wide send into two receivers.
            // A level edit changes the logical send without changing its destinations.
            for at in [Some(index), companion].into_iter().flatten() {
                set_db(
                    &mut routes.get_mut(at).ok_or_else(target)?.level,
                    db,
                    &SEND_LEVEL_DB,
                )?;
            }
            if routes == mix.routes.effective() {
                return Ok(());
            }
        }
        Action::Gain { .. } | Action::Effect { .. } | Action::AppendEffect { .. } => unreachable!(),
    }
    // The domain validator checks duplicate endpoints, feedback, controls
    // and sidechain selectors. Explicit [] disconnects even the final send.
    mix.routes = AuthoredRoutes::Explicit(routes);
    Ok(())
}

/// Write one dB level after checking it against the control's schema range.
/// An authored value outside the dial stays until the operator writes another.
pub(super) fn set_db(
    level: &mut Option<Level>,
    db: f64,
    range: &ControlRange,
) -> Result<(), Issue> {
    if !range.accepts(db) {
        return Err(Issue::refusal(
            "clip.level_range",
            "Choose a level within the control's range.",
        ));
    }
    let next = Level::Db(db);
    if level.unwrap_or(Level::Db(0.0)) != next {
        *level = Some(next);
    }
    Ok(())
}

#[tauri::command]
pub(crate) async fn clip_detector_ports<R: tauri::Runtime>(
    request: detector::PortsRequest,
    app: tauri::AppHandle<R>,
) -> Result<Vec<String>, Issue> {
    detector::inspect(&app, request.base, request.receiver).map(|ports| ports.labels)
}

#[tauri::command]
pub(crate) async fn clip_edit_output<R: tauri::Runtime>(
    request: OutputEdit,
    state: tauri::State<'_, AppState>,
    app: tauri::AppHandle<R>,
) -> Result<super::clip_reply::EditReply, Issue> {
    if effects::handles(&request.action) {
        return effects::apply(&state, request).await;
    }
    let facts = read_facts(&state, request.base)?;
    let ports = detector_target(&request.action)
        .map(|(receiver, _)| detector::inspect(&app, request.base, receiver))
        .transpose()?;
    apply_with_ports(&state, request, facts, ports).await
}

pub(super) fn resolve_output(
    source: &InstrumentClip,
    instrument: InstrumentId,
    output: Option<OutputConfigurationId>,
) -> Result<(usize, Option<usize>), Issue> {
    let part = source
        .instruments
        .iter()
        .position(|i| i.id == instrument)
        .ok_or_else(target)?;
    let port = if let Some(id) = output {
        Some(
            source
                .outputs
                .iter()
                .position(|o| o.id == id && o.instrument == instrument)
                .ok_or_else(target)?,
        )
    } else {
        if source.instruments[part].main_mix.is_none()
            && source.outputs.iter().any(|o| o.instrument == instrument)
        {
            return Err(target());
        }
        None
    };
    Ok((part, port))
}

fn detector_target(action: &Action) -> Option<(detector::Receiver, u32)> {
    match action {
        Action::Add {
            to: To::Detector {
                receiver, input, ..
            },
        }
        | Action::Retarget {
            to: To::Detector {
                receiver, input, ..
            },
            ..
        } => Some((*receiver, *input)),
        _ => None,
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OptionsRequest {
    base: Base,
    scope: Scope,
    placement_id: Option<PlacementId>,
    clip_id: ClipId,
    #[serde(default)]
    instrument_id: Option<InstrumentId>,
    output_id: Option<OutputConfigurationId>,
    replace: Option<usize>,
}

#[derive(Debug, Serialize)]
pub(crate) struct Options {
    base: Base,
    #[serde(flatten)]
    routes: OutputRouteOptions,
}

#[tauri::command]
pub(crate) async fn clip_route_options(
    request: OptionsRequest,
    state: tauri::State<'_, AppState>,
) -> Result<Options, Issue> {
    options(&state, request).await
}

async fn options(state: &AppState, request: OptionsRequest) -> Result<Options, Issue> {
    let (project, session, facts) = {
        let inner = state.lock_inner();
        request.base.check(&inner)?;
        let document = inner.authored.as_ref().ok_or_else(target)?;
        (
            document.project.clone(),
            document.session.clone(),
            RouteFactsRead::capture(&inner),
        )
    };
    options_with(state, request, project, session, facts).await
}

async fn options_with(
    state: &AppState,
    request: OptionsRequest,
    project: Project,
    session: Option<ClipSession>,
    facts: RouteFactsRead,
) -> Result<Options, Issue> {
    let base = request.base;
    let captured = facts.clone();
    let routes = run_blocking(move || {
        Ok(inspect(
            project,
            session.as_ref(),
            request,
            captured.capabilities(),
        ))
    })
    .await
    .map_err(publication)?;
    let inner = state.lock_inner();
    base.check(&inner)?;
    facts.check(&inner)?;
    Ok(Options {
        base,
        routes: routes?,
    })
}

fn inspect(
    project: Project,
    session: Option<&ClipSession>,
    request: OptionsRequest,
    capabilities: &Capabilities,
) -> Result<OutputRouteOptions, Issue> {
    let prepared = clip_scoped::prepare(
        project,
        session,
        clip_scoped::Target::request(request.placement_id, Some(request.clip_id), request.scope)?,
    )?;
    let project = prepared.project;
    let mut options = match (
        &prepared.ids.original_definition(&project)?.content,
        request.instrument_id,
    ) {
        (ClipContent::Instrument(source), Some(instrument_id)) => {
            let (part, port) = resolve_output(source, instrument_id, request.output_id)?;
            let clip = prepared.ids.selected_definition(&project)?;
            let ClipContent::Instrument(draft) = &clip.content else {
                return Err(target());
            };
            let instrument = &draft.instruments[part].name;
            let (selector, mix) = port.map_or_else(
                || {
                    (
                        OutputSelector::Main,
                        draft.instruments[part].main_mix.as_ref(),
                    )
                },
                |port| {
                    let output = &draft.outputs[port];
                    (output.selector.clone(), Some(&output.mix))
                },
            );
            let routes = mix
                .map_or(&AuthoredRoutes::Omitted, |mix| &mix.routes)
                .effective();
            companion(
                &project,
                prepared.ids.original,
                prepared.selected,
                routes,
                request.replace,
            )?;
            project
                .output_route_options(
                    &clip.name,
                    instrument,
                    &selector,
                    request.replace,
                    capabilities,
                )
                .map_err(|error| Issue::from(*error))?
                .ok_or_else(target)?
        }
        (ClipContent::Sample(_), None) if request.output_id.is_none() => {
            let clip = prepared.ids.selected_definition(&project)?;
            let ClipContent::Sample(draft) = &clip.content else {
                return Err(target());
            };
            companion(
                &project,
                prepared.ids.original,
                prepared.selected,
                draft.mix.routes.effective(),
                request.replace,
            )?;
            project
                .sample_route_options(clip.id, request.replace, capabilities)
                .map_err(|error| Issue::from(*error))?
                .ok_or_else(target)?
        }
        _ => return Err(target()),
    };
    if prepared.ids.original != prepared.selected {
        options.detectors.retain(|choice| {
            !matches!(
                choice.receiver,
                DetectorRouteReceiver::Clip { clip_id, .. }
                    if clip_id == prepared.ids.original || clip_id == prepared.selected
            )
        });
    }
    Ok(options)
}

fn read_facts(state: &AppState, base: Base) -> Result<RouteFactsRead, Issue> {
    let inner = state.lock_inner();
    base.check(&inner)?;
    Ok(RouteFactsRead::capture(&inner))
}

#[cfg(test)]
async fn apply(
    state: &AppState,
    request: OutputEdit,
) -> Result<super::clip_reply::EditReply, Issue> {
    if effects::handles(&request.action) {
        return effects::apply(state, request).await;
    }
    let facts = read_facts(state, request.base)?;
    apply_with(state, request, facts).await
}

#[cfg(test)]
async fn apply_with(
    state: &AppState,
    request: OutputEdit,
    facts: RouteFactsRead,
) -> Result<super::clip_reply::EditReply, Issue> {
    apply_with_ports(state, request, facts, None).await
}

/// The level edits a mixer fader makes on an instrument output.
#[derive(Clone, Copy)]
pub(super) enum MixAction {
    Gain { db: f64 },
    Level { index: usize, db: f64 },
}

/// How a mixer reaches an instrument definition without isolating it.
#[derive(Clone, Copy)]
pub(super) enum Linked {
    Definition,
    Placement(PlacementId),
}

/// Edit one instrument output's gain or send level for every occurrence.
/// `guard` sees the output's mix before the change and can refuse it.
pub(super) async fn edit_mix(
    state: &AppState,
    base: Base,
    scope: Linked,
    (clip_id, instrument_id, output_id): (ClipId, InstrumentId, Option<OutputConfigurationId>),
    action: MixAction,
    guard: impl FnOnce(&Project, &OutputMix, &Capabilities) -> Result<(), Issue> + Send + 'static,
) -> Result<super::clip_reply::EditReply, Issue> {
    let (placement_id, scope) = match scope {
        Linked::Definition => (None, Scope::Definition),
        Linked::Placement(id) => (Some(id), Scope::Linked),
    };
    let request = OutputEdit {
        base,
        scope,
        placement_id,
        clip_id,
        instrument_id: Some(instrument_id),
        output_id,
        action: match action {
            MixAction::Gain { db } => Action::Gain { db },
            MixAction::Level { index, db } => Action::Level { index, db },
        },
    };
    let facts = read_facts(state, base)?;
    apply_guarded(state, request, facts, None, guard).await
}

async fn apply_with_ports(
    state: &AppState,
    request: OutputEdit,
    facts: RouteFactsRead,
    ports: Option<detector::Ports>,
) -> Result<super::clip_reply::EditReply, Issue> {
    apply_guarded(state, request, facts, ports, |_, _, _| Ok(())).await
}

async fn apply_guarded(
    state: &AppState,
    request: OutputEdit,
    facts: RouteFactsRead,
    ports: Option<detector::Ports>,
    guard: impl FnOnce(&Project, &OutputMix, &Capabilities) -> Result<(), Issue> + Send + 'static,
) -> Result<super::clip_reply::EditReply, Issue> {
    let (label, existing_destination) = match &request.action {
        Action::Add {
            to: To::NewBus { .. },
        }
        | Action::Retarget {
            to: To::NewBus { .. },
            ..
        } => ("Create and connect bus", false),
        Action::Add { .. } | Action::Retarget { .. } => ("Edit output", true),
        Action::Remove { .. } => ("Edit output", false),
        Action::Level { .. } => ("Edit send level", false),
        Action::Gain { .. } => ("Edit output gain", false),
        Action::Effect { .. } | Action::AppendEffect { .. } => unreachable!(),
    };
    let captured = facts.clone();
    let level_only = matches!(&request.action, Action::Gain { .. } | Action::Level { .. });
    let selected = detector_target(&request.action);
    let inspected = ports.clone();
    clip_scoped::edit_if(
        state,
        request.base,
        clip_scoped::Target::request(request.placement_id, Some(request.clip_id), request.scope)?,
        label,
        move |project, clip, ids, _| {
            if let Some((DetectorRouteReceiver::Clip { clip_id, .. }, _)) = selected
                && clip_id == ids.original
                && ids.original != clip
            {
                return Err(Issue::refusal(
                    "clip.detector",
                    "Make this clip unique before selecting its own detector, or edit all source placements.",
                ));
            }
            enum ResolvedTarget {
                Instrument(usize, Option<usize>),
                Sample,
            }
            let (resolved, had_mix, before) = match (
                &ids.original_definition(project)?.content,
                request.instrument_id,
            ) {
                (ClipContent::Instrument(source), Some(instrument_id)) => {
                    let (part, port) = resolve_output(source, instrument_id, request.output_id)?;
                    let original_mix = match port {
                        Some(index) => Some(&source.outputs[index].mix),
                        None => source.instruments[part].main_mix.as_ref(),
                    };
                    (
                        ResolvedTarget::Instrument(part, port),
                        original_mix.is_some(),
                        original_mix.cloned().unwrap_or_default(),
                    )
                }
                (ClipContent::Sample(source), None) if request.output_id.is_none() => {
                    (ResolvedTarget::Sample, true, source.mix.clone())
                }
                _ => return Err(target()),
            };
            guard(project, &before, captured.capabilities())?;
            let mut mix = before.clone();
            change(&mut mix, request.action, project, ids, clip, inspected.as_ref(), captured.capabilities())?;
            if mix == before {
                return Ok(());
            }
            let reuse_validation = level_only
                && ids.original == clip
                && had_mix
                && captured.covers_mix_edit(&before, &mix);
            match (
                resolved,
                &mut ids.selected_definition_mut(project, clip)?.content,
            ) {
                (ResolvedTarget::Instrument(_, Some(index)), ClipContent::Instrument(dest)) => {
                    dest.outputs[index].mix = mix;
                }
                (ResolvedTarget::Instrument(part, None), ClipContent::Instrument(dest)) => {
                    dest.instruments[part].main_mix = Some(mix);
                }
                (ResolvedTarget::Sample, ClipContent::Sample(dest)) => {
                    dest.mix = mix;
                }
                _ => return Err(target()),
            }
            let mut capabilities = Cow::Borrowed(captured.capabilities());
            if let Some((receiver, input)) = selected {
                detector::validate(
                    project,
                    receiver,
                    input,
                    inspected.as_ref(),
                    capabilities.to_mut(),
                )?;
            }
            let capabilities = capabilities.as_ref();
            if existing_destination {
                project.validate_bus_route_edit(capabilities).map_err(|error| match error {
                    BusRouteEditError::Invalid(error) => Issue::from(*error),
                    BusRouteEditError::NeedsOutputFacts => Issue::refusal(
                        "authored.output_facts",
                        "Start playback to verify the named plug-in outputs, then reopen the route picker.",
                    ),
                })?;
            } else if !reuse_validation
                && !capabilities.native_outputs.is_empty()
                && let Some(error) = project.validate_with(capabilities).into_iter()
                    .find(|finding| finding.severity() == Severity::Error)
            {
                return Err(Issue::from(error));
            }
            Ok(())
        },
        move |inner| {
            facts.check(inner)?;
            detector::admit(ports.as_ref(), inner.audio.sample_rate)
        },
    )
    .await
}

#[cfg(test)]
mod tests;
