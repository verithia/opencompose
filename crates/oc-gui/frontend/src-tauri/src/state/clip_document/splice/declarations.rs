//! Apply the source changes selected by a typed declaration edit.
//! Session IDs survive moves and copies. Parser IDs index only their own text,
//! so the bridge between snapshots is the placement's current ordinal.
use super::{
    Issue, SourcePatch, append_canonical_block, bounded_len, document_line,
    missing_source_owner as missing, newline, render_splices, track_block, track_blocks,
};
use oc_dsl::authored::{
    ClipContent, Document, Line, OutputMix, OwnedEditSession, Placement, Project, SourceTree,
    parse_document, scan_source, serialize_placement,
};
use std::ops::Range;

mod arrangement;
mod partition;
pub(crate) use arrangement::arrangement_patches;
pub(crate) use partition::{header_updates, partition};
mod labels;
pub(crate) use labels::{labels, track_metadata};
mod mixer;
pub(crate) use mixer::{MixOwner, mix_patch, mix_property};

fn line<'a>(doc: &'a Document<'_>, id: u64) -> Result<&'a Line<'a>, Issue> {
    document_line(doc, id).ok_or_else(missing)
}

fn master_line<'a>(doc: &'a Document<'_>) -> Option<&'a Line<'a>> {
    doc.source.blocks.iter().find(|line| {
        line.header_range()
            .is_some_and(|range| &doc.source.text[range] == "@master")
    })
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

type Patch = (Range<usize>, String);

fn end(line: &Line<'_>) -> usize {
    line.children.last().map_or_else(|| line.span.end(), end)
}
fn margin<'a>(source: &'a str, line: &Line<'_>) -> &'a str {
    margin_at(source, line.span.start())
}
fn margin_at(source: &str, offset: usize) -> &str {
    source[..offset]
        .rsplit(['\n', '\r'])
        .next()
        .unwrap_or_default()
}
fn after_line(source: &str, offset: usize) -> usize {
    source[offset..]
        .find('\n')
        .map_or(source.len(), |n| offset + n + 1)
}

// Preserve the same comment ownership for typed and DSL insertions.
pub(crate) fn declaration_range(source: &str, bytes: Range<usize>, prefix: &str) -> Range<usize> {
    let mut start = bytes.start - prefix.len();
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
    let mut stop = after_line(source, bytes.end);
    for row in source[stop..].split_inclusive('\n') {
        let trimmed = row.trim_start();
        if !trimmed.starts_with("//") || row.len() - trimmed.len() <= prefix.len() {
            break;
        }
        stop += row.len();
    }
    start..stop
}

// Contiguous comments aligned to a placement introduce it. A comment at row
// indentation belongs to the track. Deeper comments at the end of an inline
// block travel with its notes. Blank lines stop either association.
fn owned(source: &str, line: &Line<'_>) -> Range<usize> {
    let prefix = margin(source, line);
    declaration_range(source, line.span.start()..end(line), prefix)
}

fn with_bus<T>(
    source: &str,
    reader: Option<&OwnedEditSession>,
    index: usize,
    edit: impl FnOnce(&Line<'_>) -> Result<T, Issue>,
) -> Result<T, Issue> {
    if let Some(reader) = reader {
        return edit(&reader.bus_block(index).ok_or_else(missing)?);
    }
    let parsed = parse_document(source)?;
    let bus = parsed.project.buses.get(index).ok_or_else(missing)?;
    edit(line(&parsed, bus.id.0)?)
}

pub(crate) fn remove_bus(
    source: &str,
    reader: Option<&OwnedEditSession>,
    index: usize,
) -> Result<String, Issue> {
    with_bus(source, reader, index, |bus| {
        remove_declaration(source, bus.span.start()..end(bus))
    })
}

pub(crate) fn remove_preset(
    source: &str,
    reader: Option<&OwnedEditSession>,
    index: usize,
) -> Result<String, Issue> {
    let bytes = if let Some(reader) = reader {
        let id = reader.project().presets.get(index).ok_or_else(missing)?.id;
        reader.subtree_range(id.0).ok_or_else(missing)?
    } else {
        let parsed = parse_document(source)?;
        let id = parsed.project.presets.get(index).ok_or_else(missing)?.id;
        let block = line(&parsed, id.0)?;
        block.span.start()..end(block)
    };
    remove_declaration(source, bytes)
}

fn remove_declaration(source: &str, bytes: Range<usize>) -> Result<String, Issue> {
    // Deleting a declaration removes its own rows and inline comments.
    // A standalone comment above the declaration remains in place.
    let prefix = margin_at(source, bytes.start);
    let start = bytes.start - prefix.len();
    let end = declaration_range(source, bytes, prefix).end;
    render_splices(source, vec![(start..end, String::new())])
}

pub(crate) fn bus_mute_patch(
    source: &str,
    reader: Option<&OwnedEditSession>,
    index: usize,
    muted: bool,
) -> Result<SourcePatch, Issue> {
    with_bus(source, reader, index, |bus| {
        let change = bus.flag_edit("mute", muted).ok_or_else(missing)?;
        SourcePatch::new(source, vec![change]).ok_or_else(missing)
    })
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
        let (prefix, line) = if line.trim().is_empty()
            || line.trim_start().starts_with("//") && line.len() - line.trim_start().len() < indent
        {
            ("", line)
        } else {
            (prefix, line.get(indent..).ok_or_else(missing)?)
        };
        let line_bytes = bounded_len(prefix.len() + nl.len(), line.len())?;
        bounded_len(text.len(), line_bytes)?;
        text.push_str(prefix);
        text.push_str(line);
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
        return render_splices(source, vec![patch]);
    }
    splice_track(source, &old, new, row)
}

