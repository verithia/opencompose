//! Wire request shared by desktop placement commands and agent tools.
#[cfg(test)]
use crate::state::clip_document::{Candidate, ClipSession, placement::PlacementEdit};
use crate::{
    state::{
        AppStateInner,
        clip_document::{EditSource, Issue, placement::PlacementOperation},
    },
    tool_registry::arguments::{ProjectRevision, typed_arguments},
};
use oc_dsl::{
    authored::{
        self,
        ops::{Boundary, Edit, Scope},
    },
    position::{PositionContext, parse_position},
};

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Move,
    MakeUnique,
    Mute,
    Unmute,
    Trim,
    Split,
    Duplicate,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Edge {
    Start,
    End,
}

fn action_schema(generator: &mut schemars::r#gen::SchemaGenerator) -> schemars::schema::Schema {
    <Action as schemars::JsonSchema>::json_schema(generator)
}

fn edge_schema(generator: &mut schemars::r#gen::SchemaGenerator) -> schemars::schema::Schema {
    <Edge as schemars::JsonSchema>::json_schema(generator)
}

typed_arguments! {
    pub struct ClipOperation => ClipOperation {
        #[schemars(schema_with = "action_schema")]
        pub action: Action,
        /// Current placement ID from project_get.
        pub placement_id: u64,
        /// Destination track ID for move.
        pub track_id: Option<u64>,
        /// Project position for move, such as 3:1.
        pub start: Option<String>,
        /// Placement boundary for trim.
        #[serde(default)]
        #[schemars(schema_with = "edge_schema")]
        pub edge: Option<Edge>,
        /// Project position of the trimmed boundary, such as 3:1.
        pub position: Option<String>,
        /// New clip name for make_unique, or optional right-hand name for split.
        pub name: Option<String>,
        /// Optional quarter-note offset for duplicate (defaults to placement length).
        pub delta_quarters: Option<f64>,
        /// Current content_epoch from project_get. Required after an edit inside a transaction.
        pub expected_content_epoch: Option<u64>,
        pub expected_revision: ProjectRevision,
    }
}

impl ClipOperation {
    pub(crate) fn capture(
        &self,
        inner: &AppStateInner,
    ) -> Result<(authored::Project, EditSource), Issue> {
        let project = &inner
            .authored
            .as_ref()
            .ok_or_else(|| Issue::refusal("clip.workspace", "Open a clip project first."))?
            .project;
        self.check(
            inner.revision,
            inner.content_epoch,
            inner.clip_batch_edited(),
        )?;
        Ok((project.clone(), EditSource::capture(inner)))
    }

    pub(crate) fn check(
        &self,
        revision: u64,
        content_epoch: u64,
        provisional_edit: bool,
    ) -> Result<(), Issue> {
        if self.expected_revision.0 != revision
            || self
                .expected_content_epoch
                .is_some_and(|epoch| epoch != content_epoch)
            || (self.expected_content_epoch.is_none() && provisional_edit)
        {
            return Err(Issue::refusal(
                "clip.stale",
                "Refresh project_get and pass the current expected_content_epoch.",
            ));
        }
        Ok(())
    }

    pub(crate) fn placement_operation(
        &self,
        project: &authored::Project,
    ) -> Result<PlacementOperation, Issue> {
        let at = |text| {
            parse_position(text, PositionContext::Project, Some(&project.properties()))
                .map_err(|error| Issue::refusal("clip.position", error.to_string()))
        };
        let id = authored::PlacementId(self.placement_id);
        let edit = match (
            &self.action,
            self.track_id,
            &self.start,
            &self.name,
            &self.edge,
            &self.position,
        ) {
            (Action::Move, Some(track), Some(start), None, None, None) => Edit::Move {
                id,
                to: authored::TrackId(track),
                start: at(start)?,
                scope: Scope::Single,
            },
            (Action::Trim, None, None, None, Some(edge), Some(position)) => {
                let position = at(position)?;
                Edit::TrimBoundary {
                    id,
                    boundary: match edge {
                        Edge::Start => Boundary::Start(position),
                        Edge::End => Boundary::End(position),
                    },
                }
            }
            (Action::Mute | Action::Unmute, None, None, None, None, None) => {
                return Ok(PlacementOperation::Mute {
                    id,
                    muted: matches!(self.action, Action::Mute),
                });
            }
            (Action::MakeUnique, None, None, Some(name), None, None) => Edit::MakeClipUnique {
                id,
                name: name.clone(),
            },
            (Action::Split, None, None, name, None, Some(position)) => Edit::Split {
                id,
                at: at(position)?,
                right_name: name.clone(),
            },
            (Action::Duplicate, None, None, None, None, None) => {
                let delta_q = match self.delta_quarters {
                    Some(q) if q.is_finite() && q > 0.0 => q,
                    Some(_) => {
                        return Err(Issue::refusal(
                            "clip.position",
                            "delta_quarters must be a positive finite number.",
                        ));
                    }
                    None => {
                        let placement = project
                            .tracks
                            .iter()
                            .flat_map(|row| &row.placements)
                            .find(|entry| entry.id == id)
                            .ok_or_else(|| {
                                Issue::refusal("clip.target", "The placement no longer exists.")
                            })?;
                        let props = project.properties();
                        let clock = oc_dsl::timing::ProjectClock::new(&props)
                            .map_err(|e| Issue::refusal("clip.position", e))?;
                        let start = clock
                            .quarter_notes_at(&placement.pass.start)
                            .map_err(|e| Issue::refusal("clip.position", e))?;
                        let end = clock
                            .quarter_notes_at(&placement.pass.end)
                            .map_err(|e| Issue::refusal("clip.position", e))?;
                        (end - start).max(0.25)
                    }
                };
                let ticks = (delta_q * 480.0).round() as i128;
                let delta = oc_dsl::units::Rational::new(ticks.max(1), 480)
                    .map_err(|e| Issue::refusal("clip.position", e.to_string()))?;
                Edit::Duplicate {
                    id,
                    delta,
                    scope: Scope::Single,
                }
            }
            _ => {
                return Err(Issue::refusal(
                    "clip.arguments",
                    "Supply track_id and start for move, edge and position for trim, position for split, name for make_unique, or optional delta_quarters for duplicate. Mute and unmute take no other action fields.",
                ));
            }
        };
        Ok(PlacementOperation::Gesture(edit))
    }

    #[cfg(test)]
    pub(crate) fn stage(
        &self,
        project: authored::Project,
        source: &str,
    ) -> Result<Candidate, Issue> {
        self.stage_in_session(project, None, source)
            .map(PlacementEdit::into_candidate)
    }

    #[cfg(test)]
    pub(crate) fn stage_in_session(
        &self,
        project: authored::Project,
        session: Option<&ClipSession>,
        source: &str,
    ) -> Result<PlacementEdit, Issue> {
        self.placement_operation(&project)?
            .stage(project, session, source)
    }
}
