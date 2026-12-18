//! Session IDs survive edits, parser IDs index source spans. Bridge the two
//! by declaration order, never by assuming an ID is also a line number.
use super::{ClipContent, InstrumentClip, Issue, PlacedContent, Source, target};
use crate::state::clip_document::SourcePatch;
use oc_dsl::authored::{AutomationPoint, Document, Line, parse_document};
use std::{collections::HashSet, ops::Range};

#[cfg(test)]
mod tests;

#[derive(Clone, Copy)]
pub(super) enum Change {
    Header(usize),
    Preset(usize),
    Output(usize),
    Replace(usize, usize, usize),
    Remove(usize, usize),
    Insert(usize, usize, usize),
    Append(usize, usize),
    Instrument(usize),
}

#[derive(Clone, Copy)]
pub(super) enum AnchorChange {
    Insert(usize),
    Remove(usize),
    Replace(usize, usize),
}

pub(super) enum Changes {
    Instruments(Vec<Change>),
    Sample(Vec<&'static str>),
    Automation(Vec<AnchorChange>),
}

impl Changes {
    pub(super) fn between(before: &ClipContent, after: &ClipContent) -> Result<Self, Issue> {
        match (before, after) {
            (ClipContent::Instrument(a), ClipContent::Instrument(b)) => Ok(Self::instruments(a, b)),
            (ClipContent::Sample(a), ClipContent::Sample(b)) => {
                // Only scalar edits can use this splice. The staged document
                // round-trip rejects an unrepresented change to any other field.
                let keys = [
                    ("gain", a.gain != b.gain),
                    ("speed", a.speed != b.speed),
                    ("stretch", a.stretch != b.stretch),
                    ("pitch", a.pitch != b.pitch),
                    ("reverse", a.reverse != b.reverse),
                    ("keep_pitch", a.keep_pitch != b.keep_pitch),
                    ("invert", a.invert != b.invert),
                    ("source_tempo", a.source_tempo != b.source_tempo),
                    ("tempo_follow", a.tempo_follow != b.tempo_follow),
                    ("formant", a.formant != b.formant),
                    (
                        "preserve_formants",
                        a.preserve_formants != b.preserve_formants,
                    ),
                    (
                        "bypass_processing",
                        a.bypass_processing != b.bypass_processing,
                    ),
                ];
                Ok(Self::Sample(
                    keys.into_iter()
                        .filter_map(|(k, changed)| changed.then_some(k))
                        .collect(),
                ))
            }
            (ClipContent::Automation(a), ClipContent::Automation(b)) => {
                Ok(Self::Automation(Self::anchors(&a.points, &b.points)?))
            }
            _ => Err(target()),
        }
    }
    fn anchors(
        before: &[AutomationPoint],
        after: &[AutomationPoint],
    ) -> Result<Vec<AnchorChange>, Issue> {
        let mut changes = vec![];
        let mut old = before.iter().enumerate().peekable();
        let mut new = after.iter().enumerate().peekable();
        while let (Some(&(i, a)), Some(&(j, b))) = (old.peek(), new.peek()) {
            if a.id == b.id {
                if a != b {
                    changes.push(AnchorChange::Replace(i, j));
                }
                old.next();
                new.next();
            } else if before.len() > after.len() {
                changes.push(AnchorChange::Remove(i));
                old.next();
            } else if after.len() > before.len() {
                changes.push(AnchorChange::Insert(j));
                new.next();
            } else {
                return Err(target());
            }
        }
        changes.extend(old.map(|(i, _)| AnchorChange::Remove(i)));
        changes.extend(new.map(|(i, _)| AnchorChange::Insert(i)));
        Ok(changes)
    }

