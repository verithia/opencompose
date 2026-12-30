//! Preset ownership edits resolve the same instrument address and stage the
//! same source-preserving candidate as the desktop instrument editor.
use super::*;
use crate::state::clip_document::{
    Candidate, ClipDocument,
    selector::{ResolvedRoot, Selector},
};
use oc_dsl::authored::{
    SessionProof,
    ops::{Edit, Editor},
    validation::Capabilities,
};
use std::collections::BTreeMap;

fn missing() -> Issue {
    Issue::refusal(
        "clip.preset_target",
        "Select a whole instrument with clip(...).instrument(...) or placement(...).instrument(...).",
    )
}

fn selection(
    document: &ClipDocument,
    selector: &str,
    make_unique: bool,
) -> Result<(clip_scoped::Target, usize), Issue> {
    let selected = Selector::parse(selector)?.resolve(document)?;
    let ordinal = selected
        .instrument_slot()
        .filter(|_| selected.range.is_none())
        .ok_or_else(missing)?;
    let target = match selected.root {
        ResolvedRoot::Clip(slot @ DefinitionSlot::TopLevel { .. }) if !make_unique => {
            clip_scoped::Target::Definition(slot.id())
        }
        ResolvedRoot::Placement { id, pass: None, .. } => {
            let target = clip_scoped::Target::Placement {
                id,
                clip: None,
                isolate: true,
            };
            let resolved = target.resolve(&document.project, document.session.as_ref())?;
            if !make_unique
                && resolved.requires_isolation(&document.project, document.session.as_ref())
            {
                return Err(Issue::refusal(
                    "clip.isolation_required",
                    "Set make_unique to isolate the selected placement from other uses.",
                ));
            }
            target
        }
        _ => return Err(missing()),
    };
    Ok((target, ordinal))
}

pub(in crate::commands) fn unique_project(
    project: Project,
    id: InstrumentId,
    name: String,
    copy_automation: bool,
    proof: Option<&SessionProof>,
    capabilities: &Capabilities,
) -> Result<(Project, Vec<Issue>), Issue> {
    if name.trim().is_empty() || name.len() > 1024 {
        return Err(Issue::refusal(
            "clip.preset_name",
            "Supply a nonempty preset name within 1 KiB.",
        ));
    }
    let warnings = if copy_automation {
        Vec::new()
    } else {
        lost_automation(&project, id, capabilities)
            .map(|mut issue| {
                issue.hint = "Use copy_automation to retain this control on the new preset.".into();
                issue
            })
            .collect()
    };
    let editor = Editor::with_proof(project, 1, proof).map_err(clip_scoped::operation)?;
    let mut gesture = editor.begin();
    gesture
        .push(Edit::MakePresetUnique {
            id,
            name,
            copy_automation,
        })
        .map_err(clip_scoped::operation)?;
    let next = editor.preview(&gesture).map_err(clip_scoped::operation)?;
    Ok((next, warnings))
}

fn lost_automation(
    project: &Project,
    instrument: InstrumentId,
    capabilities: &Capabilities,
) -> impl Iterator<Item = Issue> {
    project
        .preset_automation_losses(instrument, capabilities)
        .into_iter()
        .map(|address| {
            let target = address.canonical_text();
            let mut issue = Issue::refusal(
                "clip.preset_automation_lost",
                format!("The selected instrument no longer inherits {target}."),
            );
            issue.owner = Some(target);
            issue
        })
}

pub(crate) fn make_unique(
    document: &ClipDocument,
    source: &str,
    selector: &str,
    name: &str,
    make_unique: bool,
    copy_automation: bool,
    capabilities: &Capabilities,
) -> Result<Candidate, Issue> {
    let (selection, index) = selection(document, selector, make_unique)?;
    let session = document.session.as_ref();
    let prepared = clip_scoped::prepare(document.project.clone(), session, selection)?;
    let ClipContent::Instrument(score) = &prepared
        .ids
        .selected_definition_slot()?
        .get(&prepared.project)
        .ok_or_else(missing)?
        .content
    else {
        return Err(missing());
    };
    let id = score.instruments.get(index).ok_or_else(missing)?.id;
    let proof = session.map(|session| &**session);
    let (project, warnings) = unique_project(
        prepared.project,
        id,
        name.to_owned(),
        copy_automation,
        proof,
        capabilities,
    )?;
    let mut candidate = Candidate::from_edit_reusing(project, proof, |canonical| {
        clip_scoped::unique_preset_source(
            session
                .and_then(|session| session.readback(source))
                .ok_or_else(missing)?,
            canonical,
            prepared.source,
            index,
            prepared.selected != prepared.ids.original,
        )
    })?;
    candidate.warnings.extend(warnings);
    Ok(candidate)
}

pub(crate) struct BindOptions<'a> {
    pub(crate) selector: &'a str,
    pub(crate) make_unique: bool,
    pub(crate) pad_map: &'a BTreeMap<String, String>,
    pub(crate) replace_effects: bool,
}

pub(crate) fn bind_imported(
    document: &ClipDocument,
    source: &str,
    mut preset: PresetDefinition,
    options: BindOptions<'_>,
    capabilities: &Capabilities,
) -> Result<Candidate, Issue> {
    let (target, index) = selection(document, options.selector, options.make_unique)?;
    let session = document.session.as_ref();
    let (prepared, ()) = clip_scoped::prepare_with(
        document.project.clone(),
        session,
        target,
        |project, clip| {
            let ClipContent::Instrument(score) = &clip.content else {
                return Err(missing());
            };
            let part = score.instruments.get(index).ok_or_else(missing)?;
            let current = project
                .presets
                .iter()
                .find(|existing| existing.name == part.preset)
                .ok_or_else(missing)?;
            if !options.replace_effects {
                preset.effects.clone_from(&current.effects);
            }
            replace::check_impact(
                &plan::inspect_imported_replacement(
                    project,
                    clip,
                    part,
                    current,
                    &preset,
                    !options.replace_effects,
                ),
                options.pad_map,
            )
        },
    )?;
    let ClipContent::Instrument(score) = &prepared
        .ids
        .selected_definition_slot()?
        .get(&prepared.project)
        .ok_or_else(missing)?
        .content
    else {
        return Err(missing());
    };
    let id = score.instruments.get(index).ok_or_else(missing)?.id;
    let warnings = lost_automation(&prepared.project, id, capabilities).collect::<Vec<_>>();
    let mut candidate =
        clip_scoped::stage_prepared(prepared, session, source, |project, selected, ids| {
            replace::append_and_bind(project, selected, ids, index, preset, options.pad_map)
        })?
        .ok_or_else(missing)?;
    candidate.warnings.extend(warnings);
    Ok(candidate)
}
