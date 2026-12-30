//! Relocate sparse typed history edits against stable declaration identities.
use super::*;
use sha2::{Digest, Sha256};

type Fingerprint = [u8; 32];

fn fingerprint(value: &impl Serialize) -> Option<Fingerprint> {
    let mut hash = Sha256::new();
    serde_json::to_writer(&mut hash, value).ok()?;
    Some(hash.finalize().into())
}

#[derive(Deserialize, Serialize)]
pub(in crate::state::clip_document::delta) struct RewindPlan {
    context: Fingerprint,
    clips: ListGuard,
    tracks: ListGuard,
    presets: ListGuard,
    buses: ListGuard,
    groups: ListGuard,
}

#[derive(Default, Deserialize, Serialize)]
struct ListGuard {
    edits: Vec<OwnerGuard>,
    splices: Vec<SpliceGuard>,
}

#[derive(Deserialize, Serialize)]
struct OwnerGuard {
    id: u64,
    content: Fingerprint,
}

#[derive(Deserialize, Serialize)]
struct SpliceGuard {
    removed: Vec<OwnerGuard>,
    // A zero-length source range needs a surviving gap, not an ordinal.
    left: Option<u64>,
    right: Option<u64>,
}

struct Changes<T, P> {
    edits: Vec<(usize, P)>,
    splices: Vec<Splice<T>>,
}

struct RunBoundary {
    removed: std::ops::Range<usize>,
    insertions: std::ops::Range<usize>,
}

fn layout_boundaries<T>(len: usize, runs: &[ListRun<T>]) -> Option<Vec<RunBoundary>> {
    let mut result = Vec::new();
    let mut cursor = 0;
    let mut first_insertion = 0;
    // Retained declarations must stay in order for the edit to have local gaps.
    let end = ListRun::Keep {
        start: len,
        count: 0,
    };
    for (index, run) in runs.iter().chain([&end]).enumerate() {
        if let ListRun::Keep { start, count } = *run {
            if start < cursor {
                return None;
            }
            if start > cursor || index > first_insertion {
                result.push(RunBoundary {
                    removed: cursor..start,
                    insertions: first_insertion..index,
                });
            }
            cursor = start.checked_add(count)?;
            if cursor > len {
                return None;
            }
            first_insertion = index + 1;
        }
    }
    Some(result)
}

impl<T, P> ListEdit<T, P> {
    fn changes(self) -> Option<Changes<T, P>> {
        let (edits, splices) = match self {
            Self::Edit { edits, .. } => (edits, Vec::new()),
            Self::Splice {
                start,
                remove,
                insert,
                ..
            } => (
                Vec::new(),
                vec![Splice {
                    start,
                    remove,
                    insert,
                }],
            ),
            Self::Changes { edits, splices, .. } => (edits, splices),
            Self::Layout { len, edits, runs } => {
                let boundaries = layout_boundaries(len, &runs)?;
                let mut runs = runs.into_iter();
                let mut cursor = 0;
                let mut splices = Vec::with_capacity(boundaries.len());
                for RunBoundary {
                    removed,
                    insertions,
                } in boundaries
                {
                    let mut insert = Vec::new();
                    if let Some(skip) = (insertions.start - cursor).checked_sub(1) {
                        runs.nth(skip)?;
                    }
                    for run in runs.by_ref().take(insertions.len()) {
                        let ListRun::Insert(mut items) = run else {
                            return None;
                        };
                        insert.append(&mut items);
                    }
                    cursor = insertions.end;
                    splices.push(Splice {
                        start: removed.start,
                        remove: removed.len(),
                        insert,
                    });
                }
                (edits, splices)
            }
        };
        Some(Changes { edits, splices })
    }

