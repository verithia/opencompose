//! Split a placement in place, retaining the first header and its comments.
//! Both an explicit split and isolation of a repeat produce the same pieces.
use super::*;
use oc_dsl::authored::PlacedContent;

pub(crate) fn partition(
    source: &str,
    nl: &str,
    project: &Project,
    original: &Line<'_>,
    before: &Placement,
    parts: &[Placement],
) -> Result<Vec<Patch>, Issue> {
    let (first, rest) = parts.split_first().ok_or_else(missing)?;
    let mut changes = header_updates(project, original, before, first)?;
    if !rest.is_empty() {
        let prefix = margin(source, original);
        let end = owned(source, original).end;
        let terminated = source[..end].ends_with('\n');
        let mut lines = String::new();
        for (i, part) in rest.iter().enumerate() {
            if !terminated || i != 0 {
                lines.push_str(nl);
            }
            lines.push_str(prefix);
            lines.push_str(serialize_placement(project, part)?.trim());
        }
        if terminated {
            lines.push_str(nl);
        }
        changes.push((end..end, lines));
    }
    Ok(changes)
}

pub(crate) fn header_updates(
    project: &Project,
    original: &Line<'_>,
    before: &Placement,
    after: &Placement,
) -> Result<Vec<Patch>, Issue> {
    let canonical = format!("@track row\n{}", serialize_placement(project, after)?);
    let tree = scan_source(&canonical)?;
    let updated = &tree.blocks[0].children[0];
    let (name, pass) = original.placement_tokens().ok_or_else(missing)?;
    let (next_name, next_pass) = updated.placement_tokens().ok_or_else(missing)?;
    let mut changes = Vec::new();
    let (PlacedContent::Shared(prior), PlacedContent::Shared(next)) =
        (&before.content, &after.content)
    else {
        return Err(missing());
    };
    if prior.name != next.name {
        changes.push((name, canonical[next_name].to_owned()));
    }
    if !before.pass.same_spelling(&after.pass) {
        changes.push((pass, canonical[next_pass].to_owned()));
    }
    for (key, changed) in [
        ("name", before.name != after.name),
        ("loop", before.loop_length != after.loop_length),
        ("offset", before.offset != after.offset),
        ("fade_in", before.fades.fade_in != after.fades.fade_in),
        ("fade_out", before.fades.fade_out != after.fades.fade_out),
        (
            "fade_in_curve",
            before.fades.fade_in_curve != after.fades.fade_in_curve,
        ),
        (
            "fade_out_curve",
            before.fades.fade_out_curve != after.fades.fade_out_curve,
        ),
    ] {
        if changed {
            changes.push(
                original
                    .placement_option_edit(updated, key)
                    .ok_or_else(missing)?,
            );
        }
    }
    Ok(changes)
}
