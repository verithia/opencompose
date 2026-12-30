//! Select stage observations on an already lowered full graph.

use super::SignalTap;
use crate::{
    render_clock::{RenderStage, RenderStageOwner, RenderStagePoint, RenderTap},
    state::clip_document::{
        ClipDocument,
        selector::{ResolvedRoot, Selector},
    },
};
use oc_dsl::authored::lowering::contributions::{CaptureStage, ExportScore, TapPoint};
use oc_engine::render_cache::StageTap;

pub(in crate::commands::render) struct SelectedStage {
    pub graph: StageTap,
    pub provenance: RenderStage,
}

pub(super) fn resolve(
    document: &ClipDocument,
    export: &ExportScore,
    address: &str,
) -> Result<SignalTap, String> {
    let (selector, tap) = Selector::parse_signal(address).map_err(|issue| issue.message)?;
    let tap = tap.filter(|_| selector.is_complete_stage()).ok_or(
        "Choose a bus or a placement/output with tap(source), tap(fx1), or tap(post_fx). Set the time range for the full capture.",
    )?;
    let resolved = selector.resolve(document).map_err(|issue| issue.message)?;
    let (owner, kind, stage, muted) = match resolved.root {
        ResolvedRoot::Bus(index) => {
            let bus = &document.project.buses[index];
            (
                bus.id.0,
                RenderStageOwner::Bus,
                export
                    .bus_capture_stage(bus.id, tap.point)
                    .map_err(|error| error.to_string())?,
                bus.muted,
            )
        }
        ResolvedRoot::Placement { id, .. } => {
            let performance = export
                .placement_capture_stage(id, resolved.instrument_id(), &tap)
                .map_err(|error| {
                    format!("The placement does not identify one active graph stage. {error}")
                })?;
            (
                id.0,
                RenderStageOwner::Performance {
                    clip_id: performance.clip.0,
                    instrument_id: performance.instrument.map(|id| id.0),
                    output_id: performance.output.map(|id| id.0),
                    port: performance.port,
                },
                performance.stage,
                false,
            )
        }
        _ => return Err("A synchronized stage requires a bus or a placement.".into()),
    };
    let (graph, node, effect_id) = match stage {
        CaptureStage::Physical(index) => (
            StageTap::TrackPreFader(index),
            export
                .score
                .tracks
                .get(index)
                .ok_or("Missing lowered stage source")?
                .name
                .clone(),
            None,
        ),
        CaptureStage::Bus {
            slot,
            effects,
            effect_id,
        } => {
            let name = export
                .score
                .buses
                .get(slot)
                .ok_or("Missing lowered insert stage")?
                .name
                .clone();
            (
                StageTap::Bus {
                    name: name.clone(),
                    effects,
                },
                name,
                effect_id,
            )
        }
    };
    let position = match tap.point {
        TapPoint::Source => RenderStagePoint::Source,
        TapPoint::AfterInsert(slot) => RenderStagePoint::AfterInsert {
            slot: u32::try_from(slot.get()).map_err(|_| "Insert slot is out of range")?,
            effect_id: effect_id.ok_or("Missing authored insert identity")?.0,
        },
        TapPoint::PostFx => RenderStagePoint::PostFx,
    };
    Ok(SignalTap {
        node,
        target: address.to_owned(),
        kind: RenderTap::InsertStage,
        owner,
        muted,
        stage: Some(SelectedStage {
            graph,
            provenance: RenderStage {
                selector: address.to_owned(),
                owner: kind,
                position,
                tap_trim_frames: None,
            },
        }),
    })
}
