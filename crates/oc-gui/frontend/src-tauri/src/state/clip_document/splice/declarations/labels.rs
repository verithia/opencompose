//! A label edit preserves declaration order. Pair the original and canonical
//! owners by ordinal, using each parser's IDs only in its own source map.
use super::{
    ClipContent, Issue, Line, Patch, dependencies, insert, line, missing, render_splices,
    track_block,
};
use oc_dsl::authored::{Document, PlacedContent, scan_source};

fn property(a: &Line<'_>, b: &Line<'_>, key: &str, canonical: &str) -> Result<Patch, Issue> {
    let from = a.property_range(key).ok_or_else(missing)?;
    let to = b.property_range(key).ok_or_else(missing)?;
    Ok((from, canonical[to].to_owned()))
}

fn blocks<'a>(rows: &'a [Line<'a>], key: &'static str) -> impl Iterator<Item = &'a Line<'a>> {
    rows.iter()
        .filter(move |row| row.text.split_whitespace().next() == Some(key))
}

pub(crate) fn track_metadata(
    source: &str,
    reader: Option<&oc_dsl::authored::OwnedEditSession>,
    track: &oc_dsl::authored::TrackRow,
    index: usize,
) -> Result<super::SourcePatch, Issue> {
    let tree;
    let block = reader.and_then(|r| r.track_block(index));
    let row = match &block {
        Some(row) => row,
        None => {
            tree = scan_source(source)?;
            track_block(&tree, index).ok_or_else(missing)?
        }
    };
    let header = oc_dsl::authored::serialize_track_header(track)?;
    let tree = scan_source(&header)?;
    let next = track_block(&tree, 0).ok_or_else(missing)?;
    let mut changes = vec![(row.span.start()..row.span.end(), next.text.to_owned())];
    let is_field =
        |field: &&Line<'_>| !field.text.starts_with('@') && !field.text.starts_with("clip:");
    // Preserve the old comments while replacing the metadata lines. Long
    // canonical headers can reserve separate lines for their properties.
    for field in row.children.iter().filter(is_field) {
        changes.push((field.span.start()..field.span.end(), String::new()));
    }
    let fields = next
        .children
        .iter()
        .filter(is_field)
        .map(|field| field.text)
        .collect::<Vec<_>>()
        .join("\n");
    if !fields.is_empty() {
        changes.push(insert(source, row, &fields, 0)?);
    }
    super::SourcePatch::new(source, changes).ok_or_else(missing)
}

pub(crate) fn labels(
    source: &str,
    reader: Option<&super::OwnedEditSession>,
    canonical: &Document<'_>,
) -> Result<String, Issue> {
    // Each reader's source map is keyed by its own parser IDs.
    if let Some(reader) = reader {
        reader
            .clone()
            .with_document(|old| label_splices(old, canonical))
            .1
    } else {
        label_splices(&super::parse_document(source)?, canonical)
    }
}

