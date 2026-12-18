//! Reversible history for authored source and its session identities.
use oc_dsl::{
    authored::{ClipContent, Project},
    change::ChangeSet,
    diff::compressed,
    source_map::SourceLimits,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::HashMap, ops::Range};

mod subtrees;
use subtrees::ProjectEdit;
pub(crate) use subtrees::{same_clip, same_placement, same_position};

pub(super) const HEADER: &[u8] = b"OC-CLIP\x02";
const INVALID: &str = "Invalid clip history delta";
// Bound sparse rename and reference edits without joining distant lines.
pub(crate) const MAX_TEXT_EDITS: usize = 4096;

type Result<T> = std::result::Result<T, String>;
type Stamp = [u8; 32];

pub(super) fn check_watermark(watermark: u64) -> Result<()> {
    const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;
    // The desktop represents IDs as numbers. Leave room for every identity in one edit.
    let reserve = SourceLimits::default().max_parse_nodes as u64;
    if watermark > MAX_SAFE_INTEGER - reserve {
        return Err("Invalid clip history identity watermark".into());
    }
    Ok(())
}

fn stamp(project: &Project, source: &str) -> Stamp {
    let mut digest = Sha256::new();
    digest.update((source.len() as u64).to_le_bytes());
    digest.update(source);
    let mut id = |id: u64| digest.update(id.to_le_bytes());
    for track in &project.tracks {
        id(track.id.0);
        for placement in &track.placements {
            id(placement.id.0);
        }
    }
    for clip in project.definitions() {
        id(clip.id.0);
        match &clip.content {
            ClipContent::Instrument(clip) => {
                for part in &clip.instruments {
                    id(part.id.0);
                    for event in &part.events {
                        id(event.id.0);
                    }
                }
                for output in &clip.outputs {
                    id(output.id.0);
                }
            }
            ClipContent::Automation(clip) => {
                for point in &clip.points {
                    id(point.id.0);
                }
            }
            ClipContent::Sample(_) => {}
        }
    }
    for preset in &project.presets {
        id(preset.id.0);
        for effect in preset.effects.iter().flat_map(|group| &group.chain) {
            id(effect.id.0);
        }
    }
    for bus in &project.buses {
        id(bus.id.0);
        for effect in &bus.effects {
            id(effect.id.0);
        }
    }
    if let Some(master) = &project.master {
        for effect in &master.effects {
            id(effect.id.0);
        }
    }
    for group in &project.placement_groups {
        id(group.id.0);
    }
    // Revision and the allocation watermark can advance when the cursor moves.
    digest.finalize().into()
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct TextEdit<T> {
    start: usize,
    removed: usize,
    insert: T,
}

impl<'a> TextEdit<&'a str> {
    fn from_ranges(removed: Range<usize>, insert: Range<usize>, source: &'a str) -> Self {
        Self {
            start: removed.start,
            removed: removed.len(),
            insert: &source[insert],
        }
    }
}

impl<T: AsRef<str>> TextEdit<T> {
    fn apply(self, text: &mut String) -> Result<()> {
        let end = self.start.checked_add(self.removed).ok_or(INVALID)?;
        let length = text
            .len()
            .checked_sub(self.removed)
            .and_then(|n| n.checked_add(self.insert.as_ref().len()))
            .ok_or(INVALID)?;
        if text.get(self.start..end).is_none()
            || length > SourceLimits::default().document.max_encoded_bytes
        {
            return Err(INVALID.into());
        }
        text.replace_range(self.start..end, self.insert.as_ref());
        Ok(())
    }
}

fn trim_changed(old: &str, new: &str) -> (Range<usize>, Range<usize>) {
    let shared = old
        .bytes()
        .zip(new.bytes())
        .take_while(|(a, b)| a == b)
        .count();
    let start = old.floor_char_boundary(shared);
    let mut tail = old[start..]
        .bytes()
        .rev()
        .zip(new[start..].bytes().rev())
        .take_while(|(a, b)| a == b)
        .count();
    while !old.is_char_boundary(old.len() - tail) || !new.is_char_boundary(new.len() - tail) {
        tail -= 1;
    }
    (start..old.len() - tail, start..new.len() - tail)
}

fn next_matching_line(text: &str, line: &str) -> Option<usize> {
    const LINE_LOOKAHEAD: usize = 16;
    if line.is_empty() {
        return None;
    }
    let mut offset = 0;
    text.split_inclusive('\n')
        .take(LINE_LOOKAHEAD + 1)
        .map(|next| {
            let start = offset;
            offset += next.len();
            (start, next)
        })
        .skip(1)
        .find_map(|(start, next)| (next == line).then_some(start))
}

struct LineOffsets<'a>(HashMap<&'a str, Vec<usize>>);

