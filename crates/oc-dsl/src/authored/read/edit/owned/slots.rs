//! The opening parse reserves a contiguous ID range per declaration. An edit
//! can add children without renumbering later declarations. The header keeps
//! its ID, while excess children share a bounded, recyclable slot table.
//! These are reader locations only. Persistent IDs come from reconciliation.
use super::*;

#[derive(Clone, Debug)]
pub(super) struct Slots {
    base: usize,
    pub(super) count: usize,
    spill: Arc<Spill>,
    pub(super) moved: Arc<HashMap<usize, (usize, usize)>>,
}

#[derive(Debug, Default, Clone)]
struct Spill {
    // By zero-based slot beyond the opening parse, then (block, local ordinal).
    owners: Vec<Option<(usize, usize)>>,
    free: Vec<usize>,
}

impl Slots {
    pub(super) fn new(count: usize) -> Self {
        Self {
            base: count,
            count,
            spill: Arc::default(),
            moved: Arc::default(),
        }
    }

    pub(super) fn capacity(&self) -> usize {
        self.base + self.spill.owners.len()
    }

    pub(super) fn lookup(&self, index: usize) -> Option<(usize, usize)> {
        *self.spill.owners.get(index.checked_sub(self.base)?)?
    }

    pub(super) fn resize(
        &mut self,
        previous: &Snapshot,
        i: usize,
        fragment: &mut Document<'_>,
    ) -> Option<Arc<[usize]>> {
        let block = &previous.blocks[i];
        let entry = &previous.index[i];
        let old = block.ids.len();
        let new = fragment.lines.len();
        let initial = entry.after - entry.before;
        if new == initial && old == initial {
            return Some(Arc::clone(&block.extra));
        }
        if !matches!(entry.owner, Owner::Clip(_) | Owner::Track(_)) || initial == 0 || new == 0 {
            return None;
        }
        self.count = self.count.checked_sub(old)?.checked_add(new)?;
        let needed = new.saturating_sub(initial);
        let extra = if needed == block.extra.len() {
            Arc::clone(&block.extra)
        } else {
            // Inline placements carry both a placement and a definition ID.
            let limit = previous
                .limits
                .max_parse_nodes
                .min(previous.limits.max_map_entries)
                .checked_mul(2)?;
            let slots = Arc::make_mut(&mut self.spill);
            let mut extra = block.extra.to_vec();
            while extra.len() > needed {
                let slot = extra.pop()?.checked_sub(self.base)?;
                slots.owners[slot] = None;
                slots.free.push(slot);
            }
            while extra.len() < needed {
                let slot = match slots.free.pop() {
                    Some(slot) => slot,
                    None => {
                        if self.base.checked_add(slots.owners.len())? >= limit {
                            return None;
                        }
                        slots.owners.push(None);
                        slots.owners.len() - 1
                    }
                };
                slots.owners[slot] = Some((i, initial - 1 + extra.len()));
                extra.push(self.base + slot);
            }
            Arc::from(extra)
        };
        if new != initial {
            let map = |id: u64| {
                let local = usize::try_from(id.checked_sub(1)?)
                    .ok()?
                    .checked_sub(entry.before)?;
                let index = entry.location(local, new, &extra)?;
                Some((index + 1) as u64)
            };
            match entry.owner {
                Owner::Clip(_) => {
                    let [definition] = fragment.project.clips.as_mut_slice() else {
                        return None;
                    };
                    // Reader::definition assigns the header after the last child.
                    if definition.id.0 != (entry.before + new) as u64 {
                        return None;
                    }
                    identity::reindex_clip(definition.make_mut(), map)?;
                }
                // The track header also comes last. Owner::replace then
                // checks every placement ID and name before keeping groups.
                Owner::Track(_) => {
                    let [track] = fragment.project.tracks.as_slice() else {
                        return None;
                    };
                    if track.id.0 != (entry.before + new) as u64 {
                        return None;
                    }
                    movement::reindex_track(fragment, map, None)?;
                }
                _ => return None,
            }
        }
        Some(extra)
    }
}

impl Entry {
    pub(super) fn location(&self, local: usize, count: usize, extra: &[usize]) -> Option<usize> {
        let initial = self.after - self.before;
        if local >= count {
            return None;
        }
        if count == initial {
            return Some(self.before + local);
        }
        if local == count - 1 {
            return Some(self.after - 1);
        }
        if local < initial - 1 {
            return Some(self.before + local);
        }
        extra.get(local + 1 - initial).copied()
    }
}

