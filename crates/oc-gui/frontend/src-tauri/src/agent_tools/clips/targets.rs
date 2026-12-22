//! Resolve a live typed ID through the parser's declaration map for the
//! exact same source. An operation can allocate IDs out of source order.
use super::{Candidate, ClipDocument, Issue};
use crate::state::clip_document::{ClipSession, inspection::visit_details};
#[cfg(test)]
use oc_dsl::authored::ClipContent;
use oc_dsl::authored::{self, Line, PlacedContent, Project};
use serde::{Serialize, Serializer, ser::SerializeSeq};
use slots::{Slot, Target};
use std::ops::Range;

mod slots;

#[derive(Serialize)]
pub(super) struct Hit {
    pub kind: &'static str,
    pub id: u64,
    pub path: String,
    pub name: String,
    pub affected_placements: usize,
}

#[cfg(test)]
thread_local! {
    pub(crate) static WALKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static BEFORE_WALK: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) };
    static LOCATE_FALLBACKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Stream each target to the serializer, stopping as soon as its output is full.
pub(super) struct TargetList<'a>(pub &'a Project);

impl Serialize for TargetList<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(None)?;
        visit(self.0, |hit| seq.serialize_element(&hit))?;
        seq.end()
    }
}

pub(super) fn visit<E>(
    project: &Project,
    mut emit: impl FnMut(Hit) -> Result<(), E>,
) -> Result<(), E> {
    #[cfg(test)]
    {
        WALKS.set(WALKS.get() + 1);
        if let Some(signal) = BEFORE_WALK.take() {
            signal();
        }
    }
    visit_details(project, |kind, id, name, count, _, _| {
        emit(Hit {
            kind,
            id,
            path: format!("{kind}:{id}"),
            name: name.into(),
            affected_placements: count.owner,
        })
    })
}

