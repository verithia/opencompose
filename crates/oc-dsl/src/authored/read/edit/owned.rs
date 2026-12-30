//! A shareable editor snapshot stores offsets, so its borrowed views can
//! refer to an exact source supplied by a caller without self-borrowing.
use super::*;
use crate::source_map::Sections;
use splice::shifted;
use std::sync::Weak;
mod history;
mod isolation;
mod layout;
mod movement;
mod slots;
pub use isolation::IsolationReadback;
use slots::Slots;

#[derive(Clone, Debug)]
pub struct OwnedEditSession(Arc<Snapshot>);

#[derive(Debug)]
struct Snapshot {
    text: Shared<String>,
    crlf: usize,
    project: Project,
    blocks: Vec<Block>,
    node_count: usize,
    unique_tracks: bool,
    id_order: Arc<[usize]>,
    slots: Slots,
    sections: Sections,
    warnings: Vec<crate::ParseWarning>,
    limits: SourceLimits,
    index: Arc<[Entry]>,
    form: Arc<FormBlocks>,
    clip_ids: Arc<HashMap<String, ClipId>>,
    remaining: bounds::Budget,
    identity: Arc<()>,
    previous: Option<RefreshOrigin>,
    transfer: Option<movement::Transfer>,
    isolation: Option<isolation::Refresh>,
}

/// Form declarations do not allocate parser IDs. Index their block ordinals
/// once on open. Owner-local refreshes and appended isolation clips preserve
/// those ordinals, while the byte positions come from the current snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormOwner {
    Header,
    Section(usize),
    Marker(usize),
}

#[derive(Debug, Default)]
struct FormBlocks {
    header: Option<usize>,
    sections: Vec<usize>,
    markers: Vec<usize>,
}

impl FormBlocks {
    fn new(entries: &[Entry]) -> Self {
        let mut result = Self::default();
        for (i, entry) in entries.iter().enumerate() {
            match entry.owner {
                Owner::Header => result.header = Some(i),
                Owner::Marker(n) => {
                    debug_assert_eq!(n, result.markers.len());
                    result.markers.push(i);
                }
                Owner::Section(n) => {
                    debug_assert_eq!(n, result.sections.len());
                    result.sections.push(i);
                }
                _ => {}
            }
        }
        result
    }

    fn block(&self, owner: FormOwner) -> Option<usize> {
        match owner {
            FormOwner::Header => self.header,
            FormOwner::Section(i) => self.sections.get(i).copied(),
            FormOwner::Marker(i) => self.markers.get(i).copied(),
        }
    }
}

#[derive(Debug)]
struct RefreshOrigin {
    identity: Weak<()>,
    owner: Owner,
    replaced: Range<usize>,
    inserted: Range<usize>,
}

// Owner-local offsets let a source splice share unchanged syntax and IDs.
#[derive(Clone, Debug)]
struct Block {
    start: usize,
    nodes: Arc<[LineSpan]>,
    ids: Arc<[ByteSpan]>,
    extra: Arc<[usize]>,
    relocated: Arc<[usize]>,
}

impl Block {
    fn pack(text: &str, line: Line<'_>, ids: &[ByteSpan]) -> Self {
        let start = line.span.start();
        let local = &text[start..];
        let offset = -(start as isize);
        let mut nodes = Vec::new();
        LineSpan::pack(line, local, offset, &mut nodes);
        Self {
            start,
            nodes: nodes.into(),
            extra: Arc::default(),
            relocated: Arc::default(),
            ids: ids
                .iter()
                .map(|span| shifted(local, *span, offset))
                .collect(),
        }
    }

    fn bind<'a>(&self, text: &'a str) -> Line<'a> {
        LineSpan::bind(&self.nodes, text, self.start as isize, 0)
    }
}

// Preorder keeps each subtree contiguous. Its end points at the next sibling
// or the end of the enclosing block.
#[derive(Debug)]
struct LineSpan {
    span: ByteSpan,
    subtree_end: usize,
}

impl LineSpan {
    fn pack(line: Line<'_>, text: &str, offset: isize, out: &mut Vec<Self>) {
        let at = out.len();
        out.push(Self {
            span: shifted(text, line.span, offset),
            subtree_end: 0,
        });
        for child in line.children {
            Self::pack(child, text, offset, out);
        }
        out[at].subtree_end = out.len();
    }

    fn bind<'a>(lines: &[Self], text: &'a str, offset: isize, at: usize) -> Line<'a> {
        let span = shifted(text, lines[at].span, offset);
        let mut children = Vec::new();
        let mut child = at + 1;
        while child < lines[at].subtree_end {
            children.push(Self::bind(lines, text, offset, child));
            child = lines[child].subtree_end;
        }
        Line {
            text: span.text(text).expect("span belongs to matching source"),
            span,
            children,
        }
    }
}

impl OwnedEditSession {
    /// Open an editor snapshot with the parser's normal source limits.
    pub fn open(text: &str, limits: SourceLimits) -> Result<Self, Diagnostic> {
        EditSession::open(text, limits).map(Self::from_session)
    }

    /// Parse a publication without copying the caller's source allocation.
    pub fn open_shared(text: Shared<String>, limits: SourceLimits) -> Result<Self, Diagnostic> {
        let session = EditSession::open(&text, limits)?;
        Ok(Self::pack(session, text.clone()))
    }

    pub(in crate::authored) fn unique_track_names(&self) -> bool {
        self.0.unique_tracks
    }

    /// The exact text that produced the cached document.
    pub fn text(&self) -> &str {
        &self.0.text
    }

    /// Share the exact source buffer with the installed document.
    pub fn shared_text(&self) -> Shared<String> {
        self.0.text.clone()
    }

