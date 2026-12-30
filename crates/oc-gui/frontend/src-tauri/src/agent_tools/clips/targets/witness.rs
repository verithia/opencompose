//! Read and verify the exact declaration selected by a structural operation.
use super::{
    batch::{owner, removal_range, scope},
    *,
};
use crate::state::clip_document::selector::{ResolvedRoot, Selector};
use authored::{DeclarationOwner, OwnedEditSession};
use sha2::{Digest, Sha256};

type Version = (u64, u64, u64);

fn stale() -> Issue {
    Issue::refusal(
        "clip.stale",
        "Read the selected declaration again. Its identity, source, use set or insertion anchor changed.",
    )
}

struct Declaration<'a> {
    text: &'a str,
    kind: &'static str,
    id: Option<u64>,
    name: &'a str,
    bytes: Range<usize>,
    root: ResolvedRoot,
    instrument: Option<u64>,
}

fn declaration<'a>(
    document: &'a ClipDocument,
    source: &'a str,
    target: &crate::state::clip_document::selector::ResolvedSelector<'_>,
) -> Result<Declaration<'a>, Issue> {
    let project = &document.project;
    let reader = document
        .session
        .as_ref()
        .and_then(|s| s.readback(source))
        .ok_or_else(missing)?;
    let (bytes, kind, id, name) = if let ResolvedRoot::Form(part) = target.root {
        let (kind, name) = match part {
            authored::FormOwner::Header => ("header", ""),
            authored::FormOwner::Section(i) => ("section", project.sections[i].name.as_str()),
            authored::FormOwner::Marker(i) => ("marker", project.markers[i].name.as_str()),
        };
        (
            reader.form_range(part).ok_or_else(missing)?,
            kind,
            None,
            name,
        )
    } else {
        let region = owner(document, source, target)?;
        let node = region.slot.target(project).ok_or_else(missing)?;
        (region.bytes, node.kind, Some(node.id), node.name)
    };
    let bytes = extract_range(source, bytes);
    Ok(Declaration {
        text: &source[bytes.clone()],
        kind,
        id,
        name,
        bytes,
        root: target.root,
        instrument: target.instrument_id().map(|id| id.0),
    })
}

fn append(digest: &mut Sha256, value: &(impl serde::Serialize + ?Sized)) -> Result<(), Issue> {
    serde_json::to_writer(digest, value).map_err(|_| stale())
}

fn context(
    digest: &mut Sha256,
    document: &ClipDocument,
    declaration: &Declaration<'_>,
) -> Result<(), Issue> {
    let project = &document.project;
    match declaration.root {
        ResolvedRoot::Clip(definition @ DefinitionSlot::TopLevel { id, index }) => {
            let rows = document
                .indexed_clip_use_rows(definition)
                .ok_or_else(stale)?;
            for row in rows {
                append(digest, &(row.id, &row.name, row.muted))?;
                for placement in &row.placements {
                    if matches!(&placement.content, PlacedContent::Shared(reference) if reference.id == Some(id))
                    {
                        append(digest, placement)?;
                    }
                }
            }
            if declaration.instrument.is_some() {
                let clip = &project.clips[index];
                let authored::ClipContent::Instrument(body) = &clip.content else {
                    return Err(stale());
                };
                append(digest, &(id, clip.authored_length, body.step))?;
            }
        }
        ResolvedRoot::Placement { row, slot, .. } => {
            let track = &project.tracks[row];
            append(digest, &(track.id, &track.name, track.muted))?;
            if let PlacedContent::Shared(reference) = &track.placements[slot].content {
                let id = reference.id.ok_or_else(stale)?;
                let slot = ClipSession::definition_slot(document.session.as_ref(), project, id)
                    .ok_or_else(stale)?;
                let clip = slot.get(project).ok_or_else(stale)?;
                append(digest, &(id, &clip.name, clip.authored_length))?;
            }
            for group in &project.placement_groups {
                if group.members.contains(&track.placements[slot].id) {
                    append(digest, group)?;
                }
            }
        }
        _ => {}
    }
    Ok(())
}

fn anchor_key(project: &Project, owner: DeclarationOwner) -> (&'static str, u64, &str) {
    use DeclarationOwner::*;
    match owner {
        Clip(i) => ("clip", project.clips[i].id.0, ""),
        Track(i) => ("track", project.tracks[i].id.0, ""),
        Preset(i) => ("preset", project.presets[i].id.0, ""),
        Bus(i) => ("bus", project.buses[i].id.0, ""),
        Group(i) => ("group", project.placement_groups[i].id.0, ""),
        Section(i) => ("section", 0, &project.sections[i].name),
        Marker(i) => ("marker", 0, &project.markers[i].name),
        Source(i) => ("source", 0, &project.controls.sources[i].name),
        Link(i) => ("link", 0, &project.controls.links[i].name),
        Master => ("master", 0, ""),
        Header => ("header", 0, ""),
        Version => ("version", 0, ""),
    }
}

