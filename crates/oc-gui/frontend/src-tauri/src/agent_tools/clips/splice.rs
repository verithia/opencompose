//! Apply only the source changes selected by the typed placement operation.
//! Session IDs survive moves and copies. Parser IDs index only their own text,
//! so the bridge between snapshots is the placement's current ordinal.
use super::Issue;
use crate::state::clip_document::SourcePatch;
use oc_dsl::authored::{
    ClipContent, Document, Line, OutputMix, OwnedEditSession, Placement, Project, SourceTree,
    parse_document, scan_source, serialize_placement,
};
use std::ops::Range;

mod labels;
pub(crate) use labels::{labels, track_metadata};
mod mixer;
pub(crate) use mixer::{MixOwner, mix_patch, mix_property};

#[cfg(test)]
mod tests;
#[cfg(test)]
mod track_move_tests;

pub(super) fn missing() -> Issue {
    Issue::refusal(
        "clip.source",
        "Could not locate this edit in the current source.",
    )
}

fn line<'a>(doc: &'a Document<'_>, id: u64) -> Result<&'a Line<'a>, Issue> {
    let at = doc.lines.get(id as usize - 1).ok_or_else(missing)?.start();
    let mut lines = &doc.source.blocks;
    loop {
        let n = lines.partition_point(|line| line.span.start() <= at);
        let row = lines
            .get(n.checked_sub(1).ok_or_else(missing)?)
            .ok_or_else(missing)?;
        if row.span.start() == at {
            return Ok(row);
        }
        lines = &row.children;
    }
}

fn master_line<'a>(doc: &'a Document<'_>) -> Option<&'a Line<'a>> {
    doc.source.blocks.iter().find(|line| {
        line.header_range()
            .is_some_and(|range| &doc.source.text[range] == "@master")
    })
}

fn track_blocks<'a>(tree: &'a SourceTree<'a>) -> impl Iterator<Item = &'a Line<'a>> {
    tree.blocks
        .iter()
        .filter(|row| row.text.split_whitespace().next() == Some("@track"))
}

fn track_block<'a>(tree: &'a SourceTree<'a>, index: usize) -> Option<&'a Line<'a>> {
    track_blocks(tree).nth(index)
}

fn placed(project: &Project, mut index: usize) -> Result<(usize, &Placement), Issue> {
    for (row, track) in project.tracks.iter().enumerate() {
        if let Some(placement) = track.placements.get(index) {
            return Ok((row, placement));
        }
        index -= track.placements.len();
    }
    Err(missing())
}

fn selected<'a>(doc: &'a Document<'_>, index: usize) -> Result<(usize, &'a Line<'a>), Issue> {
    let (row, placement) = placed(&doc.project, index)?;
    Ok((row, line(doc, placement.id.0)?))
}

// The authored reader collects placements only from direct track children.
// Header-only edits can locate them without parsing every event in the file.
fn placement_line<'a>(
    tree: &'a SourceTree<'a>,
    index: usize,
) -> Result<(usize, &'a Line<'a>), Issue> {
    track_blocks(tree)
        .enumerate()
        .flat_map(|(i, track)| {
            track
                .children
                .iter()
                .filter(|row| row.is_track_placement())
                .map(move |row| (i, row))
        })
        .nth(index)
        .ok_or_else(missing)
}

pub(crate) fn set_mute(
    source: &str,
    reader: Option<&OwnedEditSession>,
    row: usize,
    slot: usize,
    muted: bool,
) -> Result<SourcePatch, Issue> {
    let tree;
    let header = reader.and_then(|r| r.placement_header(row, slot));
    let line = match &header {
        Some(line) => line,
        None => {
            tree = scan_source(source)?;
            track_block(&tree, row)
                .ok_or_else(missing)?
                .children
                .iter()
                .filter(|line| line.is_track_placement())
                .nth(slot)
                .ok_or_else(missing)?
        }
    };
    let (span, text) = line.placement_mute_edit(muted).ok_or_else(missing)?;
    SourcePatch::new(source, vec![(span, text.into())]).ok_or_else(missing)
}

type Patch = (Range<usize>, String);

fn apply(source: &str, mut changes: Vec<Patch>) -> Result<String, Issue> {
    changes.sort_by_key(|(bytes, _)| bytes.start);
    let mut out = String::with_capacity(source.len());
    let mut cursor = 0;
    for (bytes, text) in changes {
        out.push_str(source.get(cursor..bytes.start).ok_or_else(missing)?);
        out.push_str(&text);
        cursor = bytes.end;
    }
    out.push_str(source.get(cursor..).ok_or_else(missing)?);
    Ok(out)
}

fn newline(text: &str) -> &'static str {
    if text.contains("\r\n") { "\r\n" } else { "\n" }
}