impl<'a> LineOffsets<'a> {
    fn index(text: &'a str, start: usize, end: usize) -> Self {
        const MAX_INDEXED_LINES: usize = 65_536;
        let mut lines = HashMap::<_, Vec<_>>::new();
        let mut offset = start;
        for line in text[start..end]
            .split_inclusive('\n')
            .take(MAX_INDEXED_LINES)
        {
            lines.entry(line).or_default().push(offset);
            offset += line.len();
        }
        Self(lines)
    }

    fn skip_to(&self, line: &str, from: usize) -> Option<usize> {
        let matches = self.0.get(line)?;
        matches
            .get(matches.partition_point(|offset| *offset <= from))
            .map(|offset| *offset - from)
    }
}

fn distant_alignment(
    old: &LineOffsets<'_>,
    new: &LineOffsets<'_>,
    from: usize,
    to: usize,
    a: &str,
    b: &str,
) -> (usize, usize) {
    match (old.skip_to(b, from), new.skip_to(a, to)) {
        (Some(removed), Some(added)) if added < removed => (0, added),
        (Some(removed), _) => (removed, 0),
        (None, Some(added)) => (0, added),
        (None, None) => (a.len(), b.len()),
    }
}

/// Aligned UTF-8 byte ranges in both sources. Unlisted spans are identical.
pub(crate) fn source_edits(old: &str, new: &str) -> Vec<(Range<usize>, Range<usize>)> {
    let (before, after) = trim_changed(old, new);
    let broad_cost = before.len() + after.len();
    if broad_cost == 0 {
        return Vec::new();
    }
    if broad_cost <= 64 {
        return vec![(before, after)];
    }
    // Match whole lines on both sides even when the shared text ends midline.
    let start = old[..before.start].rfind('\n').map_or(0, |index| index + 1);
    let suffix = &old[before.end..];
    let through_line = suffix.find('\n').map_or(suffix.len(), |index| index + 1);
    let (old_end, new_end) = (before.end + through_line, after.end + through_line);
    let mut changes = Vec::new();
    let mut cost: usize = 0;
    let (mut from, mut to) = (start, start);
    let mut offsets = None;
    while from < old_end || to < new_end {
        let left = &old[from..old_end];
        let right = &new[to..new_end];
        let a = left.split_inclusive('\n').next().unwrap_or("");
        let b = right.split_inclusive('\n').next().unwrap_or("");
        let (removed, added) = if a == b {
            from += a.len();
            to += b.len();
            continue;
        } else if let Some(skip) = next_matching_line(left, b) {
            (&left[..skip], "")
        } else if let Some(skip) = next_matching_line(right, a) {
            ("", &right[..skip])
        } else if a.is_empty() || b.is_empty() {
            (left, right)
        } else {
            // A long insertion or move can put the next matching line beyond
            // the local scan. Index once, sharing line text with the input.
            let (old, new) = offsets.get_or_insert_with(|| {
                (
                    LineOffsets::index(old, from, old_end),
                    LineOffsets::index(new, to, new_end),
                )
            });
            let (remove, add) = distant_alignment(old, new, from, to, a, b);
            (&left[..remove], &right[..add])
        };
        let (old_span, new_span) = trim_changed(removed, added);
        cost = cost.saturating_add(old_span.len() + new_span.len() + 64);
        if cost >= broad_cost || changes.len() == MAX_TEXT_EDITS {
            return vec![(before, after)];
        }
        changes.push((
            from + old_span.start..from + old_span.end,
            to + new_span.start..to + new_span.end,
        ));
        from += removed.len();
        to += added.len();
    }
    changes
}