fn block(mut lines: &[Line<'_>], start: usize) -> Option<Range<usize>> {
    loop {
        let at = lines.partition_point(|line| line.span.start() <= start);
        let line = lines.get(at.checked_sub(1)?)?;
        if line.span.start() == start {
            return Some(block_bytes(line));
        }
        lines = &line.children;
    }
}

fn block_bytes(line: &Line<'_>) -> Range<usize> {
    let mut tail = line;
    while let Some(child) = tail.children.last() {
        tail = child;
    }
    line.span.start()..tail.span.end()
}

pub(super) struct Region {
    pub bytes: Range<usize>,
    pub owner: Option<Hit>,
}

fn source_start(document: &authored::Document<'_>, id: u64) -> Option<usize> {
    let index = usize::try_from(id).ok()?.checked_sub(1)?;
    Some(document.lines.get(index)?.start())
}

pub(super) fn locate(document: &ClipDocument, source: &str, path: &str) -> Result<Region, Issue> {
    let session = document.session.as_ref();
    let readback = session.and_then(|session| session.readback(source));
    locate_with_reader(
        &document.project,
        source,
        path,
        readback,
        session,
        Some(document),
    )
}

#[cfg(test)]
fn locate_detached(
    project: &Project,
    source: &str,
    path: &str,
    reader: Option<&authored::OwnedEditSession>,
) -> Result<Region, Issue> {
    locate_with_reader(
        project,
        source,
        path,
        matching_source(reader, source),
        None,
        None,
    )
}

fn locate_with_reader(
    project: &Project,
    source: &str,
    path: &str,
    readback: Option<&authored::OwnedEditSession>,
    session: Option<&ClipSession>,
    document: Option<&ClipDocument>,
) -> Result<Region, Issue> {
    if path == "project" {
        return Ok(Region {
            bytes: 0..source.len(),
            owner: None,
        });
    }
    let (kind, id) = target_key(path).ok_or_else(missing)?;
    if let Some(reader) = readback {
        let slot = Slot::find(project, kind, id, session).ok_or_else(missing)?;
        if let Some((owner, local_id)) = matching_target(slot, project, reader.project())
            && let Some(bytes) = indexed_range(slot, reader, local_id)
            && let Some(count) = slot.extract_count(project, document)
        {
            return Ok(Region {
                bytes,
                owner: Some(hit(owner, path, count)),
            });
        }
    }
    #[cfg(test)]
    LOCATE_FALLBACKS.set(LOCATE_FALLBACKS.get() + 1);
    let parsed = match readback.and_then(|snapshot| snapshot.document(source)) {
        Some(parsed) => parsed,
        None => authored::parse_document(source)?,
    };
    let mut ordinal = 0;
    let owner = visit_details(
        project,
        |candidate_kind, candidate_id, name, count, _, _| {
            if candidate_kind == kind && candidate_id == id {
                return Err(Hit {
                    kind: candidate_kind,
                    id,
                    path: path.into(),
                    name: name.into(),
                    affected_placements: count.owner,
                });
            }
            ordinal += 1;
            Ok(())
        },
    )
    .err()
    .ok_or_else(missing)?;
    let start = visit_details(&parsed.project, |local_kind, local_id, name, _, _, _| {
        if ordinal == 0 {
            return Err(if owner.kind == local_kind && owner.name == name {
                source_start(&parsed, local_id)
            } else {
                None
            });
        }
        ordinal -= 1;
        Ok(())
    })
    .err()
    .flatten()
    .ok_or_else(missing)?;
    let bytes = block(&parsed.source.blocks, start).ok_or_else(missing)?;
    Ok(Region {
        bytes,
        owner: Some(owner),
    })
}

struct EditRegion {
    bytes: Range<usize>,
    id: u64,
    slot: Slot,
}

/// Replacements need only the owner identity and bytes. The matching ordinal
/// can supply both without binding the document or counting its clip uses.
fn locate_for_edit(
    project: &Project,
    source: &str,
    path: &str,
    readback: Option<&authored::OwnedEditSession>,
    session: Option<&ClipSession>,
) -> Result<EditRegion, Issue> {
    let (kind, id) = target_key(path).ok_or_else(missing)?;
    let slot = Slot::find(project, kind, id, session).ok_or_else(missing)?;
    if let Some(reader) = matching_source(readback, source)
        && let Some((_, local_id)) = matching_target(slot, project, reader.project())
        && let Some(bytes) = indexed_range(slot, reader, local_id)
    {
        return Ok(EditRegion { bytes, id, slot });
    }
    #[cfg(test)]
    LOCATE_FALLBACKS.set(LOCATE_FALLBACKS.get() + 1);
    let parsed = authored::parse_document(source)?;
    let (_, local_id) = matching_target(slot, project, &parsed.project).ok_or_else(missing)?;
    let start = source_start(&parsed, local_id).ok_or_else(missing)?;
    let bytes = block(&parsed.source.blocks, start).ok_or_else(missing)?;
    Ok(EditRegion { bytes, id, slot })
}

fn indexed_range(
    slot: Slot,
    reader: &authored::OwnedEditSession,
    local_id: u64,
) -> Option<Range<usize>> {
    if let Slot::Placement(row, slot) = slot
        && matches!(
            reader
                .project()
                .tracks
                .get(row)?
                .placements
                .get(slot)?
                .content,
            PlacedContent::Shared(_)
        )
    {
        // The reader treats a shared use as a header. Its indented source,
        // if present, stays outside a placement-header replacement.
        let span = reader.placement_header(row, slot)?.span;
        return Some(span.start()..span.end());
    }
    reader.subtree_range(local_id)
}

fn matching_source<'a>(
    reader: Option<&'a authored::OwnedEditSession>,
    source: &str,
) -> Option<&'a authored::OwnedEditSession> {
    reader.filter(|r| std::ptr::eq(r.text(), source) || r.text() == source)
}

fn matching_target<'a>(
    slot: Slot,
    project: &'a Project,
    parsed: &Project,
) -> Option<(Target<'a>, u64)> {
    let live = slot.target(project)?;
    let local = slot.target(parsed)?;
    (live.name == local.name).then_some((live, local.id))
}

fn hit(owner: Target<'_>, path: &str, count: usize) -> Hit {
    Hit {
        kind: owner.kind,
        id: owner.id,
        path: path.into(),
        name: owner.name.into(),
        affected_placements: count,
    }
}

