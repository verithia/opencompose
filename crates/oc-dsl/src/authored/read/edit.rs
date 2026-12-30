//! Immutable editor snapshots. A top-level declaration is the unit of
//! independent parsing: even a note can change its clip's extent and IDs.
use super::*;
use crate::source_map::{ByteSpan, SourceMap, Utf16Range};
use std::{ops::Range, sync::Arc};

mod owned;
mod splice;
pub use owned::{FormOwner, IsolationReadback, OwnedEditSession};

#[derive(Debug, Clone, Copy)]
/// The authored declaration occupying one indexed source block.
pub enum Owner {
    Version,
    Header,
    Source(usize),
    Link(usize),
    Section(usize),
    Marker(usize),
    Preset(usize),
    Clip(usize),
    Track(usize),
    Group(usize),
    Bus(usize),
    Master,
}

/// The parser allocates in canonical order, independently of source order.
#[derive(Clone, Debug)]
struct Entry {
    owner: Owner,
    before: usize,
    after: usize,
    spent: bounds::Budget,
    warnings: usize,
    lengths: LengthSpellings,
}

pub(super) struct Index {
    remaining: bounds::Budget,
    entries: Vec<(usize, Entry)>,
    warnings: usize,
    pub(super) all_lengths: LengthSpellings,
}

impl Reader {
    pub(super) fn record(&mut self, line: &Line<'_>, owner: Owner) {
        if let Some(index) = &mut self.index {
            let before = index.entries.last().map_or(0, |(_, p)| p.after);
            let spent = index.remaining.spent(self.budget);
            index.remaining = self.budget;
            let warnings = self.warnings.total() - index.warnings;
            index.warnings += warnings;
            let lengths = std::mem::take(&mut self.lengths);
            if !lengths.is_empty() {
                index.all_lengths.merge(&lengths);
            }
            index.entries.push((
                line.span.start(),
                Entry {
                    owner,
                    before,
                    after: self.lines.len(),
                    spent,
                    warnings,
                    lengths,
                },
            ));
        }
    }
}

/// A read-only document coupled to the dependency index for the same text.
/// Keep the previous snapshot until a replacement has parsed successfully.
#[derive(Debug)]
pub struct EditSession<'s> {
    document: Document<'s>,
    limits: SourceLimits,
    index: Arc<[Entry]>,
    clip_ids: Arc<HashMap<String, ClipId>>,
    remaining: bounds::Budget,
    reparsed: Option<ByteSpan>,
}

impl<'s> EditSession<'s> {
    pub fn open(text: &'s str, limits: SourceLimits) -> Result<Self, Diagnostic> {
        let mut reader = Reader::new(text, limits);
        reader.index = Some(Index {
            remaining: reader.budget,
            entries: Vec::new(),
            warnings: 0,
            all_lengths: LengthSpellings::default(),
        });
        let document = read_document(text, limits, &mut reader)?;
        let mut index = reader.index.expect("editor records declaration boundaries");
        index.entries.sort_unstable_by_key(|(start, _)| *start);
        debug_assert_eq!(index.entries.len(), document.source.blocks.len());
        let index = index.entries.into_iter().map(|(_, entry)| entry).collect();
        Ok(Self {
            document,
            limits,
            index,
            clip_ids: reader.clips,
            remaining: reader.budget,
            reparsed: None,
        })
    }

    pub fn document(&self) -> &Document<'s> {
        &self.document
    }

    /// The declaration refreshed in the new source, or None for a full parse.
    pub fn reparsed_block(&self) -> Option<ByteSpan> {
        self.reparsed
    }

    /// The edit range is in the previous snapshot. Syntax failures refer
    /// to the new text, malformed UTF-16 ranges to the old text. Stale
    /// ranges, boundary changes and global dependencies force a full parse.
    pub fn reparse<'a>(
        &self,
        text: &'a str,
        replaced: Utf16Range,
    ) -> Result<EditSession<'a>, Diagnostic> {
        let source = &self.document.source;
        let invalid = |byte| {
            Issue(&source.text[byte..byte], D::InvalidUtf16).locate(source.text, &source.blocks)
        };
        let byte = |point| source.map.byte_at(source.text, point).map_err(invalid);
        let start = byte(replaced.start)?;
        let end = byte(replaced.end)?;
        if end < start {
            return Err(invalid(end));
        }
        match self.refresh(text, start, end) {
            Some(next) => Ok(next),
            None => EditSession::open(text, self.limits),
        }
    }

    fn refresh<'a>(&self, text: &'a str, start: usize, end: usize) -> Option<EditSession<'a>> {
        let source = &self.document.source;
        let old = source.text;
        if text.len() > self.limits.max_source_bytes()
            || !text.starts_with(&old[..start])
            || !text.ends_with(&old[end..])
        {
            return None;
        }
        let i = declaration_at(&source.blocks, start, |line| line.span.start())?;
        let first = source.blocks[i].span.start();
        let last = source
            .blocks
            .get(i + 1)
            .map_or(old.len(), |line| line.span.start());
        let previous = RefreshBase {
            old_len: old.len(),
            project: &self.document.project,
            target: None,
            warnings: &self.document.warnings,
            limits: self.limits,
            index: &self.index,
            clip_ids: &self.clip_ids,
            remaining: self.remaining,
        };
        let refreshed = previous.parse(
            text,
            start..end,
            PreviousDeclaration::new(old, first..last)?,
            i,
        )?;
        // Borrowed documents use the dense ID order of a fresh parse.
        let entry = &self.index[i];
        if refreshed.document.lines.len() != entry.after - entry.before {
            return None;
        }
        let spliced = previous.splice_metadata(i, refreshed.old_span, text, refreshed.document)?;
        let document = self.splice(i, refreshed.old_span, text, spliced)?;
        Some(EditSession {
            document,
            limits: self.limits,
            index: refreshed.index,
            clip_ids: Arc::clone(&self.clip_ids),
            remaining: refreshed.remaining,
            reparsed: Some(refreshed.new_span),
        })
    }
}

