//! Keep the performance and its output mixes on the instrument. The new
//! reference plays the chosen preset's own source, state and output effects.
use super::*;
use crate::state::clip_document::Candidate;
use oc_dsl::{
    address::{Address, RouteDestination, SidechainOwner},
    authored::{AuthoredRoutes, ClipContent, OutputMix},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    base: Base,
    placement_id: PlacementId,
    clip_id: ClipId,
    instrument_id: InstrumentId,
    from_preset_id: PresetId,
    preset_id: PresetId,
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

fn compatible(old: &PresetSource, new: &PresetSource) -> bool {
    match (old, new) {
        (PresetSource::Device { .. }, PresetSource::Device { .. }) => true,
        (PresetSource::Kit { pads: a, .. }, PresetSource::Kit { pads: b, .. }) => {
            // Both named hits and numbered notes must keep their mapping.
            let map: std::collections::HashMap<_, _> = b
                .iter()
                .map(|pad| (&pad.name, pad.note.checked_to_midi()))
                .collect();
            a.len() == b.len()
                && a.iter().all(|p| {
                    p.note
                        .checked_to_midi()
                        .is_some_and(|note| map.get(&p.name) == Some(&Some(note)))
                })
        }
        _ => false,
    }
}

// An ordinal send or automation endpoint can still validate but acquire a
// different meaning when it addresses a replacement recipe. Refuse even
// dormant bindings. Mix controls remain on the unchanged output or send.
fn check_bindings(
    project: &Project,
    clip: &str,
    part: &InstrumentDefinition,
    to: &str,
) -> Result<(), Issue> {
    let control = |target: &Address| {
        target
            .preset_name()
            .is_some_and(|name| name == part.preset || name == to)
            || matches!(target,
                Address::ClipParameter { clip: c, instrument, .. }
                | Address::ClipOutputEffect { clip: c, instrument, .. }
                if c == clip && instrument == &part.name)
    };
    let incoming = |mix: &OutputMix| {
        matches!(&mix.routes, AuthoredRoutes::Explicit(routes) if routes.iter().any(|send|
            matches!(&send.destination, RouteDestination::Sidechain {
                owner: SidechainOwner::Clip { clip: c, instrument, .. }, ..
            } if c == clip && instrument == &part.name)))
    };
    if project
        .controls
        .links
        .iter()
        .flat_map(|link| &link.targets)
        .any(|t| control(&t.target))
        || project.buses.iter().any(|bus| incoming(&bus.mix))
        || project.definitions().any(|c| match &c.content {
            ClipContent::Automation(lane) => control(&lane.target),
            ClipContent::Sample(sample) => incoming(&sample.mix),
            ClipContent::Instrument(score) => {
                score
                    .instruments
                    .iter()
                    .filter_map(|i| i.main_mix.as_ref())
                    .any(incoming)
                    || score.outputs.iter().any(|o| incoming(&o.mix))
            }
        })
    {
        return Err(bound());
    }
    Ok(())
}

fn stage(project: Project, source: &str, request: Request) -> Result<Candidate, Issue> {
    let target = clip_scoped::target;
    let clip = project
        .definitions()
        .find(|c| c.id == request.clip_id)
        .ok_or_else(target)?;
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
    let new = project
        .presets
        .iter()
        .find(|p| p.id == request.preset_id)
        .ok_or_else(target)?;
    if old.id == new.id {
        return Err(target());
    }
    // The project alone cannot prove auxiliary port compatibility across
    // two device instances. Never silently remap a port to the main output.
    if !compatible(&old.source, &new.source)
        || score
            .outputs
            .iter()
            .any(|o| o.instrument == part.id && !o.selector.is_main_port())
        || old
            .effects
            .iter()
            .chain(&new.effects)
            .any(|group| !group.selector.is_main_port())
    {
        return Err(incompatible());
    }
    check_bindings(&project, &clip.name, part, &new.name)?;
    let name = new.name.clone();
    let candidate = clip_scoped::stage(
        project,
        source,
        request.placement_id,
        request.scope,
        |project, selected, ids| {
            if ids.original != request.clip_id {
                return Err(target());
            }
            // Isolation assigns new IDs and retains declaration order.
            body(project, selected)?
                .instruments
                .get_mut(index)
                .ok_or_else(target)?
                .preset = name;
            Ok(())
        },
    )?
    .ok_or_else(target)?;
    if let Some(gap) = &candidate.document.playback_gap {
        return Err(Issue::refusal("clip.playback", gap.message.clone()));
    }
    Ok(candidate)
}

pub(super) async fn apply(state: &AppState, request: Request) -> Result<ProjectSnapshot, Issue> {
    let base = request.base;
    let (project, source) = {
        let inner = state.lock_inner();
        base.check(&inner)?;
        let doc = inner.authored.as_ref().ok_or_else(clip_scoped::target)?;
        (doc.project.clone(), inner.dsl_source.clone())
    };
    let next = run_blocking(move || Ok(stage(project, &source, request)))
        .await
        .map_err(|message| Issue::refusal("clip.publication", message))??;
    base.publish(
        &mut state.lock_inner(),
        Some(next),
        "Change instrument preset",
    )
}
