//! Score source fragments retained across recording publications.

use std::ops::Range;

use oc_dsl::{
    authored::Shared,
    serializer::{serialize_automation_to_with, serialize_preset_to},
    source_map::{SourceLimits, SourceMap, SourceOwner, SourcePart, SourceSubject},
};

use crate::state::{AppStateInner, ScoreAutomationEdit};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Slot {
    Preset(usize),
    Lane(usize, usize),
}

struct Fragment {
    slot: Slot,
    original: Range<usize>,
    original_units: Range<usize>,
    bytes: usize,
    units: usize,
}

impl Fragment {
    fn anchor_order(&self) -> (usize, bool, Slot) {
        // A new lane at the start of the next declaration comes before it.
        (self.original.start, !self.original.is_empty(), self.slot)
    }
}

/// The original score locations plus the replacements since that source was read.
pub(crate) struct ScoreAutomationSource {
    base: Shared<String>,
    current: Shared<String>,
    map: SourceMap,
    utf16: Vec<(usize, usize)>,
    pub(super) current_units: usize,
    newline: &'static str,
    fragments: Vec<Fragment>,
    pub(super) duration: f64,
    pub(super) audio_count: usize,
}

pub(super) struct SourcePublication {
    pub(super) source: String,
    pub(super) edits: Vec<(usize, usize, String)>,
    units: usize,
    fragments: Vec<Fragment>,
}

struct Replacement {
    fragment: Fragment,
    range: Range<usize>,
    units: Range<usize>,
    text: String,
}

impl ScoreAutomationSource {
    pub(crate) fn bind(inner: &mut AppStateInner) {
        Self::bind_map(inner, None);
    }

    pub(crate) fn bind_map(inner: &mut AppStateInner, map: Option<SourceMap>) {
        inner.score_automation_source = if inner.authored.is_some() {
            None
        } else if let Some(map) = map {
            Some(Self::new(inner, map))
        } else {
            Self::read(inner)
        };
    }

    fn read(inner: &AppStateInner) -> Option<Self> {
        let source = &inner.dsl_source;
        let document = oc_dsl::parser::parse_document(source, SourceLimits::default()).ok()?;
        let parsed = document.project();
        // Programmatic callers can install a score before they install its source.
        // Only use locations that identify the same authored owners.
        if !parsed.tracks.iter().map(|track| &track.name).eq(inner
            .project
            .tracks
            .iter()
            .map(|track| &track.name))
            || !parsed.presets.iter().map(|preset| &preset.name).eq(inner
                .project
                .presets
                .iter()
                .map(|preset| &preset.name))
        {
            return None;
        }
        Some(Self::new(inner, document.source_map().clone()))
    }

    fn new(inner: &AppStateInner, map: SourceMap) -> Self {
        let source = &inner.dsl_source;
        let mut utf16 = vec![(0, 0)];
        let mut checkpoint = 0;
        let mut units = 0;
        for (byte, ch) in source.char_indices() {
            if byte - checkpoint >= 256 {
                utf16.push((byte, units));
                checkpoint = byte;
            }
            units += ch.len_utf16();
        }
        Self {
            base: source.clone(),
            current: source.clone(),
            map,
            utf16,
            current_units: units,
            newline: if source.contains("\r\n") {
                "\r\n"
            } else {
                "\n"
            },
            fragments: Vec::new(),
            duration: crate::project_extent::arrangement_seconds(&inner.project).unwrap_or(0.0),
            audio_count: inner.project.audio_clip_count(),
        }
    }

    pub(super) fn stage(
        inner: &mut AppStateInner,
        edit: &ScoreAutomationEdit,
        lane_index: usize,
    ) -> Result<Option<SourcePublication>, String> {
        if inner
            .score_automation_source
            .as_ref()
            .is_none_or(|index| !index.matches(&inner.dsl_source))
        {
            Self::bind(inner);
        }
        let Some(index) = inner.score_automation_source.as_ref() else {
            return Ok(None);
        };
        let mut replacements = Vec::with_capacity(2);
        if let Some((slot, preset)) = &edit.preset {
            let mut text = String::new();
            serialize_preset_to(preset, &mut text);
            text.truncate(text.trim_end_matches('\n').len());
            let Some(replacement) = index.replace(Slot::Preset(*slot), text) else {
                return Ok(None);
            };
            replacements.push(replacement);
        }
        let mut text = String::new();
        serialize_automation_to_with(&edit.lane, Some(&inner.project.properties), &mut text);
        text.truncate(text.trim_end_matches('\n').len());
        let Some(replacement) = index.replace(Slot::Lane(edit.track_index, lane_index), text)
        else {
            return Ok(None);
        };
        replacements.push(replacement);
        let limits = SourceLimits::default();
        let new_len = replacements
            .iter()
            .try_fold(inner.dsl_source.len(), |len, replacement| {
                len.checked_sub(replacement.range.len())?
                    .checked_add(replacement.text.len())
            })
            .filter(|len| *len <= limits.max_source_bytes())
            .ok_or("Source exceeds the document byte limit")?;
        let new_fragments = replacements
            .iter()
            .filter(|replacement| {
                !index
                    .fragments
                    .iter()
                    .any(|previous| previous.slot == replacement.fragment.slot)
            })
            .count();
        if index.fragments.len() + new_fragments > limits.max_map_entries {
            return Err("Source location budget exceeded for automation edits".into());
        }
        replacements.sort_unstable_by_key(|edit| (edit.range.start, edit.fragment.anchor_order()));

        let mut source = String::new();
        source
            .try_reserve_exact(new_len)
            .map_err(|_| "Cannot allocate automation source")?;
        let mut edits = Vec::with_capacity(replacements.len());
        let mut fragments = Vec::with_capacity(replacements.len());
        let mut byte = 0;
        let mut unit = 0;
        let mut units = index.current_units;
        for replacement in replacements {
            source.push_str(
                inner
                    .dsl_source
                    .get(byte..replacement.range.start)
                    .ok_or("Automation source ranges overlap")?,
            );
            source.push_str(&replacement.text);
            edits.push((
                replacement
                    .units
                    .start
                    .checked_sub(unit)
                    .ok_or("Automation source ranges overlap")?,
                replacement.units.len(),
                replacement.text,
            ));
            byte = replacement.range.end;
            unit = replacement.units.end;
            units = units
                .checked_add_signed(
                    replacement.fragment.units as isize - replacement.units.len() as isize,
                )
                .ok_or("Invalid automation source offsets")?;
            fragments.push(replacement.fragment);
        }
        source.push_str(
            inner
                .dsl_source
                .get(byte..)
                .ok_or("Invalid automation source offsets")?,
        );
        Ok(Some(SourcePublication {
            source,
            edits,
            units,
            fragments,
        }))
    }