fn end(line: &Line<'_>) -> usize {
    line.children.last().map_or_else(|| line.span.end(), end)
}
fn margin<'a>(source: &'a str, line: &Line<'_>) -> &'a str {
    source[..line.span.start()]
        .rsplit(['\n', '\r'])
        .next()
        .unwrap_or_default()
}
fn after_line(source: &str, offset: usize) -> usize {
    source[offset..]
        .find('\n')
        .map_or(source.len(), |n| offset + n + 1)
}

// Contiguous comments aligned to a placement introduce it. A comment at row
// indentation belongs to the track. Deeper comments at the end of an inline
// block travel with its notes. Blank lines stop either association.
fn owned(source: &str, line: &Line<'_>) -> Range<usize> {
    let prefix = margin(source, line);
    let mut start = line.span.start() - prefix.len();
    while start > 0 {
        let previous = source[..start].strip_suffix('\n').unwrap_or("");
        let text = previous.rsplit('\n').next().unwrap_or("");
        if !text
            .strip_prefix(prefix)
            .is_some_and(|s| s.starts_with("//"))
        {
            break;
        }
        start = previous.len() - text.len();
    }
    let mut stop = after_line(source, end(line));
    for row in source[stop..].split_inclusive('\n') {
        let trimmed = row.trim_start();
        if !trimmed.starts_with("//") || row.len() - trimmed.len() <= prefix.len() {
            break;
        }
        stop += row.len();
    }
    start..stop
}

fn insert(source: &str, parent: &Line<'_>, block: &str, indent: usize) -> Result<Patch, Issue> {
    insert_with_newline(source, parent, block, indent, newline(source))
}

fn insert_with_newline(
    source: &str,
    parent: &Line<'_>,
    block: &str,
    indent: usize,
    nl: &str,
) -> Result<Patch, Issue> {
    // Keep the destination's last child's trailing comments on that child.
    let at = parent.children.last().map_or_else(
        || after_line(source, parent.span.end()),
        |child| owned(source, child).end,
    );
    let first_child_margin;
    let prefix = if let Some(line) = parent.children.first() {
        margin(source, line)
    } else {
        first_child_margin = format!("{}  ", margin(source, parent));
        &first_child_margin
    };
    let mut text = String::new();
    if !source[..at].ends_with('\n') {
        text.push_str(nl);
    }
    for line in block.lines() {
        // A standalone comment can be less indented than surrounding events.
        if line.trim().is_empty()
            || line.trim_start().starts_with("//") && line.len() - line.trim_start().len() < indent
        {
            text.push_str(line);
        } else {
            text.push_str(prefix);
            text.push_str(line.get(indent..).ok_or_else(missing)?);
        }
        text.push_str(nl);
    }
    Ok((at..at, text))
}

/// Add the canonical row or its final inline placement while preserving
/// comments and spelling in all existing source blocks.
pub(crate) fn append_placement(
    source: &str,
    new: &Document<'_>,
    row: usize,
) -> Result<String, Issue> {
    let old = scan_source(source)?;
    let canonical = new.source.text;
    let track = new.project.tracks.get(row).ok_or_else(missing)?;
    if let Some(previous) = track_block(&old, row) {
        let placement = track.placements.last().ok_or_else(missing)?;
        let child = line(new, placement.id.0)?;
        let indent = margin(canonical, child).len();
        let block = &canonical[child.span.start() - indent..end(child)];
        let patch = insert(source, previous, block, indent)?;
        return apply(source, vec![patch]);
    }
    splice_track(source, &old, new, row)
}

pub(crate) fn append_definitions(
    mut source: String,
    document: &Document<'_>,
    presets: usize,
    clips: usize,
    add_master: bool,
) -> Result<String, Issue> {
    let canonical = document.source.text;
    let ids = document
        .project
        .presets
        .iter()
        .skip(presets)
        .map(|p| p.id.0)
        .chain(document.project.clips.iter().skip(clips).map(|c| c.id.0));
    let master = if add_master {
        Some(master_line(document).ok_or_else(missing)?)
    } else {
        None
    };
    let nl = newline(&source);
    for block in ids
        .map(|id| line(document, id))
        .chain(master.into_iter().map(Ok))
    {
        let block = block?;
        if !source.is_empty() && !source.ends_with('\n') {
            source.push_str(nl);
        }
        source.push_str(&canonical[block.span.start()..end(block)].replace('\n', nl));
        source.push_str(nl);
    }
    Ok(source)
}

pub(crate) fn insert_track(source: &str, new: &Document<'_>, row: usize) -> Result<String, Issue> {
    let old = scan_source(source)?;
    splice_track(source, &old, new, row)
}