    fn instruments(before: &InstrumentClip, after: &InstrumentClip) -> Self {
        let mut changes = vec![];
        for (i, part) in after.instruments.iter().enumerate() {
            let Some(old) = before.instruments.get(i) else {
                changes.push(Change::Instrument(i));
                continue;
            };
            if old.midi_channel != part.midi_channel || old.main_mix != part.main_mix {
                changes.push(Change::Header(i));
            } else if old.preset != part.preset {
                changes.push(Change::Preset(i));
            }
            let mut remaining = part.events.iter().enumerate().peekable();
            let original_ids: HashSet<_> = old.events.iter().map(|event| event.id).collect();
            for (j, event) in old.events.iter().enumerate() {
                while let Some((k, _)) = remaining.next_if(|(_, e)| !original_ids.contains(&e.id)) {
                    changes.push(Change::Insert(i, j, k));
                }
                match remaining.next_if(|(_, e)| e.id == event.id) {
                    Some((k, next)) if next != event => changes.push(Change::Replace(i, j, k)),
                    Some(_) => {}
                    None => changes.push(Change::Remove(i, j)),
                }
            }
            changes.extend(remaining.map(|(k, _)| Change::Append(i, k)));
        }
        for (i, (old, output)) in before.outputs.iter().zip(&after.outputs).enumerate() {
            if old.mix != output.mix {
                changes.push(Change::Output(i));
            }
        }
        Self::Instruments(changes)
    }

    pub(super) fn merge(
        &self,
        source: &str,
        new: &Document<'_>,
        selection: Source,
    ) -> Result<String, Issue> {
        let old = parse_document(source)?;
        let canonical = new.source.text;
        let newline = newline(source);
        // The isolation splice compares buses before clip outputs by ordinal.
        // Put newly declared buses on both sides of that comparison. Appending
        // also leaves all original source spans and comments in place.
        let mut extended;
        let added_buses = new.project.buses.len() > old.project.buses.len();
        let source = if added_buses {
            extended = source.to_owned();
            if !extended.ends_with('\n') {
                extended.push_str(newline);
            }
            for bus in new.project.buses.iter().skip(old.project.buses.len()) {
                extended.push_str(&block(canonical, line(new, bus.id.0)?).replace('\n', newline));
                extended.push_str(newline);
            }
            extended.as_str()
        } else {
            source
        };
        let mut append = String::new();
        for p in new.project.presets.iter().skip(old.project.presets.len()) {
            append.push_str(&block(canonical, line(new, p.id.0)?).replace('\n', newline));
            append.push_str(newline);
        }
        let mut output = if old.project.clips.len() < new.project.clips.len() {
            let Source::Placement(index) = selection else {
                return Err(target());
            };
            if added_buses {
                crate::agent_tools::clips::isolate(&parse_document(source)?, new, index)?
            } else {
                crate::agent_tools::clips::isolate(&old, new, index)?
            }
        } else {
            let output = self.merge_selected(source, &old, new, selection, selection)?;
            if matches!(self, Self::Sample(_) | Self::Automation(_)) {
                return Ok(output);
            }
            output
        };
        if !append.is_empty() {
            if !output.ends_with('\n') {
                output.push_str(newline);
            }
            output.push_str(&append);
        }
        Ok(output)
    }

    pub(super) fn is_local(&self) -> bool {
        match self {
            Self::Instruments(changes) => {
                !changes.is_empty()
                    && changes.iter().all(|change| {
                        matches!(
                            change,
                            Change::Replace(..)
                                | Change::Remove(..)
                                | Change::Insert(..)
                                | Change::Append(..)
                        )
                    })
            }
            Self::Sample(keys) => !keys.is_empty(),
            Self::Automation(changes) => !changes.is_empty(),
        }
    }

    /// Bind only the selected declaration. Parser IDs for other owners
    /// never need rebinding, even after earlier insertions shift this clip.
    pub(super) fn merge_local(
        &self,
        reader: &oc_dsl::authored::OwnedEditSession,
        new: &Document<'_>,
        index: usize,
    ) -> Result<SourcePatch, Issue> {
        let clip = reader.project().clips.get(index).ok_or_else(target)?;
        let block = reader.clip_block(index).ok_or_else(target)?;
        let source = reader.text();
        let mut edits = Vec::new();
        let (updated, content) = selected(new, Source::Definition(0))?;
        let old_line = |id| {
            let at = reader.line_span(id).ok_or_else(target)?.start();
            line_at(std::slice::from_ref(&block), at)
        };
        self.collect(
            (source, reader.newline()),
            (&block, &clip.content),
            old_line,
            (updated, content),
            new,
            &mut edits,
        )?;
        SourcePatch::new(source, edits).ok_or_else(target)
    }

