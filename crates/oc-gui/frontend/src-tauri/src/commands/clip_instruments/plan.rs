//! Shared preset replacement compatibility and impact inspection.
//! Used identically by the UI picker, backend commit path, and agent tools.
use super::*;
use crate::state::clip_document::ClipSession;
use oc_dsl::authored::{ClipDefinition, EventKind, OutputEffects, Shared};
use std::collections::{BTreeMap, BTreeSet};

mod analysis;
pub(crate) use analysis::ProjectView;
use analysis::{Analysis, BindingPolicy, Candidate, Candidates};

#[cfg(test)]
mod tests;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ReplacementStatus {
    Current,
    Compatible,
    NeedsMapping,
    Incompatible,
    Bound,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum PadMismatchKind {
    Missing,
    NoteChanged { to_note: Option<u8> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct PadImpact {
    pub(crate) pad: String,
    pub(crate) note: Option<u8>,
    pub(crate) reason: PadMismatchKind,
    pub(crate) note_count: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct ReplacementImpact {
    pub(crate) status: ReplacementStatus,
    pub(crate) reason: Option<String>,
    pub(crate) affected_notes: usize,
    pub(crate) used_pads: Shared<Vec<String>>,
    pub(crate) mismatched_pads: Vec<PadImpact>,
    pub(crate) target_pads: Vec<String>,
    pub(crate) family_change: bool,
    pub(crate) has_aux_outputs: bool,
    pub(crate) has_aux_effects: bool,
    pub(crate) has_automation: bool,
    pub(crate) has_control_links: bool,
    pub(crate) has_incoming_sidechains: bool,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct ProjectPresetSummary {
    pub(crate) id: PresetId,
    pub(crate) name: String,
    pub(crate) kind: &'static str,
    pub(crate) detail: String,
    pub(crate) effect_count: usize,
    pub(crate) use_count: usize,
    pub(crate) impact: ReplacementImpact,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct InspectRequest {
    pub(super) base: Base,
    pub(super) placement_id: Option<PlacementId>,
    pub(super) clip_id: ClipId,
    pub(super) instrument_id: InstrumentId,
    pub(super) scope: Scope,
}

#[derive(Serialize)]
pub(crate) struct InspectReply {
    pub(crate) base: Base,
    pub(crate) instrument_name: String,
    pub(crate) current_preset_id: PresetId,
    pub(crate) presets: Vec<ProjectPresetSummary>,
    pub(crate) create_device_impact: ReplacementImpact,
    pub(crate) create_kit_impact: ReplacementImpact,
}

pub(super) fn preset_kind_and_detail(preset: &PresetDefinition) -> (&'static str, String) {
    match &preset.source {
        PresetSource::Kit { pads, .. } => ("kit", format!("{} pads", pads.len())),
        PresetSource::Device {
            kind,
            plugin,
            program,
            file,
            ..
        } => {
            let label = match (plugin.as_deref(), file.as_deref(), program) {
                (Some("builtin.open_synth"), _, _) => "OpenSynth".to_owned(),
                (Some("builtin.drumkit"), _, _) => "Drum Kit".to_owned(),
                (Some(id), _, _) => id.to_owned(),
                (None, Some(path), _) => path.to_owned(),
                (None, None, Some(prog)) => format!("SoundFont #{prog}"),
                (None, None, None) => format!("{kind:?}"),
            };
            ("device", label)
        }
    }
}

impl ReplacementImpact {
    fn compatible() -> Self {
        Self {
            status: ReplacementStatus::Compatible,
            reason: None,
            affected_notes: 0,
            used_pads: Shared::default(),
            mismatched_pads: Vec::new(),
            target_pads: Vec::new(),
            family_change: false,
            has_aux_outputs: false,
            has_aux_effects: false,
            has_automation: false,
            has_control_links: false,
            has_incoming_sidechains: false,
        }
    }
}

pub(crate) fn inspect_existing_replacement(
    project: &ProjectView<'_>,
    clip: &ClipDefinition,
    part: &InstrumentDefinition,
    old: &PresetDefinition,
    candidate: &PresetDefinition,
) -> ReplacementImpact {
    inspect_candidate(project, clip, part, old, candidate.into())
}

pub(super) fn inspect_imported_replacement(
    project: &Project,
    clip: &ClipDefinition,
    part: &InstrumentDefinition,
    old: &PresetDefinition,
    new: &PresetDefinition,
    keep_host_effects: bool,
) -> ReplacementImpact {
    let preserve_local = keep_host_effects
        && match (&old.source, &new.source) {
            (
                PresetSource::Device {
                    kind: a,
                    plugin: a_plugin,
                    ..
                },
                PresetSource::Device {
                    kind: b,
                    plugin: b_plugin,
                    ..
                },
            ) => a == b && a_plugin == b_plugin,
            (PresetSource::Kit { .. }, PresetSource::Kit { .. }) => true,
            _ => false,
        };
    let candidate = Candidate {
        id: None,
        ..new.into()
    };
    let project = ProjectView::from(project);
    Analysis::new(
        &project,
        clip,
        part,
        old,
        Candidates::Single(Some(&new.name)),
    )
    .map(|analysis| {
        analysis.compare_bindings(
            candidate,
            BindingPolicy {
                preserve_local,
                allow_inherited_automation_loss: true,
            },
        )
    })
    .unwrap_or_else(|| ReplacementImpact {
        status: ReplacementStatus::Incompatible,
        reason: Some("Selected clip is not an instrument clip.".into()),
        ..ReplacementImpact::compatible()
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn inspect_replacement(
    project: &Project,
    clip: &ClipDefinition,
    part: &InstrumentDefinition,
    old: &PresetDefinition,
    new_id: Option<PresetId>,
    new_name: Option<&str>,
    new_source: &PresetSource,
    new_effects: &[OutputEffects],
) -> ReplacementImpact {
    inspect_candidate(
        &ProjectView::from(project),
        clip,
        part,
        old,
        Candidate {
            id: new_id,
            name: new_name,
            source: new_source,
            effects: new_effects,
        },
    )
}

fn inspect_candidate(
    project: &ProjectView<'_>,
    clip: &ClipDefinition,
    part: &InstrumentDefinition,
    old: &PresetDefinition,
    candidate: Candidate<'_>,
) -> ReplacementImpact {
    match Analysis::new(project, clip, part, old, Candidates::Single(candidate.name)) {
        Some(analysis) => analysis.compare(candidate),
        None => ReplacementImpact {
            status: ReplacementStatus::Incompatible,
            reason: Some("Selected clip is not an instrument clip.".into()),
            ..ReplacementImpact::compatible()
        },
    }
}

/// Verify an explicit pad mapping covers every mismatched pad that is actually
/// referenced in the clip and points only to valid pads on the target kit.
pub(super) fn validate_pad_map(
    impact: &ReplacementImpact,
    pad_map: &BTreeMap<String, String>,
) -> Result<(), Issue> {
    if impact.mismatched_pads.is_empty() {
        return Ok(());
    }
    if impact.target_pads.is_empty() {
        return Err(Issue::refusal(
            "clip.preset_incompatible",
            "Target kit has no pads to map onto.",
        ));
    }
    let valid_targets: BTreeSet<&str> = impact.target_pads.iter().map(String::as_str).collect();
    for mismatch in &impact.mismatched_pads {
        let Some(mapped) = pad_map.get(&mismatch.pad) else {
            return Err(Issue::refusal(
                "clip.preset_incompatible",
                format!(
                    "Map pad '{}' to a pad in the replacement kit before replacing.",
                    mismatch.pad
                ),
            ));
        };
        if !valid_targets.contains(mapped.as_str()) {
            return Err(Issue::refusal(
                "clip.preset_incompatible",
                format!("Mapped target pad '{mapped}' does not exist in the replacement kit."),
            ));
        }
    }
    Ok(())
}

pub(super) fn apply_pad_map(part: &mut InstrumentDefinition, pad_map: &BTreeMap<String, String>) {
    if pad_map.is_empty() {
        return;
    }
    for event in &mut part.events {
        if let EventKind::Hits { pads, .. } = &mut event.kind {
            for pad in pads {
                if let Some(target) = pad_map.get(pad.as_str()) {
                    *pad = target.clone();
                }
            }
        }
    }
}

enum Inspection<'a> {
    Catalog {
        project: ProjectView<'a>,
        clip: Shared<ClipDefinition>,
    },
    Isolate {
        project: Box<Project>,
        session: Option<ClipSession>,
        selection: clip_scoped::Target,
    },
}

impl<'a> Inspection<'a> {
    fn capture(
        project: &'a Project,
        session: Option<&ClipSession>,
        request: &InspectRequest,
    ) -> Result<Self, Issue> {
        let selection = clip_scoped::Target::request(
            request.placement_id,
            Some(request.clip_id),
            request.scope,
        )?;
        let target = selection.resolve(project, session)?;
        if target.requires_isolation(project, session) {
            return Ok(Self::Isolate {
                project: Box::new(project.clone()),
                session: session.cloned(),
                selection,
            });
        }
        let clip = target
            .definition
            .get(project)
            .ok_or_else(clip_scoped::target)?;
        Ok(Self::Catalog {
            project: ProjectView::from(project),
            clip: clip.clone(),
        })
    }

    fn into_owned(self) -> Inspection<'static> {
        match self {
            Self::Catalog { project, clip } => Inspection::Catalog {
                project: project.into_owned(),
                clip,
            },
            Self::Isolate {
                project,
                session,
                selection,
            } => Inspection::Isolate {
                project,
                session,
                selection,
            },
        }
    }

    fn inspect(self, request: &InspectRequest) -> Result<InspectReply, Issue> {
        match self {
            Self::Catalog { project, clip } => inspect_catalog(&project, &clip, request),
            Self::Isolate {
                project,
                session,
                selection,
            } => {
                // A shared occurrence reports bindings and usage counts from
                // the isolation preview.
                let prepared = clip_scoped::prepare(*project, session.as_ref(), selection)?;
                let clip = prepared.ids.original_definition(&prepared.project)?;
                inspect_catalog(&ProjectView::from(&prepared.project), clip, request)
            }
        }
    }
}

#[cfg(test)]
pub(super) fn inspect(
    project: &Project,
    session: Option<&ClipSession>,
    request: &InspectRequest,
) -> Result<InspectReply, Issue> {
    Inspection::capture(project, session, request)?.inspect(request)
}

fn inspect_catalog(
    project: &ProjectView<'_>,
    clip: &ClipDefinition,
    request: &InspectRequest,
) -> Result<InspectReply, Issue> {
    let ClipContent::Instrument(score) = &clip.content else {
        return Err(clip_scoped::target());
    };
    let part = score
        .instruments
        .iter()
        .find(|i| i.id == request.instrument_id)
        .ok_or_else(clip_scoped::target)?;
    let old = project
        .presets
        .iter()
        .find(|p| p.name == part.preset)
        .ok_or_else(clip_scoped::target)?;
    let analysis = Analysis::new(project, clip, part, old, Candidates::Catalog)
        .ok_or_else(clip_scoped::target)?;

    let presets = project
        .presets
        .iter()
        .map(|preset| {
            let (kind, detail) = preset_kind_and_detail(preset);
            let effect_count = preset.effects.iter().map(|g| g.chain.len()).sum();
            ProjectPresetSummary {
                id: preset.id,
                name: preset.name.clone(),
                kind,
                detail,
                effect_count,
                use_count: analysis.use_count(&preset.name),
                impact: analysis.compare(preset.as_ref().into()),
            }
        })
        .collect();

    let create_impact = |source: &PresetSource| {
        analysis.compare(Candidate {
            id: None,
            name: None,
            source,
            effects: &[],
        })
    };
    let create_device_impact = create_impact(&device(
        DeviceKind::Builtin,
        Some(oc_synth::synth::PLUGIN_ID.into()),
        None,
    ));
    let create_kit_impact = create_impact(&kit());

    Ok(InspectReply {
        base: request.base,
        instrument_name: part.name.clone(),
        current_preset_id: old.id,
        presets,
        create_device_impact,
        create_kit_impact,
    })
}

pub(super) async fn inspect_command(
    request: InspectRequest,
    state: &AppState,
) -> Result<InspectReply, Issue> {
    let base = request.base;
    let inspection = {
        let inner = state.lock_inner();
        base.check(&inner)?;
        let document = inner.authored.as_ref().ok_or_else(clip_scoped::target)?;
        Inspection::capture(&document.project, document.session.as_ref(), &request)?.into_owned()
    };
    let reply = run_blocking(move || Ok(inspection.inspect(&request)))
        .await
        .map_err(clip_scoped::publication)??;
    let inner = state.lock_inner();
    base.check(&inner)?;
    Ok(reply)
}
