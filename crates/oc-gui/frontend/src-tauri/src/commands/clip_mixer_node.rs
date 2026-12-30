//! Every mixer fader is one typed edit of the authored node it shows: a node's
//! own output gain, or one incoming send addressed by its source and ordinal.
//! Instrument outputs reuse the clip output operation, so the mixer and the
//! clip editor share one rule for definition sends and isolation.
use super::{
    clip_routes::{self, set_db},
    clip_scoped::{Base, definition, publication, target},
    shared::run_blocking,
};
use crate::state::{
    AppState,
    clip_document::{
        Candidate, ClipSession, EditSource, Issue, RouteFactsRead,
        splice::{
            MixOwner, append_canonical_block, bus_mute_patch, mix_patch, mix_property, newline,
            remove_bus,
        },
    },
};
use oc_device_schema::clip_controls::{OUTPUT_GAIN_DB, SEND_LEVEL_DB};
use oc_dsl::{
    address::{OutputSelector, RouteDestination, SidechainOwner},
    authored::{
        AuthoredRoutes, BusId, ClipContent, ClipId, InstrumentId, Master, OutputConfigurationId,
        OutputMix, PlacedContent, Project,
        routing::PortCatalog,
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

#[derive(Clone, Copy, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Node {
    Master {},
    Bus {
        bus_id: BusId,
    },
    Instrument {
        clip_id: ClipId,
        instrument_id: InstrumentId,
        output_id: Option<OutputConfigurationId>,
    },
    Sample {
        clip_id: ClipId,
    },
}

#[derive(Clone, Copy, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Source {
    Bus {
        bus_id: BusId,
    },
    Sample {
        clip_id: ClipId,
    },
    Instrument {
        clip_id: ClipId,
        instrument_id: InstrumentId,
        output_id: Option<OutputConfigurationId>,
    },
}

#[derive(Clone, Copy, Deserialize)]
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

/// The instrument output a request edits, with the clip output action.
struct InstrumentEdit {
    clip_id: ClipId,
    instrument_id: InstrumentId,
    output_id: Option<OutputConfigurationId>,
    action: clip_routes::MixAction,
    receiver: Option<Node>,
}

impl MixerNodeEdit {
    fn instrument(&self) -> Option<InstrumentEdit> {
        match (self.node, self.change) {
            (
                Node::Instrument {
                    clip_id,
                    instrument_id,
                    output_id,
                },
                Change::Gain { db },
            ) => Some(InstrumentEdit {
                clip_id,
                instrument_id,
                output_id,
                action: clip_routes::MixAction::Gain { db },
                receiver: None,
            }),
            (
                node,
                Change::Input {
                    source:
                        Source::Instrument {
                            clip_id,
                            instrument_id,
                            output_id,
                        },
                    index,
                    db,
                },
            ) => Some(InstrumentEdit {
                clip_id,
                instrument_id,
                output_id,
                action: clip_routes::MixAction::Level { index, db },
                receiver: Some(node),
            }),
            _ => None,
        }
    }
}

fn bus(project: &Project, id: BusId) -> Result<usize, Issue> {
    project
        .buses
        .iter()
        .position(|bus| bus.id == id)
        .ok_or_else(target)
}

/// The node whose inputs a request edits, resolved to authored names.
enum Receiver {
    Master,
    Bus(String),
    Clip {
        clip: String,
        instrument: String,
        preset: String,
        output: OutputSelector,
    },
}

impl Receiver {
    fn of(project: &Project, node: Node) -> Result<Self, Issue> {
        match node {
            Node::Master {} => Ok(Self::Master),
            Node::Bus { bus_id } => {
                Ok(Self::Bus(project.buses[bus(project, bus_id)?].name.clone()))
            }
            Node::Instrument {
                clip_id,
                instrument_id,
                output_id,
            } => {
                let clip = project
                    .definitions()
                    .find(|clip| clip.id == clip_id)
                    .ok_or_else(target)?;
                let ClipContent::Instrument(score) = &clip.content else {
                    return Err(target());
                };
                let (part, output) = clip_routes::resolve_output(score, instrument_id, output_id)?;
                let part = &score.instruments[part];
                let output = output.map_or(OutputSelector::Main, |index| {
                    score.outputs[index].selector.clone()
                });
                Ok(Self::Clip {
                    clip: clip.name.clone(),
                    instrument: part.name.clone(),
                    preset: part.preset.clone(),
                    output,
                })
            }
            Node::Sample { .. } => Err(target()),
        }
    }