    fn merge_selected(
        &self,
        source: &str,
        old: &Document<'_>,
        new: &Document<'_>,
        previous: Source,
        replacement: Source,
    ) -> Result<String, Issue> {
        let mut edits = Vec::new();
        if new.project.presets.len() > old.project.presets.len() {
            crate::agent_tools::clips::copy_control_targets(old, new, &mut edits)?;
        }
        self.collect(
            (source, newline(source)),
            selected(old, previous)?,
            |id| line(old, id),
            selected(new, replacement)?,
            new,
            &mut edits,
        )?;
        Ok(patched(source, edits))
    }

    fn collect<'a>(
        &self,
        (source, newline): (&str, &str),
        (original, before): (&Line<'_>, &ClipContent),
        old_line: impl Fn(u64) -> Result<&'a Line<'a>, Issue>,
        (new_line, after): (&Line<'_>, &ClipContent),
        new: &Document<'_>,
        edits: &mut Vec<(Range<usize>, String)>,
    ) -> Result<(), Issue> {
        let canonical = new.source.text;
        if let Self::Sample(keys) = self {
            let mut additions = Vec::new();
            for &key in keys {
                let Some(updated) = new_line.property_range(key) else {
                    // The edit cleared an optional setting back to unset.
                    edits.push((
                        removal(source, original, key).ok_or_else(target)?,
                        String::new(),
                    ));
                    continue;
                };
                let value = &canonical[updated];
                if let Some(range) = original.property_range(key) {
                    edits.push((range, value.to_owned()));
                } else {
                    additions.push(format!("{key}: {value}"));
                }
            }
            if !additions.is_empty() {
                edits.push(insert_lines(source, original, &additions, newline));
            }
            return Ok(());
        }
        if let Self::Automation(changes) = self {
            let (ClipContent::Automation(before), ClipContent::Automation(after)) = (before, after)
            else {
                return Err(target());
            };
            for &change in changes {
                let patch = match change {
                    AnchorChange::Insert(index) => {
                        let next = line(new, after.points[index].id.0)?;
                        if let Some(anchor) = before.points.get(index) {
                            let following = old_line(anchor.id.0)?;
                            insert_before(source, following, next.text, newline)
                        } else {
                            insert(source, original, next.text, newline)
                        }
                    }
                    AnchorChange::Remove(index) => {
                        let previous = old_line(before.points[index].id.0)?;
                        (span(previous), String::new())
                    }
                    AnchorChange::Replace(i, j) => {
                        let previous = old_line(before.points[i].id.0)?;
                        let next = line(new, after.points[j].id.0)?;
                        (span(previous), next.text.to_owned())
                    }
                };
                edits.push(patch);
            }
            return Ok(());
        }
        let (
            Self::Instruments(changes),
            ClipContent::Instrument(before),
            ClipContent::Instrument(after),
        ) = (self, before, after)
        else {
            return Err(target());
        };
        for &change in changes {
            let patch = match change {
                Change::Instrument(i) => {
                    let child = line(new, after.instruments[i].id.0)?;
                    insert(source, original, block(canonical, child), newline)
                }
                Change::Append(i, k) => {
                    let parent = old_line(before.instruments[i].id.0)?;
                    let child = line(new, after.instruments[i].events[k].id.0)?;
                    insert(source, parent, child.text, newline)
                }
                Change::Insert(i, j, k) => {
                    let following = old_line(before.instruments[i].events[j].id.0)?;
                    let child = line(new, after.instruments[i].events[k].id.0)?;
                    insert_before(source, following, child.text, newline)
                }
                Change::Replace(i, j, k) => {
                    let prev = old_line(before.instruments[i].events[j].id.0)?;
                    let next = line(new, after.instruments[i].events[k].id.0)?;
                    (span(prev), next.text.to_owned())
                }
                Change::Remove(i, j) => {
                    let prev = old_line(before.instruments[i].events[j].id.0)?;
                    (span(prev), String::new())
                }
                Change::Preset(i) => {
                    let prev = old_line(before.instruments[i].id.0)?;
                    let next = line(new, after.instruments[i].id.0)?;
                    let from = prev.property_range("preset").ok_or_else(target)?;
                    let to = next.property_range("preset").ok_or_else(target)?;
                    (from, canonical[to].to_owned())
                }
                Change::Header(i) | Change::Output(i) => {
                    let id = |score: &InstrumentClip| {
                        if matches!(change, Change::Output(_)) {
                            score.outputs[i].id.0
                        } else {
                            score.instruments[i].id.0
                        }
                    };
                    let prev = old_line(id(before))?;
                    let next = line(new, id(after))?;
                    // Canonical headers inline properties originally written
                    // on separate lines. Keep any trailing comments there.
                    for child in &prev.children {
                        if child.text.split_once(':').is_some_and(|(key, _)| {
                            key.chars().all(|c| c.is_ascii_alphabetic() || c == '_')
                        }) {
                            edits.push((span(child), String::new()));
                        }
                    }
                    (span(prev), next.text.to_owned())
                }
            };
            edits.push(patch);
        }
        Ok(())
    }
}

fn newline(source: &str) -> &'static str {
    if source.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    }
}

