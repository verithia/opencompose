//! Reversible history for authored source and its session identities.
use crate::state::SourceEdit;
use oc_dsl::{
    authored::{ClipContent, Project},
    change::ChangeSet,
    diff::compressed,
    source_map::SourceLimits,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::ops::Range;

mod source;
pub(crate) use source::{MAX_TEXT_EDITS, source_edits};

mod subtrees;
use subtrees::ProjectEdit;
pub(crate) use subtrees::{same_clip, same_placement, same_position};

pub(super) const HEADER: &[u8] = b"OC-CLIP\x02";
const INVALID: &str = "Invalid clip history delta";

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

#[cfg(test)]
pub(super) fn pair(old: (&Project, &str), new: (&Project, &str)) -> Result<(Vec<u8>, Vec<u8>)> {
    pair_with_ranges(old, new, &source_edits(old.1, new.1))
}

pub(super) fn pair_with_ranges(
    old: (&Project, &str),
    new: (&Project, &str),
    ranges: &[SourceEdit],
) -> Result<(Vec<u8>, Vec<u8>)> {
    let (a, before) = old;
    let (b, after) = new;
    let forward = ranges
        .iter()
        .cloned()
        .map(|(a, b)| TextEdit::from_ranges(a, b, after))
        .collect();
    let inverse = ranges
        .iter()
        .cloned()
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

pub(super) fn inverse(
    current: (&Project, &str),
    previous: (&Project, &str),
    forward_ranges: &[SourceEdit],
) -> Result<Vec<u8>> {
    let (a, before) = current;
    let (b, after) = previous;
    let text = forward_ranges
        .iter()
        .cloned()
        .map(|(old, new)| TextEdit::from_ranges(new, old, after))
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

#[cfg(test)]
fn round_trip(before: &str, after: &str, ranges: Vec<(Range<usize>, Range<usize>)>) {
    let forward = ranges
        .iter()
        .cloned()
        .map(|(a, b)| TextEdit::from_ranges(a, b, after))
        .collect();
    let inverse = ranges
        .into_iter()
        .map(|(a, b)| TextEdit::from_ranges(b, a, before))
        .collect();
    let mut text = before.to_owned();
    apply_text(forward, &mut text).unwrap();
    assert_eq!(text, after);
    apply_text(inverse, &mut text).unwrap();
    assert_eq!(text, before);
}

#[test]
fn more_separate_changes_than_the_former_cap_stay_sparse() {
    // 5,000 distant renames: one range each, none carrying the retained lines.
    let before = format!("clip: short\n// {}\n", "x".repeat(64)).repeat(5_000);
    let after = before.replace("short", "longer");
    let ranges = source_edits(&before, &after);
    assert_eq!(ranges.len(), 5_000);
    assert!(ranges.iter().all(|(a, b)| a.len() <= 5 && b.len() <= 6));
    round_trip(&before, &after, ranges);
}

#[test]
fn changes_beyond_the_range_table_fold_by_position_and_still_apply() {
    // 40,000 separate renames exceed the table. Neighbours fold within a
    // bounded number of position bins instead of replacing the whole source.
    let before = format!("clip: short\n// {}\n", "x".repeat(24)).repeat(40_000);
    let after = before.replace("short", "longer");
    let ranges = source_edits(&before, &after);
    assert!(ranges.len() <= MAX_TEXT_EDITS);
    assert!(ranges.len() > MAX_TEXT_EDITS / 2);
    let sent: usize = ranges.iter().map(|(_, b)| b.len()).sum();
    assert!(sent < after.len() / 2, "sent {sent} of {}", after.len());
    assert!(ranges.windows(2).all(|w| w[0].0.end <= w[1].0.start));
    round_trip(&before, &after, ranges);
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
fn distant_replacements_keep_the_middle_of_a_long_line_out_of_history() {
    let retained = "🎧".repeat(512 * 1024);
    let before = format!("// 🎄{retained}🔙\r\n");
    let after = format!("// 🎸{retained}🔚\r\n");
    let ranges = source_edits(&before, &after);
    assert_eq!(ranges.len(), 2);
    assert!(ranges.iter().all(|(a, b)| a.len() == 4 && b.len() == 4));
    round_trip(&before, &after, ranges);
}

#[test]
fn distant_insertions_align_beyond_the_first_bounded_line_index() {
    let head = (0..66_000)
        .map(|i| format!("// retained {i}\n"))
        .collect::<String>();
    let middle = (0..2_000)
        .map(|i| format!("// middle {i}\n"))
        .collect::<String>();
    let inserted = (0..24)
        .map(|i| format!("// inserted 🎸 {i}\n"))
        .collect::<String>();
    let before = format!("// start A\n{head}{middle}// end A\n");
    let after = format!("// start B\n{head}{inserted}{middle}// end B\n");
    for (old, new, added) in [(&before, &after, inserted.len()), (&after, &before, 0)] {
        let ranges = source_edits(old, new);
        assert_eq!(ranges.len(), 3);
        assert_eq!(
            ranges.iter().map(|(_, b)| b.len()).sum::<usize>(),
            added + 2
        );
        round_trip(old, new, ranges);
    }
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
    after.clips[0].make_mut().name = "renamed".into();
    after.clips[0].make_mut().color = Some("blue".into());
    let ClipContent::Instrument(clip) = &mut after.clips[0].make_mut().content else {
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