    /// Use CRLF for inserted lines when the source contains a CRLF ending.
    pub fn newline(&self) -> &'static str {
        if self.0.crlf != 0 { "\r\n" } else { "\n" }
    }

    /// The parsed project with parser-assigned identities.
    pub fn project(&self) -> &Project {
        &self.0.project
    }

    /// Resolve the current row through the sparse parser index. Sample rows
    /// cannot introduce instrument sidechain receivers or automation writers.
    pub(in crate::authored) fn sample_row(&self, row: usize) -> bool {
        let sample = |p: &Placement| {
            let PlacedContent::Shared(reference) = &p.content else {
                return None;
            };
            let id = reference.id?;
            let (block, _) = self
                .0
                .location(usize::try_from(id.0.checked_sub(1)?).ok()?)?;
            let Owner::Clip(index) = self.0.index.get(block)?.owner else {
                return None;
            };
            let clip = self.project().clips.get(index)?;
            (id == clip.id
                && reference.name == clip.name
                && matches!(clip.content, ClipContent::Sample(_)))
            .then_some(())
        };
        self.project()
            .tracks
            .get(row)
            .is_some_and(|track| track.placements.iter().all(|p| sample(p).is_some()))
    }

    /// Number of live parser identities, the allocation floor on a fresh parse.
    /// A resized declaration can leave holes in the temporary line table.
    pub fn object_count(&self) -> usize {
        self.0.slots.count
    }

    /// Non-fatal parser warnings at byte offsets in this snapshot.
    pub fn warnings(&self) -> &[crate::ParseWarning] {
        &self.0.warnings
    }

    /// Whether both handles identify the same snapshot.
    pub fn same_snapshot(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0.identity, &other.0.identity)
    }

    /// Whether the snapshot comes directly from refreshing this declaration in
    /// the supplied previous snapshot.
    pub fn refreshed_from(&self, previous: &Self, owner: EditOwner) -> bool {
        if let EditOwner::Tracks(a, b) = owner {
            return self
                .0
                .transfer
                .as_ref()
                .is_some_and(|t| t.matches(previous, a, b));
        }
        self.0.previous.as_ref().is_some_and(|base| {
            std::ptr::eq(base.identity.as_ptr(), Arc::as_ptr(&previous.0.identity))
                && match (base.owner, owner) {
                    (Owner::Track(a), EditOwner::Track(b))
                    | (Owner::Clip(a), EditOwner::Clip(b))
                    | (Owner::Bus(a), EditOwner::Bus(b)) => a == b,
                    _ => false,
                }
        })
    }

    /// The declaration selected while applying the last splice, if scoped.
    pub fn refreshed_owner(&self) -> Option<EditOwner> {
        if let Some(transfer) = &self.0.transfer {
            return Some(transfer.owner());
        }
        match self.0.previous.as_ref()?.owner {
            Owner::Clip(i) => Some(EditOwner::Clip(i)),
            Owner::Track(i) => Some(EditOwner::Track(i)),
            Owner::Bus(i) => Some(EditOwner::Bus(i)),
            _ => None,
        }
    }

    /// The exact replaced old range and inserted new range of the last refresh.
    pub fn refreshed_range(&self) -> Option<(Range<usize>, Range<usize>)> {
        let previous = self.0.previous.as_ref()?;
        Some((previous.replaced.clone(), previous.inserted.clone()))
    }

    /// Partition the exact source into its preamble and declarations, each
    /// extending through the whitespace and comments before the next one.
    pub fn declaration_ranges(&self) -> impl Iterator<Item = Range<usize>> + '_ {
        let first = self.0.blocks.first().map_or(self.text().len(), |b| b.start);
        (first != 0)
            .then_some(0..first)
            .into_iter()
            .chain((0..self.0.blocks.len()).map(|i| self.0.block_range(i)))
    }

    /// The declaration's byte range, including its trailing whitespace and comments.
    pub fn owner_range(&self, owner: EditOwner) -> Option<Range<usize>> {
        self.0.owner_block(owner).map(|i| self.0.block_range(i))
    }

    /// Rebind cached locations to a byte-identical caller-owned source.
    pub fn document<'a>(&self, text: &'a str) -> Option<Document<'a>> {
        (std::ptr::eq(self.text(), text) || self.text() == text).then(|| self.0.bind(text))
    }

    /// Rebind cached syntax to byte-identical text for an edit that only needs spans.
    pub fn source<'a>(&self, text: &'a str) -> Option<SourceTree<'a>> {
        (std::ptr::eq(self.text(), text) || self.text() == text).then(|| self.0.bind_source(text))
    }

    /// Exact declaration and children. Do not claim the final line's comment,
    /// its line ending, or comments introducing the next declaration.
    pub fn form_range(&self, owner: FormOwner) -> Option<Range<usize>> {
        let block = self.0.blocks.get(self.0.form.block(owner)?)?;
        let end = block.start.checked_add(block.nodes.last()?.span.end())?;
        Some(block.start..end)
    }

    /// Locate the export value in the installed declaration index. A document
    /// without a header gets one after its optional version declaration.
    pub fn export_settings_edit(
        &self,
        settings: &crate::ast::ExportSettings,
    ) -> Result<(Range<usize>, String), Diagnostic> {
        let header = self
            .0
            .form
            .header
            .map(|i| self.0.blocks[i].bind(self.text()));
        let version = self
            .0
            .index
            .first()
            .filter(|e| matches!(e.owner, Owner::Version))
            .map(|_| self.0.blocks[0].bind(self.text()));
        crate::authored::clock_edit::field_edit(
            self.text(),
            header.as_ref(),
            version.as_ref(),
            "export",
            crate::serializer::export_value(settings),
        )
    }

    /// Return just the placement header. Row and slot select the parser's
    /// own ID, which can differ from the stable ID in an edited project.
    /// Inline instruments and notes are deliberately omitted.
    pub fn placement_header(&self, row: usize, slot: usize) -> Option<Line<'_>> {
        let id = self.project().tracks.get(row)?.placements.get(slot)?.id.0;
        let line = self.header(id)?;
        line.is_track_placement().then_some(line)
    }

    /// Return just the track header by its parser ordinal.
    pub fn track_header(&self, row: usize) -> Option<Line<'_>> {
        self.header(self.project().tracks.get(row)?.id.0)
    }

    /// Rebind a single track for edits that need its child metadata.
    pub fn track_block(&self, row: usize) -> Option<Line<'_>> {
        let i = self.0.owner_block(EditOwner::Track(row))?;
        Some(self.0.blocks[i].bind(self.text()))
    }

    /// Rebind a single clip definition by its parser ordinal.
    pub fn clip_block(&self, slot: usize) -> Option<Line<'_>> {
        let i = self.0.owner_block(EditOwner::Clip(slot))?;
        Some(self.0.blocks[i].bind(self.text()))
    }

    /// Rebind a single bus declaration by its parser ordinal.
    pub fn bus_block(&self, index: usize) -> Option<Line<'_>> {
        let i = self.0.owner_block(EditOwner::Bus(index))?;
        Some(self.0.blocks[i].bind(self.text()))
    }

    /// Look up a line by its parser-assigned identity in this snapshot.
    pub fn line_span(&self, parser_id: u64) -> Option<ByteSpan> {
        let id = usize::try_from(parser_id.checked_sub(1)?).ok()?;
        let (i, local) = self.0.location(id)?;
        let block = &self.0.blocks[i];
        let span = *block.ids.get(local)?;
        Some(shifted(self.text(), span, block.start as isize))
    }

    /// The token range from a parser identity through its last descendant.
    /// The indexed preorder spans exclude indentation and trailing comments.
    pub fn subtree_range(&self, parser_id: u64) -> Option<Range<usize>> {
        let id = usize::try_from(parser_id.checked_sub(1)?).ok()?;
        let (i, local) = self.0.location(id)?;
        let block = &self.0.blocks[i];
        let span = *block.ids.get(local)?;
        let root = block
            .nodes
            .binary_search_by_key(&span.start(), |line| line.span.start())
            .ok()?;
        let last = block
            .nodes
            .get(block.nodes[root].subtree_end.checked_sub(1)?)?;
        Some(block.start + span.start()..block.start + last.span.end())
    }

    /// Rebind one owner when inserting its first effect or adding an output group.
    pub fn insert_owner_block(&self, chain: EffectChain) -> Option<Line<'_>> {
        let i = match chain {
            EffectChain::Master => self
                .0
                .index
                .iter()
                .position(|e| matches!(e.owner, Owner::Master))?,
            EffectChain::Bus(index) => self.0.owner_block(EditOwner::Bus(index))?,
            EffectChain::Preset { preset, .. } => {
                let id = self.project().presets.get(preset)?.id.0;
                self.0
                    .location(usize::try_from(id.checked_sub(1)?).ok()?)?
                    .0
            }
        };
        Some(self.0.blocks[i].bind(self.text()))
    }

    /// An effect occupies a single leaf line with its own parser ID.
    pub fn insert_line(&self, id: EffectId) -> Option<Line<'_>> {
        self.header(id.0)
    }

    pub(in crate::authored) fn empty_insert_headers(
        &self,
        id: u64,
        sole: bool,
    ) -> Option<Vec<Range<usize>>> {
        let (index, _) = self.0.location(usize::try_from(id.checked_sub(1)?).ok()?)?;
        let block = &self.0.blocks[index];
        let start = self.line_span(id)?.start().checked_sub(block.start)?;
        let at = block
            .nodes
            .binary_search_by_key(&start, |n| n.span.start())
            .ok()?;
        let mut ranges = vec![];
        for parent in block.nodes[..at]
            .iter()
            .rev()
            .filter(|n| n.subtree_end > at)
        {
            let span = shifted(self.text(), parent.span, block.start as isize);
            let header = span.text(self.text())?;
            if header == "effects:" {
                if sole {
                    ranges.push(span.start()..span.end());
                }
                return Some(ranges);
            }
            if !header.starts_with("out(") {
                return None;
            }
            ranges.push(span.start()..span.end());
        }
        None
    }

    pub(in crate::authored) fn control_link_blocks(
        &self,
    ) -> impl Iterator<Item = (usize, Line<'_>)> {
        self.0.index.iter().enumerate().filter_map(|(i, entry)| {
            let Owner::Link(link) = entry.owner else {
                return None;
            };
            Some((link, self.0.blocks[i].bind(self.text())))
        })
    }

    pub(in crate::authored) fn property(&self, id: u64, key: &str) -> Option<Range<usize>> {
        let header = self.header(id)?;
        if let Some(range) = header.property_range(key) {
            return Some(range);
        }
        // A declaration can put a property on its own line.
        let (index, _) = self.0.location(usize::try_from(id.checked_sub(1)?).ok()?)?;
        let block = &self.0.blocks[index];
        let start = header.span.start().checked_sub(block.start)?;
        let at = block
            .nodes
            .binary_search_by_key(&start, |n| n.span.start())
            .ok()?;
        LineSpan::bind(&block.nodes, self.text(), block.start as isize, at).property_range(key)
    }

    fn header(&self, parser_id: u64) -> Option<Line<'_>> {
        let span = self.line_span(parser_id)?;
        Some(Line {
            text: span.text(self.text())?,
            span,
            children: Vec::new(),
        })
    }

    /// Inspect a snapshot using a temporary borrowed document. A fresh snapshot
    /// can lend the document its project without copying it.
    pub fn with_document<T>(self, inspect: impl FnOnce(&Document<'_>) -> T) -> (Self, T) {
        let snapshot = match Arc::try_unwrap(self.0) {
            Ok(snapshot) => snapshot,
            Err(shared) => {
                let result = inspect(&shared.bind(&shared.text));
                return (Self(shared), result);
            }
        };
        let source = snapshot.bind_source(&snapshot.text);
        let lines = snapshot.bind_lines(&snapshot.text);
        let document = Document {
            source,
            lines,
            project: snapshot.project,
            warnings: snapshot.warnings,
        };
        let result = inspect(&document);
        let snapshot = Self(Arc::new(Snapshot {
            project: document.project,
            warnings: document.warnings,
            ..snapshot
        }));
        (snapshot, result)
    }

    /// Reparse one changed declaration. The caller can reopen when the edit
    /// needs a full parse. Byte-identical input has no refresh.
    pub fn refresh(&self, text: &str) -> Option<Self> {
        if text.len() > self.0.limits.max_source_bytes() {
            return None;
        }
        let old = self.text();
        let prefix = old
            .bytes()
            .zip(text.bytes())
            .take_while(|(a, b)| a == b)
            .count();
        if prefix == old.len() && prefix == text.len() {
            return None;
        }
        let start = old.floor_char_boundary(prefix);
        let mut suffix = old[start..]
            .bytes()
            .rev()
            .zip(text[start..].bytes().rev())
            .take_while(|(a, b)| a == b)
            .count();
        while !old.is_char_boundary(old.len() - suffix)
            || !text.is_char_boundary(text.len() - suffix)
        {
            suffix -= 1;
        }
        let replaced = start..old.len() - suffix;
        let snapshot = &self.0;
        let i = declaration_at(&snapshot.blocks, replaced.start, |b| b.start)?;
        let before = snapshot.prepare_splice(i, replaced)?;
        snapshot.refresh_at(text.into(), before, None)
    }

    /// Locate the declaration that owns this byte, including its trailing trivia.
    pub fn declaration_range_at(&self, byte: usize) -> Option<Range<usize>> {
        let index = declaration_at(&self.0.blocks, byte, |block| block.start)?;
        let range = self.0.block_range(index);
        (byte <= range.end).then_some(range)
    }

    /// Refresh disjoint splices in source order, one per declaration. The
    /// anchors address the original snapshot. Retained bytes are copied once
    /// into a private buffer which can hold all intermediate lengths.
    pub fn refresh_declarations(&self, changes: &[(Range<usize>, String)]) -> Option<Self> {
        let mut remaining = self.text().len();
        let mut largest = remaining;
        let mut previous = remaining;
        for (range, replacement) in changes.iter().rev() {
            if range.end > previous || self.text().get(range.clone())? == replacement {
                return None;
            }
            remaining = remaining
                .checked_sub(range.len())?
                .checked_add(replacement.len())?;
            largest = largest.max(remaining);
            previous = range.start;
        }
        if largest > self.0.limits.max_source_bytes() {
            return None;
        }
        let mut changes = changes.iter().rev();
        let (range, replacement) = changes.next()?;
        let mut next = self.refresh_part(range.clone(), replacement, None, largest)?;
        for (range, replacement) in changes {
            next = next.refresh_in_place(range.clone(), replacement, None)?;
        }
        Some(next)
    }

    /// Apply a known byte splice to this snapshot and refresh one declaration.
    /// Returns None if the edit needs a full parse or leaves the text unchanged.
    pub fn refresh_splice(&self, replaced: Range<usize>, replacement: &str) -> Option<Self> {
        self.refresh_part(replaced, replacement, None, 0)
    }

    fn refresh_part(
        &self,
        replaced: Range<usize>,
        replacement: &str,
        plan: Option<movement::Part>,
        reserve_at_least: usize,
    ) -> Option<Self> {
        let old = self.text();
        let len = old
            .len()
            .checked_sub(replaced.len())?
            .checked_add(replacement.len())?;
        if len > self.0.limits.max_source_bytes() || old.get(replaced.clone())? == replacement {
            return None;
        }
        // Validate declaration containment before allocating a full-document copy.
        let snapshot = &self.0;
        let i = match &plan {
            Some(part) => part.block,
            None => declaration_at(&snapshot.blocks, replaced.start, |b| b.start)?,
        };
        let before = snapshot.prepare_splice(i, replaced.clone())?;
        let mut text = String::new();
        text.try_reserve_exact(len.max(reserve_at_least)).ok()?;
        text.push_str(&old[..replaced.start]);
        text.push_str(replacement);
        text.push_str(&old[replaced.end..]);
        snapshot.refresh_at(text, before, plan)
    }

    fn refresh_in_place(
        self,
        replaced: Range<usize>,
        replacement: &str,
        plan: Option<movement::Part>,
    ) -> Option<Self> {
        let mut snapshot = Arc::into_inner(self.0)?;
        let old = &snapshot.text;
        let len = old
            .len()
            .checked_sub(replaced.len())?
            .checked_add(replacement.len())?;
        if len > snapshot.limits.max_source_bytes() || old.get(replaced.clone())? == replacement {
            return None;
        }
        let block = match &plan {
            Some(part) => part.block,
            None => declaration_at(&snapshot.blocks, replaced.start, |block| block.start)?,
        };
        let before = snapshot.prepare_splice(block, replaced)?.into_owned();
        let mut text = std::mem::take(&mut snapshot.text).into_inner();
        debug_assert!(text.capacity() >= len);
        let buffer = text.as_ptr();
        text.replace_range(before.replaced.clone(), replacement);
        debug_assert_eq!(text.as_ptr(), buffer);
        snapshot.refresh_at(text, before, plan)
    }
}