fn insert_boundary(reader: &OwnedEditSession, declaration: &Declaration<'_>) -> Option<usize> {
    if declaration.instrument.is_some()
        || matches!(declaration.root, ResolvedRoot::Placement { .. })
    {
        return None;
    }
    let block = reader.declaration_range_at(declaration.bytes.start)?;
    (block.start == declaration.bytes.start).then_some(block.end)
}

pub(super) fn insert_after(
    document: &ClipDocument,
    source: &str,
    selector: &str,
) -> Result<usize, Issue> {
    let target = Selector::parse(selector)?.resolve(document)?;
    let declaration = declaration(document, source, &target)?;
    let reader = document
        .session
        .as_ref()
        .and_then(|s| s.readback(source))
        .ok_or_else(missing)?;
    let boundary = insert_boundary(reader, &declaration).ok_or_else(scope)?;
    // The next owner's introducing comments stay with that sibling.
    let range = splice::declaration_range(source, declaration.bytes, "");
    Ok(boundary.min(range.end))
}

fn base(
    document: &ClipDocument,
    source: &str,
    selector: &str,
    version: Version,
    declaration: &Declaration<'_>,
    insert: bool,
) -> Result<Option<String>, Issue> {
    let mut digest = Sha256::new();
    append(
        &mut digest,
        &(
            "oc.declaration.v1",
            version,
            selector,
            insert,
            declaration.kind,
            declaration.id,
            declaration.name,
            &document.project.clock,
            oc_dsl::version::resolve(document.project.version.as_deref())
                .map_err(|_| stale())?
                .number(),
        ),
    )?;
    append(&mut digest, &declaration.text)?;
    if insert {
        let reader = document
            .session
            .as_ref()
            .and_then(|s| s.readback(source))
            .ok_or_else(missing)?;
        let Some(boundary) = insert_boundary(reader, declaration) else {
            return Ok(None);
        };
        let successor = reader
            .declaration_at_start(boundary)
            .map(|owner| anchor_key(&document.project, owner));
        append(&mut digest, &successor)?;
        digest.update(&source.as_bytes()[declaration.bytes.end..boundary]);
    } else {
        let removed = removal_range(source, declaration.bytes.clone());
        append(&mut digest, &source[removed])?;
        context(&mut digest, document, declaration)?;
    }
    Ok(Some(format!("{:x}", digest.finalize())))
}

fn needs_current_revision(root: ResolvedRoot) -> bool {
    matches!(
        root,
        ResolvedRoot::Preset(_)
            | ResolvedRoot::Bus(_)
            | ResolvedRoot::Form(authored::FormOwner::Header)
    )
}

pub(in crate::agent_tools::clips) struct Read<'a> {
    pub dsl: &'a str,
    pub kind: &'static str,
    pub id: Option<u64>,
    pub name: &'a str,
    pub declaration_base: String,
    pub current_revision_only: bool,
    pub insert_base: Option<String>,
}

pub(in crate::agent_tools::clips) fn read_declaration<'a>(
    document: &'a ClipDocument,
    source: &'a str,
    selector: &str,
    version: Version,
) -> Result<Read<'a>, Issue> {
    let target = Selector::parse(selector)?.resolve(document)?;
    let selected = declaration(document, source, &target)?;
    Ok(Read {
        dsl: selected.text,
        kind: selected.kind,
        id: selected.id,
        name: selected.name,
        current_revision_only: needs_current_revision(selected.root),
        declaration_base: base(document, source, selector, version, &selected, false)?
            .ok_or_else(stale)?,
        insert_base: base(document, source, selector, version, &selected, true)?,
    })
}

pub(in crate::agent_tools::clips) fn check_declaration_base(
    document: &ClipDocument,
    source: &str,
    selector: &str,
    version: Version,
    expected: &str,
    insert: bool,
    is_stale: bool,
) -> Result<(), Issue> {
    let changed = || {
        Issue::refusal(
            "clip.stale",
            format!(
                "Read {selector} again. Its identity, source, use set or insertion anchor changed."
            ),
        )
    };
    let target = Selector::parse(selector)?
        .resolve(document)
        .map_err(|_| changed())?;
    let selected = declaration(document, source, &target)?;
    // Receiver arity or bindings can change independently of mixer and
    // preset source. The complete graph is still checked on a fresh base.
    if is_stale && !insert && needs_current_revision(selected.root) {
        return Err(Issue::refusal(
            "clip.stale",
            "This declaration requires a current read because its edit can affect project-wide bindings.",
        ));
    }
    if base(document, source, selector, version, &selected, insert)?.as_deref() != Some(expected) {
        return Err(changed());
    }
    Ok(())
}