fn missing() -> Issue {
    Issue::refusal(
        "clip.target",
        "Read project_get and use the current typed ID.",
    )
}

fn target_key(path: &str) -> Option<(&str, u64)> {
    let (kind, id) = path.split_once(':')?;
    // Accept the exact decimal spelling emitted by the target list.
    if (id.len() > 1 && id.starts_with('0')) || !id.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((kind, id.parse().ok()?))
}

pub(super) fn replacement_in_session(
    document: &ClipDocument,
    source: &str,
    path: &str,
    text: &str,
) -> Result<(Candidate, Range<usize>), Issue> {
    if path == "project" {
        return Candidate::parse_edit(text.into(), &document.project)
            .map(|candidate| (candidate, 0..source.len()));
    }
    let readback = document.session.as_ref().and_then(|s| s.readback(source));
    let region = locate_for_edit(
        &document.project,
        source,
        path,
        readback,
        document.session.as_ref(),
    )?;
    let original = region.bytes.clone();
    let patch = replace_region(source, original.clone(), text)?;
    let candidate = Candidate::parse_edit_in_session(
        patch,
        document,
        source,
        |reader, owner| {
            let anchor =
                region.anchor(reader.project(), |id| Some(reader.line_span(id)?.start()))?;
            let slot = match (owner, region.slot) {
                (authored::EditOwner::Track(row), Slot::Placement(target, slot))
                    if target == row =>
                {
                    Some(slot)
                }
                _ => None,
            };
            Some((anchor, slot))
        },
        |parsed| region.anchor_in(parsed).map(Some),
    )?;
    Ok((candidate, original))
}

/// Insert one or more top-level DSL declarations (`@preset`, `@clip`, `@track`,
/// `@bus`, `@section`, `@group`, `@master`) at end of file or immediately after
/// a named top-level target, returning the reconciled candidate and every newly
/// allocated target hit.
pub(super) fn insert_in_session(
    document: &ClipDocument,
    source: &str,
    after: Option<&str>,
    dsl: &str,
) -> Result<(Candidate, Vec<Hit>), Issue> {
    let snippet = dsl.trim();
    if snippet.is_empty() {
        return Err(Issue::refusal(
            "clip.scope",
            "Pass one or more top-level DSL blocks (starting with @preset, @clip, @track, @bus, @section, @group, or @master).",
        ));
    }
    let first_non_comment = snippet
        .lines()
        .map(str::trim_end)
        .find(|line| !line.trim().is_empty() && !line.trim_start().starts_with("//"));
    let Some(header) = first_non_comment else {
        return Err(Issue::refusal(
            "clip.scope",
            "Insert snippet must contain at least one top-level declaration.",
        ));
    };
    if !header.starts_with('@') {
        return Err(Issue::refusal(
            "clip.scope",
            "Top-level declarations in project_insert must start at column 0 with '@'.",
        ));
    }
    let insert_at = if let Some(after_path) = after {
        let readback = document.session.as_ref().and_then(|s| s.readback(source));
        let region = locate_for_edit(
            &document.project,
            source,
            after_path,
            readback,
            document.session.as_ref(),
        )?;
        let at_col_zero =
            region.bytes.start == 0 || source.as_bytes()[region.bytes.start - 1] == b'\n';
        if !at_col_zero {
            return Err(Issue::refusal(
                "clip.scope",
                "The 'after' anchor must be a top-level declaration (track, clip, preset, bus, or master).",
            ));
        }
        region.bytes.end
    } else {
        source.len()
    };

    let mut next_source = String::with_capacity(source.len() + snippet.len() + 4);
    let head = source[..insert_at].trim_end_matches('\n');
    let tail = &source[insert_at..];
    next_source.push_str(head);
    if !head.is_empty() {
        next_source.push_str("\n\n");
    }
    next_source.push_str(snippet);
    if tail.trim().is_empty() {
        next_source.push('\n');
    } else {
        next_source.push_str("\n\n");
        next_source.push_str(tail.trim_start_matches('\n'));
    }

    let candidate = Candidate::parse_edit(next_source, &document.project)?;
    let mut existing = std::collections::HashSet::new();
    let _ = visit(&document.project, |hit| {
        existing.insert((hit.kind, hit.id));
        Ok::<(), ()>(())
    });
    let mut created = Vec::new();
    let _ = visit(&candidate.document.project, |hit| {
        if !existing.contains(&(hit.kind, hit.id)) {
            created.push(hit);
        }
        Ok::<(), ()>(())
    });
    Ok((candidate, created))
}