struct PreviousSplice<'a> {
    block: usize,
    declaration: PreviousDeclaration<'a>,
    old_len: usize,
    removed_crlf: usize,
    replaced: Range<usize>,
}

impl PreviousSplice<'_> {
    fn into_owned(self) -> PreviousSplice<'static> {
        PreviousSplice {
            declaration: self.declaration.into_owned(),
            block: self.block,
            old_len: self.old_len,
            removed_crlf: self.removed_crlf,
            replaced: self.replaced,
        }
    }
}

impl Snapshot {
    fn prepare_splice(&self, block: usize, replaced: Range<usize>) -> Option<PreviousSplice<'_>> {
        let declaration = self.block_range(block);
        // The replacement must start on its own line. Other starts can
        // share a sparse scalar checkpoint with the previous declaration.
        if replaced.start < declaration.start
            || replaced.end > declaration.end
            || (declaration.start != 0 && !self.text[..declaration.start].ends_with(['\n', '\r']))
        {
            return None;
        }
        Some(PreviousSplice {
            block,
            declaration: PreviousDeclaration::new(&self.text, declaration)?,
            old_len: self.text.len(),
            removed_crlf: crlf_at(&self.text, &replaced),
            replaced,
        })
    }

    fn refresh_at(
        &self,
        text: String,
        before: PreviousSplice<'_>,
        plan: Option<movement::Part>,
    ) -> Option<OwnedEditSession> {
        let PreviousSplice {
            block: i,
            declaration,
            old_len,
            removed_crlf,
            replaced,
        } = before;
        let snapshot = self;
        let previous = RefreshBase {
            old_len,
            project: &snapshot.project,
            target: plan.as_ref().map(|p| &*p.target),
            warnings: &snapshot.warnings,
            limits: snapshot.limits,
            index: &snapshot.index,
            clip_ids: &snapshot.clip_ids,
            remaining: snapshot.remaining,
        };
        let mut refreshed = previous.parse(&text, replaced.clone(), declaration, i)?;
        let mut slots = snapshot.slots.clone();
        let target = previous.target.map(|row| (previous.project, row));
        let relocated = Arc::clone(
            plan.as_ref()
                .map_or(&snapshot.blocks[i].relocated, |p| &p.ids),
        );
        let extra = if relocated.is_empty() {
            slots.resize(snapshot, i, &mut refreshed.document)?
        } else {
            movement::assign(
                &mut refreshed.document,
                &snapshot.index[i],
                &relocated,
                target,
            )?;
            Arc::default()
        };
        let Spliced {
            project,
            warnings,
            comments,
            map,
            block,
            lines,
        } = previous.splice_metadata(i, refreshed.old_span, &text, refreshed.document)?;
        let fragment = refreshed.new_span.text(&text)?;
        let mut changed = Block::pack(fragment, block, &lines);
        let node_count = snapshot.node_count - snapshot.blocks[i].nodes.len() + changed.nodes.len();
        let limit = snapshot
            .limits
            .max_map_entries
            .min(snapshot.limits.max_parse_nodes);
        let sections =
            snapshot
                .sections
                .replace(i, fragment.len(), map, comments, snapshot.limits)?;
        if node_count > limit.checked_sub(sections.comment_count())? {
            return None;
        }
        changed.extra = extra;
        changed.relocated = relocated;
        changed.start = refreshed.new_span.start();
        let mut blocks = snapshot.blocks.clone();
        blocks[i] = changed;
        let delta = text.len() as isize - old_len as isize;
        if delta != 0 {
            for block in &mut blocks[i + 1..] {
                block.start = block.start.checked_add_signed(delta)?;
            }
        }
        let inserted = replaced.start..text.len().checked_sub(old_len - replaced.end)?;
        let crlf = snapshot.crlf - removed_crlf + crlf_at(&text, &inserted);
        let unique_tracks = match snapshot.index[i].owner {
            Owner::Track(row) if project.tracks[row].name != snapshot.project.tracks[row].name => {
                identity::unique_tracks(&project)
            }
            _ => snapshot.unique_tracks,
        };
        Some(OwnedEditSession(Arc::new(Snapshot {
            unique_tracks,
            crlf,
            project,
            blocks,
            node_count,
            id_order: Arc::clone(&snapshot.id_order),
            slots,
            sections,
            warnings,
            limits: snapshot.limits,
            form: Arc::clone(&snapshot.form),
            index: refreshed.index,
            clip_ids: Arc::clone(&snapshot.clip_ids),
            remaining: refreshed.remaining,
            text: text.into(),
            identity: Arc::new(()),
            transfer: None,
            isolation: None,
            previous: Some(RefreshOrigin {
                identity: Arc::downgrade(&snapshot.identity),
                owner: snapshot.index[i].owner,
                replaced,
                inserted,
            }),
        })))
    }
}

