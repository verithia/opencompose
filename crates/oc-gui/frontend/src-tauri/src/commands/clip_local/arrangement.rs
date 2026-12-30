//! Resolve each exact arrangement selector on the batch's checked base.
use super::{ClipDocument, DeclarationChange, Issue, ResolvedRoot, Selector};
use crate::state::clip_document::selector::ResolvedSelector;
use oc_dsl::{
    authored::ops::{ArrangementEdit, ArrangementRange, RangeTransfer, TransferKind},
    position::{Position, PositionContext},
    units::Rational,
};

fn scope() -> Issue {
    Issue::refusal(
        "clip.arrangement_scope",
        "Use project.range(a,b), project.section(name), or track(name).range(a,b). Whole-bar edits require a project selector.",
    )
}

impl DeclarationChange {
    pub(crate) fn is_arrangement(&self) -> bool {
        matches!(
            self,
            Self::MoveRange { .. }
                | Self::DuplicateRange { .. }
                | Self::InsertBars { .. }
                | Self::DeleteBars { .. }
        )
    }

    pub(crate) fn arrangement(&self, document: &ClipDocument) -> Result<ArrangementEdit, Issue> {
        let selector = match self {
            Self::MoveRange { selector, .. }
            | Self::DuplicateRange { selector, .. }
            | Self::InsertBars { selector, .. }
            | Self::DeleteBars { selector, .. } => selector,
            _ => return Err(scope()),
        };
        let source = Selector::parse(selector)?.resolve(document)?;
        let range = source
            .range
            .map(|w| ArrangementRange {
                start: w.start,
                end: w.end,
            })
            .ok_or_else(scope)?;
        match self {
            Self::MoveRange {
                at,
                to_track,
                make_unique,
                ..
            }
            | Self::DuplicateRange {
                at,
                to_track,
                make_unique,
                ..
            } => {
                let row = match source.root {
                    ResolvedRoot::Project => None,
                    ResolvedRoot::Track { row, .. } => Some(row),
                    _ => return Err(scope()),
                };
                let to_row = if let Some(selector) = to_track {
                    let target = Selector::parse(selector)?.resolve(document)?;
                    match target.root {
                        ResolvedRoot::Track {
                            row: destination, ..
                        } if target.range.is_none() && row.is_some() => Some(destination),
                        _ => {
                            return Err(Issue::refusal(
                                "clip.arrangement_destination",
                                "For to_track, supply one whole track selector and select a single source track.",
                            ));
                        }
                    }
                } else {
                    None
                };
                let kind = if matches!(self, Self::MoveRange { .. }) {
                    TransferKind::Move
                } else {
                    TransferKind::Duplicate
                };
                Ok(ArrangementEdit::Transfer(RangeTransfer {
                    kind,
                    range,
                    row,
                    to_row,
                    at: position(document, &source, at)?,
                    make_unique: *make_unique,
                }))
            }
            Self::InsertBars {
                at,
                carry_clock,
                make_unique,
                ..
            } if matches!(source.root, ResolvedRoot::Project) => Ok(ArrangementEdit::InsertBars {
                source: range,
                at: position(document, &source, at)?,
                carry_clock: *carry_clock,
                make_unique: *make_unique,
            }),
            Self::DeleteBars {
                carry_clock,
                make_unique,
                ..
            } if matches!(source.root, ResolvedRoot::Project) => Ok(ArrangementEdit::DeleteBars {
                range,
                carry_clock: *carry_clock,
                make_unique: *make_unique,
            }),
            _ => Err(scope()),
        }
    }
}

fn position(
    document: &ClipDocument,
    source: &ResolvedSelector<'_>,
    token: &str,
) -> Result<Rational, Issue> {
    let bad = |msg| Issue::refusal("clip.arrangement_position", msg);
    let properties = document.project.properties();
    let at = Position::parse(token, PositionContext::Project, Some(&properties))
        .map_err(|e| bad(e.to_string()))?;
    let q = source
        .clock()
        .project_position(&at)
        .map_err(|e| bad(e.to_string()))?;
    if q.is_negative() {
        return Err(bad("Use a nonnegative project position.".into()));
    }
    Ok(q)
}