fn replace_region(
    source: &str,
    bytes: Range<usize>,
    text: &str,
) -> Result<crate::state::clip_document::SourcePatch, Issue> {
    let start = bytes.start;
    let prefix = &source[..start];
    let indent = prefix.rsplit_once('\n').map_or(prefix, |(_, tail)| tail);
    let text = text.trim();
    if text.is_empty()
        || text.lines().skip(1).any(|s| {
            !s.trim().is_empty()
                && (!s.starts_with(indent) || !s[indent.len()..].starts_with([' ', '\t']))
        })
    {
        return Err(Issue::refusal(
            "clip.scope",
            "Replace one declaration with its indented children. Use project for structural edits.",
        ));
    }
    crate::state::clip_document::SourcePatch::new(source, vec![(bytes, text.to_owned())])
        .ok_or_else(|| Issue::refusal("clip.scope", "Replacement exceeds the source limit."))
}

impl EditRegion {
    // Check the exact first byte so the ordinal cannot anchor a different
    // owner when the replacement changes the source structure.
    fn anchor(
        &self,
        project: &Project,
        start: impl FnOnce(u64) -> Option<usize>,
    ) -> Option<authored::IdentityAnchor> {
        let replacement = self.slot.target(project)?;
        if start(replacement.id)? != self.bytes.start {
            return None;
        }
        Some(self.slot.anchor(self.id, replacement.id))
    }

    fn anchor_in(
        &self,
        parsed: &authored::Document<'_>,
    ) -> Result<authored::IdentityAnchor, Issue> {
        self.anchor(&parsed.project, |id| source_start(parsed, id))
            .ok_or_else(|| {
                Issue::refusal(
                    "clip.scope",
                    "The replacement must keep the same kind of owner.",
                )
            })
    }
}

#[test]
fn target_lookup_keeps_live_ids_and_exact_paths() {
    let source = "@clip c | length: 1q\n@track Keys\n  clip: c [0 - 1]\n";
    let mut live = authored::parse(source).unwrap();
    let track = authored::TrackId(700);
    live.tracks[0].make_mut().id = track;
    let region = locate_detached(&live, source, "track:700", None).unwrap();
    assert_eq!(&source[region.bytes], "@track Keys\n  clip: c [0 - 1]");
    let owner = region.owner.unwrap();
    assert_eq!(owner.id, track.0);
    assert_eq!(owner.path, "track:700");
    assert_eq!(owner.affected_placements, 1);
    for path in ["track:0700", "track:+700", "clip:700", "track:701"] {
        assert_eq!(
            locate_detached(&live, source, path, None)
                .err()
                .unwrap()
                .code,
            "clip.target"
        );
    }
}