fn declaration_at<T>(blocks: &[T], byte: usize, start: impl Fn(&T) -> usize) -> Option<usize> {
    blocks
        .partition_point(|block| start(block) <= byte)
        .checked_sub(1)
}

struct RefreshBase<'a> {
    // A transfer changes the expected symbols of its two rows atomically.
    target: Option<&'a TrackRow>,
    old_len: usize,
    project: &'a Project,
    warnings: &'a [crate::ParseWarning],
    limits: SourceLimits,
    index: &'a Arc<[Entry]>,
    clip_ids: &'a Arc<HashMap<String, ClipId>>,
    remaining: bounds::Budget,
}

struct PreviousDeclaration<'a> {
    span: ByteSpan,
    keyword: Option<std::borrow::Cow<'a, str>>,
}

impl<'a> PreviousDeclaration<'a> {
    fn new(text: &'a str, range: Range<usize>) -> Option<Self> {
        Some(Self {
            span: ByteSpan::checked(text, range.start, range.end).ok()?,
            keyword: text.get(range)?.split_whitespace().next().map(Into::into),
        })
    }

    fn into_owned(self) -> PreviousDeclaration<'static> {
        PreviousDeclaration {
            span: self.span,
            keyword: self.keyword.map(|word| word.into_owned().into()),
        }
    }
}

struct Refreshed<'a> {
    old_span: ByteSpan,
    new_span: ByteSpan,
    document: Document<'a>,
    index: Arc<[Entry]>,
    remaining: bounds::Budget,
}

struct Spliced<'a> {
    project: Project,
    warnings: Vec<crate::ParseWarning>,
    comments: Vec<ByteSpan>,
    map: SourceMap,
    block: Line<'a>,
    lines: Vec<ByteSpan>,
}

impl RefreshBase<'_> {
    // The caller establishes that text outside the replaced range is unchanged.
    fn parse<'a>(
        &self,
        text: &'a str,
        replaced: Range<usize>,
        declaration: PreviousDeclaration<'_>,
        i: usize,
    ) -> Option<Refreshed<'a>> {
        let first = declaration.span.start();
        let last = declaration.span.end();
        let limits = self.limits;
        if text.len() > limits.max_source_bytes()
            || replaced.end > last
            || text.len().checked_sub(self.old_len - replaced.end)? < replaced.start
        {
            return None;
        }
        let after = text.len().checked_sub(self.old_len - last)?;
        let fragment = text.get(first..after)?;
        if last < self.old_len && !fragment.ends_with(['\n', '\r']) {
            return None;
        }

        let entry = &self.index[i];
        let mut reader = Reader::new(fragment, limits);
        reader.id_base = entry.before;
        entry.owner.seed(&mut reader, self.project, self.clip_ids)?;
        // Retained declarations keep their charges. Only this declaration's
        // old contribution becomes available to the fragment parser.
        let available = self.remaining.reclaim(entry.spent);
        reader.budget = available;
        let changed = read_document(fragment, limits, &mut reader).ok()?;
        let [line] = changed.source.blocks.as_slice() else {
            return None;
        };
        if line.text.split_whitespace().next() != declaration.keyword.as_deref()
            || line.span.start() != 0
            || (!entry.lengths.is_empty() && entry.lengths != changed.project.length_spellings)
        {
            return None;
        }

        let new_span = ByteSpan::checked(text, first, after).ok()?;
        let spent = available.spent(reader.budget);
        let mut index = Arc::clone(self.index);
        let warnings = splice::warning_count(&changed.warnings);
        if spent != entry.spent
            || warnings != entry.warnings
            || entry.lengths != changed.project.length_spellings
        {
            let entry = &mut Arc::make_mut(&mut index)[i];
            entry.spent = spent;
            entry.warnings = warnings;
            entry.lengths = changed.project.length_spellings.clone();
        }
        Some(Refreshed {
            old_span: declaration.span,
            new_span,
            document: changed,
            index,
            remaining: reader.budget,
        })
    }
}

