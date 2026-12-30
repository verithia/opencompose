//! Publish a complete arrangement through the same batch candidate and
//! optimistic publication guard as other authored edits.
use super::*;
use oc_dsl::authored::ops::EditError;

#[cfg(test)]
mod tests;

pub(super) fn stage(
    document: &ClipDocument,
    source: &str,
    changes: &[DeclarationChange],
) -> Result<Batch, Issue> {
    if changes.iter().any(|change| !change.is_arrangement()) {
        return Err(Issue::refusal(
            "clip.arrangement_batch",
            "Batch the arrangement transfers together. Use a separate edit for other declarations.",
        ));
    }
    let operations = changes
        .iter()
        .map(|change| change.arrangement(document))
        .collect::<Result<Vec<_>, _>>()?;
    let session = document.session.as_ref().ok_or_else(missing)?;
    let base = &document.project;
    let mut plan = base.plan_arrangement(&operations, session).map_err(|e| match e {
        EditError::IsolationRequired => Issue::refusal("clip.make_unique", "This edit splits an existing placement. Use make_unique: true to authorize the split."),
        EditError::Dependency(_) => Issue::refusal("clip.arrangement_dependency", e.to_string()),
        EditError::Arrangement(_) => Issue::refusal("clip.arrangement", e.to_string()),
        other => Issue::from(other),
    })?;
    if plan.placements.is_empty() && base.clock == plan.project.clock {
        return Ok(Batch {
            candidate: None,
            created: Vec::new(),
            created_total: 0,
            transform_count: 0,
            macro_results: Vec::new(),
        });
    }
    const MAX_CREATED: usize = 64;
    let mut created = Vec::new();
    let mut created_total = 0;
    for change in &plan.placements {
        let original = base.tracks[change.row].placements[change.slot].id;
        for (_, p) in change.pieces.iter().filter(|(_, p)| p.id != original) {
            created_total += 1;
            if created.len() < MAX_CREATED {
                let name = p.name.as_deref().unwrap_or_else(|| match &p.content {
                    PlacedContent::Shared(clip) => &clip.name,
                    PlacedContent::Inline(clip) => &clip.name,
                });
                // Keep receipts bounded even with unusually long authored names.
                let name = name.get(..name.floor_char_boundary(512)).unwrap_or(name);
                created.push(Hit::new("placement", p.id.0, name, 1));
            }
        }
    }
    let cuts = plan.cuts;
    let durations = std::mem::take(&mut plan.durations);
    let mut candidate = Candidate::from_arrangement(base, session, source, plan)?;
    if cuts {
        candidate.warnings.push(Issue::refusal(
            "clip.arrangement_cut",
            "Cut boundaries may retrigger held notes or change audio and automation transitions.",
        ));
    }
    for d in durations {
        candidate.warnings.push(Issue::refusal(
            "clip.arrangement_clock",
            format!("Destination clock changes the slice from {} bars ({:.6} seconds) to {} bars ({:.6} seconds).", d.source_bars, d.source_seconds, d.destination_bars, d.destination_seconds),
        ));
    }
    if created_total > created.len() {
        candidate.warnings.push(Issue::refusal(
            "clip.arrangement_receipt",
            format!(
                "Showing the first {} of {created_total} new placement IDs.",
                created.len()
            ),
        ));
    }
    Ok(Batch {
        candidate: Some(candidate),
        created,
        created_total,
        transform_count: 0,
        macro_results: Vec::new(),
    })
}