#[test]
fn indexed_targets_keep_exact_subtree_boundaries_and_live_id_counts() {
    let source = concat!(
        "// Preamble 🎼\r\n",
        "@track unrelated\r\n  clip: shared [0 - 1]\r\n",
        "@track Keys // row\r\n",
        "  clip: shared [0 - 1], name: first // standalone use\r\n",
        "  @pattern \"Inside 🎹\" [1 - 2], name: second // inline\r\n",
        "    - \"Inline part\" | preset: p // instrument\r\n",
        "      D4 q // tail\r\n",
        "@clip shared // standalone\r\n  - voice | preset: p\r\n    C4 q // tail\r\n",
        "@preset p | source: builtin\r\n",
    );
    let reader = authored::OwnedEditSession::open(source, Default::default()).unwrap();
    let mut live = reader.project().clone();
    let clip = live.clips[0].make_mut();
    clip.id = authored::ClipId(700);
    let ClipContent::Instrument(body) = &mut clip.content else {
        panic!("expected instruments");
    };
    body.instruments[0].id = authored::InstrumentId(701);
    for track in &mut live.tracks {
        let placement = &mut track.make_mut().placements[0];
        let PlacedContent::Shared(reference) = &mut placement.content else {
            panic!("expected shared clip");
        };
        reference.id = Some(authored::ClipId(700));
    }
    let track = live.tracks[1].make_mut();
    track.id = authored::TrackId(702);
    track.placements[0].id = authored::PlacementId(703);
    track.placements[1].id = authored::PlacementId(704);
    let PlacedContent::Inline(clip) = &mut track.placements[1].content else {
        panic!("expected inline clip");
    };
    let clip = clip.make_mut();
    clip.id = authored::ClipId(705);
    let ClipContent::Instrument(body) = &mut clip.content else {
        panic!("expected instruments");
    };
    body.instruments[0].id = authored::InstrumentId(706);

    let target_clip = "@pattern \"Inside 🎹\" [1 - 2], name: second // inline\r\n    - \"Inline part\" | preset: p // instrument\r\n      D4 q";
    let track_text = format!(
        "@track Keys // row\r\n  clip: shared [0 - 1], name: first // standalone use\r\n  {target_clip}"
    );
    for (path, count, text) in [
        ("track:702", 2, track_text.as_str()),
        ("placement:703", 1, "clip: shared [0 - 1], name: first"),
        ("placement:704", 1, target_clip),
        ("clip:705", 1, target_clip),
        (
            "instrument:706",
            1,
            "- \"Inline part\" | preset: p // instrument\r\n      D4 q",
        ),
        (
            "clip:700",
            2,
            "@clip shared // standalone\r\n  - voice | preset: p\r\n    C4 q",
        ),
        ("instrument:701", 2, "- voice | preset: p\r\n    C4 q"),
    ] {
        let old = locate_detached(&live, source, path, None).unwrap();
        let fallbacks = LOCATE_FALLBACKS.get();
        let extracted = locate_detached(&live, source, path, Some(&reader)).unwrap();
        let edited = locate_for_edit(&live, source, path, Some(&reader), None).unwrap();
        assert_eq!(LOCATE_FALLBACKS.get(), fallbacks);
        assert_eq!(extracted.bytes, old.bytes);
        assert_eq!(edited.bytes, extracted.bytes);
        assert_eq!(&source[extracted.bytes], text);
        let owner = extracted.owner.unwrap();
        assert_eq!(owner.affected_placements, count);
        assert_eq!(
            serde_json::to_value(owner).unwrap(),
            serde_json::to_value(old.owner.unwrap()).unwrap()
        );
        assert_eq!(edited.id, target_key(path).unwrap().1);
    }
    let fallbacks = LOCATE_FALLBACKS.get();
    for path in ["clip:0700", "track:+702", "placement:700", "instrument:707"] {
        assert_eq!(
            locate_detached(&live, source, path, Some(&reader))
                .err()
                .unwrap()
                .code,
            "clip.target"
        );
    }
    assert_eq!(LOCATE_FALLBACKS.get(), fallbacks);
    let changed = source.replace("Preamble", "Detached");
    assert_eq!(changed.len(), source.len());
    let detached = locate_detached(&live, &changed, "track:702", Some(&reader)).unwrap();
    assert_eq!(LOCATE_FALLBACKS.get(), fallbacks + 1);
    assert_eq!(&changed[detached.bytes], track_text);
}