impl TrackRow {
    // Splitting shared placements introduces anonymous rows, never new symbols.
    // Group bindings use parser IDs, which may move when a row grows.
    pub(in crate::authored) fn retains_shared_names(&self, next: &Self) -> bool {
        self.name == next.name
            && self
                .placements
                .iter()
                .chain(&next.placements)
                .all(|p| matches!(p.content, PlacedContent::Shared(_)))
            && self
                .placements
                .iter()
                .filter_map(|p| p.name.as_deref())
                .eq(next.placements.iter().filter_map(|p| p.name.as_deref()))
    }
}

impl Owner {
    fn seed(
        self,
        reader: &mut Reader,
        p: &Project,
        clip_ids: &Arc<HashMap<String, ClipId>>,
    ) -> Option<()> {
        if matches!(self, Self::Track(_) | Self::Section(_) | Self::Marker(_)) {
            reader.clock = p.properties();
            reader.timeline.clock = crate::timing::ProjectClock::new(&reader.clock).ok()?;
        }
        match self {
            Self::Track(_) => reader.clips = Arc::clone(clip_ids),
            Self::Group(_) => reader.placements.extend(
                p.tracks
                    .iter()
                    .flat_map(|t| &t.placements)
                    .filter_map(|v| Some((v.name.clone()?, v.id))),
            ),
            _ => {}
        }
        Some(())
    }

    fn replace(
        self,
        old: &Project,
        mut part: Project,
        target: Option<&TrackRow>,
    ) -> Option<Project> {
        let mut next = old.clone();
        match self {
            Self::Version => next.version = part.version,
            Self::Header => {
                // Position equality permits default-meter aliases. At a
                // different meter those aliases can shift tempo changes
                // and change the normalized length of an elapsed loop.
                if old.clock != part.clock
                    || !part.clock.tempo_map.is_empty()
                    || !part.clock.time_sig_map.is_empty()
                {
                    return None;
                }
                next.name = part.name;
                next.export = part.export;
                next.clock = part.clock;
            }
            Self::Source(i) => next.controls.sources[i] = part.controls.sources.pop()?,
            Self::Link(i) => next.controls.links[i] = part.controls.links.pop()?,
            Self::Section(i) => next.sections[i] = part.sections.pop()?,
            Self::Marker(i) => next.markers[i] = part.markers.pop()?,
            Self::Preset(i) => {
                let preset = part.presets.pop()?;
                if preset.name != old.presets[i].name {
                    return None;
                }
                next.presets[i] = preset;
            }
            Self::Clip(i) => {
                let clip = part.clips.pop()?;
                // The retained track bindings and name index rely on both.
                if clip.name != old.clips[i].name || clip.id != old.clips[i].id {
                    return None;
                }
                next.clips[i] = clip;
            }
            Self::Track(i) => {
                let track = part.tracks.pop()?;
                // Publishing a new placement or inline name changes group
                // binding or duplicate detection outside this declaration.
                fn symbols(p: &Placement) -> (PlacementId, Option<&str>, Option<&str>) {
                    let inline = match &p.content {
                        PlacedContent::Inline(c) => Some(c.name.as_str()),
                        PlacedContent::Shared(_) => None,
                    };
                    (p.id, p.name.as_deref(), inline)
                }
                let same_bindings = target
                    .unwrap_or(&old.tracks[i])
                    .placements
                    .iter()
                    .map(symbols)
                    .eq(track.placements.iter().map(symbols));
                if !(same_bindings
                    || target.is_none()
                        && old.placement_groups.is_empty()
                        && old.tracks[i].retains_shared_names(&track))
                {
                    return None;
                }
                next.tracks[i] = track;
            }
            Self::Group(i) => {
                let group = part.placement_groups.pop()?;
                if old.placement_groups[i].name != group.name {
                    return None;
                }
                next.placement_groups[i] = group;
            }
            Self::Bus(i) => {
                let bus = part.buses.pop()?;
                let prior = old.buses.get(i)?;
                if bus.name != prior.name || bus.id != prior.id {
                    return None;
                }
                next.buses[i] = bus;
            }
            Self::Master => next.master = part.master,
        }
        if !part.length_spellings.is_empty() {
            next.length_spellings.merge(&part.length_spellings);
        }
        Some(next)
    }
}