    fn selects(
        &self,
        destination: &RouteDestination,
        project: &Project,
        capabilities: &Capabilities,
    ) -> bool {
        match (self, destination) {
            (
                Self::Master,
                RouteDestination::Master
                | RouteDestination::Sidechain {
                    owner: SidechainOwner::Master,
                    ..
                },
            ) => true,
            (
                Self::Bus(bus),
                RouteDestination::Bus(name)
                | RouteDestination::Sidechain {
                    owner: SidechainOwner::Bus(name),
                    ..
                },
            ) => bus == name,
            (
                Self::Clip {
                    clip,
                    instrument,
                    preset,
                    output,
                },
                RouteDestination::Sidechain {
                    owner:
                        SidechainOwner::Clip {
                            clip: to_clip,
                            instrument: to_instrument,
                            output: to_output,
                        },
                    ..
                },
            ) => {
                if clip != to_clip || instrument != to_instrument {
                    return false;
                }
                if output == to_output || output.is_main_port() && to_output.is_main_port() {
                    return true;
                }
                if !matches!(output, OutputSelector::Port(_))
                    && !matches!(to_output, OutputSelector::Port(_))
                {
                    return false;
                }
                let Some(preset) = project.presets.iter().find(|entry| entry.name == *preset)
                else {
                    return false;
                };
                let catalog = PortCatalog::for_preset(preset, capabilities);
                catalog
                    .proven_number(preset.id, output)
                    .is_some_and(|number| {
                        catalog.proven_number(preset.id, to_output) == Some(number)
                    })
            }
            _ => false,
        }
    }

    fn receives(
        &self,
        routes: &AuthoredRoutes,
        index: usize,
        project: &Project,
        capabilities: &Capabilities,
    ) -> Result<(), Issue> {
        let send = routes.effective().get(index).ok_or_else(target)?;
        if self.selects(&send.destination, project, capabilities) {
            Ok(())
        } else {
            Err(target())
        }
    }
}