#[test]
fn installed_clip_extraction_counts_placements_only_in_referencing_rows() {
    use crate::state::clip_document::inspection::{CLIP_USE_SCANS, INDEX_BUILDS};
    let source = concat!(
        "@preset p | source: builtin, plugin: \"builtin.open_synth\"\n",
        "@clip shared\n  - voice | preset: p\n    C4 q\n",
        "@clip other\n  - voice | preset: p\n    E4 q\n",
        "@track refs\n",
        "  clip: shared [0 - 1]\n",
        "  clip: shared [1 - 2], mute\n",
        "  @clip inline [2 - 3]\n    - voice | preset: p\n      D4 q\n",
        "@track other\n  clip: other [0 - 1]\n",
    );
    let candidate = Candidate::parse(source.to_owned()).unwrap();
    let document = &candidate.document;
    let project = &document.project;
    let session = document.session.as_ref().unwrap();
    let reader = session.readback(source).unwrap();
    let clip = &project.clips[0];
    let ClipContent::Instrument(body) = &clip.content else {
        panic!("expected instruments");
    };
    let PlacedContent::Inline(inline) = &project.tracks[0].placements[2].content else {
        panic!("expected inline clip");
    };
    let builds = INDEX_BUILDS.get();
    for (path, count) in [
        (format!("clip:{}", clip.id.0), 2),
        (format!("instrument:{}", body.instruments[0].id.0), 2),
        (format!("clip:{}", inline.id.0), 1),
    ] {
        let scans = CLIP_USE_SCANS.get();
        let indexed = locate(document, source, &path).unwrap();
        assert_eq!(CLIP_USE_SCANS.get(), scans);
        assert_eq!(indexed.owner.unwrap().affected_placements, count);
        let detached = locate_detached(project, source, &path, Some(reader)).unwrap();
        assert_eq!(CLIP_USE_SCANS.get(), scans + 1);
        assert_eq!(detached.owner.unwrap().affected_placements, count);
    }
    assert_eq!(INDEX_BUILDS.get(), builds);
}

#[test]
fn mixer_extract_and_edit_use_the_exact_indexed_subtree() {
    use crate::state::clip_document::inspection::DETAIL_WALKS;
    let source = concat!(
        "@preset p | source: vst3, plugin: \"test.fake.two_bus_unity\"\r\n",
        "  effects:\r\n",
        "    out(2):\r\n",
        "      - compression: ratio=2:1 // preset comment\r\n",
        "@bus aux\r\n",
        "  effects:\r\n",
        "    - compression: ratio=3:1 // bus comment\r\n",
        "@master\r\n",
        "  effects:\r\n",
        "    - limiter: ceiling=-1dB // master comment\r\n",
        "@clip shared\r\n",
        "  - a | preset: p\r\n    C4 q\r\n",
        "  - b | preset: p\r\n    G4 q\r\n",
        "@track row\r\n",
        "  clip: shared [0 - 1]\r\n",
        "  clip: shared [1 - 2], mute\r\n",
        "  @clip inline [2 - 3]\r\n",
        "    - c | preset: p\r\n      E4 q\r\n",
    );
    let reader = authored::OwnedEditSession::open(source, Default::default()).unwrap();
    let mut live = reader.project().clone();
    live.presets[0].make_mut().id = authored::PresetId(700);
    live.buses[0].make_mut().id = authored::BusId(701);
    live.presets[0].make_mut().effects[0].chain[0].id = authored::EffectId(702);
    live.buses[0].make_mut().effects[0].id = authored::EffectId(703);
    live.master.as_mut().unwrap().effects[0].id = authored::EffectId(704);
    let mut document = Candidate::parse(source.into()).unwrap().document;
    document.project = live.clone();
    let snapshot = document.clone();
    for (path, count, expected) in [
        (
            "preset:700",
            3,
            "@preset p | source: vst3, plugin: \"test.fake.two_bus_unity\"\r\n  effects:\r\n    out(2):\r\n      - compression: ratio=2:1",
        ),
        (
            "bus:701",
            0,
            "@bus aux\r\n  effects:\r\n    - compression: ratio=3:1",
        ),
        ("effect:702", 3, "- compression: ratio=2:1"),
        ("effect:703", 0, "- compression: ratio=3:1"),
        ("effect:704", 0, "- limiter: ceiling=-1dB"),
    ] {
        let cold = locate_detached(&live, source, path, None).unwrap();
        let fallbacks = LOCATE_FALLBACKS.get();
        let walks = DETAIL_WALKS.get();
        let extracted = locate(&snapshot, source, path).unwrap();
        let edited = locate_for_edit(&live, source, path, Some(&reader), None).unwrap();
        assert_eq!(LOCATE_FALLBACKS.get(), fallbacks, "{path}");
        // Preset extraction builds the index once. Reading the installed
        // document thereafter uses the same allocation as the captured copy.
        assert_eq!(
            DETAIL_WALKS.get(),
            walks + usize::from(path == "preset:700"),
            "{path}"
        );
        assert!(std::ptr::eq(
            snapshot.inspection_targets().rows(),
            document.inspection_targets().rows()
        ));
        assert_eq!(extracted.bytes, cold.bytes, "{path}");
        assert_eq!(edited.bytes, extracted.bytes, "{path}");
        assert_eq!(&source[extracted.bytes], expected, "{path}");
        let owner = extracted.owner.unwrap();
        assert_eq!(owner.affected_placements, count, "{path}");
        assert_eq!(
            serde_json::to_value(owner).unwrap(),
            serde_json::to_value(cold.owner.unwrap()).unwrap(),
            "{path}"
        );
    }
    let different = source.replace("preset comment", "stale snapshot");
    let before = LOCATE_FALLBACKS.get();
    let detached = locate_detached(&live, &different, "effect:702", Some(&reader)).unwrap();
    assert_eq!(LOCATE_FALLBACKS.get(), before + 1);
    assert_eq!(&different[detached.bytes], "- compression: ratio=2:1");
    assert_eq!(detached.owner.unwrap().affected_placements, 3);
    let edited = Candidate::parse_edit(
        source.replace("  clip: shared [1 - 2], mute\r\n", ""),
        &document.project,
    )
    .unwrap()
    .document;
    let preset = edited.project.presets[0].id;
    assert_eq!(
        edited.inspection_targets().preset_owner_uses(0, preset),
        Some(2)
    );
    assert_eq!(
        document
            .inspection_targets()
            .preset_owner_uses(0, authored::PresetId(700)),
        Some(3)
    );
}

