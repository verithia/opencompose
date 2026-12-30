//! Shared preset replacement compatibility and impact inspection.
//! Used identically by the UI picker, backend commit path, and agent tools.
use super::*;
use oc_dsl::{
    address::{Address, RouteDestination, SidechainOwner},
    authored::{AuthoredRoutes, ClipDefinition, EventKind, OutputEffects, OutputMix},
};
use std::collections::{BTreeMap, BTreeSet, HashMap};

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

#[derive(Debug, Clone, Serialize)]
pub(crate) struct ReplacementImpact {
    pub(crate) status: ReplacementStatus,
    pub(crate) reason: Option<String>,
    pub(crate) affected_notes: usize,
    pub(crate) used_pads: Vec<String>,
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

pub(super) fn preset_use_count(project: &Project, preset_name: &str) -> usize {
    project
        .definitions()
        .filter_map(|clip| match &clip.content {
            ClipContent::Instrument(score) => Some(&score.instruments),
            _ => None,
        })
        .flatten()
        .filter(|part| part.preset == preset_name)
        .count()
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

struct Bindings {
    automation: bool,
    control_links: bool,
    incoming_sidechains: bool,
}

fn inspect_bindings(
    project: &Project,
    clip: &str,
    part: &InstrumentDefinition,
    to_name: Option<&str>,
) -> Bindings {
    let matches_control = |target: &Address| {
        target
            .preset_name()
            .is_some_and(|name| name == part.preset || to_name == Some(name))
            || matches!(
                target,
                Address::ClipParameter {
                    clip: c,
                    instrument,
                    ..
                } | Address::ClipOutputEffect {
                    clip: c,
                    instrument,
                    ..
                } if c == clip && instrument == &part.name
            )
    };
    let matches_incoming = |mix: &OutputMix| {
        matches!(&mix.routes, AuthoredRoutes::Explicit(routes) if routes.iter().any(|send| {
            matches!(&send.destination, RouteDestination::Sidechain {
                owner: SidechainOwner::Clip { clip: c, instrument, .. }, ..
            } if c == clip && instrument == &part.name)
        }))
    };

    let control_links = project
        .controls
        .links
        .iter()
        .flat_map(|link| &link.targets)
        .any(|t| matches_control(&t.target));

    let mut automation = false;
    let mut incoming_sidechains = project.buses.iter().any(|bus| matches_incoming(&bus.mix));
    for def in project.definitions() {
        match &def.content {
            ClipContent::Automation(lane) => {
                automation |= matches_control(&lane.target);
            }
            ClipContent::Sample(sample) => {
                incoming_sidechains |= matches_incoming(&sample.mix);
            }
            ClipContent::Instrument(score) => {
                incoming_sidechains |= score
                    .instruments
                    .iter()
                    .filter_map(|i| i.main_mix.as_ref())
                    .any(matches_incoming)
                    || score.outputs.iter().any(|o| matches_incoming(&o.mix));
            }
        }
    }

    Bindings {
        automation,
        control_links,
        incoming_sidechains,
    }
}

fn event_usage(part: &InstrumentDefinition) -> (usize, BTreeMap<String, usize>) {
    let mut total_notes = 0usize;
    let mut pad_counts: BTreeMap<String, usize> = BTreeMap::new();
    for event in &part.events {
        match &event.kind {
            EventKind::Notes { pitches, .. } => {
                total_notes += pitches.len();
            }
            EventKind::Hits { pads, .. } => {
                total_notes += pads.len();
                for pad in pads {
                    *pad_counts.entry(pad.clone()).or_insert(0) += 1;
                }
            }
            EventKind::Rest { .. } | EventKind::Controller(_) => {}
        }
    }
    (total_notes, pad_counts)
}

pub(crate) fn inspect_existing_replacement(
    project: &Project,
    clip: &ClipDefinition,
    part: &InstrumentDefinition,
    old: &PresetDefinition,
    candidate: &PresetDefinition,
) -> ReplacementImpact {
    inspect_replacement(
        project,
        clip,
        part,
        old,
        Some(candidate.id),
        Some(&candidate.name),
        &candidate.source,
        &candidate.effects,
    )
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
    let ClipContent::Instrument(score) = &clip.content else {
        return ReplacementImpact {
            status: ReplacementStatus::Incompatible,
            reason: Some("Selected clip is not an instrument clip.".into()),
            affected_notes: 0,
            used_pads: Vec::new(),
            mismatched_pads: Vec::new(),
            target_pads: Vec::new(),
            family_change: false,
            has_aux_outputs: false,
            has_aux_effects: false,
            has_automation: false,
            has_control_links: false,
            has_incoming_sidechains: false,
        };
    };

    let (affected_notes, pad_counts) = event_usage(part);
    let used_pads: Vec<String> = pad_counts.keys().cloned().collect();
    let target_pads: Vec<String> = match new_source {
        PresetSource::Kit { pads, .. } => pads.iter().map(|p| p.name.clone()).collect(),
        PresetSource::Device { .. } => Vec::new(),
    };

    let bindings = inspect_bindings(project, &clip.name, part, new_name);
    let has_aux_outputs = score
        .outputs
        .iter()
        .any(|o| o.instrument == part.id && !o.selector.is_main_port());
    let has_aux_effects = old
        .effects
        .iter()
        .chain(new_effects)
        .any(|group| !group.selector.is_main_port());
    let family_change = matches!(
        (&old.source, new_source),
        (PresetSource::Device { .. }, PresetSource::Kit { .. })
            | (PresetSource::Kit { .. }, PresetSource::Device { .. })
    );

    if new_id == Some(old.id) || new_name == Some(part.preset.as_str()) {
        return ReplacementImpact {
            status: ReplacementStatus::Current,
            reason: Some("Currently assigned preset.".into()),
            affected_notes,
            used_pads,
            mismatched_pads: Vec::new(),
            target_pads,
            family_change: false,
            has_aux_outputs,
            has_aux_effects,
            has_automation: bindings.automation,
            has_control_links: bindings.control_links,
            has_incoming_sidechains: bindings.incoming_sidechains,
        };
    }

    if bindings.automation || bindings.control_links || bindings.incoming_sidechains {
        let mut parts = Vec::new();
        if bindings.automation {
            parts.push("automation");
        }
        if bindings.control_links {
            parts.push("control links");
        }
        if bindings.incoming_sidechains {
            parts.push("incoming sidechains");
        }
        return ReplacementImpact {
            status: ReplacementStatus::Bound,
            reason: Some(format!(
                "Has {} bound to this instrument or preset.",
                parts.join(", ")
            )),
            affected_notes,
            used_pads,
            mismatched_pads: Vec::new(),
            target_pads,
            family_change,
            has_aux_outputs,
            has_aux_effects,
            has_automation: bindings.automation,
            has_control_links: bindings.control_links,
            has_incoming_sidechains: bindings.incoming_sidechains,
        };
    }

    if has_aux_outputs || has_aux_effects {
        return ReplacementImpact {
            status: ReplacementStatus::Incompatible,
            reason: Some(
                "Uses auxiliary output ports or per-port effects that cannot be remapped automatically."
                    .into(),
            ),
            affected_notes,
            used_pads,
            mismatched_pads: Vec::new(),
            target_pads,
            family_change,
            has_aux_outputs,
            has_aux_effects,
            has_automation: false,
            has_control_links: false,
            has_incoming_sidechains: false,
        };
    }

    if family_change {
        // Switching between a melodic device and a drum kit on a non-empty part
        // would invalidate notes or pad hits; refuse unless the instrument has no events.
        if affected_notes > 0 {
            return ReplacementImpact {
                status: ReplacementStatus::Incompatible,
                reason: Some(format!(
                    "Switches between melodic instrument and drum kit ({affected_notes} note(s) would not transfer)."
                )),
                affected_notes,
                used_pads,
                mismatched_pads: Vec::new(),
                target_pads,
                family_change: true,
                has_aux_outputs: false,
                has_aux_effects: false,
                has_automation: false,
                has_control_links: false,
                has_incoming_sidechains: false,
            };
        }
        return ReplacementImpact {
            status: ReplacementStatus::Compatible,
            reason: None,
            affected_notes: 0,
            used_pads,
            mismatched_pads: Vec::new(),
            target_pads,
            family_change: true,
            has_aux_outputs: false,
            has_aux_effects: false,
            has_automation: false,
            has_control_links: false,
            has_incoming_sidechains: false,
        };
    }

    if let (PresetSource::Kit { pads: old_pads, .. }, PresetSource::Kit { pads: new_pads, .. }) =
        (&old.source, new_source)
    {
        let old_map: HashMap<&str, Option<u8>> = old_pads
            .iter()
            .map(|p| (p.name.as_str(), p.note.checked_to_midi()))
            .collect();
        let new_map: HashMap<&str, Option<u8>> = new_pads
            .iter()
            .map(|p| (p.name.as_str(), p.note.checked_to_midi()))
            .collect();

        // Check every pad actually used in this clip's events; when the clip has no
        // pad hits yet, check the kit's defined pads so empty clips still surface layout diffs.
        let mut mismatched = Vec::new();
        if !pad_counts.is_empty() {
            for (pad, count) in &pad_counts {
                let old_note = old_map.get(pad.as_str()).copied().flatten();
                match new_map.get(pad.as_str()) {
                    None => mismatched.push(PadImpact {
                        pad: pad.clone(),
                        note: old_note,
                        reason: PadMismatchKind::Missing,
                        note_count: *count,
                    }),
                    Some(&new_note) if old_note.is_some() && new_note != old_note => {
                        mismatched.push(PadImpact {
                            pad: pad.clone(),
                            note: old_note,
                            reason: PadMismatchKind::NoteChanged { to_note: new_note },
                            note_count: *count,
                        });
                    }
                    Some(_) => {}
                }
            }
        } else {
            for pad in old_pads {
                let old_note = pad.note.checked_to_midi();
                match new_map.get(pad.name.as_str()) {
                    None => mismatched.push(PadImpact {
                        pad: pad.name.clone(),
                        note: old_note,
                        reason: PadMismatchKind::Missing,
                        note_count: 0,
                    }),
                    Some(&new_note) if new_note != old_note => mismatched.push(PadImpact {
                        pad: pad.name.clone(),
                        note: old_note,
                        reason: PadMismatchKind::NoteChanged { to_note: new_note },
                        note_count: 0,
                    }),
                    Some(_) => {}
                }
            }
        }

        if !mismatched.is_empty() {
            let status = if new_pads.is_empty() {
                ReplacementStatus::Incompatible
            } else {
                ReplacementStatus::NeedsMapping
            };
            let missing_names: Vec<&str> =
                mismatched.iter().take(4).map(|m| m.pad.as_str()).collect();
            let suffix = if mismatched.len() > 4 {
                format!(" (+{} more)", mismatched.len() - 4)
            } else {
                String::new()
            };
            return ReplacementImpact {
                status,
                reason: Some(format!(
                    "Kit pads differ: {}{suffix}. Map pads before replacing.",
                    missing_names.join(", ")
                )),
                affected_notes,
                used_pads,
                mismatched_pads: mismatched,
                target_pads,
                family_change: false,
                has_aux_outputs: false,
                has_aux_effects: false,
                has_automation: false,
                has_control_links: false,
                has_incoming_sidechains: false,
            };
        }
    }

    ReplacementImpact {
        status: ReplacementStatus::Compatible,
        reason: None,
        affected_notes,
        used_pads,
        mismatched_pads: Vec::new(),
        target_pads,
        family_change: false,
        has_aux_outputs: false,
        has_aux_effects: false,
        has_automation: false,
        has_control_links: false,
        has_incoming_sidechains: false,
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

pub(super) fn inspect(
    project: &Project,
    session: Option<&crate::state::clip_document::ClipSession>,
    request: &InspectRequest,
) -> Result<InspectReply, Issue> {
    let selection =
        clip_scoped::Target::request(request.placement_id, Some(request.clip_id), request.scope)?;
    let prepared = clip_scoped::prepare(project.clone(), session, selection)?;
    let clip = prepared.ids.original_definition(&prepared.project)?;
    let ClipContent::Instrument(score) = &clip.content else {
        return Err(clip_scoped::target());
    };
    let part = score
        .instruments
        .iter()
        .find(|i| i.id == request.instrument_id)
        .ok_or_else(clip_scoped::target)?;
    let old = prepared
        .project
        .presets
        .iter()
        .find(|p| p.name == part.preset)
        .ok_or_else(clip_scoped::target)?;

    let presets = prepared
        .project
        .presets
        .iter()
        .map(|preset| {
            let (kind, detail) = preset_kind_and_detail(preset);
            let effect_count = preset.effects.iter().map(|g| g.chain.len()).sum();
            let use_count = preset_use_count(&prepared.project, &preset.name);
            let impact = inspect_existing_replacement(&prepared.project, clip, part, old, preset);
            ProjectPresetSummary {
                id: preset.id,
                name: preset.name.clone(),
                kind,
                detail,
                effect_count,
                use_count,
                impact,
            }
        })
        .collect();

    let synth_source = device(
        DeviceKind::Builtin,
        Some(oc_synth::synth::PLUGIN_ID.into()),
        None,
    );
    let kit_source = kit();
    let create_device_impact = inspect_replacement(
        &prepared.project,
        clip,
        part,
        old,
        None,
        None,
        &synth_source,
        &[],
    );
    let create_kit_impact = inspect_replacement(
        &prepared.project,
        clip,
        part,
        old,
        None,
        None,
        &kit_source,
        &[],
    );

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
    let (project, session) = {
        let inner = state.lock_inner();
        base.check(&inner)?;
        let document = inner.authored.as_ref().ok_or_else(clip_scoped::target)?;
        (document.project.clone(), document.session.clone())
    };
    let reply = run_blocking(move || Ok(inspect(&project, session.as_ref(), &request)))
        .await
        .map_err(clip_scoped::publication)??;
    let inner = state.lock_inner();
    base.check(&inner)?;
    Ok(reply)
}
