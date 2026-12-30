use super::*;
use crate::authored::ops::IsolatedPlacement;

impl PlacementValidation {
    /// Reuse diagnostics for a private instrument copy with independent note
    /// events and an unchanged occupied interval. Unsupported dependencies
    /// and existing overlap warnings on the affected row need a fresh report.
    /// `previous` must supply the document for this report and `next` must be
    /// the verified reader refresh for its isolation splice.
    pub fn after_isolation<'a>(
        &self,
        previous: &OwnedEditSession,
        next: &'a OwnedEditSession,
        edit: IsolationReadback,
        isolation: &IsolatedPlacement,
    ) -> Option<(Diagnostics<'a>, Self)> {
        let changes = next.isolation_changes(previous, edit)?;
        let project = previous.project();
        if edit.added_clips != 1
            || self.dependencies.isolation_blocked
            || !project.controls.sources.is_empty()
            || !project.controls.links.is_empty()
        {
            return None;
        }
        let DefinitionSlot::TopLevel { index, .. } = isolation.definition() else {
            return None;
        };
        let original = project.clips.get(index)?;
        let private = next.project().clips.get(project.clips.len())?;
        let old_row = project.tracks.get(edit.row)?;
        let new_row = next.project().tracks.get(edit.row)?;
        if self.findings.iter().any(|finding| {
            matches!(&finding.kind, FindingKind::PlacementOverlap { track, .. } if *track == old_row.name)
        }) {
            return None;
        }
        let original_slot = old_row.placements.get(edit.slot)?;
        let PlacedContent::Shared(reference) = &original_slot.content else {
            return None;
        };
        if reference.id != Some(original.id) || reference.name != original.name {
            return None;
        }
        unchanged_row_siblings(old_row, new_row, edit)?;
        let clock = self.dependencies.clock.as_ref()?;
        no_row_overlap(clock, new_row)?;
        check_windows(
            clock,
            original_slot,
            &new_row.placements[edit.slot..=edit.slot + edit.added_placements],
            private,
        )?;
        let bytes = independent_copy(original, private)?;
        self.shift_report_through(next, changes, None, bytes)
    }
}

fn no_row_overlap(clock: &window::Clock, row: &TrackRow) -> Option<()> {
    if row.muted {
        return Some(());
    }
    let mut windows = row
        .placements
        .iter()
        .filter(|placement| !placement.muted)
        .map(|placement| timing::placement_window(clock, placement, None))
        .collect::<Option<Vec<_>>>()?;
    windows.sort_unstable();
    windows
        .windows(2)
        .all(|pair| pair[0].1 <= pair[1].0)
        .then_some(())
}

fn unchanged_row_siblings(old: &TrackRow, new: &TrackRow, edit: IsolationReadback) -> Option<()> {
    let unchanged = old.placements[..edit.slot]
        .iter()
        .chain(&old.placements[edit.slot + 1..]);
    let after = new.placements[..edit.slot]
        .iter()
        .chain(&new.placements[edit.slot + edit.added_placements + 1..]);
    unchanged
        .zip(after)
        .all(|(a, b)| a == b && a.pass.same_spelling(&b.pass))
        .then_some(())
}

fn check_windows(
    clock: &window::Clock,
    before: &Placement,
    pieces: &[Placement],
    private: &ClipDefinition,
) -> Option<()> {
    let (mut start, end) = timing::placement_window(clock, before, None)?;
    let mut copies = 0;
    for piece in pieces {
        let PlacedContent::Shared(reference) = &piece.content else {
            return None;
        };
        let (left, right) = timing::placement_window(clock, piece, None)?;
        if piece.muted != before.muted || left != start || right <= left {
            return None;
        }
        if reference.id == Some(private.id) && reference.name == private.name {
            copies += 1;
        } else if piece.content != before.content {
            return None;
        }
        start = right;
    }
    (copies == 1 && start == end).then_some(())
}