fn label_splices(old: &Document<'_>, new: &Document<'_>) -> Result<String, Issue> {
    let source = old.source.text;
    let canonical = new.source.text;
    let mut changes = Vec::new();
    for (before, after) in old.project.presets.iter().zip(&new.project.presets) {
        if before.name != after.name {
            let a = line(old, before.id.0)?.header_range().ok_or_else(missing)?;
            let b = line(new, after.id.0)?.header_range().ok_or_else(missing)?;
            changes.push((a, canonical[b].to_owned()));
        }
    }
    let mut renamed_placement = None;
    for (before, after) in old.project.tracks.iter().zip(&new.project.tracks) {
        for (p, q) in before.placements.iter().zip(&after.placements) {
            if p.name != q.name {
                renamed_placement = Some(p.id);
            }
            let renamed = matches!((&p.content, &q.content),
                (PlacedContent::Shared(a), PlacedContent::Shared(b)) if a.name != b.name);
            if !renamed && p.name == q.name {
                continue;
            }
            let a = line(old, p.id.0)?;
            let b = line(new, q.id.0)?;
            if renamed {
                let (symbol, _) = a.placement_tokens().ok_or_else(missing)?;
                let (next, _) = b.placement_tokens().ok_or_else(missing)?;
                changes.push((symbol, canonical[next].to_owned()));
            }
            if p.name != q.name {
                let name = &canonical[b.placement_name_range().ok_or_else(missing)?];
                if p.name.is_some() {
                    changes.push((
                        a.placement_name_range().ok_or_else(missing)?,
                        name.to_owned(),
                    ));
                } else {
                    let at = a.header_range().ok_or_else(missing)?.end;
                    changes.push((at..at, format!(", name: {name}")));
                }
            }
        }
    }
    for (c, d) in old.project.definitions().zip(new.project.definitions()) {
        let a = line(old, c.id.0)?;
        let b = line(new, d.id.0)?;
        if c.name != d.name {
            let name = |row: &Line<'_>| {
                row.placement_tokens()
                    .map(|(name, _)| name)
                    .or_else(|| row.header_range())
                    .ok_or_else(missing)
            };
            changes.push((name(a)?, canonical[name(b)?].to_owned()));
        }
        if c.color != d.color {
            if c.color.is_some() {
                changes.push(property(a, b, "color", canonical)?);
            } else {
                let at = a.span.end();
                let sep = if a.header_range().ok_or_else(missing)?.end < at {
                    ", "
                } else {
                    " | "
                };
                let color = &canonical[b.property_range("color").ok_or_else(missing)?];
                changes.push((at..at, format!("{sep}color: {color}")));
            }
        }
        match (&c.content, &d.content) {
            (ClipContent::Instrument(x), ClipContent::Instrument(y)) => {
                for (i, j) in x.instruments.iter().zip(&y.instruments) {
                    if i.preset != j.preset {
                        changes.push(property(
                            line(old, i.id.0)?,
                            line(new, j.id.0)?,
                            "preset",
                            canonical,
                        )?);
                    }
                }
            }
            (ClipContent::Automation(x), ClipContent::Automation(y)) if x.target != y.target => {
                changes.push(property(a, b, "automation", canonical)?);
            }
            (ClipContent::Sample(x), ClipContent::Sample(y)) if x.tune != y.tune => {
                let tune = |row: &&Line<'_>| row.text.starts_with("tune:");
                changes.push(property(
                    a.children.iter().find(tune).ok_or_else(missing)?,
                    b.children.iter().find(tune).ok_or_else(missing)?,
                    "reference",
                    canonical,
                )?);
            }
            _ => {}
        }
    }

    for (g, h) in old
        .project
        .placement_groups
        .iter()
        .zip(&new.project.placement_groups)
    {
        if renamed_placement.is_some_and(|id| g.members.contains(&id)) {
            let a = line(old, g.id.0)?;
            let b = line(new, h.id.0)?;
            changes.push(property(a, b, "members", canonical)?);
        }
    }

    let before = &old.source.blocks;
    let after = &new.source.blocks;
    for ((a, b), (s, t)) in blocks(before, "@control_source")
        .zip(blocks(after, "@control_source"))
        .zip(
            old.project
                .controls
                .sources
                .iter()
                .zip(&new.project.controls.sources),
        )
    {
        if s.from != t.from {
            changes.push(property(a, b, "from", canonical)?);
        }
    }
    for ((a, b), (s, t)) in blocks(before, "@control_link")
        .zip(blocks(after, "@control_link"))
        .zip(
            old.project
                .controls
                .links
                .iter()
                .zip(&new.project.controls.links),
        )
    {
        let targets = |row: &&Line<'_>| row.text.starts_with("->");
        for ((x, y), (u, v)) in a
            .children
            .iter()
            .filter(targets)
            .zip(b.children.iter().filter(targets))
            .zip(s.targets.iter().zip(&t.targets))
        {
            if u.target != v.target {
                changes.push((x.span.start()..x.span.end(), y.text.to_owned()));
                for field in &x.children {
                    changes.push((field.span.start()..field.span.end(), String::new()));
                }
            }
        }
    }
    dependencies(old, new, &mut changes)?;
    render_splices(source, changes)
}
