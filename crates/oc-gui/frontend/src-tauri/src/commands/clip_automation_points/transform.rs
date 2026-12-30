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
    Insert {
        /// Explicit clip-local position without the @ prefix, such as 2q, 3/8q, or 500ms.
        #[serde(deserialize_with = "parse_insert_position")]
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

fn parse_value<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Value, D::Error> {
    let literal = String::deserialize(deserializer)?;
    parse_automation_value(&literal).map_err(de::Error::custom)
}

fn parse_insert_position<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Position, D::Error> {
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
    updates: Vec<(usize, Option<Value>)>,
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
    let mut by_id = HashMap::with_capacity(matched.len());
    for &slot in matched {
        by_id.insert(lane.points.get(slot).ok_or_else(target)?.id, slot);
    }
    let mut updates: BTreeMap<usize, Option<&Value>> = BTreeMap::new();
    let mut insertions = Vec::new();
    for operation in operations {
        let (point_id, value) = match operation {
            PointTransform::SetValue { point_id, value } => (point_id, Some(value)),
            PointTransform::Delete { point_id } => (point_id, None),
            PointTransform::Insert { position, value } => {
                insertions.push((position.clone(), value.clone()));
                continue;
            }
        };
        let slot = *by_id.get(point_id).ok_or_else(target)?;
        if matches!(updates.insert(slot, value), Some(None)) {
            return Err(Issue::refusal(
                "clip.target",
                "The automation point was already deleted by an earlier change.",
            ));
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
            .filter(|(slot, value)| value.is_none_or(|value| lane.points[*slot].value != *value))
            .map(|(slot, value)| (slot, value.cloned()))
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
        let ClipContent::Automation(lane) =
            &mut ids.selected_definition_mut(project, selected)?.content
        else {
            return Err(target());
        };
        // Existing point selections are frozen. Working backwards preserves the
        // remaining ordinals when a matched point is deleted.
        for (slot, value) in self.updates.into_iter().rev() {
            if let Some(value) = value {
                PointUpdate {
                    value: Some(value),
                    ..PointUpdate::default()
                }
                .apply(lane, slot)?;
            } else {
                delete_point(lane, slot)?;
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
            }
        }
        Ok(())
    }
}