fn independent_copy(old: &ClipDefinition, new: &ClipDefinition) -> Option<usize> {
    let (ClipContent::Instrument(a), ClipContent::Instrument(b)) = (&old.content, &new.content)
    else {
        return None;
    };
    // An implicit main output introduces only a new node with no explicit
    // route edges. Other output and receiver shapes require the graph check.
    if a.step != b.step
        || old.authored_length != new.authored_length
        || !a.outputs.is_empty()
        || !b.outputs.is_empty()
        || a.instruments.len() != b.instruments.len()
        || !a.instruments.iter().zip(&b.instruments).all(|(a, b)| {
            b.main_mix
                .as_ref()
                .is_none_or(|mix| matches!(mix.routes, AuthoredRoutes::Omitted))
                && independent_events(a, b, false)
        })
    {
        return None;
    }
    musical_extent(old)?;
    musical_extent(new)?;
    b.instruments.iter().try_fold(0usize, |bytes, part| {
        bytes.checked_add(routes::output_label_bytes(
            &new.name,
            &part.name,
            &OutputSelector::Main,
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        authored::{lowering::Checked, ops::PlacementIsolation},
        probe::{self, Stage},
    };

    const PREFIX: &str = "@preset p | source: builtin\n@clip c\n  - v | preset: p\n    @0 C4 q\n";
    const ROW: &str = "@track t\n  clip: c [0 - 1], name: repeat, x3\n";

    fn isolate(
        previous: &OwnedEditSession,
        session: &SessionProof,
    ) -> (
        Project,
        OwnedEditSession,
        IsolationReadback,
        IsolatedPlacement,
    ) {
        let mut project = previous.project().clone();
        let replacement = parse(&previous.text().replacen("C4 q", "E4 q", 1)).unwrap();
        let edited = replacement.clips[0].clone().into_inner();
        let id = project.tracks[0].placements[0].id;
        let definition = project.placed_clip_slot(0, 0, None).unwrap();
        let isolated = project
            .isolate_placement_edit(
                PlacementIsolation {
                    row: 0,
                    slot: 0,
                    id,
                    definition,
                    pass: Some(2),
                    make_unique: true,
                    identity_floor: 100,
                },
                edited,
                session,
            )
            .unwrap();
        let mut body = previous.text().to_owned();
        let row = previous.owner_range(EditOwner::Track(0)).unwrap();
        let rewritten = serialize_track(&project, 0).unwrap();
        body.replace_range(row, &format!("{}\n", rewritten.trim_end_matches('\n')));
        let edit = IsolationReadback {
            row: 0,
            slot: 0,
            added_placements: isolated.created_placements.len(),
            added_clips: 1,
            append_at: body.len(),
        };
        if !body.ends_with('\n') {
            body.push('\n');
        }
        body.push_str(&serialize_clip(&project, previous.project().clips.len()).unwrap());
        let reader = previous.refresh_isolation(body, edit).unwrap();
        (project, reader, edit, isolated)
    }

    fn validate(reader: &OwnedEditSession) -> PlacementValidation {
        let document = reader.document(reader.text()).unwrap();
        let (report, proof) = diagnostics_for_placement_edits(&document);
        proof.unwrap_or_else(|| panic!("{:?}", report.findings))
    }

    #[test]
    fn isolated_note_proof_matches_cold_diagnostics_and_identity_watermark() {
        let text = format!(
            r#"{PREFIX}{ROW}  clip: c [7 - 8], name: keep
@clip advisory | length: q
  - v | preset: p
    @0 C4 2q
@marker m @1.23456 // 🎼"#
        );
        let previous = OwnedEditSession::open(&text, Default::default()).unwrap();
        let session = SessionProof::new(previous.project()).unwrap();
        let proof = validate(&previous);
        let (project, next, edit, isolated) = isolate(&previous, &session);

        let measured = probe::scope();
        let checked = Checked::from_isolation(project.clone(), &session, &isolated).unwrap();
        let (warm, _) = proof
            .after_isolation(&previous, &next, edit, &isolated)
            .unwrap();
        assert_eq!(measured.work(Stage::IdentityWalk), 0);
        assert_eq!(measured.work(Stage::Validation), 0);
        assert_eq!(measured.work(Stage::ParsedBytes), 0);
        let cold_checked = Checked::new(project.clone()).unwrap();
        assert_eq!(cold_checked.last_id(), checked.last_id());
        assert!(checked.last_id() > 100);
        let parsed = parse_document(next.text()).unwrap();
        let cold = diagnostics(&parsed);
        assert_eq!(
            measured.work(Stage::IdentityWalk),
            usize::from(probe::ENABLED)
        );
        assert_eq!(
            measured.work(Stage::Validation),
            usize::from(probe::ENABLED)
        );
        assert_eq!(warm.findings, cold.findings);
        assert_eq!(warm.hints, cold.hints);
        assert_eq!(warm.mixed_summary, cold.mixed_summary);
        assert_eq!(warm.findings[0].kind, FindingKind::ShortLength);
        assert!(!warm.hints.is_empty());

        let other = SessionProof::new(previous.project()).unwrap();
        assert!(Checked::from_isolation(project.clone(), &other, &isolated).is_err());
        let mut tampered = project;
        tampered.clips[0].make_mut().color = Some("#abcdef".into());
        assert!(Checked::from_isolation(tampered, &session, &isolated).is_err());
        let unopened = OwnedEditSession::open(&text, Default::default()).unwrap();
        assert!(
            proof
                .after_isolation(&unopened, &next, edit, &isolated)
                .is_none()
        );
        let mut exhausted = proof;
        exhausted.finding_budget = 0;
        assert!(
            exhausted
                .after_isolation(&previous, &next, edit, &isolated)
                .is_none()
        );
    }

    #[test]
    fn isolated_note_proof_defers_to_cold_checks_for_overlap_and_automation() {
        for suffix in [
            "  clip: c [1 - 2], name: overlap\n",
            "@clip lane | automation: master.vol\n  @1 30%\n",
        ] {
            let text = format!("{PREFIX}{ROW}{suffix}");
            let previous = OwnedEditSession::open(&text, Default::default()).unwrap();
            let session = SessionProof::new(previous.project()).unwrap();
            let proof = validate(&previous);
            let (_, next, edit, isolated) = isolate(&previous, &session);
            assert!(
                proof
                    .after_isolation(&previous, &next, edit, &isolated)
                    .is_none()
            );
            let _ = validate(&next);
        }
    }
}