impl Snapshot {
    pub(super) fn location(&self, id: usize) -> Option<(usize, usize)> {
        if let Some(&location) = self.slots.moved.get(&id) {
            return Some(location);
        }
        if id >= self.slots.base {
            return self.slots.lookup(id);
        }
        let i = self.id_block(id)?;
        let entry = &self.index[i];
        let block = &self.blocks[i];
        let count = block.ids.len();
        let index = if id + 1 == entry.after {
            count.checked_sub(1)?
        } else {
            let index = id.checked_sub(entry.before)?;
            (index + 1 < count).then_some(index)?
        };
        // A transfer can fill a position without reusing the original slot.
        (block.relocated.is_empty() || block.relocated.get(index) == Some(&id))
            .then_some((i, index))
    }

    pub(super) fn bind_lines(&self, text: &str) -> Vec<ByteSpan> {
        let vacant = ByteSpan::checked(text, 0, 0).expect("empty source prefix");
        let mut lines = vec![vacant; self.slots.capacity()];
        for &i in self.id_order.iter() {
            let block = &self.blocks[i];
            for (local, &span) in block.ids.iter().enumerate() {
                if let Some(&index) = block.relocated.get(local) {
                    lines[index] = shifted(text, span, block.start as isize);
                    continue;
                }
                let index = self.index[i]
                    .location(local, block.ids.len(), &block.extra)
                    .expect("parser slot for every live line");
                lines[index] = shifted(text, span, block.start as isize);
            }
        }
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const BASE: &str = "@preset p | source: builtin\n@clip c\n  - a | preset: p\n    C4 q\n    D4 q\n  - b | preset: p\n    E4 q\n  - b.out2\n@clip d\n  - v | preset: p\n    F4 q\n@track lead\n  clip: c [0 - 1], name: main\n  clip: d [1 - 2]\n@group g | members: [main]\n";
    fn change(reader: &OwnedEditSession, from: &str, to: &str) -> OwnedEditSession {
        let at = reader.text().find(from).unwrap();
        let next = reader.refresh_splice(at..at + from.len(), to).unwrap();
        let cold = parse_document(next.text()).unwrap();
        let doc = next.document(next.text()).unwrap();
        assert_eq!(serialize(&doc.project), serialize(&cold.project));
        assert_eq!(next.object_count(), cold.lines.len());
        assert_eq!(doc.warnings, cold.warnings);
        assert_eq!(doc.source.comments, cold.source.comments);
        assert_eq!(
            validation::diagnostics(&doc).findings,
            validation::diagnostics(&cold).findings
        );
        doc.project.check_session().unwrap();
        // Every object, including grouped placements and output references,
        // still points to its own exact line, independent of slot allocation.
        let mut spans = Vec::new();
        for (i, &span) in doc.lines.iter().enumerate() {
            let live = span.start() != span.end();
            assert_eq!(next.line_span(i as u64 + 1), live.then_some(span));
            if live {
                spans.push(span);
            }
        }
        spans.sort_by_key(|s| s.start());
        let mut expected = cold.lines.clone();
        expected.sort_by_key(|s| s.start());
        assert_eq!(spans, expected);
        assert_eq!(
            next.placement_header(0, 0).unwrap().text,
            "clip: c [0 - 1], name: main"
        );
        let ClipContent::Instrument(body) = &doc.project.clips[0].content else {
            panic!()
        };
        assert_eq!(body.outputs[0].instrument, body.instruments[1].id);
        let name = next.line_span(body.outputs[0].instrument.0).unwrap();
        assert_eq!(name.text(next.text()), Some("- b | preset: p"));
        next
    }

    #[test]
    fn clip_children_reuse_vacancies_without_rebinding_references() {
        let base = OwnedEditSession::open(BASE, Default::default()).unwrap();
        let reserve = base.object_count();
        let mut reader = base.clone();
        for _ in 0..8 {
            reader = change(&reader, "C4 q", "C4 q\n    F#5 h // 🎼\n    B4 q");
            assert_eq!(reader.0.slots.capacity(), reserve + 2);
            reader = change(&reader, "    F#5 h // 🎼\n    B4 q\n    D4 q\n", "");
            reader = change(&reader, "F4 q", "F4 q\n    G4 q");
            reader = change(&reader, "F4 q\n    G4 q", "F4 q");
            reader = change(&reader, "C4 q", "C4 q\n    D4 q");
            assert_eq!(reader.0.slots.capacity(), reserve + 2);
            assert_eq!(reader.project(), base.project());
            assert!(Shared::ptr_eq(
                &reader.project().tracks[0],
                &base.project().tracks[0]
            ));
        }
        assert_eq!(reader.text(), BASE);
        assert_eq!(base.0.slots.capacity(), reserve);
    }

    #[test]
    fn last_inline_clip_can_resize_and_move_without_rebinding_group_members() {
        let source = concat!(
            "@preset p | source: builtin\r\n",
            "@track from\r\n",
            "  @clip first [0 - 1], name: early\r\n",
            "    - keys | preset: p\r\n",
            "      C4 q\r\n",
            "  @clip last [1 - 2], name: grouped\r\n",
            "    - keys | preset: p\r\n",
            "      D4 q // keep\r\n",
            "@track to\r\n",
            "@group g | members: [early, grouped]\r\n",
        );
        let base = OwnedEditSession::open(source, Default::default()).unwrap();
        let start = source.find("C4 q").unwrap();
        // Growing the first clip would renumber the next group member.
        assert!(
            base.refresh_splice(start..start, "E4 q\r\n      ")
                .is_none()
        );

        let at = source.find(" // keep").unwrap() + " // keep".len();
        let patch = "\r\n    - added | preset: p";
        let next = base.refresh_splice(at..at, patch).unwrap();
        assert!(next.refreshed_from(&base, EditOwner::Track(0)));
        let members = &base.project().placement_groups[0].members;
        assert_eq!(&next.project().placement_groups[0].members, members);
        assert_eq!(next.project().tracks[0].placements[1].id, members[1]);
        let block = next.0.owner_block(EditOwner::Track(0)).unwrap();
        let extra_id = next.0.blocks[block].extra[0] as u64 + 1;
        let retained_line = next.line_span(extra_id).unwrap().text(next.text());
        let shrunk = next.refresh_splice(at..at + patch.len(), "").unwrap();
        assert!(shrunk.line_span(extra_id).is_none());
        for reader in [&next, &shrunk] {
            reader.project().check_session().unwrap();
            assert_eq!(
                serialize(reader.project()),
                serialize(&parse(reader.text()).unwrap())
            );
            assert_eq!(&reader.project().placement_groups[0].members, members);
        }

        let text = next.text();
        let start = text.find("  @clip last").unwrap();
        let end = text.find("@track to").unwrap();
        let at = text.find("@group").unwrap();
        let moved = next
            .refresh_track_move(
                (0, 1),
                (1, 0),
                [(start..end, ""), (at..at, &text[start..end])],
            )
            .unwrap();
        assert_eq!(moved.project().tracks[1].placements[0].id, members[1]);
        assert_eq!(&moved.project().placement_groups[0].members, members);
        assert_eq!(
            moved.line_span(extra_id).unwrap().text(moved.text()),
            retained_line
        );
        moved.project().check_session().unwrap();
        assert_eq!(
            serialize(moved.project()),
            serialize(&parse(moved.text()).unwrap())
        );
    }

    #[test]
    fn transfer_into_a_shrunk_row_does_not_revive_a_retired_parser_slot() {
        let source = concat!(
            "@preset p | source: builtin\n",
            "@track to\n",
            "  @clip first [0 - 1], name: early\n",
            "    - keys | preset: p\n",
            "      C4 q\n",
            "      D4 q\n",
            "@track from\n",
            "  @clip last [1 - 2], name: grouped\n",
            "    - keys | preset: p\n",
            "      E4 q\n",
            "@group g | members: [early, grouped]\n",
        );
        let base = OwnedEditSession::open(source, Default::default()).unwrap();
        let block = base.0.owner_block(EditOwner::Track(0)).unwrap();
        let retired = base.0.index[block].after as u64 - 1;
        let note = "      D4 q\n";
        let at = source.find(note).unwrap();
        let shrunk = base.refresh_splice(at..at + note.len(), "").unwrap();
        assert!(base.line_span(retired).is_some());
        assert!(shrunk.line_span(retired).is_none());

        let text = shrunk.text();
        let start = text.find("  @clip last").unwrap();
        let end = text.find("@group").unwrap();
        let at = text.find("@track from").unwrap();
        let moved = shrunk
            .refresh_track_move(
                (1, 0),
                (0, 1),
                [(start..end, ""), (at..at, &text[start..end])],
            )
            .unwrap();
        assert!(moved.line_span(retired).is_none());
        let doc = moved.document(moved.text()).unwrap();
        doc.project.check_session().unwrap();
        for (index, span) in doc.lines.into_iter().enumerate() {
            assert_eq!(
                moved.line_span(index as u64 + 1),
                (span.start() != span.end()).then_some(span)
            );
        }
    }

    #[test]
    fn sparse_reconciliation_allocates_live_ids_as_on_reopen() {
        let base = OwnedEditSession::open(BASE, Default::default()).unwrap();
        let shrunk = change(&base, "    D4 q\n", "");
        let grown = change(&shrunk, "F4 q", "F4 q\n    B4 q");
        let previous = parse(shrunk.text()).unwrap();
        let dense = parse(grown.text()).unwrap();
        assert!(grown.project().checked_last_id().unwrap() > dense.checked_last_id().unwrap());
        assert_eq!(
            grown.reconcile_with_anchor(&previous, None).unwrap(),
            identity::reconcile(&previous, &dense).unwrap()
        );
    }
}