impl OwnedEditSession {
    /// Keep an already parsed editor session without rebuilding its index.
    pub fn from_session(session: EditSession<'_>) -> Self {
        let text = session.document.source.text.into();
        Self::pack(session, text)
    }

    fn pack(session: EditSession<'_>, text: Shared<String>) -> Self {
        let Document {
            project,
            warnings,
            source,
            lines,
        } = session.document;
        let mut id_order: Vec<_> = (0..session.index.len())
            .filter(|&i| session.index[i].before < session.index[i].after)
            .collect();
        id_order.sort_unstable_by_key(|&i| session.index[i].before);
        let blocks: Vec<_> = source
            .blocks
            .into_iter()
            .zip(session.index.iter())
            .map(|(line, entry)| Block::pack(source.text, line, &lines[entry.before..entry.after]))
            .collect();
        let sections = Sections::split(
            source.map,
            source.comments,
            blocks
                .iter()
                .map(|b| b.start)
                .chain(std::iter::once(source.text.len())),
        );
        let node_count = blocks.iter().map(|block| block.nodes.len()).sum();
        Self(Arc::new(Snapshot {
            unique_tracks: identity::unique_tracks(&project),
            text,
            crlf: crlf_at(source.text, &(0..source.text.len())),
            project,
            blocks,
            node_count,
            id_order: id_order.into(),
            slots: Slots::new(lines.len()),
            sections,
            warnings,
            limits: session.limits,
            form: Arc::new(FormBlocks::new(&session.index)),
            index: session.index,
            clip_ids: session.clip_ids,
            remaining: session.remaining,
            identity: Arc::new(()),
            transfer: None,
            isolation: None,
            previous: None,
        }))
    }
}

