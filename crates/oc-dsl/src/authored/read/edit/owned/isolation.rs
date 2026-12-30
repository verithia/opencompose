//! Refresh the track and appended clips as one reader snapshot.
use super::*;

/// The shape of a staged placement isolation splice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IsolationReadback {
    pub row: usize,
    pub slot: usize,
    pub added_placements: usize,
    pub added_clips: usize,
    pub append_at: usize,
}

#[derive(Debug)]
pub(super) struct Refresh {
    previous: Weak<()>,
    edit: IsolationReadback,
    changes: [(Range<usize>, Range<usize>); 2],
}

impl OwnedEditSession {
    pub(in crate::authored) fn isolation_changes(
        &self,
        previous: &Self,
        edit: IsolationReadback,
    ) -> Option<&[(Range<usize>, Range<usize>); 2]> {
        let refresh = self.0.isolation.as_ref()?;
        (refresh.edit == edit && refresh.previous.as_ptr() == Arc::as_ptr(&previous.0.identity))
            .then_some(&refresh.changes)
    }

    /// Read the changed row and appended clips while retaining the other
    /// declarations and their parser identities. The caller verifies the
    /// changed declarations against the typed edit before publication.
    pub fn refresh_isolation(&self, text: String, edit: IsolationReadback) -> Option<Self> {
        let old = &self.0;
        if edit.added_placements > 2
            || edit.added_clips != 1
            || text.len() > old.limits.max_source_bytes()
        {
            return None;
        }
        let prior_row = movement::Part::new(old, edit.row)?;
        let i = prior_row.block;
        let entry = &old.index[i];
        let original = old.block_range(i);
        let unchanged = old.text.len().checked_sub(original.end)?;
        let row_end = edit.append_at.checked_sub(unchanged)?;
        let (body, tail) = text.split_at_checked(edit.append_at)?;
        if body.get(..original.start)? != old.text.get(..original.start)?
            || body.get(row_end..)? != old.text.get(original.end..)?
        {
            return None;
        }
        let row_text = body.get(original.start..row_end)?;
        if unchanged != 0 && !row_text.ends_with('\n') {
            return None;
        }
        let available = old.remaining.reclaim(entry.spent);
        let mut clips_reader = Reader::new(tail, old.limits);
        clips_reader.id_base = old.slots.capacity();
        clips_reader.budget = available;
        clips_reader.index = Some(Index {
            remaining: available,
            entries: Vec::new(),
            warnings: 0,
            all_lengths: LengthSpellings::default(),
        });
        let appended = read_document(tail, old.limits, &mut clips_reader).ok()?;
        if appended.source.blocks.len() != edit.added_clips
            || appended.project.clips.len() != edit.added_clips
        {
            return None;
        }
        let separator = tail.get(..appended.source.blocks.first()?.span.start())?;
        if body.ends_with('\n') {
            if !separator.is_empty() {
                return None;
            }
        } else if !matches!(separator, "\n" | "\r\n") {
            return None;
        }
        let mut slots = old.slots.clone();
        let clip_ids = slots.reserve_tail(appended.lines.len(), old.limits)?;
        slots.count = slots.count.checked_add(clip_ids.len())?;
        let mut names = old.clip_ids.clone();
        for clip in &appended.project.clips {
            if Arc::make_mut(&mut names)
                .insert(clip.name.clone(), clip.id)
                .is_some()
            {
                return None;
            }
        }

        let mut row_reader = Reader::new(row_text, old.limits);
        row_reader.budget = clips_reader.budget;
        entry.owner.seed(&mut row_reader, &old.project, &names)?;
        let mut row = read_document(row_text, old.limits, &mut row_reader).ok()?;
        let [row_line] = row.source.blocks.as_slice() else {
            return None;
        };
        if row_line.span.start() != 0 || row.project.tracks.len() != 1 {
            return None;
        }
        let ids = row_ids(edit, &prior_row, &row, &mut slots, old.limits)?;
        movement::reindex_track(
            &mut row,
            |id| Some((ids.get(usize::try_from(id).ok()?.checked_sub(1)?)? + 1) as u64),
            None,
        )?;
        let prior = &prior_row.target;
        if !prior.same_header(row.project.tracks.first()?) {
            return None;
        }
        slots.relocate_row(i, &prior_row.ids, &ids)?;

        let mut project = old.project.clone();
        if !entry.lengths.is_empty() && entry.lengths != row.project.length_spellings {
            return None;
        }
        // Reusing other declarations is safe while their canonical spelling
        // table has exactly the same preferred representations.
        project
            .length_spellings
            .merge(&row.project.length_spellings);
        project
            .length_spellings
            .merge(&appended.project.length_spellings);
        if project.length_spellings != old.project.length_spellings {
            return None;
        }
        project.tracks[edit.row] = row.project.tracks.pop()?;
        project.clips.extend(appended.project.clips);

        let mut blocks = old.blocks.clone();
        let mut new_row = Block::pack(row_text, row.source.blocks.pop()?, &row.lines);
        new_row.start = original.start;
        new_row.relocated = ids.into();
        let mut node_count = old.node_count - blocks[i].nodes.len() + new_row.nodes.len();
        blocks[i] = new_row;
        let shift = row_end as isize - original.end as isize;
        for block in &mut blocks[i + 1..] {
            block.start = block.start.checked_add_signed(shift)?;
        }
        let mut index = old.index.to_vec();
        index[i].spent = clips_reader.budget.spent(row_reader.budget);
        index[i].warnings = splice::warning_count(&row.warnings);
        index[i].lengths = row.project.length_spellings;
        let ends = appended
            .source
            .blocks
            .iter()
            .map(|line| line.span.start())
            .chain(std::iter::once(tail.len()))
            .collect::<Vec<_>>();
        let clips_index = clips_reader.index?;
        let mut id_order = old.id_order.to_vec();
        for ((_, mut entry), line) in clips_index.entries.into_iter().zip(appended.source.blocks) {
            let Owner::Clip(ordinal) = entry.owner else {
                return None;
            };
            let mut block = Block::pack(tail, line, appended.lines.get(entry.before..entry.after)?);
            node_count = node_count.checked_add(block.nodes.len())?;
            block.start = block.start.checked_add(edit.append_at)?;
            entry.owner = Owner::Clip(old.project.clips.len().checked_add(ordinal)?);
            entry.before = entry.before.checked_add(clip_ids.start)?;
            entry.after = entry.after.checked_add(clip_ids.start)?;
            id_order.push(blocks.len());
            blocks.push(block);
            index.push(entry);
        }
        if blocks.len() != old.blocks.len() + edit.added_clips {
            return None;
        }
        let suffix = Sections::split(
            appended.source.map,
            appended.source.comments,
            ends.into_iter(),
        );
        let sections = old
            .sections
            .replace(
                i,
                row_text.len(),
                row.source.map,
                row.source.comments,
                old.limits,
            )?
            .append(suffix, old.limits)?;
        let limit = old.limits.max_map_entries.min(old.limits.max_parse_nodes);
        if node_count > limit.checked_sub(sections.comment_count())? {
            return None;
        }
        let changed = ByteSpan::checked(&old.text, original.start, original.end).ok()?;
        let warnings = splice::splice_warnings(
            &old.warnings,
            row.warnings,
            entry.warnings,
            changed,
            body,
            shift,
        )?;
        let append = ByteSpan::checked(body, body.len(), body.len()).ok()?;
        let warnings = splice::splice_warnings(
            &warnings,
            appended.warnings,
            0,
            append,
            &text,
            tail.len() as isize,
        )?;
        let crlf = old
            .crlf
            .checked_sub(crlf_at(&old.text, &original))?
            .checked_add(crlf_at(body, &(original.start..row_end)))?
            .checked_add(crlf_at(&text, &(edit.append_at..text.len())))?;
        let inserted = original.start..row_end;
        let append_at = old.text.len();
        let changes = [
            (original, inserted),
            (append_at..append_at, edit.append_at..text.len()),
        ];
        Some(Self(Arc::new(Snapshot {
            text: text.into(),
            crlf,
            project,
            blocks,
            node_count,
            unique_tracks: old.unique_tracks,
            id_order: id_order.into(),
            slots,
            sections,
            warnings,
            limits: old.limits,
            form: Arc::clone(&old.form),
            index: index.into(),
            clip_ids: names,
            remaining: row_reader.budget,
            identity: Arc::new(()),
            previous: None,
            transfer: None,
            isolation: Some(Refresh {
                previous: Arc::downgrade(&old.identity),
                edit,
                changes,
            }),
        })))
    }
}