#[test]
fn agent_splices_share_the_editor_receipt_for_a_track_and_an_instrument() {
    use crate::state::clip_document::EditSource;
    use crate::{commands, state::AppState};
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::new();
    let mut inner = state.lock_inner();
    inner.audio.set_automatic_preload(false);
    let text = format!(
        concat!(
            "// {}\n",
            "@preset p | source: builtin, plugin: \"builtin.open_synth\"\n",
            "@clip c\n  - v | preset: p\n    C4 q\n",
            "@track row\n  clip: c [0 - 1]\n",
            "@track inline\n  @clip take [0 - 1], name: inside\n    - v | preset: p\n      C4 q\n",
        ),
        "🎹".repeat(4096),
    );
    commands::install_clip_project(
        &mut inner,
        dir.path().join("Local.ocp"),
        Candidate::parse(text).unwrap(),
        true,
    )
    .unwrap();
    let current = inner.authored.as_ref().unwrap();
    let source = EditSource::capture(&inner);
    let p = &current.project;
    let ClipContent::Instrument(content) = &p.clips[0].content else {
        panic!("instrument fixture")
    };
    let PlacedContent::Inline(inline) = &p.tracks[1].placements[0].content else {
        panic!("inline clip fixture")
    };
    let ClipContent::Instrument(inline_content) = &inline.content else {
        panic!("inline instrument fixture")
    };
    let row = &p.tracks[0];
    let reader = current.session.as_ref().unwrap().readback(&source).unwrap();
    assert!(std::ptr::eq(reader.text(), &*source));
    let mut detached = current.clone();
    detached.session = None;
    for (key, replacement) in [
        (
            format!("instrument:{}", content.instruments[0].id.0),
            "- v | preset: p\n    D4 q",
        ),
        (
            format!("clip:{}", p.clips[0].id.0),
            "@clip c\n  - v | preset: p\n    D4 q",
        ),
        (
            format!("placement:{}", row.placements[0].id.0),
            "clip: c [1 - 2]",
        ),
        (
            format!("track:{}", row.id.0),
            "@track row\n  clip: c [1 - 2]",
        ),
        (
            format!("clip:{}", inline.id.0),
            "@clip take [0 - 1], name: inside\n    - v | preset: p\n      D4 q",
        ),
        (
            format!("instrument:{}", inline_content.instruments[0].id.0),
            "- v | preset: p\n      D4 q",
        ),
    ] {
        let work = oc_dsl::probe::scope();
        let (next, before) = replacement_in_session(current, &source, &key, replacement).unwrap();
        assert!(
            next.document.local_edit_from(current).is_some(),
            "{key} {:?}",
            work.counts()
        );
        assert_eq!(
            next.document.local_changes_from(current).unwrap(),
            crate::state::clip_document::changes(p, &next.document.project),
            "{key}"
        );
        assert!(work.parsed_bytes() < 512, "{key} {}", work.parsed_bytes());
        assert_eq!(work.counts().renders, 0, "{key}");
        assert_eq!(work.counts().identity_walks, 0, "{key}");
        if key.starts_with("placement:") {
            assert_eq!(work.counts().validations, 0, "{key}");
        }
        drop(work);
        let validation_work = oc_dsl::probe::scope();
        let validation =
            commands::validate_edit_in_project(&inner, replacement.into(), key.clone());
        assert!(validation.valid, "{key} {:?}", validation.errors);
        assert_eq!(validation.parsed_dsl.as_deref(), Some(next.source.as_str()));
        assert!(validation_work.parsed_bytes() < 512, "{key}");
        assert_eq!(validation_work.counts().renders, 0, "{key}");
        drop(validation_work);
        let (cold, cold_before) =
            replacement_in_session(&detached, &source, &key, replacement).unwrap();
        assert_eq!(before, cold_before);
        assert_eq!(next.source, cold.source);
        assert_eq!(next.document.project, cold.document.project);
        assert_eq!(next.prepared_score(), cold.prepared_score());
    }
}

