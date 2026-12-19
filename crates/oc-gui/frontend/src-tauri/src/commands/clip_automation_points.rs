//! Source-preserving edits to authored automation anchors.
use super::clip_scoped::{self, Base, Ids, Scope, target};
use crate::state::{
    AppState,
    clip_document::{ClipSession, Issue},
};
use oc_dsl::{
    ast::{AutomationBezier, Curve},
    authored::{
        AutomationClip, AutomationPoint, Bezier, ClipContent, ClipId, PlacedContent, PlacementId,
        PointId, Project, Value,
    },
    position::{Position, PositionContext, parse_position},
};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AutomationPointsRequest {
    base: Base,
    placement_id: Option<PlacementId>,
    timing_placement_id: Option<PlacementId>,
    clip_id: ClipId,
    scope: Scope,
    change: Change,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Change {
    Insert {
        position: String,
        value: Value,
        shape: Option<Shape>,
    },
    Update {
        point_id: PointId,
        position: Option<String>,
        value: Option<Value>,
        shape: Option<Shape>,
    },
    Delete {
        point_id: PointId,
    },
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Shape {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    curve: Option<Curve>,
    curvature: Option<f64>,
    tension: Option<f64>,
    bezier: Option<Bezier>,
}

impl Shape {
    fn validate(&self) -> Result<(), Issue> {
        let invalid = |message| Issue::refusal("clip.curve", message);
        if matches!(self.curve, Some(Curve::Bezier(_))) {
            return Err(invalid("Put Bézier handles in the bezier field."));
        }
        if let Some(Bezier(handles)) = self.bezier {
            if self.curve.is_some() || self.tension.is_some() || self.curvature.is_some() {
                return Err(invalid(
                    "Bézier handles cannot be combined with another curve shape.",
                ));
            }
            AutomationBezier::try_from(handles).map_err(invalid)?;
        }
        Ok(())
    }

    fn apply(self, anchor: &mut AutomationPoint) {
        anchor.curve = self.curve;
        anchor.curvature = self.curvature;
        anchor.tension = self.tension;
        anchor.bezier = self.bezier;
    }
}

fn automation(content: &ClipContent) -> Result<&AutomationClip, Issue> {
    match content {
        ClipContent::Automation(lane) => Ok(lane),
        _ => Err(target()),
    }
}

fn position(text: &str) -> Result<Position, Issue> {
    parse_position(text, PositionContext::Clip, None)
        .map_err(|e| Issue::refusal("clip.position", e.to_string()))
}

/// The successor's old implicit position would change when this anchor moves
/// or disappears. Keep the following anchors at their original times.
fn pin_successor(lane: &mut AutomationClip, index: usize) -> Result<(), Issue> {
    if lane.points.get(index).is_some_and(|p| p.position.is_none()) {
        let at = lane.musical_anchor(index).ok_or_else(|| {
            Issue::refusal(
                "clip.cursor",
                "Give the following automation anchor an explicit position in the clip source first.",
            )
        })?;
        lane.points[index].position = Some(Position::from_quarters(at));
    }
    Ok(())
}

impl AutomationPointsRequest {
    fn apply(
        self,
        project: &mut Project,
        clip: ClipId,
        ids: &mut Ids,
        session: Option<&ClipSession>,
    ) -> Result<(), Issue> {
        if self.timing_placement_id.is_some()
            && (self.placement_id.is_some() || !matches!(&self.change, Change::Insert { .. }))
        {
            return Err(target());
        }
        let original = ids.original_definition(project)?;
        let lane = automation(&original.content)?;
        // An occurrence copy gets fresh IDs. Look up the original ID and edit
        // the corresponding anchor without depending on parser line numbers.
        let existing = |id| {
            lane.points
                .iter()
                .position(|p| p.id == id)
                .ok_or_else(target)
        };
        let mut inserted = None;
        let at = match &self.change {
            Change::Update { point_id, .. } | Change::Delete { point_id } => existing(*point_id)?,
            Change::Insert { position: text, .. } => {
                let position = position(text)?;
                let at = if let Some(id) = self.placement_id.or(self.timing_placement_id) {
                    let (row, slot) =
                        ClipSession::placement_slot(session, project, id).ok_or_else(target)?;
                    let placement = &project.tracks[row].placements[slot];
                    // A reference clock cannot redirect a definition edit or borrow
                    // timing from a placement of another clip.
                    if self.timing_placement_id.is_some()
                        && !matches!(&placement.content, PlacedContent::Shared(clip) if clip.id == Some(ids.original))
                    {
                        return Err(target());
                    }
                    lane.insertion_index(project, placement, &position)
                } else {
                    lane.source_insertion_index(project, &position)
                }
                .map_err(|e| Issue::refusal("clip.position", e.to_string()))?;
                inserted = Some(position);
                at
            }
        };
        if let Change::Insert {
            shape: Some(shape), ..
        }
        | Change::Update {
            shape: Some(shape), ..
        } = &self.change
        {
            shape.validate()?;
        }
        let ClipContent::Automation(lane) =
            &mut ids.selected_definition_mut(project, clip)?.content
        else {
            return Err(target());
        };
        match self.change {
            Change::Insert { value, shape, .. } => {
                pin_successor(lane, at)?;
                let mut point = AutomationPoint {
                    id: PointId(ids.next()?),
                    position: inserted,
                    value,
                    curve: None,
                    curvature: None,
                    tension: None,
                    bezier: None,
                };
                shape.unwrap_or_default().apply(&mut point);
                lane.points.insert(at, point);
            }
            Change::Update {
                position: text,
                value,
                shape,
                ..
            } => {
                if let Some(text) = text {
                    let position = position(&text)?;
                    if lane.points[at].position.as_ref() != Some(&position) {
                        pin_successor(lane, at + 1)?;
                        lane.points[at].position = Some(position);
                    }
                }
                let point = &mut lane.points[at];
                if let Some(value) = value {
                    point.value = value;
                }
                if let Some(shape) = shape {
                    shape.apply(point);
                }
            }
            Change::Delete { .. } => {
                pin_successor(lane, at + 1)?;
                lane.points.remove(at);
            }
        }
        Ok(())
    }
}

#[tauri::command]
pub(crate) async fn clip_automation_points(
    request: AutomationPointsRequest,
    state: tauri::State<'_, AppState>,
) -> Result<super::clip_reply::EditReply, Issue> {
    apply(&state, request).await
}

async fn apply(
    state: &AppState,
    request: AutomationPointsRequest,
) -> Result<super::clip_reply::EditReply, Issue> {
    let label = match &request.change {
        Change::Insert { .. } => "Insert automation anchor",
        Change::Update { .. } => "Edit automation anchor",
        Change::Delete { .. } => "Delete automation anchor",
    };
    let selection =
        clip_scoped::Target::request(request.placement_id, Some(request.clip_id), request.scope)?;
    clip_scoped::edit_staged(
        state,
        request.base,
        label,
        move |project, session, source, _| {
            clip_scoped::stage(project, session, source, selection, |project, id, ids| {
                request.apply(project, id, ids, session)
            })
        },
        |_| Ok(()),
    )
    .await
}

#[cfg(test)]
mod tests;
