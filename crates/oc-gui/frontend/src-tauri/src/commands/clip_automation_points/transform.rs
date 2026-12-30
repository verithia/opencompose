//! Prepare explicit insertions and identity-bound edits of automation keys.

use super::*;
use oc_dsl::{authored::parse_automation_value, source_map::SourceLimits, units::Rational};
use schemars::JsonSchema;
use serde::{Deserializer, Serialize, de};
use std::collections::{BTreeMap, HashMap};

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum PointTransform {
    SetValue {
        /// Identity of an existing point in the checked selection.
        #[schemars(with = "u64")]
        point_id: PointId,
        /// One authored value literal in the target's units, such as 0.35, -6dB, or 1.25s.
        #[serde(deserialize_with = "parse_value")]
        #[schemars(with = "String")]
        value: Value,
    },
    Move {
        /// Identity of an existing point in the checked selection.
        #[schemars(with = "u64")]
        point_id: PointId,
        /// New clip-local position without @. Keep the point between its neighbors.
        #[serde(deserialize_with = "parse_point_position")]
        #[schemars(with = "String")]
        position: Position,
    },
    SetCurve {
        /// Identity of an existing point in the checked selection.
        #[schemars(with = "u64")]
        point_id: PointId,
        /// Replace the outgoing curve shape. An empty object clears point overrides.
        shape: Shape,
    },
    Insert {
        /// Explicit clip-local position without the @ prefix, such as 2q, 3/8q, or 500ms.
        #[serde(deserialize_with = "parse_point_position")]
        #[schemars(with = "String")]
        position: Position,
        /// One authored value literal in the target's units, such as 0.35, -6dB, or 1.25s.
        #[serde(deserialize_with = "parse_value")]
        #[schemars(with = "String")]
        value: Value,
    },
    Delete {
        /// Identity of an existing point in the checked selection.
        #[schemars(with = "u64")]
        point_id: PointId,
    },
}

impl PointTransform {
    fn point_id(&self) -> Option<PointId> {
        match self {
            Self::SetValue { point_id, .. }
            | Self::Move { point_id, .. }
            | Self::SetCurve { point_id, .. }
            | Self::Delete { point_id } => Some(*point_id),
            Self::Insert { .. } => None,
        }
    }
}

fn parse_value<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Value, D::Error> {
    let literal = String::deserialize(deserializer)?;
    parse_automation_value(&literal).map_err(de::Error::custom)
}

