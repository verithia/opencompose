//! Adapt one validated take plan to the same bounded source patch as other
//! local edits. Only placement headers change. Comments belong to the first cut.
use super::{BatchTransform, ClipDocument, Issue, ResolvedRoot, Selector, clip_scoped};
use crate::state::clip_document::selector::MatchMode;
use oc_dsl::authored::{ops::TakeRegion, serialize_placement};

pub(super) fn prepare(
    document: &ClipDocument,
    source: &str,
    selector: &str,
    group: &str,
    take: u32,
    trim_db: Option<f64>,
    crossfade_ms: u32,
) -> Result<BatchTransform, Issue> {
    let selected = Selector::parse(selector)?.resolve(document)?;
    let (ResolvedRoot::Track { row, .. }, Some(window)) = (
        selected.root,
        selected.range.filter(|w| w.mode == MatchMode::Overlap),
    ) else {
        return Err(Issue::refusal(
            "clip.take",
            "Use track(name).range(a,b,overlap) to include passes that start before the cut.",
        ));
    };
    let session = document.session.as_ref().ok_or_else(clip_scoped::target)?;
    let reader = session.readback(source).ok_or_else(clip_scoped::target)?;
    let project = &document.project;
    let region = TakeRegion {
        group,
        take,
        start: window.start,
        end: window.end,
        trim_db,
        crossfade_ms,
    };
    let rows = project
        .plan_take_region(
            row,
            selected
                .placements()?
                .into_iter()
                .map(|item| (item.slot, item.clip)),
            selected.clock(),
            session,
            region,
        )
        .map_err(|e| Issue::refusal("clip.take", e.to_string()))?;
    let mut patches = clip_scoped::BatchPatches::default();
    let mut remaining = oc_dsl::source_map::SourceLimits::default().max_source_bytes();
    for (slot, pieces) in rows {
        let header = reader
            .placement_header(row, slot)
            .ok_or_else(clip_scoped::target)?;
        let mut span = header.span.start()..header.span.end();
        let indent = source[..span.start].rsplit('\n').next().unwrap_or_default();
        if !indent.trim().is_empty() {
            return Err(clip_scoped::target());
        }
        let suffix = source[span.end..].split('\n').next().unwrap_or_default();
        let eol = if suffix.ends_with('\r')
            || suffix.is_empty()
                && source[..span.start]
                    .trim_end_matches([' ', '\t'])
                    .ends_with("\r\n")
        {
            "\r\n"
        } else {
            "\n"
        };
        let comment = suffix.trim_end_matches('\r');
        span.end += comment.len();
        let mut replacement = String::new();
        for (index, piece) in pieces.into_iter().enumerate() {
            let line = serialize_placement(project, &piece).map_err(Issue::from)?;
            let extra = if index == 0 {
                comment.len()
            } else {
                eol.len() + indent.len()
            };
            remaining = remaining
                .checked_sub(line.trim().len() + extra)
                .ok_or_else(|| {
                    Issue::refusal("clip.take", "The take fragments exceed the document limit.")
                })?;
            if index != 0 {
                replacement.push_str(eol);
                replacement.push_str(indent);
            }
            replacement.push_str(line.trim());
            if index == 0 {
                replacement.push_str(comment);
            }
        }
        patches.edits.push((span, replacement));
    }
    Ok(BatchTransform {
        placement: None,
        patches,
    })
}