fn edit_level(routes: &mut AuthoredRoutes, index: usize, db: f64) -> Result<bool, Issue> {
    let send = routes.effective().get(index).ok_or_else(target)?;
    let mut level = send.level;
    set_db(&mut level, db, &SEND_LEVEL_DB)?;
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

#[cfg(test)]
fn stage(
    project: Project,
    text: &str,
    request: MixerNodeEdit,
    capabilities: &Capabilities,
) -> Result<Option<Candidate>, Issue> {
    stage_reusing(project, None, text, request, capabilities)
}

fn stage_reusing(
    mut project: Project,
    previous: Option<&ClipSession>,
    text: &str,
    request: MixerNodeEdit,
    capabilities: &Capabilities,
) -> Result<Option<Candidate>, Issue> {
    let (owner, key, changed) = match (request.node, request.change) {
        (Node::Sample { clip_id }, Change::Gain { db }) => {
            let ordinal = sample_ordinal(&project, clip_id)?;
            let gain = &mut sample_mix(&mut project, clip_id)?.gain;
            let old = *gain;
            set_db(gain, db, &OUTPUT_GAIN_DB)?;
            (MixOwner::Sample(ordinal), "vol", *gain != old)
        }
        (Node::Bus { bus_id }, Change::Gain { db }) => {
            let index = bus(&project, bus_id)?;
            let gain = &mut project.buses[index].make_mut().mix.gain;
            let old = *gain;
            set_db(gain, db, &OUTPUT_GAIN_DB)?;
            (MixOwner::Bus(index), "vol", *gain != old)
        }
        (Node::Master {}, Change::Gain { db }) => {
            let previous = project.master.as_ref().and_then(|master| master.gain);
            let mut next = previous;
            set_db(&mut next, db, &OUTPUT_GAIN_DB)?;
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
        (Node::Instrument { .. }, Change::Gain { .. }) => return Err(target()),
        (node, Change::Input { source, index, db }) => {
            let receiver = Receiver::of(&project, node)?;
            let (owner, routes) = match source {
                Source::Bus { bus_id } => {
                    let bus = bus(&project, bus_id)?;
                    receiver.receives(
                        &project.buses[bus].mix.routes,
                        index,
                        &project,
                        capabilities,
                    )?;
                    (
                        MixOwner::Bus(bus),
                        &mut project.buses[bus].make_mut().mix.routes,
                    )
                }
                Source::Sample { clip_id } => {
                    let (ordinal, clip) = project
                        .definitions()
                        .enumerate()
                        .find(|(_, clip)| clip.id == clip_id)
                        .ok_or_else(target)?;
                    let ClipContent::Sample(sample) = &clip.content else {
                        return Err(target());
                    };
                    receiver.receives(&sample.mix.routes, index, &project, capabilities)?;
                    (
                        MixOwner::Sample(ordinal),
                        &mut sample_mix(&mut project, clip_id)?.routes,
                    )
                }
                Source::Instrument { .. } => return Err(target()),
            };
            (owner, "routes", edit_level(routes, index, db)?)
        }
    };
    publishable(project, previous, text, capabilities, owner, key, changed)
}

fn sample_ordinal(project: &Project, clip_id: ClipId) -> Result<usize, Issue> {
    project
        .definitions()
        .position(|clip| clip.id == clip_id)
        .ok_or_else(target)
}

fn sample_mix(project: &mut Project, clip_id: ClipId) -> Result<&mut OutputMix, Issue> {
    match &mut definition(project, clip_id)?.content {
        ClipContent::Sample(sample) => Ok(&mut sample.mix),
        _ => Err(target()),
    }
}

fn publishable(
    mut project: Project,
    previous: Option<&ClipSession>,
    text: &str,
    capabilities: &Capabilities,
    owner: MixOwner,
    key: &str,
    changed: bool,
) -> Result<Option<Candidate>, Issue> {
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
    if let Some(session) = previous
        && let Some(reader) = session.readback(text)
        && let Some(patch) = mix_patch(reader, &project, owner, key)
        && let Some(target) = match owner {
            MixOwner::Bus(index) => Some(oc_dsl::authored::EditOwner::Bus(index)),
            MixOwner::Sample(index) => Some(oc_dsl::authored::EditOwner::Clip(index)),
            MixOwner::Master => None,
        }
        && let Some(next) = Candidate::from_subtree(&project, session, &patch, target, None)
    {
        return next.map(Some);
    }
    Candidate::from_edit_reusing(project, previous.map(|s| &**s), |canonical| {
        mix_property(text, canonical, owner, key)
    })
    .map(Some)
}

#[tauri::command]
pub(crate) async fn clip_edit_mixer_node(
    request: MixerNodeEdit,
    state: tauri::State<'_, AppState>,
) -> Result<super::clip_reply::EditReply, Issue> {
    apply(&state, request).await
}

pub(super) async fn apply(
    state: &AppState,
    request: MixerNodeEdit,
) -> Result<super::clip_reply::EditReply, Issue> {
    if let Some(edit) = request.instrument() {
        return edit_instrument(state, request.base, edit).await;
    }
    let base = request.base;
    let label = match request.change {
        Change::Gain { .. } => "Edit mixer gain",
        Change::Input { .. } => "Edit input send level",
    };
    let (project, session, text, facts) = {
        let inner = state.lock_inner();
        base.check(&inner)?;
        let doc = inner.authored.as_ref().ok_or_else(target)?;
        (
            doc.project.clone(),
            doc.session.clone(),
            EditSource::capture(&inner),
            RouteFactsRead::capture(&inner),
        )
    };
    let captured = facts.clone();
    let next = run_blocking(move || {
        Ok(stage_reusing(
            project,
            session.as_ref(),
            &text,
            request,
            captured.capabilities(),
        ))
    })
    .await
    .map_err(publication)??;
    let mut inner = state.lock_inner();
    base.check(&inner)?;
    facts.check(&inner)?;
    base.publish(&mut inner, next, label)
}

/// A shared definition is edited as itself; an inline clip through the one
/// placement that holds it. Either way every occurrence hears the change.
fn instrument_scope(project: &Project, clip_id: ClipId) -> Result<clip_routes::Linked, Issue> {
    if project.clips.iter().any(|clip| clip.id == clip_id) {
        return Ok(clip_routes::Linked::Definition);
    }
    project
        .tracks
        .iter()
        .flat_map(|row| &row.placements)
        .find(|p| matches!(&p.content, PlacedContent::Inline(c) if c.id == clip_id))
        .map(|p| clip_routes::Linked::Placement(p.id))
        .ok_or_else(target)
}

async fn edit_instrument(
    state: &AppState,
    base: Base,
    edit: InstrumentEdit,
) -> Result<super::clip_reply::EditReply, Issue> {
    let scope = {
        let inner = state.lock_inner();
        base.check(&inner)?;
        instrument_scope(
            &inner.authored.as_ref().ok_or_else(target)?.project,
            edit.clip_id,
        )?
    };
    let receiver = edit.receiver;
    let index = match edit.action {
        clip_routes::MixAction::Level { index, .. } => Some(index),
        clip_routes::MixAction::Gain { .. } => None,
    };
    clip_routes::edit_mix(
        state,
        base,
        scope,
        (edit.clip_id, edit.instrument_id, edit.output_id),
        edit.action,
        move |project, mix, capabilities| match (receiver, index) {
            (Some(node), Some(index)) => {
                Receiver::of(project, node)?.receives(&mix.routes, index, project, capabilities)
            }
            _ => Ok(()),
        },
    )
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ManageBusRequest {
    base: Base,
    action: BusAction,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum BusAction {
    Create { name: String },
    Delete { bus_id: BusId },
    SetMute { bus_id: BusId, muted: bool },
}

#[tauri::command]
pub(crate) async fn clip_manage_bus(
    request: ManageBusRequest,
    state: tauri::State<'_, AppState>,
) -> Result<super::clip_reply::EditReply, Issue> {
    clip_manage_bus_inner(&state, request).await
}

async fn clip_manage_bus_inner(
    state: &AppState,
    request: ManageBusRequest,
) -> Result<super::clip_reply::EditReply, Issue> {
    use super::clip_scoped::{Ids, edit_staged};
    use oc_dsl::authored::Bus;
    let label = match &request.action {
        BusAction::Create { .. } => "Add bus",
        BusAction::Delete { .. } => "Delete bus",
        BusAction::SetMute { .. } => "Toggle bus mute",
    };
    let base = request.base;
    edit_staged(
        state,
        base,
        label,
        move |mut project, session, source, _| {
            let proof = session.map(|s| &**s);
            let reader = session.and_then(|session| session.readback(source));
            let changed = match request.action {
                BusAction::Create { name } => {
                    let trimmed = name.trim();
                    if trimmed.is_empty() {
                        return Err(Issue::refusal("clip.bus_name", "Bus name cannot be empty."));
                    }
                    if project.buses.iter().any(|b| b.name == trimmed) {
                        return Err(Issue::refusal(
                            "clip.bus_exists",
                            format!("A bus named '{trimmed}' already exists."),
                        ));
                    }
                    let anchor = project
                        .definitions()
                        .next()
                        .map(|c| c.id)
                        .unwrap_or(ClipId(1));
                    let id = BusId(Ids::for_project(&project, anchor, proof)?.next()?);
                    project.buses.push(
                        Bus {
                            id,
                            name: trimmed.to_owned(),
                            muted: false,
                            mix: OutputMix::default(),
                            effects: Vec::new(),
                        }
                        .into(),
                    );
                    let block = oc_dsl::authored::serialize_bus(&project, project.buses.len() - 1)?;
                    let mut changed = source.to_owned();
                    append_canonical_block(
                        &mut changed,
                        block.trim_end_matches('\n'),
                        newline(source),
                    )?;
                    changed
                }
                BusAction::Delete { bus_id } => {
                    let index = bus(&project, bus_id)?;
                    project.buses.remove(index);
                    if project
                        .validate()
                        .iter()
                        .any(|finding| finding.severity() == Severity::Error)
                    {
                        return Err(Issue::refusal(
                            "clip.bus_in_use",
                            "Cannot delete a bus while tracks, clips, or other buses route to it.",
                        ));
                    }
                    remove_bus(source, reader, index)?
                }
                BusAction::SetMute { bus_id, muted } => {
                    let index = bus(&project, bus_id)?;
                    if project.buses[index].muted == muted {
                        return Ok(None);
                    }
                    project.buses[index].make_mut().muted = muted;
                    let patch = bus_mute_patch(source, reader, index, muted)?;
                    if let Some(session) = session
                        && let Some(candidate) = Candidate::from_subtree(
                            &project,
                            session,
                            &patch,
                            oc_dsl::authored::EditOwner::Bus(index),
                            None,
                        )
                    {
                        return candidate.map(Some);
                    }
                    patch.render(source)
                }
            };
            Candidate::from_splice_reusing(project, proof, changed).map(Some)
        },
        |_| Ok(()),
    )
    .await
}

#[cfg(test)]
mod tests;