    pub(super) fn matches(&self, source: &Shared<String>) -> bool {
        Shared::ptr_eq(&self.current, source)
    }

    pub(super) fn commit(&mut self, publication: SourcePublication, current: Shared<String>) {
        self.current_units = publication.units;
        for next in publication.fragments {
            if let Some(previous) = self
                .fragments
                .iter_mut()
                .find(|previous| previous.slot == next.slot)
            {
                *previous = next;
            } else {
                self.fragments.push(next);
            }
        }
        self.current = current;
    }

    fn original(&self, slot: Slot) -> Option<Range<usize>> {
        let (owner, part) = match slot {
            Slot::Preset(index) => (SourceOwner::Preset(index), SourcePart::Whole),
            Slot::Lane(track, lane) => {
                (SourceOwner::Track(track), SourcePart::AutomationLane(lane))
            }
        };
        if let Some(span) = self.map.span(SourceSubject { owner, part }) {
            let body = self
                .base
                .get(span.start()..span.end())?
                .trim_end_matches(char::is_whitespace);
            return Some(span.start()..span.start() + body.len());
        }
        if matches!(slot, Slot::Lane(..)) {
            let span = self.map.span(SourceSubject {
                owner,
                part: SourcePart::Whole,
            })?;
            // Insertion follows the last declaration line, including its comment.
            let rest = self.base.get(span.end()..)?;
            let end = if rest.trim_start_matches([' ', '\t']).starts_with("//") {
                span.end() + rest.find(['\r', '\n']).unwrap_or(rest.len())
            } else {
                span.end()
            };
            return Some(end..end);
        }
        None
    }

    fn replace(&self, slot: Slot, text: String) -> Option<Replacement> {
        let previous = self.fragments.iter().find(|fragment| fragment.slot == slot);
        let original = previous
            .map(|previous| previous.original.clone())
            .or_else(|| self.original(slot))?;
        let original_units = if let Some(previous) = previous {
            previous.original_units.clone()
        } else {
            self.units_at(original.start)?..self.units_at(original.end)?
        };
        let mut byte = original.start;
        let mut unit = original_units.start;
        let anchor_order = (original.start, !original.is_empty(), slot);
        for fragment in &self.fragments {
            if fragment.anchor_order() < anchor_order {
                byte = byte.checked_add_signed(
                    fragment.bytes as isize - fragment.original.len() as isize,
                )?;
                unit = unit.checked_add_signed(
                    fragment.units as isize - fragment.original_units.len() as isize,
                )?;
            }
        }
        let old_bytes = previous.map_or(original.len(), |previous| previous.bytes);
        let old_units = previous.map_or(original_units.len(), |previous| previous.units);
        let text = match slot {
            Slot::Lane(..) if original.is_empty() => {
                let suffix = if self
                    .base
                    .as_bytes()
                    .get(original.start)
                    .is_some_and(|next| !matches!(next, b'\r' | b'\n'))
                {
                    self.newline
                } else {
                    ""
                };
                format!("{}{text}{suffix}", self.newline)
            }
            Slot::Lane(..) => text.trim_start_matches(' ').to_owned(),
            Slot::Preset(_) if self.newline == "\r\n" => text.replace('\n', self.newline),
            Slot::Preset(_) => text,
        };
        Some(Replacement {
            range: byte..byte + old_bytes,
            units: unit..unit + old_units,
            fragment: Fragment {
                slot,
                original,
                original_units,
                bytes: text.len(),
                units: text.encode_utf16().count(),
            },
            text,
        })
    }

    fn units_at(&self, byte: usize) -> Option<usize> {
        let index = self
            .utf16
            .partition_point(|(position, _)| *position <= byte)
            - 1;
        let (start, units) = self.utf16[index];
        Some(units + self.base.get(start..byte)?.encode_utf16().count())
    }
}
