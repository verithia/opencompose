//! Session IDs survive edits, parser IDs index source spans. Bridge the two
//! by declaration order, never by assuming an ID is also a line number.
use super::{ClipContent, InstrumentClip, Issue, PlacedContent, target};
use oc_dsl::authored::{Document, Line, parse_document};
use std::ops::Range;

enum Change {
    Header(usize),
    Preset(usize),
    Output(usize),
    Replace(usize, usize, usize),
    Remove(usize, usize),
    Append(usize, usize),
    Instrument(usize),
}

pub(super) struct Changes(Vec<Change>);

impl Changes {
    pub(super) fn between(before: &InstrumentClip, after: &InstrumentClip) -> Self {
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
            for (j, event) in old.events.iter().enumerate() {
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
        Self(changes)
    }

    pub(super) fn merge(
        self,
        source: &str,
        canonical: &str,
        index: usize,
    ) -> Result<String, Issue> {
        let old = parse_document(source)?;
        let new = parse_document(canonical)?;
        let newline = if source.contains("\r\n") {
            "\r\n"
        } else {
            "\n"
        };
        // The isolation splice compares buses before clip outputs by ordinal.
        // Put newly declared buses on both sides of that comparison. Appending
        // also leaves all original source spans and comments in place.
        let mut extended;
        let source = if new.project.buses.len() > old.project.buses.len() {
            extended = source.to_owned();
            if !extended.ends_with('\n') {
                extended.push_str(newline);
            }
            for bus in new.project.buses.iter().skip(old.project.buses.len()) {
                extended.push_str(&block(canonical, line(&new, bus.id.0)?).replace('\n', newline));
                extended.push_str(newline);
            }
            extended.as_str()
        } else {
            source
        };
        let mut edits = Vec::new();
        let mut append = String::new();
        for p in new.project.presets.iter().skip(old.project.presets.len()) {
            append.push_str(&block(canonical, line(&new, p.id.0)?).replace('\n', newline));
            append.push_str(newline);
        }
        let mut output = if old.project.clips.len() < new.project.clips.len() {
            crate::agent_tools::clips::isolate(source, canonical, index)?
        } else {
            let (original, before) = selected(&old, index)?;
            let (_, after) = selected(&new, index)?;
            for change in self.0 {
                let patch = match change {
                    Change::Instrument(i) => {
                        let child = line(&new, after.instruments[i].id.0)?;
                        insert(source, original, block(canonical, child), newline)
                    }
                    Change::Append(i, k) => {
                        let parent = line(&old, before.instruments[i].id.0)?;
                        let child = line(&new, after.instruments[i].events[k].id.0)?;
                        insert(source, parent, child.text, newline)
                    }
                    Change::Replace(i, j, k) => {
                        let prev = line(&old, before.instruments[i].events[j].id.0)?;
                        let next = line(&new, after.instruments[i].events[k].id.0)?;
                        (span(prev), next.text.to_owned())
                    }
                    Change::Remove(i, j) => {
                        let prev = line(&old, before.instruments[i].events[j].id.0)?;
                        (span(prev), String::new())
                    }
                    Change::Preset(i) => {
                        let prev = line(&old, before.instruments[i].id.0)?;
                        let next = line(&new, after.instruments[i].id.0)?;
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
                        let prev = line(&old, id(before))?;
                        let next = line(&new, id(after))?;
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
            edits.sort_by_key(|(range, _)| range.start);
            let mut output = source.to_owned();
            for (range, text) in edits.into_iter().rev() {
                output.replace_range(range, &text);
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
}

fn selected<'a>(
    doc: &'a Document<'_>,
    index: usize,
) -> Result<(&'a Line<'a>, &'a InstrumentClip), Issue> {
    let placement = doc
        .project
        .tracks
        .iter()
        .flat_map(|row| &row.placements)
        .nth(index)
        .ok_or_else(target)?;
    let clip = match &placement.content {
        PlacedContent::Inline(c) => c.as_ref(),
        PlacedContent::Shared(r) => doc
            .project
            .clips
            .iter()
            .find(|c| Some(c.id) == r.id)
            .ok_or_else(target)?,
    };
    let ClipContent::Instrument(body) = &clip.content else {
        return Err(target());
    };
    Ok((line(doc, clip.id.0)?, body))
}

fn line<'a>(doc: &'a Document<'_>, id: u64) -> Result<&'a Line<'a>, Issue> {
    let at = doc.lines.get(id as usize - 1).ok_or_else(target)?.start();
    let mut rows = &doc.source.blocks;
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
    let margin = |line: &Line<'_>| {
        source[..line.span.start()]
            .rsplit('\n')
            .next()
            .unwrap_or_default()
    };
    let indent = parent
        .children
        .first()
        .map_or_else(|| format!("{}  ", margin(parent)), |c| margin(c).to_owned());
    let end = parent.span.start() + block(source, parent).len();
    let at = source[end..]
        .find('\n')
        .map_or(source.len(), |n| end + n + 1);
    let prefix = if source[..at].ends_with('\n') {
        ""
    } else {
        newline
    };
    (at..at, format!("{prefix}{indent}{text}{newline}"))
}
