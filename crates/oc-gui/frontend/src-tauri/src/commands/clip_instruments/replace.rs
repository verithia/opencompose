//! Keep the performance and its output mixes on the instrument. The new
//! reference plays the chosen preset's own source, state and output effects.
use super::{
    external::StagedFiles,
    plan::{ReplacementStatus, apply_pad_map, inspect_replacement, validate_pad_map},
    *,
};
use std::collections::BTreeMap;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    base: Base,
    placement_id: Option<PlacementId>,
    clip_id: ClipId,
    instrument_id: InstrumentId,
    from_preset_id: PresetId,
    #[serde(default)]
    preset_id: Option<PresetId>,
    #[serde(default)]
    source: Option<Source>,
    #[serde(default)]
    pad_map: BTreeMap<String, String>,
    scope: Scope,
}

fn incompatible() -> Issue {
    Issue::refusal(
        "clip.preset_incompatible",
        "Choose a main-output preset with a compatible instrument or matching kit pads.",
    )
}

fn bound() -> Issue {
    Issue::refusal(
        "clip.preset_bound",
        "Check the instrument's automation, control links and incoming sidechains in the source.",
    )
}

pub(super) fn check_impact(
    impact: &plan::ReplacementImpact,
    pad_map: &BTreeMap<String, String>,
) -> Result<(), Issue> {
    match impact.status {
        ReplacementStatus::Current => Err(clip_scoped::target()),
        ReplacementStatus::Bound => Err(bound()),
        ReplacementStatus::Incompatible => Err(incompatible()),
        ReplacementStatus::NeedsMapping => validate_pad_map(impact, pad_map),
        ReplacementStatus::Compatible => Ok(()),
    }
}

pub(super) fn append_and_bind(
    project: &mut Project,
    selected: ClipId,
    ids: &mut Ids,
    index: usize,
    mut preset: PresetDefinition,
    pad_map: &BTreeMap<String, String>,
) -> Result<(), Issue> {
    preset.id = PresetId(ids.next()?);
    for effect in preset.effects.iter_mut().flat_map(|group| &mut group.chain) {
        effect.id = oc_dsl::authored::EffectId(ids.next()?);
    }
    let name = preset.name.clone();
    project.presets.push(preset.into());
    bind(project, selected, ids, index, name, pad_map)
}

fn bind(
    project: &mut Project,
    selected: ClipId,
    ids: &Ids,
    index: usize,
    name: String,
    pad_map: &BTreeMap<String, String>,
) -> Result<(), Issue> {
    let ClipContent::Instrument(score) =
        &mut ids.selected_definition_mut(project, selected)?.content
    else {
        return Err(clip_scoped::target());
    };
    let part = score
        .instruments
        .get_mut(index)
        .ok_or_else(clip_scoped::target)?;
    part.preset = name;
    apply_pad_map(part, pad_map);
    Ok(())
}

enum PlannedTarget {
    Existing {
        index: usize,
        name: String,
        pad_map: BTreeMap<String, String>,
    },
    Create {
        index: usize,
        preset: PresetDefinition,
        pad_map: BTreeMap<String, String>,
    },
}

fn resolve_source(request: &Request) -> Result<Source, Issue> {
    match (&request.source, request.preset_id) {
        (Some(source), None) => Ok(source.clone()),
        (None, Some(preset_id)) => Ok(Source::Reuse { preset_id }),
        _ => Err(clip_scoped::target()),
    }
}

pub(super) async fn apply(state: &AppState, request: Request) -> Result<EditReply, Issue> {
    let target = clip_scoped::target;
    let chosen_source = resolve_source(&request)?;
    let (font, dest_project_path) = {
        let inner = state.lock_inner();
        (inner.audio.soundfont_path.clone(), inner.file_path.clone())
    };
    let stamp = chosen_source.inventory_stamp();
    let staged_files = std::sync::Arc::new(std::sync::Mutex::new(StagedFiles::empty()));
    let staged_for_edit = std::sync::Arc::clone(&staged_files);

    let reply = clip_scoped::edit_staged(
        state,
        request.base,
        "Change instrument preset",
        move |project, session, source_text, _| {
            let selection = clip_scoped::Target::request(
                request.placement_id,
                Some(request.clip_id),
                request.scope,
            )?;
            let (prepared, planned) =
                clip_scoped::prepare_with(project, session, selection, |project, clip| {
                    let ClipContent::Instrument(score) = &clip.content else {
                        return Err(target());
                    };
                    let index = score
                        .instruments
                        .iter()
                        .position(|i| i.id == request.instrument_id)
                        .ok_or_else(target)?;
                    let part = &score.instruments[index];
                    let old = project
                        .presets
                        .iter()
                        .find(|p| p.id == request.from_preset_id && p.name == part.preset)
                        .ok_or_else(target)?;

                    match &chosen_source {
                        Source::Reuse { preset_id } => {
                            let new = project
                                .presets
                                .iter()
                                .find(|p| p.id == *preset_id)
                                .ok_or_else(target)?;
                            let impact = inspect_replacement(
                                project,
                                clip,
                                part,
                                old,
                                Some(new.id),
                                Some(&new.name),
                                &new.source,
                                &new.effects,
                            );
                            check_impact(&impact, &request.pad_map)?;
                            Ok(PlannedTarget::Existing {
                                index,
                                name: new.name.clone(),
                                pad_map: request.pad_map.clone(),
                            })
                        }
                        other => {
                            let mut preview_ids =
                                Ids::for_project(project, clip.id, session.map(|s| &**s))?;
                            let (preset, files) = build_new_preset(
                                project,
                                &mut preview_ids,
                                other.clone(),
                                font.as_deref(),
                                dest_project_path.as_deref(),
                            )?;
                            let impact = inspect_replacement(
                                project,
                                clip,
                                part,
                                old,
                                None,
                                Some(&preset.name),
                                &preset.source,
                                &preset.effects,
                            );
                            check_impact(&impact, &request.pad_map)?;
                            staged_for_edit
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .extend(files);
                            Ok(PlannedTarget::Create {
                                index,
                                preset,
                                pad_map: request.pad_map.clone(),
                            })
                        }
                    }
                })?;

            clip_scoped::stage_prepared(prepared, session, source_text, |project, selected, ids| {
                match planned {
                    PlannedTarget::Existing {
                        index,
                        name,
                        pad_map,
                    } => bind(project, selected, ids, index, name, &pad_map),
                    PlannedTarget::Create {
                        index,
                        preset,
                        pad_map,
                    } => append_and_bind(project, selected, ids, index, preset, &pad_map),
                }
            })
        },
        move |_| {
            stamp
                .map(|stamp| {
                    oc_host::pin_plugin_inventory_generation(stamp).ok_or_else(stale_inventory)
                })
                .transpose()
        },
    )
    .await?;
    staged_files
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear_keep();
    Ok(reply)
}
