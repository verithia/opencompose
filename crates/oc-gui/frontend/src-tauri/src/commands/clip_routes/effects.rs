//! An insert belongs to the named preset, independently of the output mix.
//! A local sound edit may need both a new clip and a new preset in one undo.
use super::{Action, OutputEdit, read_facts, resolve_output};
use crate::{
    commands::{
        clip_instruments::isolate::unique_project,
        clip_reply::EditReply,
        clip_scoped::{self, EffectSlot, Ids, Scope, Target, target},
    },
    state::{
        AppState,
        clip_document::{Candidate, ClipSession, Issue},
    },
};
use oc_dsl::{
    address::{ParameterIdentity, SchemaPath},
    ast::EffectType,
    authored::{
        ClipContent, Effect, EffectId, InstrumentId, OutputEffects, OutputSelector, Project,
        SessionProof, Value, routing::PortCatalog, validation::Capabilities,
    },
};
use serde::Deserialize;
use std::collections::HashSet;

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Setting {
    Bypass { value: bool },
    Factor { value: f64 },
}

impl Setting {
    fn update(self, fx: &mut Effect) -> Result<bool, Issue> {
        if matches!(fx.device, EffectType::Plugin(_)) {
            return Err(target());
        }
        let (name, next, default) = match self {
            Setting::Bypass { value } => ("bypass", Value::Bool(value), Value::Bool(false)),
            Setting::Factor { value } if fx.device == EffectType::Gain => {
                let p = oc_device_schema::find_device("gain")
                    .and_then(|device| device.param("factor"))
                    .ok_or_else(target)?;
                if !(p.min..=p.max).contains(&value) {
                    return Err(Issue::refusal(
                        "clip.fx_range",
                        format!("Gain factor must be between {} and {}.", p.min, p.max),
                    ));
                }
                ("factor", Value::Number(value), Value::Number(p.default))
            }
            _ => return Err(target()),
        };
        let key = ParameterIdentity::SchemaPath(
            SchemaPath::new(vec![name.into()]).map_err(|_| target())?,
        );
        if let Some((_, old)) = fx.attributes.iter_mut().find(|(k, _)| k == &key) {
            if std::mem::discriminant(old) != std::mem::discriminant(&next) {
                return Err(target());
            }
            if *old == next {
                return Ok(false);
            }
            *old = next;
        } else {
            if default == next {
                return Ok(false);
            }
            fx.attributes.push((key, next));
        }
        Ok(true)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Builtin {
    Gain,
    Compression,
}

impl Builtin {
    fn create(self, id: EffectId) -> Result<Effect, Issue> {
        // Gain defaults to unity. Leave dynamics off until explicitly enabled.
        let mut effect = Effect {
            id,
            label: None,
            device: match self {
                Self::Gain => EffectType::Gain,
                Self::Compression => EffectType::Compression,
            },
            attributes: Vec::new(),
        };
        if matches!(self, Self::Compression) {
            Setting::Bypass { value: true }.update(&mut effect)?;
        }
        Ok(effect)
    }
}

enum Change {
    Attributes(Vec<(ParameterIdentity, Value)>),
    Append(Builtin),
}

fn shared(project: &Project, name: &str) -> bool {
    project
        .definitions()
        .filter_map(|c| match &c.content {
            ClipContent::Instrument(score) => Some(&score.instruments),
            _ => None,
        })
        .flatten()
        .filter(|i| i.preset == name)
        .nth(1)
        .is_some()
}

fn copy(
    project: Project,
    id: InstrumentId,
    name: &str,
    proof: Option<&SessionProof>,
    capabilities: &Capabilities,
    copy_automation: bool,
) -> Result<(Project, Vec<Issue>), Issue> {
    let used: HashSet<_> = project.presets.iter().map(|p| p.name.as_str()).collect();
    let name = (2..=used.len() + 2)
        .map(|n| format!("{name} {n}"))
        .find(|n| !used.contains(n.as_str()))
        .ok_or_else(target)?;
    unique_project(project, id, name, copy_automation, proof, capabilities)
}

pub(super) fn handles(action: &Action) -> bool {
    matches!(action, Action::Effect { .. } | Action::AppendEffect { .. })
}

fn stage(
    project: Project,
    session: Option<&ClipSession>,
    source: &str,
    selection: Target,
    request: OutputEdit,
    capabilities: &Capabilities,
) -> Result<Option<Candidate>, Issue> {
    let (preset_id, copy_automation) = match &request.action {
        Action::Effect {
            preset_id,
            copy_automation,
            ..
        }
        | Action::AppendEffect {
            preset_id,
            copy_automation,
            ..
        } => (*preset_id, *copy_automation),
        _ => return Err(target()),
    };
    let proof = session.map(|session| &**session);
    let original_selection = match selection {
        Target::Placement { id, clip, .. } => Target::Placement {
            id,
            clip,
            isolate: false,
        },
        Target::Definition(_) => selection,
    };
    let clip_scoped::Prepared {
        mut project,
        ids,
        source: source_selection,
        ..
    } = clip_scoped::prepare(project, session, original_selection)?;
    let original = ids.original;
    let score = project
        .definitions()
        .find_map(|clip| match &clip.content {
            ClipContent::Instrument(score) if clip.id == original => Some(score),
            _ => None,
        })
        .ok_or_else(target)?;
    let instrument_id = request.instrument_id.ok_or_else(target)?;
    let (part, port) = resolve_output(score, instrument_id, request.output_id)?;
    let selector = port.map_or(&OutputSelector::Main, |i| &score.outputs[i].selector);
    let name = score.instruments[part].preset.clone();
    let selector = selector.clone();
    let preset = project
        .presets
        .iter()
        .position(|p| p.id == preset_id && p.name == name)
        .ok_or_else(target)?;
    let recipe = &project.presets[preset];
    let groups = &recipe.effects;
    // Resolve the slot against the original recipe. Copied inserts get fresh
    // IDs, while group and chain order stay intact across isolation.
    let (group, slot, change) = match request.action {
        Action::Effect {
            effect_id, setting, ..
        } => {
            let catalog = PortCatalog::for_preset(recipe, capabilities);
            let port = catalog
                .resolve(preset_id, &selector)
                .map_err(|_| target())?;
            let group = catalog
                .editable_insert_group(recipe, &port)
                .ok_or_else(target)?;
            let chain = &groups[group].chain;
            let slot = chain
                .iter()
                .position(|fx| fx.id == effect_id)
                .ok_or_else(target)?;
            let mut next = chain[slot].clone();
            if !setting.update(&mut next)? {
                return Ok(None);
            }
            (group, slot, Change::Attributes(next.attributes))
        }
        Action::AppendEffect { device, .. } => {
            // A named port may alias a numbered one. The playback projection
            // cannot resolve named effect groups without a port inventory.
            if matches!(selector, OutputSelector::Port(_))
                || groups
                    .iter()
                    .any(|g| matches!(g.selector, OutputSelector::Port(_)))
            {
                return Err(target());
            }
            let group = groups
                .iter()
                .position(|g| {
                    g.selector == selector || (g.selector.is_main_port() && selector.is_main_port())
                })
                .unwrap_or(groups.len());
            (
                group,
                groups.get(group).map_or(0, |g| g.chain.len()),
                Change::Append(device),
            )
        }
        _ => return Err(target()),
    };
    let mut warnings = Vec::new();
    let mut isolated = false;
    let owner = if matches!(request.scope, Scope::Occurrence) {
        let prepared = clip_scoped::prepare(project, session, selection)?;
        let selected = prepared.selected;
        isolated = selected != original;
        project = prepared.project;
        if selected != original || shared(&project, &name) {
            let id = project
                .definitions()
                .find_map(|clip| match &clip.content {
                    ClipContent::Instrument(score) if clip.id == selected => {
                        score.instruments.get(part).map(|entry| entry.id)
                    }
                    _ => None,
                })
                .ok_or_else(target)?;
            (project, warnings) = copy(project, id, &name, proof, capabilities, copy_automation)?;
            project.presets.len().checked_sub(1).ok_or_else(target)?
        } else {
            preset
        }
    } else {
        preset
    };
    match change {
        Change::Attributes(attributes) => {
            project.presets[owner].make_mut().effects[group].chain[slot].attributes = attributes;
        }
        Change::Append(device) => {
            let id = EffectId(Ids::for_project(&project, original, proof)?.next()?);
            let next = device.create(id)?;
            let groups = &mut project.presets[owner].make_mut().effects;
            if group == groups.len() {
                groups.push(OutputEffects {
                    selector,
                    chain: vec![next],
                });
            } else {
                groups[group].chain.push(next);
            }
        }
    }
    let mut candidate = Candidate::from_edit_reusing(project, proof, |canonical| {
        if owner != preset {
            let old = session
                .and_then(|s| s.readback(source))
                .ok_or_else(target)?;
            clip_scoped::unique_preset_source(old, canonical, source_selection, part, isolated)
        } else {
            let old = session
                .and_then(|s| s.readback(source))
                .ok_or_else(target)?;
            clip_scoped::effect_source(
                old,
                canonical,
                EffectSlot {
                    chain: oc_dsl::authored::EffectChain::Preset { preset, group },
                    slot,
                },
            )
        }
    })?;
    candidate.warnings.extend(warnings);
    Ok(Some(candidate))
}

pub(super) async fn apply(state: &AppState, request: OutputEdit) -> Result<EditReply, Issue> {
    let label = if matches!(request.action, Action::AppendEffect { .. }) {
        "Append preset effect"
    } else {
        "Edit preset effect"
    };
    let selection = Target::request(request.placement_id, Some(request.clip_id), request.scope)?;
    let facts = read_facts(state, request.base)?;
    let captured = facts.clone();
    let (reply, warnings) = clip_scoped::edit_staged_with_result(
        state,
        request.base,
        label,
        move |project, session, source, _| {
            let staged = stage(
                project,
                session,
                source,
                selection,
                request,
                captured.capabilities(),
            )?;
            let warnings = staged
                .as_ref()
                .into_iter()
                .flat_map(|candidate| &candidate.warnings)
                .filter(|warning| warning.code == "clip.preset_automation_lost")
                .cloned()
                .collect::<Vec<_>>();
            Ok((staged, warnings))
        },
        move |inner| facts.check(inner),
    )
    .await?;
    Ok(reply.with_warnings(warnings))
}