    fn guarded(
        &self,
        mut owner: impl FnMut(usize) -> Option<OwnerGuard>,
        mut id: impl FnMut(usize) -> Option<u64>,
    ) -> Option<ListGuard> {
        let mut guard = ListGuard::default();
        // Large declaration changes keep their exact document endpoint.
        const MAX_GUARDED_OWNERS: usize = 64;
        let mut budget = MAX_GUARDED_OWNERS;
        let mut splice = |start: usize, count: usize| -> Option<()> {
            budget = budget.checked_sub(count.checked_add(1)?)?;
            let end = start.checked_add(count)?;
            guard.splices.push(SpliceGuard {
                removed: (start..end).map(&mut owner).collect::<Option<_>>()?,
                left: start.checked_sub(1).and_then(&mut id),
                right: id(end),
            });
            Some(())
        };
        let edits = match self {
            Self::Edit { edits, .. } => edits.as_slice(),
            Self::Splice { start, remove, .. } => {
                splice(*start, *remove)?;
                &[]
            }
            Self::Changes { edits, splices, .. } => {
                for change in splices {
                    splice(change.start, change.remove)?;
                }
                edits.as_slice()
            }
            Self::Layout { len, edits, runs } => {
                for boundary in layout_boundaries(*len, runs)? {
                    splice(boundary.removed.start, boundary.removed.len())?;
                }
                edits.as_slice()
            }
        };
        if edits.len() > budget {
            return None;
        }
        guard.edits = edits
            .iter()
            .map(|(index, _)| owner(*index))
            .collect::<Option<_>>()?;
        Some(guard)
    }
}

fn guard<T: Serialize, P>(
    list: &[T],
    edit: Option<&ListEdit<T, P>>,
    id: impl Fn(&T) -> u64,
) -> Option<ListGuard> {
    match edit {
        Some(edit) => edit.guarded(
            |at| {
                let item = list.get(at)?;
                Some(OwnerGuard {
                    id: id(item),
                    content: fingerprint(item)?,
                })
            },
            |at| list.get(at).map(&id),
        ),
        None => Some(ListGuard::default()),
    }
}

fn relocate<T: Serialize, P>(
    list: &[T],
    edit: Option<ListEdit<T, P>>,
    guard: ListGuard,
    id: impl Fn(&T) -> u64,
) -> Result<Option<ListEdit<T, P>>> {
    let Some(edit) = edit else {
        return if guard.edits.is_empty() && guard.splices.is_empty() {
            Ok(None)
        } else {
            Err(INVALID.into())
        };
    };
    let Changes {
        mut edits,
        mut splices,
    } = edit.changes().ok_or(INVALID)?;
    if edits.len() != guard.edits.len() || splices.len() != guard.splices.len() {
        return Err(INVALID.into());
    }
    let stale = || {
        "A changed declaration or its insertion position no longer matches the recorded edit"
            .to_owned()
    };
    let slots: HashMap<_, _> = list
        .iter()
        .enumerate()
        .map(|(i, item)| (id(item), i))
        .collect();
    let locate = |guard: OwnerGuard| {
        let at = *slots.get(&guard.id).ok_or_else(|| {
            format!(
                "Declaration {} is missing from the current document",
                guard.id
            )
        })?;
        if fingerprint(&list[at]) != Some(guard.content) {
            return Err(format!(
                "Declaration {} changed since the recorded edit",
                guard.id
            ));
        }
        Ok(at)
    };
    for ((at, _), expected) in edits.iter_mut().zip(guard.edits) {
        *at = locate(expected)?;
    }
    for (splice, expected) in splices.iter_mut().zip(guard.splices) {
        if splice.remove != expected.removed.len() {
            return Err(INVALID.into());
        }
        let mut removed = expected.removed.into_iter();
        splice.start = if let Some(first) = removed.next() {
            let start = locate(first)?;
            for (offset, guard) in removed.enumerate() {
                if locate(guard)? != start + offset + 1 {
                    return Err(stale());
                }
            }
            start
        } else {
            let left = expected
                .left
                .map_or(Some(0), |key| slots.get(&key).map(|&i| i + 1));
            let right = expected
                .right
                .map_or(Some(list.len()), |key| slots.get(&key).copied());
            left.filter(|&at| Some(at) == right).ok_or_else(|| {
                format!(
                    "The declaration's insertion position changed between {:?} and {:?}",
                    expected.left, expected.right
                )
            })?
        };
    }
    edits.sort_unstable_by_key(|(index, _)| *index);
    splices.sort_unstable_by_key(|splice| splice.start);
    let len = list.len();
    Ok(Some(if splices.is_empty() {
        ListEdit::Edit { len, edits }
    } else {
        ListEdit::Changes {
            len,
            edits,
            splices,
        }
    }))
}