fn row_ids(
    edit: IsolationReadback,
    prior: &movement::Part,
    next: &Document<'_>,
    slots: &mut Slots,
    limits: SourceLimits,
) -> Option<Vec<usize>> {
    let track = next.project.tracks.first()?;
    let existing = &prior.target.placements;
    existing.get(edit.slot)?;
    if track.placements.len() != existing.len().checked_add(edit.added_placements)? {
        return None;
    }
    let mut ids = vec![None; next.lines.len()];
    let local = |slot: usize| {
        let id = if slot == track.placements.len() {
            track.id.0
        } else {
            track.placements.get(slot)?.id.0
        };
        usize::try_from(id.checked_sub(1)?).ok()
    };
    *ids.get_mut(local(track.placements.len())?)? = Some(*prior.ids.last()?);
    for (i, prior_placement) in existing.iter().enumerate() {
        let slot = i + if i > edit.slot {
            edit.added_placements
        } else {
            0
        };
        if prior_placement.name != track.placements[slot].name {
            return None;
        }
        let old_at = prior.start(i)?;
        let next_at = local(slot)?;
        if i == edit.slot {
            *ids.get_mut(next_at)? = Some(*prior.ids.get(old_at)?);
        } else {
            let old_ids = prior.ids.get(old_at..prior.start(i + 1)?)?;
            let new_ids = ids.get_mut(next_at..local(slot + 1)?)?;
            if old_ids.len() != new_ids.len() {
                return None;
            }
            for (&old, new) in old_ids.iter().zip(new_ids) {
                *new = Some(old);
            }
        }
    }
    let inserted = edit.slot + 1..edit.slot + 1 + edit.added_placements;
    if track
        .placements
        .get(inserted)?
        .iter()
        .any(|p| p.name.is_some())
    {
        return None;
    }
    let mut fresh = slots.reserve_tail(ids.iter().filter(|id| id.is_none()).count(), limits)?;
    ids.into_iter()
        .map(|id| id.or_else(|| fresh.next()))
        .collect()
}