pub(crate) fn appended_placement_patches(
    old: &OwnedEditSession,
    new: &Document<'_>,
) -> Result<Vec<Patch>, Issue> {
    let canonical = new.source.text;
    let mut edits = Vec::new();
    for (row, (before, after)) in old
        .project()
        .tracks
        .iter()
        .zip(&new.project.tracks)
        .enumerate()
    {
        let added = after
            .placements
            .get(before.placements.len()..)
            .ok_or_else(missing)?;
        if let [first, ..] = added {
            let parent = old.track_block(row).ok_or_else(missing)?;
            let first = line(new, first.id.0)?;
            let last = line(new, added.last().ok_or_else(missing)?.id.0)?;
            let indent = margin(canonical, first).len();
            let block = &canonical[first.span.start() - indent..end(last)];
            edits.push(insert(old.text(), &parent, block, indent)?);
        }
    }
    Ok(edits)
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
        append_canonical_block(&mut source, &canonical[block.span.start()..end(block)], nl)?;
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
    append_canonical_block(&mut text, &canonical[block.span.start()..end(block)], nl)?;
    render_splices(source, vec![(at..at, text)])
}

pub(in crate::state::clip_document) fn move_placement(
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
        return render_splices(source, vec![pass]);
    }
    let destination = track_block(&old, to).ok_or_else(missing)?;
    render_splices(
        source,
        move_between_tracks(source, original, destination, pass, newline(source))?,
    )
}

