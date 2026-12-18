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
        // Only top-level clips can change size independently. Track children
        // can bind to groups in other declarations.
        if !matches!(entry.owner, Owner::Clip(_)) || initial == 0 || new == 0 {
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
            let [definition] = fragment.project.clips.as_mut_slice() else {
                return None;
            };
            // Reader::definition assigns the header after the last child.
            if definition.id.0 != (entry.before + new) as u64 {
                return None;
            }
            identity::reindex_clip(definition.make_mut(), |id| {
                let local = usize::try_from(id.checked_sub(1)?)
                    .ok()?
                    .checked_sub(entry.before)?;
                let index = entry.location(local, new, &extra)?;
                Some((index + 1) as u64)
            })?;
        }
        Some(extra)
    }
}

impl Entry {
    fn location(&self, local: usize, count: usize, extra: &[usize]) -> Option<usize> {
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
        let count = self.blocks[i].ids.len();
        if id + 1 == entry.after {
            return Some((i, count.checked_sub(1)?));
        }
        let index = id.checked_sub(entry.before)?;
        (index + 1 < count).then_some((i, index))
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