/// Source bytes that hold `key: value` with one separator, or the whole
/// indented line when the property stands alone on it. The staged parse
/// rejects any result that does not read back as the edited clip.
fn removal(source: &str, line: &Line<'_>, key: &str) -> Option<Range<usize>> {
    let value = line.property_range(key)?;
    let before = source[..value.start].trim_end_matches([' ', '\t']);
    let before = before.strip_suffix(':')?.trim_end_matches([' ', '\t']);
    let start = before.strip_suffix(key).map(str::len)?;
    let prefix = source[..start].trim_end_matches([' ', '\t']);
    let rest = &source[value.end..];
    let tail = rest.len() - rest.trim_start_matches([' ', '\t']).len();
    if let Some(after) = rest[tail..].strip_prefix(',') {
        let gap = after.len() - after.trim_start_matches([' ', '\t']).len();
        return Some(start..value.end + tail + 1 + gap);
    }
    if prefix.ends_with(',') {
        return Some(prefix.len() - 1..value.end);
    }
    if prefix.ends_with('|') {
        return Some(prefix.len() - 1..value.end);
    }
    let line_start = prefix.rfind('\n').map_or(0, |n| n + 1);
    if prefix.len() != line_start {
        return None;
    }
    let rest = &rest[tail..];
    let end = if rest.starts_with("\r\n") {
        2
    } else if rest.starts_with('\n') || rest.is_empty() {
        rest.len().min(1)
    } else {
        return Some(start..value.end);
    };
    Some(line_start..value.end + tail + end)
}

fn patched(source: &str, mut edits: Vec<(Range<usize>, String)>) -> String {
    edits.sort_by_key(|(range, _)| range.start);
    let mut output = String::with_capacity(source.len());
    let mut consumed = 0;
    for (range, text) in edits {
        output.push_str(&source[consumed..range.start]);
        output.push_str(&text);
        consumed = range.end;
    }
    output.push_str(&source[consumed..]);
    output
}

fn selected<'a>(
    doc: &'a Document<'_>,
    selection: Source,
) -> Result<(&'a Line<'a>, &'a ClipContent), Issue> {
    let clip = match selection {
        Source::Definition(index) => doc.project.clips.get(index).ok_or_else(target)?,
        Source::Placement(index) => {
            let placement = doc
                .project
                .tracks
                .iter()
                .flat_map(|row| &row.placements)
                .nth(index)
                .ok_or_else(target)?;
            match &placement.content {
                PlacedContent::Inline(c) => c.as_ref(),
                PlacedContent::Shared(r) => doc
                    .project
                    .clips
                    .iter()
                    .find(|c| Some(c.id) == r.id)
                    .ok_or_else(target)?,
            }
        }
    };
    Ok((line(doc, clip.id.0)?, &clip.content))
}

