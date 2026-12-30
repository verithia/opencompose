//! Apply the typed arrangement in the installed source without rewriting
//! the definitions, other placement fields, or unaffected rows.
use super::*;
use oc_dsl::authored::{FormOwner, ops::ArrangementPlan, serialize_placement_groups};
use std::collections::{BTreeMap, BTreeSet, HashMap};

pub(crate) fn arrangement_patches(
    reader: &OwnedEditSession,
    base: &Project,
    plan: &ArrangementPlan,
) -> Result<Vec<Patch>, Issue> {
    let source = reader.text();
    let nl = reader.newline();
    let mut patches = Vec::new();
    let mut append = BTreeMap::<usize, String>::new();
    let mut budget = oc_dsl::source_map::SourceLimits::default().max_source_bytes();
    for edit in &plan.placements {
        let original = reader
            .placement_header(edit.row, edit.slot)
            .ok_or_else(missing)?;
        let before = &base.tracks[edit.row].placements[edit.slot];
        let local: Vec<_> = edit
            .pieces
            .iter()
            .filter(|(row, _)| *row == edit.row)
            .map(|(_, p)| p.clone())
            .collect();
        let mut transferred = false;
        for (row, part) in edit.pieces.iter().filter(|(row, _)| *row != edit.row) {
            let target = append.entry(*row).or_default();
            if part.id == before.id {
                let bytes = owned(source, &original);
                let indent = margin(source, &original).len();
                let updates = header_updates(&plan.project, &original, before, part)?;
                let relative = updates
                    .into_iter()
                    .map(|(r, text)| (r.start - bytes.start..r.end - bytes.start, text))
                    .collect();
                let block = render_splices(&source[bytes.clone()], relative)?;
                for line in block.lines() {
                    if let Some(line) = line
                        .get(indent..)
                        .filter(|_| line.len() - line.trim_start().len() >= indent)
                    {
                        target.push_str("  ");
                        target.push_str(line);
                    } else {
                        target.push_str(line);
                    }
                    target.push('\n');
                }
                charge(&mut budget, block.len())?;
                patches.push((bytes, String::new()));
                transferred = true;
            } else {
                let block = serialize_placement(&plan.project, part)?;
                charge(&mut budget, block.len())?;
                target.push_str(&block);
            }
        }
        if local.is_empty() {
            if !transferred {
                patches.push(remove_code(
                    source,
                    original.span.start()..original.span.end(),
                ));
            }
        } else {
            let edits = partition(source, nl, &plan.project, &original, before, &local)?;
            for (_, replacement) in &edits {
                charge(&mut budget, replacement.len())?;
            }
            patches.extend(edits);
        }
    }
    for (row, p) in &plan.additions {
        let block = serialize_placement(&plan.project, p)?;
        charge(&mut budget, block.len())?;
        append.entry(*row).or_default().push_str(&block);
    }
    for (row, block) in append {
        let parent = reader.track_block(row).ok_or_else(missing)?;
        let (range, mut text) = insert_with_newline(source, &parent, &block, 2, nl)?;
        if range.start == source.len() && !source.ends_with('\n') {
            text.truncate(text.len() - nl.len());
        }
        patches.push((range, text));
    }
    group_patches(reader, base, plan, &mut patches)?;
    if base.clock != plan.project.clock {
        let range = reader.form_range(FormOwner::Header).ok_or_else(missing)?;
        let text = oc_dsl::authored::splice_project_clock(
            &source[range.clone()],
            plan.project.clock.clone(),
        )?;
        patches.push((
            range,
            text.trim_end().replace("\r\n", "\n").replace('\n', nl),
        ));
    }
    Ok(patches)
}

fn charge(budget: &mut usize, bytes: usize) -> Result<(), Issue> {
    *budget = budget.checked_sub(bytes).ok_or_else(|| {
        Issue::refusal(
            "authored.limit",
            "Arrangement fragments exceed the document limit.",
        )
    })?;
    Ok(())
}

fn remove_code(source: &str, span: Range<usize>) -> Patch {
    let end = after_line(source, span.end);
    if source[span.end..end].trim().is_empty() {
        let start = span.start - margin_at(source, span.start).len();
        (start..end, String::new())
    } else {
        let suffix = &source[span.end..end];
        let comment = span.end + suffix.len() - suffix.trim_start_matches([' ', '\t']).len();
        (span.start..comment, String::new())
    }
}

fn group_patches(
    reader: &OwnedEditSession,
    base: &Project,
    plan: &ArrangementPlan,
    patches: &mut Vec<Patch>,
) -> Result<(), Issue> {
    let old = &base.placement_groups;
    let new = &plan.project.placement_groups;
    if old == new {
        return Ok(());
    }
    let ids: BTreeSet<_> = new.iter().map(|group| group.id).collect();
    let mut retained = 0;
    for (group, parsed) in old.iter().zip(&reader.project().placement_groups) {
        if ids.contains(&group.id) {
            retained += 1;
        } else {
            let span = reader.subtree_range(parsed.id.0).ok_or_else(missing)?;
            patches.push(remove_code(reader.text(), span));
        }
    }
    if retained < new.len() {
        let names: HashMap<_, _> = plan
            .placements
            .iter()
            .flat_map(|e| &e.pieces)
            .chain(&plan.additions)
            .filter_map(|(_, p)| p.name.as_ref().map(|name| (p.id, name.clone())))
            .collect();
        let block = serialize_placement_groups(&new[retained..], &names)?;
        let source = reader.text();
        let nl = reader.newline();
        // Insert at the end of the declaration stream, where all new members
        // can be resolved by name on final readback.
        let mut text = String::from(nl);
        text.push_str(&block.trim_end().replace('\n', nl));
        if source.ends_with('\n') {
            text.push_str(nl);
        }
        if let Some((_, tail)) = patches
            .iter_mut()
            .find(|(range, _)| range.start == source.len())
        {
            tail.push_str(&text);
        } else {
            patches.push((source.len()..source.len(), text));
        }
    }
    Ok(())
}
