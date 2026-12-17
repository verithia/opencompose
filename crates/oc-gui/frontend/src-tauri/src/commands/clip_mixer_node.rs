//! Receiving mixer nodes expose each authored send without changing source gain.
use super::{
    clip_routes::set_db,
    clip_scoped::{Base, definition, publication, target},
    shared::run_blocking,
};
use crate::{
    agent_tools::clips::{MixOwner, mix_property},
    state::{
        AppState,
        clip_document::{Candidate, Issue, RouteFactsRead},
    },
};
use oc_dsl::{
    address::{RouteDestination, SidechainOwner},
    authored::{
        AuthoredRoutes, BusId, ClipContent, ClipId, Master, Project,
        validation::{Capabilities, Severity},
    },
};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MixerNodeEdit {
    base: Base,
    node: Node,
    change: Change,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Node {
    Master {},
    Bus { bus_id: BusId },
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Source {
    Bus { bus_id: BusId },
    Sample { clip_id: ClipId },
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Change {
    Gain {
        db: f64,
    },
    Input {
        source: Source,
        index: usize,
        db: f64,
    },
}

fn bus(project: &Project, id: BusId) -> Result<usize, Issue> {
    project
        .buses
        .iter()
        .position(|bus| bus.id == id)
        .ok_or_else(target)
}

fn selected_receiver(destination: &RouteDestination, bus: Option<&str>) -> bool {
    match destination {
        RouteDestination::Master
        | RouteDestination::Sidechain {
            owner: SidechainOwner::Master,
            ..
        } => bus.is_none(),
        RouteDestination::Bus(name)
        | RouteDestination::Sidechain {
            owner: SidechainOwner::Bus(name),
            ..
        } => bus == Some(name.as_str()),
        _ => false,
    }
}

fn edit_level(
    routes: &mut AuthoredRoutes,
    bus: Option<&str>,
    index: usize,
    db: f64,
) -> Result<bool, Issue> {
    let send = routes.effective().get(index).ok_or_else(target)?;
    if !selected_receiver(&send.destination, bus) {
        return Err(target());
    }
    let mut level = send.level;
    set_db(&mut level, db);
    if send.level == level {
        return Ok(false);
    }
    if let AuthoredRoutes::Explicit(sends) = routes {
        sends[index].level = level;
    } else {
        let mut send = routes.effective()[0].clone();
        send.level = level;
        *routes = AuthoredRoutes::Explicit(vec![send]);
    }
    Ok(true)
}

fn stage(
    mut project: Project,
    text: &str,
    request: MixerNodeEdit,
    capabilities: &Capabilities,
) -> Result<Option<Candidate>, Issue> {
    let receiver = match request.node {
        Node::Master {} => None,
        Node::Bus { bus_id } => Some(bus(&project, bus_id)?),
    };
    let (owner, key, changed) = match request.change {
        Change::Gain { db } => {
            if let Some(index) = receiver {
                let gain = &mut project.buses[index].mix.gain;
                let old = *gain;
                set_db(gain, db);
                (MixOwner::Bus(index), "vol", *gain != old)
            } else {
                let previous = project.master.as_ref().and_then(|master| master.gain);
                let mut next = previous;
                set_db(&mut next, db);
                if next != previous {
                    project
                        .master
                        .get_or_insert_with(|| Master {
                            gain: None,
                            loudness: None,
                            effects: vec![],
                        })
                        .gain = next;
                }
                (MixOwner::Master, "vol", next != previous)
            }
        }
        Change::Input { source, index, db } => {
            let destination = receiver.map(|i| project.buses[i].name.clone());
            let destination = destination.as_deref();
            let (owner, routes) = match source {
                Source::Bus { bus_id } => {
                    let bus = bus(&project, bus_id)?;
                    (MixOwner::Bus(bus), &mut project.buses[bus].mix.routes)
                }
                Source::Sample { clip_id } => {
                    let ordinal = project
                        .definitions()
                        .position(|clip| clip.id == clip_id)
                        .ok_or_else(target)?;
                    let ClipContent::Sample(sample) =
                        &mut definition(&mut project, clip_id)?.content
                    else {
                        return Err(target());
                    };
                    (MixOwner::Sample(ordinal), &mut sample.mix.routes)
                }
            };
            (owner, "routes", edit_level(routes, destination, index, db)?)
        }
    };
    if !changed {
        return Ok(None);
    }
    if !capabilities.native_outputs.is_empty()
        && let Some(error) = project
            .validate_with(capabilities)
            .into_iter()
            .find(|finding| finding.severity() == Severity::Error)
    {
        return Err(Issue::from(error));
    }
    project.revision = project
        .revision
        .checked_add(1)
        .ok_or_else(|| Issue::refusal("clip.limit", "The clip revision limit was reached."))?;
    Candidate::from_edit(project, |canonical| {
        mix_property(text, &canonical, owner, key)
    })
    .map(Some)
}

#[tauri::command]
pub(crate) async fn clip_edit_mixer_node(
    request: MixerNodeEdit,
    state: tauri::State<'_, AppState>,
) -> Result<super::clip_reply::EditReply, Issue> {
    let base = request.base;
    let label = match request.change {
        Change::Gain { .. } => "Edit mixer gain",
        Change::Input { .. } => "Edit input send level",
    };
    let (project, text, facts) = {
        let inner = state.lock_inner();
        base.check(&inner)?;
        let doc = inner.authored.as_ref().ok_or_else(target)?;
        (
            doc.project.clone(),
            inner.dsl_source.clone(),
            RouteFactsRead::capture(&inner),
        )
    };
    let captured = facts.clone();
    let next = run_blocking(move || Ok(stage(project, &text, request, captured.capabilities())))
        .await
        .map_err(publication)??;
    let mut inner = state.lock_inner();
    base.check(&inner)?;
    facts.check(&inner)?;
    base.publish(&mut inner, next, label).map(Into::into)
}

#[cfg(test)]
mod tests;