fn line<'a>(doc: &'a Document<'_>, id: u64) -> Result<&'a Line<'a>, Issue> {
    let at = doc.lines.get(id as usize - 1).ok_or_else(target)?.start();
    line_at(&doc.source.blocks, at)
}

fn line_at<'a>(mut rows: &'a [Line<'a>], at: usize) -> Result<&'a Line<'a>, Issue> {
    loop {
        let n = rows.partition_point(|line| line.span.start() <= at);
        let row = rows
            .get(n.checked_sub(1).ok_or_else(target)?)
            .ok_or_else(target)?;
        if row.span.start() == at {
            return Ok(row);
        }
        rows = &row.children;
    }
}

fn span(line: &Line<'_>) -> Range<usize> {
    line.span.start()..line.span.end()
}

fn block<'a>(source: &'a str, line: &Line<'_>) -> &'a str {
    let mut last = line;
    while let Some(next) = last.children.last() {
        last = next;
    }
    &source[line.span.start()..last.span.end()]
}

fn insert(source: &str, parent: &Line<'_>, text: &str, newline: &str) -> (Range<usize>, String) {
    insert_lines(source, parent, &[text], newline)
}

fn insert_before(
    source: &str,
    line: &Line<'_>,
    text: &str,
    newline: &str,
) -> (Range<usize>, String) {
    let at = line.span.start();
    let margin = margin(source, line);
    (at..at, format!("{text}{newline}{margin}"))
}

fn margin<'a>(source: &'a str, row: &Line<'_>) -> &'a str {
    source[..row.span.start()]
        .rsplit(['\r', '\n'])
        .next()
        .unwrap_or_default()
}

fn child_indent(source: &str, parent: &Line<'_>) -> String {
    parent.children.first().map_or_else(
        || format!("{}  ", margin(source, parent)),
        |child| margin(source, child).to_owned(),
    )
}

fn insert_lines(
    source: &str,
    parent: &Line<'_>,
    lines: &[impl AsRef<str>],
    newline: &str,
) -> (Range<usize>, String) {
    insert_after(
        source,
        parent,
        lines,
        newline,
        &child_indent(source, parent),
    )
}

fn insert_after(
    source: &str,
    sibling: &Line<'_>,
    lines: &[impl AsRef<str>],
    newline: &str,
    indent: &str,
) -> (Range<usize>, String) {
    let end = sibling.span.start() + block(source, sibling).len();
    // Anchor before the line break so the splice belongs to this declaration
    // while any trailing comment stays on its original line.
    let at = source[end..]
        .find(['\r', '\n'])
        .map_or(source.len(), |offset| end + offset);
    let ending = match &source.as_bytes()[at..] {
        [b'\r', b'\n', ..] => "\r\n",
        [b'\r', ..] => "\r",
        [b'\n', ..] => "\n",
        _ => newline,
    };
    let mut content = String::new();
    for line in lines {
        content.push_str(ending);
        content.push_str(indent);
        content.push_str(line.as_ref());
    }
    if at == source.len() {
        content.push_str(newline);
    }
    (at..at, content)
}

pub(in crate::commands) fn preset_reference_source(
    source: &str,
    canonical: &Document<'_>,
    selection: Source,
    instrument: usize,
) -> Result<String, Issue> {
    Changes::Instruments(vec![Change::Preset(instrument)]).merge(source, canonical, selection)
}

pub(crate) struct EffectSlot {
    pub preset: usize,
    pub group: usize,
    pub slot: usize,
}