#[test]
fn isolation_readback_reparses_two_fragments_and_retains_bindings() {
    use crate::probe;
    let prefix = "@preset p | source: builtin\r\n@clip a\r\n  - v | preset: p\r\n    @0 C4 q\r\n";
    let old_row = concat!(
        "@track lead\r\n",
        "  clip: a [0 - 1], x2, name: selected // 🎼 repeat\r\n",
        "  clip: a [2 - 3], name: keep\r\n",
    );
    let changed_row = concat!(
        "@track lead\r\n",
        "  clip: a [0 - 1], name: selected // 🎼 repeat\r\n",
        "  clip: new [1 - 2]\r\n",
        "  clip: a [2 - 3], name: keep\r\n",
    );
    let suffix = "@group group | members: [keep] // end 🎸";
    let declaration = "@clip new\r\n  - v | preset: p\r\n    @0 E4 q // private 🎵";
    for ending in ["", "\r\n"] {
        let base = format!("{prefix}{old_row}{suffix}{ending}");
        let reader = OwnedEditSession::open(&base, Default::default()).unwrap();
        let retained = reader.project().tracks[0].placements[1].id;
        let body = format!("{prefix}{changed_row}{suffix}{ending}");
        let separator = if ending.is_empty() { "\r\n" } else { "" };
        let tail = format!("{separator}{declaration}{ending}");
        let text = format!("{body}{tail}");
        let edit = IsolationReadback {
            row: 0,
            slot: 0,
            added_placements: 1,
            added_clips: 1,
            append_at: body.len(),
        };
        let work = probe::scope();
        let next = reader.refresh_isolation(text.clone(), edit).unwrap();
        if probe::ENABLED {
            assert_eq!(
                work.work(probe::Stage::ParsedBytes),
                changed_row.len() + tail.len()
            );
        }
        drop(work);
        let parsed = next.document(&text).unwrap();
        let cold = parse_document(&text).unwrap();
        assert_eq!(serialize(&parsed.project), serialize(&cold.project));
        assert_eq!(parsed.source.comments, cold.source.comments);
        assert_eq!(parsed.warnings, cold.warnings);
        assert_eq!(parsed.project.tracks[0].placements[2].id, retained);
        assert_eq!(parsed.project.placement_groups[0].members, [retained]);
        for (at, _) in text.char_indices() {
            let point = ByteSpan::checked(&text, at, at).unwrap();
            assert_eq!(
                parsed.source.utf16_range(point).ok(),
                cold.source.utf16_range(point).ok(),
            );
        }
        assert_eq!(
            next.placement_header(0, 1).unwrap().text,
            "clip: new [1 - 2]"
        );
        assert_eq!(next.clip_block(1).unwrap().text, "@clip new");
        let at = text.find("E4 q").unwrap() + "E4 q".len();
        let extended = next.refresh_splice(at..at, "\r\n    @1 F4 q").unwrap();
        assert_eq!(
            extended.clip_block(1).unwrap().children[0].children.len(),
            2
        );
        assert!(
            reader
                .refresh_isolation(text.replace("@group group", "@group other"), edit)
                .is_none()
        );
    }
}