fn parse_point_position<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Position, D::Error> {
    let literal = String::deserialize(deserializer)?;
    position(&literal).map_err(|error| de::Error::custom(error.message))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub(crate) struct PointTransformStats {
    pub changed_points: usize,
    pub inserted_points: usize,
    pub deleted_points: usize,
}

#[derive(Debug)]
pub(in crate::commands) struct PreparedPointTransform {
    original: ClipId,
    updates: Vec<(usize, Option<PointUpdate>)>,
    insertions: Vec<(Position, Value)>,
}

pub(in crate::commands) fn prepare_point_transform(
    definition: &ClipDefinition,
    matched: &[usize],
    operations: &[PointTransform],
) -> Result<PreparedPointTransform, Issue> {
    let lane = automation(&definition.content)?;
    if matched.len().saturating_add(operations.len()) > SourceLimits::default().max_index_entries {
        return Err(Issue::refusal(
            "clip.limit",
            "Too many automation point changes.",
        ));
    }
    let mut by_id: HashMap<_, _> = operations
        .iter()
        .filter_map(PointTransform::point_id)
        .map(|id| (id, None))
        .collect();
    if !by_id.is_empty() {
        for &slot in matched {
            let point = lane.points.get(slot).ok_or_else(target)?;
            if let Some(index) = by_id.get_mut(&point.id) {
                *index = Some(slot);
            }
        }
    }
    let mut updates: BTreeMap<usize, Option<PointUpdate>> = BTreeMap::new();
    let mut insertions = Vec::new();
    for operation in operations {
        if let PointTransform::Insert { position, value } = operation {
            insertions.push((position.clone(), value.clone()));
            continue;
        }
        let slot = operation
            .point_id()
            .and_then(|id| by_id[&id])
            .ok_or_else(target)?;
        let entry = updates
            .entry(slot)
            .or_insert_with(|| Some(PointUpdate::default()));
        let update = entry.as_mut().ok_or_else(|| {
            Issue::refusal(
                "clip.target",
                "The automation point was already deleted by an earlier change.",
            )
        })?;
        match operation {
            PointTransform::SetValue { value, .. } => update.value = Some(value.clone()),
            PointTransform::Move { position, .. } => update.position = Some(position.clone()),
            PointTransform::SetCurve { shape, .. } => {
                shape.validate()?;
                update.shape = Some(shape.clone());
            }
            PointTransform::Delete { .. } => *entry = None,
            PointTransform::Insert { .. } => unreachable!("insertions have no existing ID"),
        }
    }

    // Each insertion or deletion can traverse the lane or shift its tail.
    // Bound that work independently of the number of matched existing points.
    let structural = insertions.len() + updates.values().filter(|value| value.is_none()).count();
    if structural.saturating_mul(lane.points.len().saturating_add(insertions.len()))
        > SourceLimits::default().max_index_entries
    {
        return Err(Issue::refusal(
            "clip.limit",
            "Too many automation point changes for this lane.",
        ));
    }

    Ok(PreparedPointTransform {
        original: definition.id,
        updates: updates
            .into_iter()
            .filter_map(|(slot, change)| {
                let Some(mut update) = change else {
                    return Some((slot, None));
                };
                let p = &lane.points[slot];
                update.position = update
                    .position
                    .filter(|position| p.position.as_ref() != Some(position));
                update.value = update.value.filter(|value| p.value != *value);
                update.shape = update.shape.filter(|shape| Shape::from_point(p) != *shape);
                (update.position.is_some() || update.value.is_some() || update.shape.is_some())
                    .then_some((slot, Some(update)))
            })
            .collect(),
        insertions,
    })
}

impl PreparedPointTransform {
    pub(in crate::commands) fn stats(&self) -> PointTransformStats {
        PointTransformStats {
            changed_points: self.updates.len() + self.insertions.len(),
            inserted_points: self.insertions.len(),
            deleted_points: self
                .updates
                .iter()
                .filter(|(_, value)| value.is_none())
                .count(),
        }
    }

    pub(in crate::commands) fn apply(
        self,
        project: &mut Project,
        selected: ClipId,
        ids: &mut Ids,
        origin: Rational,
        mut readback: Option<&mut PointReadback>,
    ) -> Result<(), Issue> {
        if ids.original != self.original {
            return Err(target());
        }
        if self.updates.is_empty() && self.insertions.is_empty() {
            return Ok(());
        }
        let clock = if self.insertions.is_empty() {
            None
        } else {
            Some(project.prepared_clock().ok_or_else(target)?)
        };
        let mut tracked = Vec::new();
        if let Some(receipt) = readback.as_deref_mut() {
            let original = automation(&ids.original_definition(project)?.content)?;
            for (slot, update) in &self.updates {
                let Some(update) = update else { continue };
                if update.position.is_some() || update.shape.is_some() {
                    if tracked.len() == MAX_POINT_NEIGHBORHOODS {
                        receipt.neighborhoods_truncated = true;
                        break;
                    }
                    tracked.push((*slot, neighbors(original, *slot)));
                }
            }
        }
        let ClipContent::Automation(lane) =
            &mut ids.selected_definition_mut(project, selected)?.content
        else {
            return Err(target());
        };
        // Existing point selections are frozen. Working backwards preserves the
        // remaining ordinals when a matched point is deleted.
        for (slot, update) in self.updates.into_iter().rev() {
            match update {
                Some(update) => update.apply(lane, slot)?,
                None => {
                    delete_point(lane, slot)?;
                    for (current, _) in &mut tracked {
                        if slot < *current {
                            *current -= 1;
                        }
                    }
                }
            }
        }
        if let Some(clock) = clock {
            for (position, value) in self.insertions {
                let lane = automation(&ids.selected_definition(project)?.content)?;
                let at = lane
                    .insertion_index_in_pass(&clock, origin, &position)
                    .map_err(|e| Issue::refusal("clip.position", e.to_string()))?;
                let ClipContent::Automation(lane) =
                    &mut ids.selected_definition_mut(project, selected)?.content
                else {
                    return Err(target());
                };
                insert_point(lane, at, ids, position, value, None)?;
                for (current, _) in &mut tracked {
                    if at <= *current {
                        *current += 1;
                    }
                }
            }
        }
        if let Some(readback) = readback.filter(|_| !tracked.is_empty()) {
            let lane = automation(&ids.selected_definition(project)?.content)?;
            for (slot, before) in tracked {
                readback.neighborhoods.push(PointNeighborhood {
                    before,
                    after: neighbors(lane, slot),
                });
            }
        }
        Ok(())
    }
}

const MAX_POINT_NEIGHBORHOODS: usize = 8;

#[derive(Default, serde::Serialize)]
pub(crate) struct PointReadback {
    #[serde(rename = "point_neighborhoods", skip_serializing_if = "Vec::is_empty")]
    pub neighborhoods: Vec<PointNeighborhood>,
    #[serde(
        rename = "point_neighborhoods_truncated",
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub neighborhoods_truncated: bool,
}

#[derive(serde::Serialize)]
pub(crate) struct PointNeighborhood {
    before: Neighbors,
    after: Neighbors,
}

#[derive(serde::Serialize)]
struct Neighbors {
    point: Option<PointAnchor>,
    #[serde(flatten)]
    adjacent: PointNeighbors,
}

#[derive(serde::Serialize)]
pub(crate) struct PointNeighbors {
    previous: Option<PointAnchor>,
    next: Option<PointAnchor>,
}

#[derive(serde::Serialize)]
struct PointAnchor {
    point_id: PointId,
    position: Option<String>,
    shape: Shape,
}

fn point_anchor(lane: &AutomationClip, slot: usize) -> Option<PointAnchor> {
    lane.points.get(slot).map(|p| PointAnchor {
        point_id: p.id,
        position: p.position.as_ref().map(Position::canonical_clip_text),
        shape: Shape::from_point(p),
    })
}

pub(crate) fn adjacent_points(lane: &AutomationClip, slot: usize) -> PointNeighbors {
    PointNeighbors {
        previous: slot
            .checked_sub(1)
            .and_then(|slot| point_anchor(lane, slot)),
        next: point_anchor(lane, slot + 1),
    }
}

fn neighbors(lane: &AutomationClip, slot: usize) -> Neighbors {
    Neighbors {
        point: point_anchor(lane, slot),
        adjacent: adjacent_points(lane, slot),
    }
}