fn crlf_at(text: &str, range: &Range<usize>) -> usize {
    // Include pairs that touch the splice, including an empty splice between CR and LF.
    let start = range.start.saturating_sub(1);
    let end = range.end.saturating_add(1).min(text.len());
    text.as_bytes()[start..end]
        .windows(2)
        .filter(|pair| *pair == b"\r\n")
        .count()
}

impl Snapshot {
    fn block_range(&self, index: usize) -> Range<usize> {
        self.blocks[index].start
            ..self
                .blocks
                .get(index + 1)
                .map_or(self.text.len(), |b| b.start)
    }

    fn id_block(&self, id: usize) -> Option<usize> {
        let slot = self
            .id_order
            .partition_point(|&i| self.index[i].after <= id);
        self.id_order.get(slot).copied()
    }

    fn owner_block(&self, owner: EditOwner) -> Option<usize> {
        let id = match owner {
            EditOwner::Tracks(_, _) => return None,
            EditOwner::Track(row) => self.project.tracks.get(row)?.id.0,
            EditOwner::Clip(slot) => self.project.clips.get(slot)?.id.0,
            EditOwner::Bus(index) => self.project.buses.get(index)?.id.0,
        };
        self.location(usize::try_from(id.checked_sub(1)?).ok()?)
            .map(|(block, _)| block)
    }