pub(in crate::state::clip_document) fn move_local_placement(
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
    let span = pass.start.checked_sub(bytes.start).ok_or_else(missing)?
        ..pass.end.checked_sub(bytes.start).ok_or_else(missing)?;
    let block = render_splices(
        source.get(bytes.clone()).ok_or_else(missing)?,
        vec![(span, replacement)],
    )?;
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

/// A split appends a sibling to the edited placement. A single duplicate
/// appends one to the last placement, irrespective of the source slot.
pub(in crate::state::clip_document) fn grow_placement(
    source: &str,
    reader: Option<&OwnedEditSession>,
    previous: &Project,
    project: &Project,
    row: usize,
    slot: usize,
) -> Result<SourcePatch, Issue> {
    let before = previous.tracks[row]
        .placements
        .get(slot)
        .ok_or_else(missing)?;
    let parts = project.tracks[row]
        .placements
        .get(slot..=slot + 1)
        .ok_or_else(missing)?;
    let edits = if let Some(reader) = reader {
        let header = reader.placement_header(row, slot).ok_or_else(missing)?;
        partition(source, reader.newline(), project, &header, before, parts)?
    } else {
        let old = scan_source(source)?;
        let header = track_block(&old, row)
            .and_then(|track| {
                track
                    .children
                    .iter()
                    .filter(|line| line.is_track_placement())
                    .nth(slot)
            })
            .ok_or_else(missing)?;
        partition(source, newline(source), project, header, before, parts)?
    };
    SourcePatch::new(source, edits).ok_or_else(missing)
}

pub(in crate::state::clip_document) fn trim_placement(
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

pub(in crate::state::clip_document) fn edit_local_placement(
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
    let (row, _) = placed(&old.project, index)?;
    let slot = index
        - old.project.tracks[..row]
            .iter()
            .map(|track| track.placements.len())
            .sum::<usize>();
    let output = render_splices(source, isolation_patches(old, new, row, slot)?)?;
    append_definitions(
        output,
        new,
        new.project.presets.len(),
        old.project.clips.len(),
        false,
    )
}

pub(crate) fn isolation_patches(
    old: &Document<'_>,
    new: &Document<'_>,
    row: usize,
    slot: usize,
) -> Result<Vec<Patch>, Issue> {
    let canonical = new.source.text;
    let placement = |doc: &Document<'_>| {
        doc.project
            .tracks
            .get(row)
            .and_then(|track| track.placements.get(slot))
            .map(|placement| placement.id.0)
            .ok_or_else(missing)
    };
    let original = line(old, placement(old)?)?;
    let updated = line(new, placement(new)?)?;
    let (name, _) = original.placement_tokens().ok_or_else(missing)?;
    let (replacement, _) = updated.placement_tokens().ok_or_else(missing)?;
    let mut changes = vec![(name, canonical[replacement].to_owned())];
    dependencies(old, new, &mut changes)?;
    Ok(changes)
}

/// The explicit Make Unique command changes the binding and dependencies
/// but leaves the definition body untouched. Copy the same source bytes as
/// a scoped edit with no note, point or sample changes.
pub(in crate::state::clip_document) fn make_unique(
    old: &Document<'_>,
    new: &Document<'_>,
    row: usize,
    slot: usize,
) -> Result<String, Issue> {
    let original = old
        .project
        .placed_clip_slot(row, slot, None)
        .and_then(|owner| owner.get(&old.project))
        .ok_or_else(missing)?;
    let added = new
        .project
        .clips
        .get(old.project.clips.len())
        .ok_or_else(missing)?;
    let source = old.source.text;
    let copy = copy_definition(
        source,
        line(old, original.id.0)?,
        new.source.text,
        line(new, added.id.0)?,
        Vec::new(),
    )?;
    let patches = isolation_patches(old, new, row, slot)?;
    append_copy(source, newline(source), patches, &copy).map(|(output, _)| output)
}

/// Keep the authored body, including event spelling and owned comments,
/// when lifting inline content or renaming a shared definition.
pub(crate) fn copy_definition(
    source: &str,
    block: &Line<'_>,
    canonical: &str,
    updated: &Line<'_>,
    mut edits: Vec<Patch>,
) -> Result<String, Issue> {
    let start = block.span.start();
    let margin = margin(source, block);
    let end = definition_end(source, end(block), margin.len());
    if block.text.starts_with("@clip") {
        edits.push((
            definition_symbol(source, block).ok_or_else(missing)?,
            canonical[definition_symbol(canonical, updated).ok_or_else(missing)?].to_owned(),
        ));
    } else {
        // The original placement still owns its header comment.
        let after = block.span.end();
        let stop = source[after..]
            .find(['\r', '\n'])
            .map_or(source.len(), |offset| after + offset);
        edits.push((start..stop, updated.text.to_owned()));
    }
    for (range, _) in &mut edits {
        if range.start < start || range.end > end {
            return Err(missing());
        }
        *range = range.start - start..range.end - start;
    }
    let copy = render_splices(&source[start..end], edits)?;
    if margin.is_empty() {
        return Ok(copy);
    }
    let mut lines = copy.split_inclusive('\n');
    let mut lifted = String::with_capacity(copy.len());
    lifted.push_str(lines.next().ok_or_else(missing)?);
    for line in lines {
        lifted.push_str(line.strip_prefix(margin).unwrap_or(line));
    }
    Ok(lifted)
}

fn definition_symbol(source: &str, line: &Line<'_>) -> Option<Range<usize>> {
    let header = line.header_range()?;
    let name = source
        .get(header.clone())?
        .split_once(char::is_whitespace)?
        .1
        .trim_start();
    Some(header.end - name.len()..header.end)
}

fn definition_end(source: &str, last_token: usize, indent: usize) -> usize {
    let mut end = after_line(source, last_token);
    let mut cursor = end;
    for line in source[end..].split_inclusive('\n') {
        cursor += line.len();
        let text = line.trim_start();
        if text.starts_with("//") && line.len() - text.len() > indent {
            end = cursor;
        } else if !text.is_empty() {
            break;
        }
    }
    end
}

pub(crate) fn append_copy(
    source: &str,
    newline: &str,
    changes: Vec<Patch>,
    copy: &str,
) -> Result<(String, usize), Issue> {
    let mut output = render_splices(source, changes)?;
    let append_at = output.len();
    let copy = copy
        .strip_suffix("\r\n")
        .or_else(|| copy.strip_suffix('\n'))
        .unwrap_or(copy);
    let separator = if output.ends_with('\n') { "" } else { newline };
    let ending = if source.ends_with('\n') { newline } else { "" };
    let added = separator.len() + copy.len() + ending.len();
    bounded_len(output.len(), added)?;
    output.push_str(separator);
    output.push_str(copy);
    output.push_str(ending);
    Ok((output, append_at))
}
