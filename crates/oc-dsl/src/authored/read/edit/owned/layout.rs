//! A single declaration can enter or leave at a proven block boundary.
use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Clip,
    Track,
    Preset,
    Bus,
}

impl Kind {
    fn keyword(text: &str) -> Option<Self> {
        Some(match text.split_whitespace().next()? {
            "@clip" | "@pattern" | "@phrase" => Self::Clip,
            "@track" => Self::Track,
            "@preset" | "@kit" => Self::Preset,
            "@bus" => Self::Bus,
            _ => return None,
        })
    }

    fn owner(owner: Owner) -> Option<(Self, usize)> {
        Some(match owner {
            Owner::Clip(i) => (Self::Clip, i),
            Owner::Track(i) => (Self::Track, i),
            Owner::Preset(i) => (Self::Preset, i),
            Owner::Bus(i) => (Self::Bus, i),
            _ => return None,
        })
    }

    fn at(self, i: usize) -> Owner {
        match self {
            Self::Clip => Owner::Clip(i),
            Self::Track => Owner::Track(i),
            Self::Preset => Owner::Preset(i),
            Self::Bus => Owner::Bus(i),
        }
    }

    fn insert(
        self,
        project: &mut Project,
        names: &mut Arc<HashMap<String, ClipId>>,
        at: usize,
        mut added: Project,
    ) -> Option<()> {
        match self {
            Self::Clip => {
                let clip = added.clips.pop()?;
                if names.contains_key(&clip.name)
                    || project.definitions().any(|other| other.name == clip.name)
                {
                    return None;
                }
                Arc::make_mut(names).insert(clip.name.clone(), clip.id);
                project.clips.insert(at, clip);
            }
            Self::Track => {
                let track = added.tracks.pop()?;
                // Named placements and inline names participate in retained
                // parser bindings. Their attachment needs a full graph read.
                if track.placements.iter().any(|placement| {
                    placement.name.is_some()
                        || !matches!(placement.content, PlacedContent::Shared(_))
                }) {
                    return None;
                }
                project.tracks.insert(at, track);
            }
            Self::Preset => {
                let preset = added.presets.pop()?;
                if project
                    .presets
                    .iter()
                    .any(|other| other.name == preset.name)
                {
                    return None;
                }
                project.presets.insert(at, preset);
            }
            Self::Bus => project.buses.insert(at, added.buses.pop()?),
        }
        project.length_spellings.merge(&added.length_spellings);
        Some(())
    }

    fn remove(
        self,
        project: &mut Project,
        names: &mut Arc<HashMap<String, ClipId>>,
        at: usize,
    ) -> Option<()> {
        match self {
            Self::Clip => {
                let clip = project.clips.get(at)?;
                if project.tracks.iter().flat_map(|track| &track.placements).any(|placement| {
                    matches!(&placement.content, PlacedContent::Shared(reference) if reference.id == Some(clip.id))
                }) {
                    return None;
                }
                Arc::make_mut(names).remove(&clip.name);
                project.clips.remove(at);
            }
            Self::Track => {
                if project.tracks.get(at)?.placements.iter().any(|placement| {
                    placement.name.is_some()
                        || !matches!(placement.content, PlacedContent::Shared(_))
                }) {
                    return None;
                }
                project.tracks.remove(at);
            }
            Self::Preset => {
                project.presets.remove(at);
            }
            Self::Bus => {
                project.buses.remove(at);
            }
        }
        Some(())
    }
}