#[test]
fn local_replacement_refusal_does_not_validate_twice() {
    let candidate = Candidate::parse(
        concat!(
            "@preset p | source: builtin, plugin: \"builtin.open_synth\"\n",
            "@clip c\n  - v | preset: p\n    C4 q\n",
            "@track row\n  clip: c [0 - 1]\n",
        )
        .into(),
    )
    .unwrap();
    let clip = &candidate.document.project.clips[0];
    let key = format!("clip:{}", clip.id.0);
    let replacement = "@clip c\n  - v | preset: missing\n    C4 q";
    let work = oc_dsl::probe::scope();
    let indexed = replacement_in_session(&candidate.document, &candidate.source, &key, replacement)
        .unwrap_err();
    assert_eq!(indexed.code, "authored.missing_preset");
    assert_eq!(
        work.counts().validations,
        usize::from(oc_dsl::probe::ENABLED)
    );
    assert_eq!(work.counts().renders, 0);
    assert_eq!(work.counts().lowerings, 0);
    drop(work);

    let mut detached = candidate.document;
    detached.session = None;
    let cold = replacement_in_session(&detached, &candidate.source, &key, replacement).unwrap_err();
    assert_eq!(indexed.code, cold.code);
    assert_eq!(indexed.span, cold.span);
    assert_eq!(indexed.message, cold.message);
}

#[test]
fn placement_rename_rechecks_group_membership() {
    let candidate = Candidate::parse(
        concat!(
            "@preset p | source: builtin, plugin: \"builtin.open_synth\"\n",
            "@clip c\n  - v | preset: p\n    C4 q\n",
            "@track row\n  clip: c [0 - 1], name: one\n  clip: c [1 - 2], name: two\n",
            "@group linked | members: [one, two], link: [move]\n",
        )
        .into(),
    )
    .unwrap();
    let placement = &candidate.document.project.tracks[0].placements[0];
    let key = format!("placement:{}", placement.id.0);
    let replacement = "clip: c [0 - 1], name: renamed";
    let indexed = replacement_in_session(&candidate.document, &candidate.source, &key, replacement)
        .unwrap_err();
    let mut detached = candidate.document;
    detached.session = None;
    let cold = replacement_in_session(&detached, &candidate.source, &key, replacement).unwrap_err();
    assert_eq!(indexed.code, cold.code);
    assert_eq!(indexed.span, cold.span);
    assert_eq!(indexed.message, cold.message);
}