fn splice_track(
    source: &str,
    old: &SourceTree<'_>,
    new: &Document<'_>,
    row: usize,
) -> Result<String, Issue> {
    let canonical = new.source.text;
    let track = new.project.tracks.get(row).ok_or_else(missing)?;
    let block = line(new, track.id.0)?;
    let at = if let Some(next) = track_block(old, row) {
        owned(source, next).start
    } else {
        source.len()
    };
    let nl = newline(source);
    let mut text = String::new();
    if at > 0 && !source[..at].ends_with('\n') {
        text.push_str(nl);
    }
    text.push_str(&canonical[block.span.start()..end(block)].replace('\n', nl));
    text.push_str(nl);
    apply(source, vec![(at..at, text)])
}

pub(super) fn move_placement(
    source: &str,
    new: &Document<'_>,
    before: usize,
    after: usize,
) -> Result<String, Issue> {
    let old = scan_source(source)?;
    let canonical = new.source.text;
    let (from, original) = placement_line(&old, before)?;
    let (to, updated) = selected(new, after)?;
    let pass = placement_pass(canonical, original, updated)?;
    if from == to {
        return apply(source, vec![pass]);
    }
    let destination = track_block(&old, to).ok_or_else(missing)?;
    apply(
        source,
        move_between_tracks(source, original, destination, pass, newline(source))?,
    )
}

pub(super) fn move_local_placement(
    reader: &OwnedEditSession,
    (row, slot): (usize, usize),
    to: usize,
    project: &Project,
    after: &Placement,
) -> Result<Vec<Patch>, Issue> {
    let track = reader.track_block(row).ok_or_else(missing)?;
    let original = track
        .children
        .iter()
        .filter(|line| line.is_track_placement())
        .nth(slot)
        .ok_or_else(missing)?;
    let destination = reader.track_block(to).ok_or_else(missing)?;
    with_placement_header(project, after, |canonical, updated| {
        move_between_tracks(
            reader.text(),
            original,
            &destination,
            placement_pass(canonical, original, updated)?,
            reader.newline(),
        )
    })
}

fn move_between_tracks(
    source: &str,
    original: &Line<'_>,
    destination: &Line<'_>,
    (pass, replacement): Patch,
    nl: &str,
) -> Result<Vec<Patch>, Issue> {
    let bytes = owned(source, original);
    let mut block = source[bytes.clone()].to_owned();
    block.replace_range(
        pass.start - bytes.start..pass.end - bytes.start,
        &replacement,
    );
    let append = append_within_owner(
        source,
        destination,
        &block,
        margin(source, original).len(),
        nl,
    )?;
    Ok(vec![(bytes, String::new()), append])
}

// Anchor an append inside its owner even when another declaration starts
// immediately after the final line break. Preserve mixed line endings.
fn append_within_owner(
    source: &str,
    parent: &Line<'_>,
    block: &str,
    indent: usize,
    nl: &str,
) -> Result<Patch, Issue> {
    let (mut at, mut text) = insert_with_newline(source, parent, block, indent, nl)?;
    if let Some(ending) = ["\r\n", "\n"]
        .into_iter()
        .find(|ending| source[..at.start].ends_with(*ending))
    {
        at.start -= ending.len();
        if text.ends_with(ending) {
            text.truncate(text.len() - ending.len());
            at.end = at.start;
        }
        text.insert_str(0, ending);
    }
    Ok((at, text))
}

pub(super) fn trim_placement(
    source: &str,
    project: &Project,
    new: &Document<'_>,
    index: usize,
) -> Result<String, Issue> {
    let old = scan_source(source)?;
    let canonical = new.source.text;
    let (_, before) = placed(project, index)?;
    let (_, after) = placed(&new.project, index)?;
    let (_, original) = placement_line(&old, index)?;
    let updated = line(new, after.id.0)?;
    Ok(trim(source, canonical, before, after, original, updated)?.render(source))
}

pub(super) fn edit_local_placement(
    source: &str,
    row: &Line<'_>,
    before: &Placement,
    after: &Placement,
    project: &Project,
    trim_boundary: bool,
) -> Result<SourcePatch, Issue> {
    with_placement_header(project, after, |canonical, updated| {
        if trim_boundary {
            trim(source, canonical, before, after, row, updated)
        } else {
            SourcePatch::new(source, vec![placement_pass(canonical, row, updated)?])
                .ok_or_else(missing)
        }
    })
}