fn apply_text(edits: Vec<TextEdit<impl AsRef<str>>>, source: &mut String) -> Result<()> {
    if edits.len() > MAX_TEXT_EDITS {
        return Err(INVALID.into());
    }
    if edits.len() == 1 {
        return edits
            .into_iter()
            .next()
            .expect("one source edit")
            .apply(source);
    }
    let mut cursor = 0;
    let mut length = source.len();
    for edit in &edits {
        let end = edit.start.checked_add(edit.removed).ok_or(INVALID)?;
        if edit.start < cursor || source.get(edit.start..end).is_none() {
            return Err(INVALID.into());
        }
        length = length
            .checked_sub(edit.removed)
            .and_then(|n| n.checked_add(edit.insert.as_ref().len()))
            .ok_or(INVALID)?;
        cursor = end;
    }
    if length > SourceLimits::default().document.max_encoded_bytes {
        return Err(INVALID.into());
    }
    if edits.is_empty() {
        return Ok(());
    }
    let mut text = String::with_capacity(length);
    cursor = 0;
    for edit in edits {
        text.push_str(&source[cursor..edit.start]);
        text.push_str(edit.insert.as_ref());
        cursor = edit.start + edit.removed;
    }
    text.push_str(&source[cursor..]);
    *source = text;
    Ok(())
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Delta<T> {
    from: Stamp,
    to: Stamp,
    text: Vec<TextEdit<T>>,
    project: ProjectEdit,
    description: ChangeSet,
}

fn limits() -> compressed::CodecLimits {
    let mut limits = SourceLimits::default().document;
    limits.max_encoded_bytes -= HEADER.len();
    limits
}
fn encode(delta: &Delta<impl Serialize>) -> Result<Vec<u8>> {
    let data = compressed::encode_value(delta, limits()).map_err(|reason| reason.to_string())?;
    let mut encoded = Vec::with_capacity(HEADER.len() + data.len());
    encoded.extend_from_slice(HEADER);
    encoded.extend(data);
    Ok(encoded)
}

fn decode(bytes: &[u8]) -> Result<Delta<String>> {
    let delta: Delta<String> =
        compressed::decode_value(bytes.strip_prefix(HEADER).ok_or(INVALID)?, limits())
            .map_err(|reason| reason.to_string())?;
    delta.project.validate_watermark()?;
    Ok(delta)
}

pub(super) fn pair(old: (&Project, &str), new: (&Project, &str)) -> Result<(Vec<u8>, Vec<u8>)> {
    let (a, before) = old;
    let (b, after) = new;
    let ranges = source_edits(before, after);
    let forward = ranges
        .iter()
        .cloned()
        .map(|(a, b)| TextEdit::from_ranges(a, b, after))
        .collect();
    let inverse = ranges
        .into_iter()
        .map(|(a, b)| TextEdit::from_ranges(b, a, before))
        .collect();
    let from = stamp(a, before);
    let to = stamp(b, after);
    let encode_direction = |from, to, text, a, b| {
        encode(&Delta {
            from,
            to,
            text,
            project: ProjectEdit::between(a, b),
            description: super::changes(a, b),
        })
    };
    Ok((
        encode_direction(from, to, forward, a, b)?,
        encode_direction(to, from, inverse, b, a)?,
    ))
}

pub(super) fn inverse(current: (&Project, &str), previous: (&Project, &str)) -> Result<Vec<u8>> {
    let (a, before) = current;
    let (b, after) = previous;
    let text = source_edits(before, after)
        .into_iter()
        .map(|(a, b)| TextEdit::from_ranges(a, b, after))
        .collect();
    encode(&Delta {
        from: stamp(a, before),
        to: stamp(b, after),
        text,
        project: ProjectEdit::between(a, b),
        description: ChangeSet {
            changes: Vec::new(),
            more: 0,
        },
    })
}

pub(super) fn describe(bytes: &[u8]) -> Option<ChangeSet> {
    #[derive(Deserialize)]
    struct Description {
        description: ChangeSet,
    }
    let stored: Description =
        compressed::decode_value(bytes.strip_prefix(HEADER)?, limits()).ok()?;
    Some(stored.description)
}

pub(super) fn apply(bytes: &[u8], project: &mut Project, source: &mut String) -> Result<()> {
    let delta = decode(bytes)?;
    if delta.from != stamp(project, source) {
        return Err("Clip history base changed".into());
    }
    apply_text(delta.text, source)?;
    delta.project.apply(project)?;
    if delta.to != stamp(project, source) {
        return Err(INVALID.into());
    }
    Ok(())
}

pub(super) fn verify_result(bytes: &[u8], project: &Project, source: &str) -> Result<()> {
    if decode(bytes)?.to != stamp(project, source) {
        return Err("Clip history checkpoint disagrees with its edit".into());
    }
    Ok(())
}

#[test]
fn renaming_shared_references_keeps_intervening_source_out_of_history() {
    let before = format!("clip: short [0 - 1]\n// {}\n", "x".repeat(512)).repeat(512);
    let after = before.replace("short", "longer");
    let ranges = source_edits(&before, &after);
    assert_eq!(ranges.len(), 512);
    assert!(ranges.iter().all(|(a, b)| a.len() <= 5 && b.len() <= 6));
    let edits = ranges
        .into_iter()
        .map(|(a, b)| TextEdit::from_ranges(a, b, &after))
        .collect();
    let mut text = before;
    apply_text(edits, &mut text).unwrap();
    assert_eq!(text, after);
}

#[test]
fn sparse_text_edits_keep_utf8_and_unedited_lines_out_of_both_directions() {
    let between = "// unrelated notes 🎧\r\n".repeat(500);
    let before = format!("// color 🎄\r\n{between}// end 🔙");
    let after = format!("// color 🎸\r\n{between}// ended 🔚");
    let ranges = source_edits(&before, &after);
    let forward: Vec<_> = ranges
        .iter()
        .cloned()
        .map(|(a, b)| TextEdit::from_ranges(a, b, &after))
        .collect();
    let inverse: Vec<_> = ranges
        .into_iter()
        .map(|(a, b)| TextEdit::from_ranges(b, a, &before))
        .collect();
    assert_eq!(forward.len(), 2);
    assert_eq!(inverse.len(), 2);
    let mut restored = before.clone();
    apply_text(forward, &mut restored).unwrap();
    assert_eq!(restored, after);
    apply_text(inverse, &mut restored).unwrap();
    assert_eq!(restored, before);
}

#[test]
fn source_ranges_skip_unchanged_lines_after_distant_insertions_and_deletions() {
    let common = (0..200)
        .map(|i| format!("// unchanged 🎧 line {i}\r\n"))
        .collect::<String>();
    let before = format!("// deleted 左\r\n{common}// after 音\r\n// tail 🎷\r\n");
    let after = format!("{common}// after 音\r\n// added 右\r\n// tail 🎷\r\n");
    let ranges = source_edits(&before, &after);
    assert_eq!(ranges.len(), 2);
    assert!(ranges.iter().all(|(a, b)| a.is_empty() || b.is_empty()));
    let mut restored = before.clone();
    apply_text(
        ranges
            .iter()
            .cloned()
            .map(|(a, b)| TextEdit::from_ranges(a, b, &after))
            .collect(),
        &mut restored,
    )
    .unwrap();
    assert_eq!(restored, after);
    apply_text(
        ranges
            .into_iter()
            .map(|(a, b)| TextEdit::from_ranges(b, a, &before))
            .collect(),
        &mut restored,
    )
    .unwrap();
    assert_eq!(restored, before);
    assert!(source_edits(&before, &before).is_empty());
}

#[test]
fn source_ranges_keep_distant_unchanged_blocks_out_of_insertions_and_moves() {
    let moved = (0..24)
        .map(|i| format!("// moved 🎸 {i}\r\n"))
        .collect::<String>();
    let retained = (0..400)
        .map(|i| format!("// retained 🎧 {i}\r\n"))
        .collect::<String>();
    let before = format!("{moved}{retained}// old end\r\n");
    for after in [
        format!("{retained}// new end\r\n"),
        format!("{retained}{moved}// new end\r\n"),
    ] {
        for (old, new) in [(&before, &after), (&after, &before)] {
            let edits: Vec<_> = source_edits(old, new)
                .into_iter()
                .map(|(a, b)| TextEdit::from_ranges(a, b, new))
                .collect();
            assert!(edits.iter().all(|edit| {
                !old[edit.start..edit.start + edit.removed].contains("retained")
                    && !edit.insert.contains("retained")
            }));
            let mut text = old.to_string();
            apply_text(edits, &mut text).unwrap();
            assert_eq!(&text, new);
        }
    }
}

#[cfg(test)]
fn many_events() -> Project {
    let notes = "    C4 q\n".repeat(500);
    let source = format!(
        "@preset keys | source: builtin, plugin: \"builtin.open_synth\"\n@clip line\n  - voice | preset: keys\n{notes}"
    );
    oc_dsl::authored::parse(&source).unwrap()
}

#[test]
fn clip_and_part_headers_and_distant_event_deletions_store_only_changed_subtrees() {
    use oc_dsl::authored::{Level, OutputMix};

    let before = many_events();
    let mut after = before.clone();
    after.clips[0].name = "renamed".into();
    after.clips[0].color = Some("blue".into());
    let ClipContent::Instrument(clip) = &mut after.clips[0].content else {
        unreachable!()
    };
    clip.instruments[0].main_mix = Some(OutputMix {
        gain: Some(Level::Db(-6.0)),
        ..OutputMix::default()
    });
    clip.instruments[0].events.remove(430);
    clip.instruments[0].events.remove(40);
    clip.instruments[0].events[230].channel = Some(7.try_into().unwrap());

    let mut restored = before.clone();
    for (a, b) in [(&before, &after), (&after, &before)] {
        let wire = serde_json::to_vec(&ProjectEdit::between(a, b)).unwrap();
        assert!(
            wire.len() < 2_000,
            "{} bytes to encode three events and two headers",
            wire.len()
        );
        let patch: ProjectEdit = serde_json::from_slice(&wire).unwrap();
        patch.apply(&mut restored).unwrap();
        assert!(same_clip(&restored.clips[0], &b.clips[0]));
    }
}

#[test]
fn authored_delta_refuses_an_exhausted_watermark_before_changing_content() {
    let mut old = many_events();
    let mut next = old.clone();
    next.identity_high_water = u64::MAX;
    let (forward, _) = pair((&old, "before"), (&next, "after")).unwrap();
    let mut source = "before".to_owned();
    assert_eq!(
        apply(&forward, &mut old, &mut source).unwrap_err(),
        "Invalid clip history identity watermark"
    );
    assert_eq!(source, "before");
    assert_ne!(old.identity_high_water, u64::MAX);
}