/// Splice one recipe entry by ordinal, preserving the authored spelling of
/// the other entries and any existing implicit main group.
pub(crate) fn effect_source(
    old: &Document<'_>,
    new: &Document<'_>,
    EffectSlot {
        preset,
        group,
        slot,
    }: EffectSlot,
) -> Result<String, Issue> {
    let source = old.source.text;
    let before = old.project.presets.get(preset).ok_or_else(target)?;
    let after = new.project.presets.get(preset).ok_or_else(target)?;
    let fx = after
        .effects
        .get(group)
        .and_then(|group| group.chain.get(slot))
        .ok_or_else(target)?;
    let next = line(new, fx.id.0)?;
    let nl = newline(source);
    let patch = if let Some(previous) = before.effects.get(group) {
        if let Some(existing) = previous.chain.get(slot) {
            (span(line(old, existing.id.0)?), next.text.to_owned())
        } else if slot == previous.chain.len() {
            let last = line(old, previous.chain.last().ok_or_else(target)?.id.0)?;
            insert_after(source, last, &[next.text], nl, margin(source, last))
        } else {
            return Err(target());
        }
    } else if group == before.effects.len() && slot == 0 {
        let canonical = new.source.text;
        let effects = |row: &'_ Line<'_>| {
            row.children
                .iter()
                .position(|child| child.text == "effects:")
        };
        let written = line(new, after.id.0)?;
        let written = &written.children[effects(written).ok_or_else(target)?];
        let original = line(old, before.id.0)?;
        let (parent, added) = if let Some(index) = effects(original) {
            (
                &original.children[index],
                written.children.last().ok_or_else(target)?,
            )
        } else {
            (original, written)
        };
        let indent = child_indent(source, parent);
        let text = block(canonical, added).replace(
            &format!("\n{}", margin(canonical, added)),
            &format!("{nl}{indent}"),
        );
        insert_after(source, parent, &[text], nl, &indent)
    } else {
        return Err(target());
    };
    Ok(patched(source, vec![patch]))
}

#[test]
fn local_clip_splice_matches_full_canonical_splice() {
    use oc_dsl::authored::{parse, serialize, serialize_clip};

    let source = concat!(
        "// project comment\r\n",
        "@preset p | source: builtin\r\n",
        "@clip sample | sample: \"take.wav\"\r\n",
        "@clip score\r\n",
        "  - lead | preset: p\r\n",
        "    @0q C4 q // keep this comment\r\n",
        "@track row\r\n",
        "  clip: score [0q - 4q]\r\n",
    );
    let original = parse_document(source).unwrap();
    let mut edited = parse(source).unwrap();
    let score = edited.clips[1].make_mut();
    let ClipContent::Instrument(score) = &mut score.content else {
        panic!("expected instrument clip");
    };
    score.instruments[0].events[0].position = Some(oc_dsl::position::Position::from_quarters(
        oc_dsl::units::Rational::from_i128(1),
    ));
    let changes =
        Changes::between(&original.project.clips[1].content, &edited.clips[1].content).unwrap();
    assert!(changes.is_local());
    let full = serialize(&edited);
    let local = serialize_clip(&edited, 1).unwrap();
    let canonical = parse_document(&local).unwrap();
    let ClipContent::Instrument(score) = &canonical.project.clips[0].content else {
        panic!("expected canonical instrument clip");
    };
    let replacement = line(&canonical, score.instruments[0].events[0].id.0)
        .unwrap()
        .text;
    let expected = changes
        .merge(
            source,
            &parse_document(&full).unwrap(),
            Source::Definition(1),
        )
        .unwrap();
    let reader = oc_dsl::authored::OwnedEditSession::open(source, Default::default()).unwrap();
    let actual = changes
        .merge_local(&reader, &canonical, 1)
        .unwrap()
        .render(source);
    assert_eq!(actual, expected);
    assert_ne!(replacement, "@0q C4 q");
    // Only the event token span changes, leaving both comments, all
    // surrounding whitespace, and the CRLF line endings byte-for-byte.
    assert_eq!(actual, source.replacen("@0q C4 q", replacement, 1));
}