fn with_placement_header<T>(
    project: &Project,
    placement: &Placement,
    edit: impl FnOnce(&str, &Line<'_>) -> Result<T, Issue>,
) -> Result<T, Issue> {
    // Scan the canonical track child with only the parent syntactic context
    // it needs. A shared reference need not resolve in this fragment.
    let canonical = format!("@track t\n{}", serialize_placement(project, placement)?);
    let tree = scan_source(&canonical)?;
    let (_, updated) = placement_line(&tree, 0)?;
    edit(&canonical, updated)
}

fn placement_pass(
    canonical: &str,
    original: &Line<'_>,
    updated: &Line<'_>,
) -> Result<Patch, Issue> {
    let (_, pass) = original.placement_tokens().ok_or_else(missing)?;
    let (_, next_pass) = updated.placement_tokens().ok_or_else(missing)?;
    Ok((pass, canonical[next_pass].to_owned()))
}

fn trim(
    source: &str,
    canonical: &str,
    before: &Placement,
    after: &Placement,
    original: &Line<'_>,
    updated: &Line<'_>,
) -> Result<SourcePatch, Issue> {
    let mut patches = Vec::new();
    if before.pass != after.pass {
        patches.push(placement_pass(canonical, original, updated)?);
    }
    for (key, changed) in [
        ("loop", before.loop_length != after.loop_length),
        ("offset", before.offset != after.offset),
    ] {
        if changed {
            patches.push(
                original
                    .placement_option_edit(updated, key)
                    .ok_or_else(missing)?,
            );
        }
    }
    SourcePatch::new(source, patches).ok_or_else(missing)
}

// MakeClipUnique may add a detector route or retarget a scoped sidechain.
// Compare only the owners that existed before the copy, in declaration order.
fn outputs(project: &Project, shared: usize) -> Vec<(u64, &OutputMix)> {
    let mut result = project
        .buses
        .iter()
        .map(|b| (b.id.0, &b.mix))
        .collect::<Vec<_>>();
    for clip in project.definitions().filter(|c| {
        project
            .clips
            .get(shared)
            .is_none_or(|fresh| fresh.id != c.id)
    }) {
        match &clip.content {
            ClipContent::Sample(sample) => result.push((clip.id.0, &sample.mix)),
            ClipContent::Instrument(body) => {
                result.extend(
                    body.instruments
                        .iter()
                        .filter_map(|i| i.main_mix.as_ref().map(|mix| (i.id.0, mix))),
                );
                result.extend(body.outputs.iter().map(|o| (o.id.0, &o.mix)));
            }
            ClipContent::Automation(_) => {}
        }
    }
    result
}

fn dependencies(
    old: &Document<'_>,
    new: &Document<'_>,
    changes: &mut Vec<Patch>,
) -> Result<(), Issue> {
    let canonical = new.source.text;
    let shared = old.project.clips.len();
    for ((a, prior), (b, next)) in outputs(&old.project, shared)
        .into_iter()
        .zip(outputs(&new.project, shared))
    {
        if prior.routes == next.routes {
            continue;
        }
        let from = line(old, a)?.property_range("routes").ok_or_else(missing)?;
        let to = line(new, b)?.property_range("routes").ok_or_else(missing)?;
        changes.push((from, canonical[to].to_owned()));
    }

    copy_control_targets(old, new, changes)
}

pub(crate) fn copy_control_targets(
    old: &Document<'_>,
    new: &Document<'_>,
    changes: &mut Vec<Patch>,
) -> Result<(), Issue> {
    let source = old.source.text;
    let canonical = new.source.text;
    // Control links have no session IDs. The editor only appends targets
    // within each existing declaration.
    let links = |line: &&Line<'_>| line.text.split_whitespace().next() == Some("@control_link");
    let original = old.source.blocks.iter().filter(links);
    let written = new.source.blocks.iter().filter(links);
    for ((a, b), link) in original.zip(written).zip(&old.project.controls.links) {
        for target in b
            .children
            .iter()
            .filter(|l| l.text.starts_with("->"))
            .skip(link.targets.len())
        {
            let indent = margin(canonical, target).len();
            let block = &canonical[target.span.start() - indent..end(target)];
            changes.push(insert(source, a, block, indent)?);
        }
    }
    Ok(())
}

/// Splice a private definition and the reassigned reference. Existing
/// definition comments stay on the original and are never duplicated.
pub(crate) fn isolate(
    old: &Document<'_>,
    new: &Document<'_>,
    index: usize,
) -> Result<String, Issue> {
    let source = old.source.text;
    let canonical = new.source.text;
    let (_, original) = selected(old, index)?;
    let (_, updated) = selected(new, index)?;
    let (name, _) = original.placement_tokens().ok_or_else(missing)?;
    let (replacement, _) = updated.placement_tokens().ok_or_else(missing)?;
    let mut changes = vec![(name, canonical[replacement].to_owned())];
    dependencies(old, new, &mut changes)?;
    let mut output = apply(source, changes)?;
    let clip = line(new, new.project.clips.last().ok_or_else(missing)?.id.0)?;
    let nl = newline(source);
    if !output.ends_with('\n') {
        output.push_str(nl);
    }
    output.push_str(&canonical[clip.span.start()..end(clip)].replace('\n', nl));
    output.push_str(nl);
    Ok(output)
}
