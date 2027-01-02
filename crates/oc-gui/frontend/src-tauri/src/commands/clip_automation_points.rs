//! Source-preserving edits to authored automation anchors.
use super::clip_scoped::{self, Base, Ids, Scope, target};
use crate::state::{
    AppState,
    clip_document::{ClipSession, Issue},
};
use oc_dsl::{
    ast::{AutomationBezier, Curve},
    authored::{
        AutomationClip, AutomationPoint, Bezier, ClipContent, ClipDefinition, ClipId,
        PlacedContent, Placement, PlacementId, PointId, Project, Value,
    },
    position::{Position, PositionContext, parse_position},
};
use serde::{Deserialize, Serialize};

mod transform;

pub(crate) use transform::{PointReadback, PointTransform, PointTransformStats, adjacent_points};
pub(super) use transform::{PreparedPointTransform, prepare_point_transform};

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

const MAX_REPLACE_POINTS: usize = 512;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReplacePoint {
    position: String,
    value: Value,
    shape: Option<Shape>,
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
    Replace {
        points: Vec<ReplacePoint>,
    },
}

#[derive(Debug, Default, Clone, PartialEq, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Shape {
    /// Shape of the outgoing segment: linear, stairs, half_sine, smooth or exponential.
    #[schemars(with = "Option<String>")]
    #[serde(skip_serializing_if = "Option::is_none")]
    curve: Option<Curve>,
    /// Signed curvature for an exponential curve.
    #[serde(skip_serializing_if = "Option::is_none")]
    curvature: Option<f64>,
    /// Smooth curve blend from 0 to 1.
    #[serde(skip_serializing_if = "Option::is_none")]
    tension: Option<f64>,
    /// Unit cubic control coordinates [x1, y1, x2, y2] in 0..=1.
    #[schemars(with = "Option<[f64; 4]>")]
    #[serde(skip_serializing_if = "Option::is_none")]
    bezier: Option<Bezier>,
}

impl Shape {
    fn from_point(point: &AutomationPoint) -> Self {
        Self {
            curve: point.curve,
            curvature: point.curvature,
            tension: point.tension,
            bezier: point.bezier,
        }
    }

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
        if let Some(curvature) = self.curvature
            && (self.curve != Some(Curve::Exponential)
                || !oc_device_schema::automation_curves::valid_curvature(curvature))
        {
            return Err(invalid(
                "Curvature requires an exponential curve and a supported finite value.",
            ));
        }
        if let Some(tension) = self.tension
            && (self.curve != Some(Curve::Smooth) || !(0.0..=1.0).contains(&tension))
        {
            return Err(invalid(
                "Tension requires a smooth curve and a value in 0..=1.",
            ));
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

fn insertion_index(
    project: &Project,
    lane: &AutomationClip,
    placement: Option<&Placement>,
    position: &Position,
) -> Result<usize, Issue> {
    match placement {
        Some(placement) => lane.insertion_index(project, placement, position),
        None => lane.source_insertion_index(project, position),
    }
    .map_err(|e| Issue::refusal("clip.position", e.to_string()))
}

fn insert_point(
    lane: &mut AutomationClip,
    at: usize,
    ids: &mut Ids,
    position: Position,
    value: Value,
    shape: Option<Shape>,
) -> Result<(), Issue> {
    pin_successor(lane, at)?;
    let mut point = AutomationPoint {
        id: PointId(ids.next()?),
        position: Some(position),
        value,
        curve: None,
        curvature: None,
        tension: None,
        bezier: None,
    };
    shape.unwrap_or_default().apply(&mut point);
    lane.points.insert(at, point);
    Ok(())
}

fn delete_point(lane: &mut AutomationClip, at: usize) -> Result<(), Issue> {
    if at >= lane.points.len() {
        return Err(target());
    }
    pin_successor(lane, at + 1)?;
    lane.points.remove(at);
    Ok(())
}

#[derive(Debug, Default)]
struct PointUpdate {
    position: Option<Position>,
    value: Option<Value>,
    shape: Option<Shape>,
}

impl PointUpdate {
    fn apply(self, lane: &mut AutomationClip, at: usize) -> Result<(), Issue> {
        if let Some(position) = self.position
            && lane.points.get(at).ok_or_else(target)?.position.as_ref() != Some(&position)
        {
            pin_successor(lane, at + 1)?;
            lane.points[at].position = Some(position);
        }
        let point = lane.points.get_mut(at).ok_or_else(target)?;
        if let Some(value) = self.value {
            point.value = value;
        }
        if let Some(shape) = self.shape {
            shape.apply(point);
        }
        Ok(())
    }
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
        let mut replacement = None;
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
                    insertion_index(project, lane, Some(placement), &position)?
                } else {
                    insertion_index(project, lane, None, &position)?
                };
                inserted = Some(position);
                at
            }
            Change::Replace { points } => {
                if points.is_empty() || points.len() > MAX_REPLACE_POINTS {
                    return Err(Issue::refusal(
                        "clip.limit",
                        format!(
                            "Automation shape replacement requires between 1 and {MAX_REPLACE_POINTS} anchors."
                        ),
                    ));
                }
                let mut parsed = Vec::with_capacity(points.len());
                for point in points {
                    let pos = position(&point.position)?;
                    if let Some(shape) = &point.shape {
                        shape.validate()?;
                    }
                    parsed.push((pos, point.value.clone(), point.shape.clone()));
                }
                replacement = Some(parsed);
                0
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
                insert_point(lane, at, ids, inserted.ok_or_else(target)?, value, shape)?;
            }
            Change::Update {
                position: text,
                value,
                shape,
                ..
            } => {
                PointUpdate {
                    position: text.as_deref().map(position).transpose()?,
                    value,
                    shape,
                }
                .apply(lane, at)?;
            }
            Change::Delete { .. } => delete_point(lane, at)?,
            Change::Replace { .. } => {
                let specs = replacement.ok_or_else(target)?;
                let mut built = Vec::with_capacity(specs.len());
                for (pos, value, shape) in specs {
                    let mut point = AutomationPoint {
                        id: PointId(ids.next()?),
                        position: Some(pos),
                        value,
                        curve: None,
                        curvature: None,
                        tension: None,
                        bezier: None,
                    };
                    shape.unwrap_or_default().apply(&mut point);
                    built.push(point);
                }
                lane.points = built;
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
        Change::Replace { .. } => "Apply automation shape",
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
