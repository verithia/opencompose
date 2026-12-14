//! One authored output or send per operation. Route indices belong to the
//! exact base revision, including when cloning expands a detector send.
use super::{
    clip_scoped::{self, Base, Ids, Scope, body, target},
    shared::ProjectSnapshot,
};
use crate::state::{AppState, clip_document::Issue};
use oc_dsl::{
    address::{RouteDestination, RouteScope, SidechainOwner},
    authored::{
        AuthoredRoutes, Bus, BusId, ClipId, InstrumentClip, InstrumentId, OutputConfigurationId,
        OutputMix, PlacementId, Project, Route,
    },
};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OutputEdit {
    base: Base,
    scope: Scope,
    placement_id: PlacementId,
    clip_id: ClipId,
    instrument_id: InstrumentId,
    output_id: Option<OutputConfigurationId>,
    action: Action,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    Add { to: To },
    Retarget { index: usize, to: To },
    Remove { index: usize },
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum To {
    Master {},
    Bus { bus_id: BusId },
    NewBus { name: String },
}

impl To {
    fn resolve(self, project: &mut Project, ids: &mut Ids) -> Result<RouteDestination, Issue> {
        let bus = |id| project.buses.iter().find(|b| b.id == id).ok_or_else(target);
        Ok(match self {
            To::Master {} => RouteDestination::Master,
            To::Bus { bus_id } => RouteDestination::Bus(bus(bus_id)?.name.clone()),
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
                project.buses.push(Bus {
                    id: BusId(ids.next()?),
                    name: name.clone(),
                    muted: false,
                    mix: OutputMix::default(),
                    effects: Vec::new(),
                });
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
    action: &Action,
) -> Result<Option<usize>, Issue> {
    if original == selected {
        return Ok(None);
    }
    let index = match *action {
        Action::Retarget { index, .. } | Action::Remove { index } => index,
        Action::Add { .. } => return Ok(None),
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
) -> Result<(), Issue> {
    let mut routes = match &mix.routes {
        AuthoredRoutes::Omitted => vec![route(RouteDestination::Master)],
        AuthoredRoutes::Explicit(routes) => routes.clone(),
    };
    // The companion is always later, so the submitted index stays valid.
    if let Some(at) = companion(project, ids.original, selected, &routes, &action)? {
        routes.remove(at);
    }
    match action {
        Action::Add { to } => routes.push(route(to.resolve(project, ids)?)),
        Action::Retarget { index, to } => {
            let send = routes.get_mut(index).ok_or_else(target)?;
            if matches!(send.scope, Some(RouteScope::Placement(_))) {
                return Err(target());
            }
            let to = to.resolve(project, ids)?;
            if send.destination == to {
                return Ok(());
            }
            send.destination = to;
        }
        Action::Remove { index } if index < routes.len() => {
            routes.remove(index);
        }
        Action::Remove { .. } => return Err(target()),
    }
    // The domain validator checks duplicate endpoints, feedback, controls
    // and sidechain selectors. Explicit [] disconnects even the final send.
    mix.routes = AuthoredRoutes::Explicit(routes);
    Ok(())
}

#[tauri::command]
pub(crate) async fn clip_edit_output(
    request: OutputEdit,
    state: tauri::State<'_, AppState>,
) -> Result<ProjectSnapshot, Issue> {
    apply(&state, request).await
}

fn resolve_output(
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

async fn apply(state: &AppState, request: OutputEdit) -> Result<ProjectSnapshot, Issue> {
    let label = match &request.action {
        Action::Add {
            to: To::NewBus { .. },
        }
        | Action::Retarget {
            to: To::NewBus { .. },
            ..
        } => "Create and connect bus",
        _ => "Edit output",
    };
    clip_scoped::edit(
        state,
        request.base,
        request.placement_id,
        request.scope,
        label,
        move |project, clip, ids, _| {
            if ids.original != request.clip_id {
                return Err(target());
            }
            let source = body(project, ids.original)?;
            let (part, port) = resolve_output(source, request.instrument_id, request.output_id)?;
            let mut mix = match port {
                Some(index) => source.outputs[index].mix.clone(),
                None => source.instruments[part]
                    .main_mix
                    .clone()
                    .unwrap_or_default(),
            };
            let before = mix.clone();
            change(&mut mix, request.action, project, ids, clip)?;
            if mix == before {
                return Ok(());
            }
            let destination = body(project, clip)?;
            if let Some(index) = port {
                destination.outputs[index].mix = mix;
            } else {
                destination.instruments[part].main_mix = Some(mix);
            }
            Ok(())
        },
    )
    .await
}

#[cfg(test)]
mod tests;