impl OwnedEditSession {
    /// Keep untouched syntax and parser IDs when one top-level declaration
    /// is inserted or removed at an exact indexed block boundary.
    pub fn refresh_layout(&self, replaced: Range<usize>, replacement: &str) -> Option<Self> {
        let old = &self.0;
        let retained = old.text.get(..replaced.start)?;
        if !retained.is_empty() && !retained.ends_with('\n') {
            return None;
        }
        let suffix = old.text.get(replaced.end..)?;
        let len = retained
            .len()
            .checked_add(replacement.len())?
            .checked_add(suffix.len())?;
        if len > old.limits.max_source_bytes() {
            return None;
        }
        let index = match old
            .blocks
            .binary_search_by_key(&replaced.start, |block| block.start)
        {
            Ok(index) => index,
            Err(index) if replaced.start == old.text.len() => index,
            _ => return None,
        };
        let deleting = !replaced.is_empty() && replacement.is_empty();
        let inserting = replaced.is_empty()
            && !replacement.is_empty()
            && (suffix.is_empty() || replacement.ends_with('\n'));
        let (kind, at) = if deleting {
            if index >= old.index.len() || old.block_range(index) != replaced {
                return None;
            }
            Kind::owner(old.index[index].owner)?
        } else if inserting {
            if matches!(
                old.index.get(index).map(|entry| entry.owner),
                Some(Owner::Version)
            ) {
                return None;
            }
            let kind = Kind::keyword(replacement)?;
            let at = old.index[..index]
                .iter()
                .filter(|entry| {
                    Kind::owner(entry.owner).is_some_and(|(entry_kind, _)| entry_kind == kind)
                })
                .count();
            (kind, at)
        } else {
            return None;
        };

        let mut text = String::new();
        text.try_reserve_exact(len).ok()?;
        text.push_str(retained);
        text.push_str(replacement);
        text.push_str(suffix);

        let mut project = old.project.clone();
        let mut clip_ids = Arc::clone(&old.clip_ids);
        let mut slots = old.slots.clone();
        let mut blocks = old.blocks.clone();
        let mut entries = old.index.to_vec();
        let removed_nodes;
        let removed_warnings;
        let remaining;
        let added = if deleting {
            let entry = entries.remove(index);
            // A removed spelling may have been the winning global spelling.
            if !entry.lengths.is_empty() {
                return None;
            }
            let block = blocks.remove(index);
            slots.splice_block(index, block.ids.len(), 0)?;
            removed_nodes = block.nodes.len();
            removed_warnings = entry.warnings;
            remaining = old.remaining.reclaim(entry.spent);
            kind.remove(&mut project, &mut clip_ids, at)?;
            None
        } else {
            let mut reader = Reader::new(replacement, old.limits);
            reader.budget = old.remaining;
            reader.id_base = old.slots.capacity();
            reader.index = Some(Index {
                remaining: old.remaining,
                entries: Vec::new(),
                warnings: 0,
                all_lengths: LengthSpellings::default(),
            });
            kind.at(at).seed(&mut reader, &old.project, &old.clip_ids)?;
            let mut part = read_document(replacement, old.limits, &mut reader).ok()?;
            let [line] = part.source.blocks.as_slice() else {
                return None;
            };
            if line.span.start() != 0 {
                return None;
            }
            let (_, mut entry) = reader.index.take()?.entries.pop()?;
            if Kind::owner(entry.owner) != Some((kind, 0)) {
                return None;
            }
            kind.insert(&mut project, &mut clip_ids, at, part.project)?;
            if project.length_spellings != old.project.length_spellings {
                return None;
            }
            let ids = slots.reserve_tail(part.lines.len(), old.limits)?;
            slots.splice_block(index, 0, ids.len())?;
            entry.before = ids.start;
            entry.after = ids.end;
            entry.owner = kind.at(at);
            let mut block = Block::pack(replacement, part.source.blocks.pop()?, &part.lines);
            block.start = replaced.start;
            removed_nodes = 0;
            removed_warnings = 0;
            remaining = reader.budget;
            Some((
                block,
                entry,
                part.source.map,
                part.source.comments,
                part.warnings,
            ))
        };
        let change = replacement.len() as isize - replaced.len() as isize;
        for (block, entry) in blocks[index..].iter_mut().zip(&mut entries[index..]) {
            block.start = block.start.checked_add_signed(change)?;
            if let Some((other, ordinal)) = Kind::owner(entry.owner)
                && other == kind
            {
                let ordinal = ordinal.checked_add_signed(if deleting { -1 } else { 1 })?;
                entry.owner = kind.at(ordinal);
            }
        }
        let mut node_count = old.node_count.checked_sub(removed_nodes)?;
        let (warnings, sections) = if let Some((block, entry, map, comments, warnings)) = added {
            node_count = node_count.checked_add(block.nodes.len())?;
            blocks.insert(index, block);
            entries.insert(index, entry);
            let sections = Sections::split(map, comments, [0, replacement.len()].into_iter());
            (warnings, Some(sections))
        } else {
            (Vec::new(), None)
        };
        let sections = old
            .sections
            .splice_block(index, deleting, sections, old.limits)?;
        if node_count
            > old
                .limits
                .max_map_entries
                .min(old.limits.max_parse_nodes)
                .checked_sub(sections.comment_count())?
        {
            return None;
        }
        let old_span = ByteSpan::checked(&old.text, replaced.start, replaced.end).ok()?;
        let warnings = splice::splice_warnings(
            &old.warnings,
            warnings,
            removed_warnings,
            old_span,
            &text,
            change,
        )?;
        let crlf = old
            .crlf
            .checked_sub(crlf_at(&old.text, &replaced))?
            .checked_add(crlf_at(
                &text,
                &(replaced.start..replaced.start + replacement.len()),
            ))?;
        let mut id_order: Vec<_> = (0..entries.len())
            .filter(|&i| entries[i].before < entries[i].after)
            .collect();
        id_order.sort_unstable_by_key(|&i| entries[i].before);
        Some(Self(Arc::new(Snapshot {
            unique_tracks: identity::unique_tracks(&project),
            text: text.into(),
            project,
            crlf,
            blocks,
            node_count,
            id_order: id_order.into(),
            slots,
            sections,
            warnings,
            limits: old.limits,
            form: Arc::new(FormBlocks::new(&entries)),
            index: entries.into(),
            clip_ids,
            remaining,
            identity: Arc::new(()),
            previous: None,
            transfer: None,
            isolation: None,
        })))
    }
}

#[test]
fn layout_refresh_retains_sparse_ids_comments_and_clock_after_insert_and_delete() {
    let base = "@project\r\n  time_signature: 3/4\r\n@clip c | length: 4q\r\n@track left\r\n@track keep\r\n  clip: c [2:1 - 3:1] // 🎵\r\n";
    let original = OwnedEditSession::open(base, SourceLimits::default()).unwrap();
    let placement = original.project().tracks[1].placements[0].id;
    let at = base.find("@track keep").unwrap();
    let added = "@track added\r\n  clip: c [1:1 - 2:1] // 🎸\r\n";
    let next = original.refresh_layout(at..at, added).unwrap();
    assert_eq!(next.project().tracks[2].placements[0].id, placement);
    let cold = super::super::super::parse_document(next.text()).unwrap();
    let warm = next.document(next.text()).unwrap();
    assert_eq!(serialize(&warm.project), serialize(&cold.project));
    assert_eq!(warm.source.comments, cold.source.comments);
    assert_eq!(warm.warnings, cold.warnings);
    for (at, _) in next.text().char_indices() {
        let point = ByteSpan::checked(next.text(), at, at).unwrap();
        assert_eq!(
            warm.source.utf16_range(point).ok(),
            cold.source.utf16_range(point).ok()
        );
    }
    let restored = next.refresh_layout(at..at + added.len(), "").unwrap();
    assert_eq!(restored.text(), base);
    assert_eq!(restored.project(), original.project());
    assert_eq!(
        restored.line_span(placement.0),
        original.line_span(placement.0)
    );
}