impl ProjectEdit {
    fn structural_rewind_shape(&self) -> bool {
        self.version.is_none()
            && self.name.is_none()
            && self.clock.is_none()
            && self.export.is_none()
            && self.sections.is_none()
            && self.markers.is_none()
            && self.master.is_none()
            && self.controls.is_none()
    }

    pub(in crate::state::clip_document::delta) fn rewind_plan(
        &self,
        from: &Project,
    ) -> Option<RewindPlan> {
        if !self.structural_rewind_shape() {
            return None;
        }
        let context = rewind_context(from)?;
        Some(RewindPlan {
            context,
            clips: guard(&from.clips, self.clips.as_ref(), |clip| clip.id.0)?,
            tracks: guard(&from.tracks, self.tracks.as_ref(), |track| track.id.0)?,
            presets: guard(&from.presets, self.presets.as_ref(), |preset| preset.id.0)?,
            buses: guard(&from.buses, self.buses.as_ref(), |bus| bus.id.0)?,
            groups: guard(&from.placement_groups, self.groups.as_ref(), |group| {
                group.id.0
            })?,
        })
    }

    pub(in crate::state::clip_document::delta) fn rewind(
        mut self,
        from: &Project,
        plan: RewindPlan,
    ) -> Result<Project> {
        if !self.structural_rewind_shape() || rewind_context(from) != Some(plan.context) {
            return Err(
                "Project timing or duration spellings changed since the structural edit".into(),
            );
        }
        self.clips = relocate(&from.clips, self.clips, plan.clips, |clip| clip.id.0)?;
        self.tracks = relocate(&from.tracks, self.tracks, plan.tracks, |track| track.id.0)?;
        self.presets = relocate(&from.presets, self.presets, plan.presets, |preset| {
            preset.id.0
        })?;
        self.buses = relocate(&from.buses, self.buses, plan.buses, |bus| bus.id.0)?;
        self.groups = relocate(&from.placement_groups, self.groups, plan.groups, |group| {
            group.id.0
        })?;
        self.validate_watermark()?;
        let mut next = from.clone();
        self.apply(&mut next)?;
        next.revision = from.revision;
        next.identity_high_water = from.identity_high_water.max(next.identity_high_water);
        Ok(next)
    }
}

fn rewind_context(project: &Project) -> Option<Fingerprint> {
    let version = oc_dsl::version::resolve(project.version.as_deref()).ok()?;
    fingerprint(&(version.number(), &project.clock, &project.length_spellings))
}

#[test]
fn a_monotone_layout_restores_two_deletions_around_human_changes() {
    let source = "@track left\n@track old_a\n@track middle\n@track old_b\n@track right\n";
    let initial = parse(source).unwrap();
    let applied_text = source
        .replace("@track old_a\n", "")
        .replace("@track old_b\n", "")
        .replace("@track right\n", "@track right\n@track added\n");
    let applied = reconcile_identity(&initial, &parse(&applied_text).unwrap()).unwrap();
    let current_text = format!("@track human\n{applied_text}");
    let current = reconcile_identity(&applied, &parse(&current_text).unwrap()).unwrap();
    let reverse = ProjectEdit::between(&applied, &initial);
    let witness = reverse.rewind_plan(&applied).unwrap();
    let rewound = reverse.rewind(&current, witness).unwrap();
    assert_eq!(
        serialize(&rewound),
        serialize(&parse(&format!("@track human\n{source}")).unwrap())
    );
    assert_eq!(rewound.tracks[2].id, initial.tracks[1].id);
    assert_eq!(rewound.tracks[4].id, initial.tracks[3].id);

    let current_text = applied_text.replace("@track middle\n", "@track middle\n@track human\n");
    let conflicting = reconcile_identity(&applied, &parse(&current_text).unwrap()).unwrap();
    let reverse = ProjectEdit::between(&applied, &initial);
    let witness = reverse.rewind_plan(&applied).unwrap();
    assert!(reverse.rewind(&conflicting, witness).is_err());
}