    fn bind_blocks<'a>(&self, text: &'a str) -> Vec<Line<'a>> {
        self.blocks.iter().map(|block| block.bind(text)).collect()
    }

    fn bind_source<'a>(&self, text: &'a str) -> SourceTree<'a> {
        let (map, comments) = self.sections.bind();
        SourceTree {
            text,
            blocks: self.bind_blocks(text),
            comments,
            map,
        }
    }

    fn bind<'a>(&self, text: &'a str) -> Document<'a> {
        Document {
            project: self.project.clone(),
            warnings: self.warnings.clone(),
            source: self.bind_source(text),
            lines: self.bind_lines(text),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fmt::Write;

    const SOURCE: &str = "// 🎼\r\n@project \"Owned\"\r\n  time_signature: 3/4\r\n\
        @track t\r\n  clip: c [1:1 - 2:1], name: a, x2\r\n\
        @clip c\r\n  - lead | preset: p\r\n    @1/129q C4 q // 🎸\r\n\
        @preset p | source: builtin\r\n@group g | members: [a]\r\n@marker m @1.23456";

    #[test]
    fn indexed_track_and_placement_views_follow_parser_ordinals_across_refresh() {
        let text = "@preset p | source: builtin\r\n@clip pad\r\n  - keys | preset: p\r\n    @0 C4 q\r\n\r\n@clip tail | length: q\r\n\r\n@track other\r\n@track lead\r\n  clip: pad [0 - 4], name: \"🎵\" // alias\r\n  clip: tail [8 - 9]";
        let session = OwnedEditSession::open(text, SourceLimits::default()).unwrap();
        let moved = session
            .refresh(&text.replace("[8 - 9]", "[9 - 10]"))
            .unwrap();
        for reader in [&session, &moved] {
            let source = reader.source(reader.text()).unwrap();
            let row = reader.track_block(1).unwrap();
            compare_lines(std::slice::from_ref(&row), &source.blocks[4..]);
            for (slot, child) in row.children.iter().enumerate() {
                let header = reader.placement_header(1, slot).unwrap();
                assert_eq!((header.span, header.text), (child.span, child.text));
                assert!(header.children.is_empty());
            }
            assert!(reader.placement_header(0, 0).is_none());
            assert!(reader.placement_header(1, 2).is_none());
            assert!(reader.track_block(2).is_none());
        }
    }

    #[test]
    fn form_index_follows_a_local_edit_before_the_marker() {
        let src = concat!(
            "@project \"One\"\r\n  tempo: 90 // keep\r\n",
            "@track line\r\n  // row\r\n",
            "@marker tail @5:1 // keep\r\n@section outro [5:1 - 7:1]\r\n"
        );
        let reader = OwnedEditSession::open(src, SourceLimits::default()).unwrap();
        let shifted = reader
            .refresh(&src.replace("@track line", "@track longer_name"))
            .unwrap();
        for snapshot in [&reader, &shifted] {
            let read = |owner| &snapshot.text()[snapshot.form_range(owner).unwrap()];
            assert_eq!(read(FormOwner::Header), "@project \"One\"\r\n  tempo: 90");
            assert_eq!(read(FormOwner::Marker(0)), "@marker tail @5:1");
            assert_eq!(read(FormOwner::Section(0)), "@section outro [5:1 - 7:1]");
            assert!(snapshot.form_range(FormOwner::Marker(1)).is_none());
        }
    }

    fn compare_lines(owned: &[Line<'_>], fresh: &[Line<'_>]) {
        assert_eq!(owned.len(), fresh.len());
        for (a, b) in owned.iter().zip(fresh) {
            assert_eq!(a.text, b.text);
            assert_eq!(a.span, b.span);
            compare_lines(&a.children, &b.children);
        }
    }

    fn compare_with_open(session: &OwnedEditSession, source: &str) {
        let document = session.document(source).unwrap();
        let syntax = session.source(source).unwrap();
        let fresh = EditSession::open(source, Default::default()).unwrap();
        let fresh = fresh.document();
        assert_eq!(document.source.text.as_ptr(), source.as_ptr());
        assert_eq!(syntax.text.as_ptr(), source.as_ptr());
        assert_eq!(
            serde_json::to_vec(session.project()).unwrap(),
            serde_json::to_vec(&fresh.project).unwrap()
        );
        assert_eq!(document.warnings, fresh.warnings);
        assert_eq!(document.lines, fresh.lines);
        assert_eq!(document.source.comments, fresh.source.comments);
        assert_eq!(syntax.comments, fresh.source.comments);
        compare_lines(&document.source.blocks, &fresh.source.blocks);
        compare_lines(&syntax.blocks, &fresh.source.blocks);
        for (byte, _) in source.char_indices() {
            let span = ByteSpan::checked(source, byte, byte).unwrap();
            assert_eq!(
                document.source.utf16_range(span).unwrap(),
                fresh.source.utf16_range(span).unwrap(),
            );
        }
    }

    #[test]
    fn owned_refresh_replaces_a_saturated_owner_and_updates_the_warning_total() {
        let mut text = String::from(
            "@marker before @1.23456\r\n@clip gain | automation: master.vol, length: 32q\r\n",
        );
        for _ in 0..MAX_AUTHORING_WARNINGS {
            text.push_str("  @1/256q -30dB\r\n");
        }
        text.push_str("@marker after @5.23456\r\n");
        let initial = OwnedEditSession::open(&text, Default::default()).unwrap();
        let last = text.rfind("1/256q").unwrap();
        let next = initial.refresh_splice(last..last + 6, "1/128q").unwrap();
        assert_eq!(next.refreshed_owner(), Some(EditOwner::Clip(0)));
        let fresh = EditSession::open(next.text(), Default::default()).unwrap();
        assert_eq!(next.warnings(), fresh.document().warnings);
        let next = next.refresh_splice(last..last + 6, "1/256q").unwrap();
        assert_eq!(next.warnings(), initial.warnings());
    }

    #[test]
    fn owned_refresh_refuses_when_hidden_retained_hints_would_become_visible() {
        let mut text = String::from("@clip gain | automation: master.vol, length: 32q\n");
        for _ in 0..MAX_AUTHORING_WARNINGS {
            text.push_str("  @1/256q -30dB\n");
        }
        text.push_str("@marker hidden @5.23456\n");
        let reader = OwnedEditSession::open(&text, Default::default()).unwrap();
        let last = text.rfind("1/256q").unwrap();
        assert!(reader.refresh_splice(last..last + 6, "1/128q").is_none());

        // A retained summary after the edited owner locates the first
        // suppressed warning, but cannot recover the warning itself.
        let text = text.replace("  @1/256q -30dB\n@marker", "@marker");
        let reader = OwnedEditSession::open(
            &format!("{text}@marker later @6.23456\n"),
            Default::default(),
        )
        .unwrap();
        let last = text.rfind("1/256q").unwrap();
        assert!(reader.refresh_splice(last..last + 6, "1/128q").is_none());
    }

    #[test]
    fn owned_editor_rebinds_exact_text_and_refreshes_independent_snapshots() {
        let base = {
            let text = SOURCE.to_owned();
            OwnedEditSession::open(&text, Default::default()).unwrap()
        };
        assert_eq!(base.text(), SOURCE);
        assert!(!base.document(SOURCE).unwrap().warnings.is_empty());
        let fork = base.clone();
        assert!(Arc::ptr_eq(&base.0, &fork.0));
        let next_text = SOURCE.replace("x2", "x3");
        let next = base.refresh(&next_text).unwrap();
        let third_text = next_text.replace("🎸", "🎹");
        let third = next.refresh(&third_text).unwrap();
        assert!(base.document(&next_text).is_none());
        assert!(base.source(&next_text).is_none());
        assert!(next.document(&third_text).is_none());
        assert!(third.refresh(&third_text).is_none());
        for (snapshot, text) in [(&fork, SOURCE), (&next, &next_text), (&third, &third_text)] {
            compare_with_open(snapshot, text);
        }
    }

    #[test]
    fn known_splice_reuses_unedited_syntax_and_keeps_owner_receipts() {
        let base = OwnedEditSession::open(SOURCE, Default::default()).unwrap();
        let old_owner = base.owner_range(EditOwner::Track(0)).unwrap();
        let at = SOURCE.find("x2").unwrap();
        let edited = SOURCE.replace("x2", "x12 // 🎹");
        let next = base.refresh_splice(at..at + 2, "x12 // 🎹").unwrap();
        assert_eq!(next.text(), edited);
        assert_eq!(
            next.refreshed_range(),
            Some((at..at + 2, at..at + "x12 // 🎹".len()))
        );
        assert!(next.refreshed_from(&base, EditOwner::Track(0)));
        assert!(!next.refreshed_from(&base, EditOwner::Clip(0)));
        assert!(!next.same_snapshot(&base));

        let new_owner = next.owner_range(EditOwner::Track(0)).unwrap();
        assert_eq!(old_owner.start, new_owner.start);
        assert_eq!(new_owner.end - old_owner.end, edited.len() - SOURCE.len());
        let i = declaration_at(&base.0.blocks, old_owner.start, |block| block.start).unwrap();
        for (slot, (old, new)) in base.0.blocks.iter().zip(&next.0.blocks).enumerate() {
            assert_eq!(Arc::ptr_eq(&old.nodes, &new.nodes), slot != i);
            assert_eq!(Arc::ptr_eq(&old.ids, &new.ids), slot != i);
        }
        let rebuilt: String = next
            .declaration_ranges()
            .map(|range| &next.text()[range])
            .collect();
        assert_eq!(rebuilt, edited);
        compare_with_open(&next, &edited);

        let parsed = next.document(&edited).unwrap();
        for (i, span) in parsed.lines.iter().enumerate() {
            assert_eq!(next.line_span(i as u64 + 1), Some(*span));
        }
        let moved_clip = next.clip_block(0).unwrap();
        let fresh_clip = parsed
            .source
            .blocks
            .iter()
            .find(|line| line.text == "@clip c")
            .unwrap();
        compare_lines(
            std::slice::from_ref(&moved_clip),
            std::slice::from_ref(fresh_clip),
        );
        assert!(next.track_header(0).unwrap().children.is_empty());

        let (base, ()) = base.with_document(|_| ());
        assert!(next.refreshed_from(&base, EditOwner::Track(0)));
        let independent = OwnedEditSession::open(SOURCE, Default::default()).unwrap();
        assert!(!next.refreshed_from(&independent, EditOwner::Track(0)));
    }

    #[test]
    fn track_refresh_reuses_the_clip_index_for_new_and_missing_references() {
        let text =
            "@track row\n  clip: a [0 - 1]\n@clip a | length: q\n@clip \"été 🎹\" | length: q\n";
        let base = OwnedEditSession::open(text, Default::default()).unwrap();
        let at = text.find("clip: a").unwrap() + "clip: ".len();
        let target = "\"été 🎹\"";
        let known = base.refresh_splice(at..at + 1, target).unwrap();
        let missing = known
            .refresh_splice(at..at + target.len(), "missing")
            .unwrap();
        for (snapshot, id) in [(&known, Some(base.project().clips[1].id)), (&missing, None)] {
            let PlacedContent::Shared(reference) =
                &snapshot.project().tracks[0].placements[0].content
            else {
                panic!("expected a shared clip reference");
            };
            assert_eq!(reference.id, id);
            assert!(Arc::ptr_eq(&base.0.clip_ids, &snapshot.0.clip_ids));
            compare_with_open(snapshot, snapshot.text());
        }
    }

    #[test]
    fn track_transfer_reuses_the_removal_buffer_and_preserves_source_locations() {
        let prefix = "@clip c | length: q\r\n".to_owned() + &"// 🎼\r\n".repeat(8192);
        let moved = "  clip: c [0 - 1], name: \"🎸\"\r\n";
        let inserted = "  clip: c [10 - 12], name: \"🎸\" // 🎹\r\n";
        let source = format!("{prefix}@track from\r\n{moved}@track to\r\n");
        let expected = format!("{prefix}@track from\r\n@track to\r\n{inserted}");
        let base = OwnedEditSession::open(&source, Default::default()).unwrap();
        let original = base.shared_text();
        assert!(Shared::ptr_eq(&original, &base.shared_text()));
        assert!(std::ptr::eq(original.as_str(), base.text()));
        let remove_at = source.find(moved).unwrap();
        let removal = remove_at..remove_at + moved.len();
        let at = source.len();
        let before_tail = at - moved.len();
        let id = base.project().tracks[0].placements[0].id;
        let next = base
            .refresh_track_move((0, 0), (1, 0), [(removal.clone(), ""), (at..at, inserted)])
            .unwrap();
        let published = next.shared_text();
        assert!(Shared::ptr_eq(&published, &next.shared_text()));
        assert!(std::ptr::eq(published.as_str(), next.text()));
        assert!(!Shared::ptr_eq(&original, &published));
        assert_eq!(next.text(), expected);
        assert_eq!(next.newline(), "\r\n");
        assert!(next.refreshed_from(&base, EditOwner::Tracks(0, 1)));
        assert_eq!(
            next.track_change(0),
            Some((removal.clone(), remove_at..remove_at))
        );
        assert_eq!(
            next.track_change(1),
            Some((at..at, before_tail..expected.len()))
        );
        assert_eq!(next.project().tracks[1].placements[0].id, id);
        let syntax = next.source(next.text()).unwrap();
        let fresh = EditSession::open(&expected, Default::default()).unwrap();
        compare_lines(&syntax.blocks, &fresh.document().source.blocks);
        assert_eq!(syntax.comments, fresh.document().source.comments);
        let name = expected.find('🎸').unwrap();
        let span = ByteSpan::checked(&expected, name, name + '🎸'.len_utf8()).unwrap();
        assert_eq!(
            syntax.utf16_range(span).unwrap(),
            fresh.document().source.utf16_range(span).unwrap()
        );
        let middle_of_name = source.find('🎸').unwrap() + 1;
        assert!(
            base.refresh_track_move(
                (0, 0),
                (1, 0),
                [(middle_of_name..removal.end, ""), (at..at, inserted)]
            )
            .is_none()
        );
        let restored = next
            .refresh_track_move(
                (1, 0),
                (0, 0),
                [
                    (before_tail..expected.len(), ""),
                    (remove_at..remove_at, moved),
                ],
            )
            .unwrap();
        assert_eq!(restored.text(), source);
        assert_eq!(restored.project().tracks[0].placements[0].id, id);
        assert_eq!(base.text(), source);
        assert!(std::ptr::eq(original.as_str(), base.text()));
        drop(next);
        assert_eq!(published.as_str(), expected);
    }

    #[test]
    fn known_splice_declines_changes_outside_one_valid_declaration() {
        let base = OwnedEditSession::open(SOURCE, Default::default()).unwrap();
        let broken_utf8 = SOURCE.find('🎼').unwrap() + 1;
        assert!(base.refresh_splice(broken_utf8..broken_utf8, "x").is_none());
        let at = SOURCE.find("x2").unwrap();
        assert!(base.refresh_splice(at..at + 2, "x2").is_none());
        assert!(base.refresh_splice(at..SOURCE.len(), "x3").is_none());
        assert!(
            base.refresh_splice(at..at + 2, "x3\n@track second")
                .is_none()
        );
        assert!(base.refresh_splice(at..at + 2, "x0").is_none());
        let at = SOURCE.find("C4 q").unwrap();
        assert!(base.refresh_splice(at..at + 4, "C4 0q").is_none());
        assert_eq!(base.text(), SOURCE);
    }

    #[test]
    fn newline_hint_follows_crlf_pairs_across_splice_boundaries() {
        let source = "@track row\r\n  clip: c [0 - 1]\n@clip c | length: q";
        let base = OwnedEditSession::open(source, Default::default()).unwrap();
        let at = source.find('\r').unwrap();
        assert_eq!(base.newline(), "\r\n");
        let unix = base.refresh_splice(at..at + 1, "").unwrap();
        assert_eq!(unix.newline(), "\n");
        let restored = unix.refresh_splice(at..at, "\r").unwrap();
        assert_eq!(restored.newline(), "\r\n");
        assert_eq!(restored.text(), source);
    }

    #[test]
    fn owned_editor_lends_fresh_document_and_preserves_shared_snapshots() {
        let base = OwnedEditSession::open(SOURCE, Default::default()).unwrap();
        let tracks = base.project().tracks.as_ptr();
        let (base, hints) = base.with_document(|document| {
            assert_eq!(document.project.tracks.as_ptr(), tracks);
            document.warnings.clone()
        });
        let fork = base.clone();
        let (fork, ()) = fork.with_document(|document| assert_eq!(document.warnings, hints));
        assert!(Arc::ptr_eq(&base.0, &fork.0));
        compare_with_open(&base, SOURCE);
    }

    #[test]
    fn owned_editor_requires_reopen_for_global_edits_and_retains_limits() {
        let base = OwnedEditSession::open(SOURCE, Default::default()).unwrap();
        assert!(
            base.refresh(&SOURCE.replace("x2", "x3").replace("C4", "D4"))
                .is_none()
        );
        assert!(base.refresh(&SOURCE.replace("C4 q", "C4 0q")).is_none());
        let limits = SourceLimits {
            max_parse_nodes: 128,
            ..Default::default()
        };
        let short = "@track t\n  clip: c [0 - 1]\n@clip c | length: 1q\n";
        let restricted = OwnedEditSession::open(short, limits).unwrap();
        let mut oversized = String::from("@track t\n");
        for _ in 0..129 {
            writeln!(oversized, "  clip: c [0 - 1]").unwrap();
        }
        oversized.push_str("@clip c | length: 1q\n");
        assert!(restricted.refresh(&oversized).is_none());
        assert!(OwnedEditSession::open(&oversized, limits).is_err());
        assert_eq!(restricted.text(), short);
    }

    #[test]
    fn incremental_refresh_survives_wide_lengths_in_other_declarations() {
        // Tied coprime tuplet denominators exceed MAX_PARSE_DENOMINATOR (1_000_000),
        // populating `length_spellings` (1001 * 1003 = 1_004_003).
        let mut filler = String::new();
        for i in 0..40 {
            writeln!(
                filler,
                "@clip pad_{i}\n  - v | preset: p\n    @0 C4 q\n    @1 D4 q\n    @2 E4 q\n    @3 G4 q"
            )
            .unwrap();
        }
        let source = format!(
            r#"@preset p | source: builtin
@clip wide_clip
  - v | preset: p
    @0 C4 q1001:1~q1003:1
{filler}@clip target
  - v | preset: p
    @0 C4 q
    @1 D4 q
"#
        );
        let base = OwnedEditSession::open(&source, Default::default()).unwrap();
        assert!(
            !base.project().length_spellings.is_empty(),
            "fixture must exercise non-empty length_spellings"
        );

        // Editing an unrelated declaration must stay incremental (bounded parse bytes).
        let at = source.rfind("C4 q").unwrap();
        let probe = crate::probe::scope();
        let next = base.refresh_splice(at..at + 4, "E4 h").unwrap();
        assert!(
            probe.parsed_bytes() < 256,
            "expected incremental parse, parsed {} bytes of {}",
            probe.parsed_bytes(),
            source.len()
        );
        compare_with_open(&next, next.text());

        // Adding a new wide length to `target` must also stay incremental and
        // merge the exact same `length_spellings` as a cold parse.
        let at2 = next.text().rfind("D4 q").unwrap();
        let probe2 = crate::probe::scope();
        let with_wide = next
            .refresh_splice(at2..at2 + 4, "D4 q1007:1~q1009:1")
            .unwrap();
        assert!(
            probe2.parsed_bytes() < 256,
            "expected incremental parse when adding wide length, parsed {} bytes",
            probe2.parsed_bytes()
        );
        compare_with_open(&with_wide, with_wide.text());

        // Editing a note in `wide_clip` while keeping its wide length stays incremental.
        let at3 = with_wide.text().find("C4 q1001:1~q1003:1").unwrap();
        let probe3 = crate::probe::scope();
        let same_wide = with_wide.refresh_splice(at3..at3 + 2, "F4").unwrap();
        assert!(probe3.parsed_bytes() < 256);
        compare_with_open(&same_wide, same_wide.text());

        // Removing the wide length from `wide_clip` safely falls back (`None`) so
        // stale length spellings are never kept.
        let at4 = same_wide.text().find("q1001:1~q1003:1").unwrap();
        assert!(same_wide.refresh_splice(at4..at4 + 15, "q").is_none());
    }
}
