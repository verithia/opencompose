use super::history::{CHECKPOINT_DISTANCE, ancestor_level, checkpoint, encode, seek_anchor};
use super::publication::ClipInstallation;
use super::*;
use crate::{
    commands,
    state::{AppState, UndoEdit, UndoScope},
};
use crate::{edit_history::journal::Journal, state::UndoStack};
use std::fs;

const SONG: &str = r#"// étude
@project "Duet"
@preset keys | source: builtin, plugin: "builtin.open_synth"
@clip line
  - voice | preset: keys
    @0 C4 q
@track row
  clip: line [0 - 1], name: first
  clip: line [1 - 2], name: second
"#;

fn saved_song() -> String {
    SONG.replacen(
        "@project",
        &format!("@ocp \"{}\"\n@project", oc_dsl::DSL_VERSION),
        1,
    )
}

fn opened() -> (tempfile::TempDir, AppState) {
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::new();
    {
        let mut inner = state.lock_inner();
        inner.audio.set_automatic_preload(false);
        commands::install_clip_project(
            &mut inner,
            dir.path().join("Clip.ocp"),
            Candidate::parse(SONG.into()).unwrap(),
            true,
        )
        .unwrap();
    }
    (dir, state)
}

fn edit() -> UndoEdit {
    UndoEdit::new("Edit", UndoScope::Project)
}

#[test]
fn placement_playback_gaps_compare_occurrences_and_resolve_spans_in_edited_source() {
    let source = SONG.replace("name: second", "name: second, fade_in: 1s");
    let first = Candidate::parse(source.clone()).unwrap();
    let before = first.document.playback_gap.as_ref().unwrap();
    let [location] = before.placement_fields.as_slice() else {
        panic!("{before:?}");
    };
    assert_eq!(&source[location.start..location.end], "fade_in: 1s");
    assert_eq!(
        location.placement_id,
        first.document.project.tracks[0].placements[1].id
    );
    let shifted = format!("// 🎹 changed byte offsets\n{source}");
    let next = Candidate::parse_edit(shifted.clone(), &first.document.project).unwrap();
    let after = next.document.playback_gap.as_ref().unwrap();
    assert!(after.same_cause(before));
    let [location] = after.placement_fields.as_slice() else {
        panic!("{after:?}");
    };
    assert_eq!(&shifted[location.start..location.end], "fade_in: 1s");
    assert_ne!(location.start, before.placement_fields[0].start);

    let mut truncated = after.clone();
    truncated.omitted_placements = Some(1);
    assert!(!truncated.same_cause(&truncated));

    for added in [
        source.replace("name: first", "name: first, fade_in: 1s"),
        source.replace("fade_in: 1s", "fade_in: 1s, fade_out: 1s"),
    ] {
        let added = Candidate::parse_edit(added, &first.document.project).unwrap();
        let gap = added.document.playback_gap.as_ref().unwrap();
        assert!(!gap.same_cause(before));
        assert_eq!(gap.placement_fields.len(), 2);
    }
}

#[test]
fn file_hash_is_lazy_and_bound_to_the_exact_publication() {
    let (_dir, state) = opened();
    let mut inner = state.lock_inner();
    let read = || EditSource::capture_indexed(&inner).unwrap();
    let first = read();
    let second = read();
    let digest = crate::project_data::content_sha256_bytes(SONG.as_bytes());
    assert_eq!(first.source_sha256(), digest);
    assert_eq!(second.source_sha256(), digest);
    let formatted = SONG.replace("étude", "étape");
    assert_eq!(SONG.len(), formatted.len());
    let next = Candidate::parse_edit(formatted.clone(), &inner.authored.as_ref().unwrap().project)
        .unwrap();
    let revision = inner.revision;
    inner.commit_clip(next, edit(), revision, None).unwrap();
    let fresh = EditSource::capture_indexed(&inner).unwrap();
    assert!(!first.still_installed(&inner));
    assert_eq!(first.source_sha256(), digest);
    assert_ne!(fresh.source_sha256(), digest);
    assert_eq!(
        fresh.source_sha256(),
        crate::project_data::content_sha256_bytes(formatted.as_bytes())
    );
}

#[test]
fn checked_editor_preview_still_validates_and_compares_its_final_source() {
    use authored::ops::Editor;

    let project = authored::parse(SONG).unwrap();
    let editor = Editor::new(project.clone(), 1).unwrap();
    let gesture = editor.begin();
    let invalid = Candidate::from_preview(&editor, &gesture, None, |_, _| Ok("@track".into()));
    assert!(invalid.is_err());
    let changed = Candidate::from_preview(&editor, &gesture, None, |_, doc| {
        Ok(doc.source.text.replace("C4", "D4"))
    });
    assert_eq!(changed.unwrap_err().code, "authored.roundtrip");
    let preserved = Candidate::from_preview(&editor, &gesture, None, |_, doc| {
        let text = doc.source.text;
        Ok(format!("// Preserved comment\n{text}"))
    })
    .unwrap();
    assert!(preserved.source.starts_with("// Preserved comment\n"));
    assert_eq!(preserved.document.project.tracks, project.tracks);
}

#[test]
fn editor_candidate_reuses_canonical_source_with_semantic_checks_and_session_ids() {
    let mut project = authored::parse(SONG).unwrap();
    project.tracks[0].make_mut().id = authored::TrackId(1000);
    let same = Candidate::from_edit(project.clone(), |document| {
        let track = &document.project.tracks[0];
        let span = document.lines[track.id.0 as usize - 1];
        assert_eq!(span.text(document.source.text), Some("@track \"row\""));
        assert_ne!(track.id, authored::TrackId(1000));
        Ok(document.source.text.to_owned())
    })
    .unwrap();
    assert_eq!(same.document.project.tracks[0].id, authored::TrackId(1000));
    assert!(
        same.document
            .session
            .as_ref()
            .unwrap()
            .readback(&same.source)
            .is_some()
    );

    let changed = Candidate::from_edit(project.clone(), |document| {
        Ok(document.source.text.replace("C4", "D4"))
    });
    assert_eq!(changed.unwrap_err().code, "authored.roundtrip");

    let authored::ClipContent::Instrument(clip) = &mut project.clips[0].make_mut().content else {
        panic!("Expected an instrument clip");
    };
    clip.instruments[0].preset = "absent".into();
    let rejected = Candidate::from_edit(project.clone(), |document| {
        Ok(document.source.text.to_owned())
    });
    assert_eq!(rejected.unwrap_err().code, "authored.missing_preset");
    let editor = authored::ops::Editor::new(project, 1).unwrap();
    let rejected =
        Candidate::from_preview(&editor, &editor.begin(), None, |_, _| Ok("@track".into()));
    assert_eq!(rejected.unwrap_err().code, "authored.missing_preset");
}

#[test]
fn preview_readback_keeps_the_next_placement_move_local() {
    use crate::{
        commands::clip_operation::{Action, ClipOperation},
        tool_registry::arguments::ProjectRevision,
    };
    use oc_dsl::probe;

    let editor = authored::ops::Editor::new(authored::parse(SONG).unwrap(), 1).unwrap();
    let gesture = editor.begin();
    for (prefix, preview_parses) in [("", 1), ("// retained comment\n", 2)] {
        let work = probe::scope();
        let base = Candidate::from_preview(&editor, &gesture, None, |_, document| {
            Ok(format!("{prefix}{}", document.source.text))
        })
        .unwrap();
        if probe::ENABLED {
            assert_eq!(work.take().parses, preview_parses);
        }
        let project = base.document.project;
        let row = &project.tracks[0];
        let placement_id = row.placements[0].id;
        let request = ClipOperation {
            action: Action::Move,
            placement_id: placement_id.0,
            track_id: Some(row.id.0),
            start: Some("3:1".into()),
            edge: None,
            position: None,
            name: None,
            delta_quarters: None,
            expected_revision: ProjectRevision(project.revision),
            expected_content_epoch: None,
        };
        let moved = request
            .stage_in_session(project, base.document.session.as_ref(), &base.source)
            .unwrap()
            .into_candidate();
        if probe::ENABLED {
            let counts = work.counts();
            assert_eq!(counts.parses, 1, "{counts:?}");
            assert_eq!(counts.renders, 0, "{counts:?}");
            assert_eq!(counts.identity_walks, 0, "{counts:?}");
        }
        assert!(moved.source.starts_with(prefix));
        assert_ne!(moved.source, base.source);
        assert_eq!(
            moved.document.project.tracks[0].placements[0].id,
            placement_id
        );
        assert_eq!(
            moved.score,
            Candidate::parse(moved.source.into_inner()).unwrap().score
        );
    }
}

#[test]
fn clip_candidate_defers_native_detector_alias_until_device_preparation() {
    let source = r#"@preset p | source: vst3, plugin: "instrument"
  effects:
    out(2):
      - duck | compression: ratio=2:1
@clip c
  - i | preset: p
    @0 C4 q
  - i.Snare
@bus key | routes: [clip(c).i.out(out2).fx1.sidechain1]
@track t
  clip: c [0 - 1]"#;
    let candidate = Candidate::parse(source.into()).unwrap();
    assert_eq!(candidate.source, source);
    assert_eq!(candidate.warnings[0].code, "authored.output_facts");
    assert_eq!(
        candidate.document.playback_gap.unwrap().form.as_deref(),
        Some("OutputSelector")
    );
    let invalid = source.replace("fx1.sidechain1", "fx2.sidechain1");
    assert_eq!(
        Candidate::parse(invalid).unwrap_err().code,
        "authored.unknown_route"
    );
}

#[test]
#[cfg_attr(not(debug_assertions), ignore = "whole-document work counters")]
fn structural_source_reconciliation_reuses_the_checked_canonical_document() {
    let mut previous = Candidate::parse(SONG.into()).unwrap().document.project;
    previous.identity_high_water = 1000;
    let source = format!("{SONG}  clip: line [2 - 3], name: third\n");

    let work = oc_dsl::probe::scope();
    let next = Candidate::parse_edit(source.clone(), &previous).unwrap();
    let counts = work.take();
    assert_eq!(counts.identity_walks, 3, "{counts:?}");
    assert_eq!(counts.renders, 2, "{counts:?}");

    let project = &next.document.project;
    let placements = &project.tracks[0].placements;
    assert_eq!(&placements[..2], previous.tracks[0].placements.as_slice());
    assert!(placements[2].id.0 > previous.identity_high_water);
    assert_eq!(project.identity_high_water, placements[2].id.0);
    assert_eq!(next.source, source);
    let canonical = authored::serialize(project);
    assert_eq!(
        next.document.canonical_digest,
        Some(Sha256::digest(canonical.as_bytes()).into())
    );
    let reference = Candidate::prepare_reference(project.clone(), source, next.warnings.clone());
    assert_eq!(next.prepared_score(), reference.prepared_score());
}

#[test]
fn raw_clip_source_refuses_a_rebound_automation_target_before_publication() {
    let (_dir, state) = opened();
    let mut inner = state.lock_inner();
    let source = SONG
        .replace("@clip line", "  effects:\n    - gain: factor=0.5\n    - gain: factor=0.8\n@clip line")
        .replace("@track row", "@clip ride | automation: clip(line).voice.out(main).fx1.factor, hold\n  @0 0.5\n  @1 0.5\n@track row")
        + "  clip: ride [0 - 1]\n";
    let baseline =
        Candidate::parse_edit(source.clone(), &inner.authored.as_ref().unwrap().project).unwrap();
    let revision = inner.revision;
    inner.commit_clip(baseline, edit(), revision, None).unwrap();
    let document = inner.authored.as_ref().unwrap().project.clone();
    let stamp = (
        inner.revision,
        inner.content_epoch,
        inner.undo.applied_level(),
    );
    let rebound = source.replace(
        "factor=0.5\n    - gain: factor=0.8",
        "factor=0.8\n    - gain: factor=0.5",
    );
    let err = Candidate::parse_edit(rebound, &document).err().unwrap();
    assert_eq!(err.code, "authored.identity");
    assert_eq!(
        (
            inner.revision,
            inner.content_epoch,
            inner.undo.applied_level()
        ),
        stamp
    );
    assert_eq!(inner.dsl_source, source);
    assert_eq!(inner.authored.as_ref().unwrap().project, document);
}

#[test]
fn authored_snapshot_duration_tracks_timed_loops_and_empty_arrangements() {
    let (_dir, state) = opened();
    let mut inner = state.lock_inner();
    let song = SONG.replace("@preset", "  tempo: 120\n    @2 60\n@preset");
    let looped = song.replace("[1 - 2]", "[1 - 3], loop: 3.25s");
    let empty = song.split_once("@track").unwrap().0.to_owned() + "@track row\n";
    // Two quarters at 120 BPM take one second. The loop starts half a
    // second in, crosses the tempo change and lasts 3.25 seconds.
    for (source, seconds) in [(song, 1.0), (looped, 3.75), (empty, 0.0)] {
        let next = Candidate::parse(source).unwrap();
        assert!(next.document.playback_gap.is_none());
        let revision = inner.revision;
        inner.commit_clip(next, edit(), revision, None).unwrap();
        assert_eq!(commands::snapshot(&inner).duration_seconds, seconds);
    }
}

fn edit_source(inner: &mut AppStateInner, source: String) {
    inner
        .commit_clip(
            Candidate::parse(source).unwrap(),
            edit(),
            inner.revision,
            None,
        )
        .unwrap();
}

#[test]
fn clip_history_description_can_read_a_stored_edit_without_preparing_the_source() {
    let before = Candidate::parse(SONG.to_owned()).unwrap().document.project;
    let after = Candidate::parse(SONG.replace("[1 - 2]", "[2 - 3]"))
        .unwrap()
        .document
        .project;
    let inverse = encode(&before, SONG).unwrap();
    let impossible_source = encode(&after, SONG).unwrap();
    let described = entry_changes(&impossible_source, &inverse).unwrap();
    assert_eq!(described, changes(&before, &after));
    assert!(!described.changes.is_empty());
    assert!(decode(&impossible_source).is_err());
}

#[test]
fn authored_delta_stores_a_note_subtree_and_restores_exact_source_and_ids() {
    let notes = (0..256)
        .map(|onset| format!("    @{onset} A4 q\n"))
        .collect::<String>();
    let source = SONG.replace("    @0 C4 q", &format!("{notes}    @256 C4 q"));
    let before = Candidate::parse(source).unwrap();
    let changed = before.source.replace("C4 q", "D4 q // réglage 🎵");
    let mut after = Candidate::parse_edit(changed, &before.document.project).unwrap();
    after.document.project.identity_high_water += 19;
    let entry = UndoStack::new()
        .clip_entry(
            (&before.document, &before.source),
            (&after.document, &after.source),
            edit(),
        )
        .unwrap();
    assert!(entry.forward.as_slice().starts_with(b"OC-CLIP\x05"));
    let whole = encode(&after.document.project, &after.source).unwrap();
    assert!(entry.forward.len() * 2 < whole.len());
    assert_eq!(
        entry_changes(&entry.forward, &entry.inverse),
        Some(changes(&before.document.project, &after.document.project))
    );

    let mut project = before.document.project.clone();
    let mut source = before.source.clone();
    apply_history(
        &entry.forward,
        super::history::Direction::Forward,
        &mut project,
        source.make_mut(),
    )
    .unwrap();
    assert_eq!(source, after.source);
    assert_eq!(
        serde_json::to_vec(&project).unwrap(),
        serde_json::to_vec(&after.document.project).unwrap()
    );
    apply_history(
        &entry.forward,
        super::history::Direction::Reverse,
        &mut project,
        source.make_mut(),
    )
    .unwrap();
    assert_eq!(source, before.source);
    assert_eq!(
        serde_json::to_vec(&project).unwrap(),
        serde_json::to_vec(&before.document.project).unwrap()
    );
    project.tracks[0].make_mut().id = authored::TrackId(9999);
    assert_eq!(
        apply_history(
            &entry.forward,
            super::history::Direction::Forward,
            &mut project,
            source.make_mut()
        )
        .unwrap_err(),
        "Clip history base changed"
    );
    assert_eq!(source, before.source);
}

#[test]
fn malformed_authored_delta_leaves_document_and_history_cursor_unchanged() {
    let (_dir, state) = opened();
    let mut inner = state.lock_inner();
    let source = SONG.replace("C4 q", "D4 q");
    edit_source(&mut inner, source.clone());
    let revision = inner.revision;
    inner
        .undo
        .undo
        .last_mut()
        .unwrap()
        .forward
        .truncate(delta::HEADER.len() + 4);
    assert!(inner.undo_step().is_err());
    assert_eq!(inner.dsl_source, source);
    assert_eq!(inner.revision, revision);
    assert_eq!(inner.undo.applied_level(), 1);
    assert_eq!(inner.undo.total_levels(), 1);
}

#[test]
fn clip_edits_stay_sparse_until_the_journal_writes_an_anchor() {
    let (dir, state) = opened();
    let mut inner = state.lock_inner();
    let path = dir.path().join("Clip.ocp");
    let first = format!("// first\n{SONG}");
    edit_source(&mut inner, first.clone());
    let entry = &inner.undo.undo[0];
    let id = entry.id;
    assert!(entry.forward.as_slice().starts_with(b"OC-CLIP\x05"));
    assert!(entry.inverse.is_empty());
    inner.try_sync_history().unwrap();
    let journal = Journal::open(&path).unwrap();
    assert_eq!(checkpoint(journal.head().unwrap()).unwrap().0, id);
    assert_eq!(
        journal_head(&journal, journal.head().unwrap())
            .unwrap()
            .source,
        first
    );
    let durable = inner.undo.undo[0].forward.clone();
    assert!(delta::is_reversible(&durable));
    edit_source(&mut inner, format!("// next\n{SONG}"));
    inner.try_sync_history().unwrap();
    assert_eq!(inner.undo.undo[0].forward, durable);
    assert!(
        inner.undo.undo[1]
            .forward
            .as_slice()
            .starts_with(b"OC-CLIP\x05")
    );
}

#[test]
fn clip_undo_before_first_flush_stores_the_anchor_in_redo_direction() {
    let (dir, state) = opened();
    let mut inner = state.lock_inner();
    let path = dir.path().join("Clip.ocp");
    let first = format!("// edited\n{SONG}");
    edit_source(&mut inner, first.clone());
    inner.undo_step().unwrap();
    inner.try_sync_history().unwrap();
    assert_eq!(inner.dsl_source, SONG);
    assert!(inner.undo.redo[0].forward.is_empty());
    assert!(delta::is_reversible(&inner.undo.redo[0].inverse));
    let journal = Journal::open(&path).unwrap();
    assert!(journal.head().unwrap().starts_with("oc-clip-history-v1:"));
    assert_eq!(
        super::history::checkpoints::retained(&journal, 1)
            .unwrap()
            .unwrap()
            .0,
        1
    );
    let read = || {
        let journal = Journal::open(&path).unwrap();
        journal_head(&journal, journal.head().unwrap())
            .unwrap()
            .source
    };
    assert_eq!(read(), SONG);
    inner.redo_step().unwrap();
    inner.try_sync_history().unwrap();
    assert_eq!(read(), first);
}

fn edit_scoped_note(inner: &mut AppStateInner, replacement: &str) {
    let current = inner.authored.as_ref().unwrap();
    let start = inner.dsl_source.find("C4 q").unwrap();
    let patch = SourcePatch::new(
        &inner.dsl_source,
        vec![(start..start + "C4 q".len(), replacement.into())],
    )
    .unwrap();
    let next = Candidate::parse_edit_in_session(
        patch,
        current,
        &inner.dsl_source,
        |reader, owner| {
            (owner == authored::EditOwner::Clip(0)).then_some((
                authored::IdentityAnchor::Clip(
                    current.project.clips[0].id,
                    reader.project().clips[0].id,
                ),
                None,
            ))
        },
        |_| Ok(None),
    )
    .unwrap();
    assert!(next.document.local_edit_from(current).is_some());
    inner
        .commit_clip(next, edit(), inner.revision, None)
        .unwrap();
}

#[test]
fn clip_scoped_undo_before_first_flush_encodes_one_snapshot() {
    use super::history::{take_replay_bytes, take_snapshot_encodings};

    let (dir, state) = opened();
    let mut inner = state.lock_inner();
    let path = dir.path().join("Clip.ocp");
    let first = SONG.replace("C4 q", "D4 q");
    edit_scoped_note(&mut inner, "D4 q");
    inner.undo_step().unwrap();
    take_snapshot_encodings();
    take_replay_bytes();
    delta::take_proof_work();
    inner.try_sync_history().unwrap();
    assert_eq!(take_snapshot_encodings(), 1);
    assert_eq!(take_replay_bytes(), SONG.len());
    assert!(delta::take_proof_work().0 < SONG.len());
    assert_eq!(inner.dsl_source, SONG);
    let journal = Journal::open(&path).unwrap();
    let id = inner.undo.redo[0].id;
    let watermark = inner.authored.as_ref().unwrap().project.identity_high_water;
    let head = journal.head().unwrap();
    assert!(head.starts_with(&format!("oc-clip-history-v2:{id}:{watermark}:")));
    assert_eq!(
        super::history::checkpoints::retained(&journal, 1)
            .unwrap()
            .unwrap()
            .0,
        1
    );
    let read = || {
        let journal = Journal::open(&path).unwrap();
        journal_head(&journal, journal.head().unwrap())
            .unwrap()
            .source
    };
    assert_eq!(read(), SONG);
    inner.redo_step().unwrap();
    inner.try_sync_history().unwrap();
    assert_eq!(take_snapshot_encodings(), 0);
    assert_eq!(read(), first);
    assert_eq!(
        checkpoint(Journal::open(&path).unwrap().head().unwrap())
            .unwrap()
            .0,
        id
    );

    inner.undo_step().unwrap();
    inner.try_sync_history().unwrap();
    assert_eq!(take_snapshot_encodings(), 1);
    assert_eq!(read(), SONG);
    assert!(
        Journal::open(&path)
            .unwrap()
            .head()
            .unwrap()
            .starts_with("oc-clip-history-v1:")
    );
}

fn corrupt_durable_delta(journal: &Journal) {
    let mut row = journal.read_range(0..1).unwrap().pop().unwrap();
    assert!(row.inverse.is_empty());
    let entries = journal.dir().join("entries.jsonl");
    let original = fs::read(&entries).unwrap();
    assert_eq!(
        &original[..original.len() - 1],
        serde_json::to_vec(&row).unwrap()
    );
    // Keep the stored delta tag and the indexed row size intact.
    let patch = super::history::window_patch(row.forward.clone());
    assert!(delta::is_reversible(&patch));
    let offset = row
        .forward
        .windows(patch.len())
        .position(|candidate| candidate == patch)
        .unwrap();
    row.forward[offset + delta::HEADER.len()] ^= 0xff;
    let mut corrupt = serde_json::to_vec(&row).unwrap();
    corrupt.push(b'\n');
    assert_eq!(corrupt.len(), original.len());
    fs::write(&entries, corrupt).unwrap();
}

#[test]
fn clip_cursor_flush_recovers_after_a_live_undo_of_a_corrupt_disk_row() {
    let (dir, state) = opened();
    let mut inner = state.lock_inner();
    let path = dir.path().join("Clip.ocp");
    let edited = format!("// edited\n{SONG}");
    edit_source(&mut inner, edited.clone());
    inner.try_sync_history().unwrap();

    let journal = Journal::open(&path).unwrap();
    let durable = journal.head().unwrap();
    assert!(checkpoint(durable).is_some());
    corrupt_durable_delta(&journal);
    assert!(journal_head(&journal, durable).is_err());

    inner.undo_step().unwrap();
    assert_eq!(inner.dsl_source, SONG);
    inner.try_sync_history().unwrap();
    let reopened = Journal::open(&path).unwrap();
    let head = reopened.head().unwrap();
    assert!(head.starts_with("oc-clip-history-v1:"));
    assert_eq!(journal_head(&reopened, head).unwrap().source, SONG);
}

#[test]
fn clip_fresh_journal_rejects_a_reloaded_corrupt_reversible_row() {
    use crate::state::history_journal::JournalHome;

    let (dir, state) = opened();
    let mut inner = state.lock_inner();
    let path = dir.path().join("Clip.ocp");
    edit_scoped_note(&mut inner, "D4 q");
    inner.try_sync_history().unwrap();
    inner.undo_step().unwrap();
    inner.try_sync_history().unwrap();

    let journal = Journal::open(&path).unwrap();
    corrupt_durable_delta(&journal);
    inner.undo.attach_journal(journal).unwrap();
    assert!(inner.undo.redo[0].forward.is_empty());
    assert!(delta::is_reversible(&inner.undo.redo[0].inverse));

    let fresh = dir.path().join("Fresh.ocp");
    inner
        .undo
        .adopt_journal(Journal::open(&fresh).unwrap(), JournalHome::Fresh);
    assert!(inner.try_sync_history().is_err());
    let reopened = Journal::open(&fresh).unwrap();
    assert_eq!(reopened.len(), 0);
    assert!(inner.redo_step().is_err());
    assert_eq!(inner.dsl_source, SONG);
}

#[test]
fn clip_following_checkpoint_validates_recovery_and_survives_branch_truncation() {
    let (dir, state) = opened();
    let mut inner = state.lock_inner();
    let path = dir.path().join("Clip.ocp");
    let initial_watermark = inner.authored.as_ref().unwrap().project.identity_high_water;
    edit_scoped_note(&mut inner, "C4 q\n    @1 F4 q");
    let watermark = inner.authored.as_ref().unwrap().project.identity_high_water;
    assert!(watermark > initial_watermark);
    inner.undo_step().unwrap();
    inner.try_sync_history().unwrap();

    let mut journal = Journal::open(&path).unwrap();
    let saved = journal.head().unwrap().to_owned();
    let id = journal.id_at(0).unwrap();
    let prefix = format!("oc-clip-history-v2:{id}:{watermark}:");
    let snapshot = saved.strip_prefix(&prefix).unwrap();
    let recovered = journal_head(&journal, &saved).unwrap();
    assert_eq!(recovered.source, SONG);
    assert_eq!(recovered.document.project.identity_high_water, watermark);

    let missing = format!("oc-clip-history-v2:0:{watermark}:{snapshot}");
    assert!(journal_head(&journal, &missing).is_err());
    let exhausted = format!("oc-clip-history-v2:{id}:{}:{snapshot}", u64::MAX);
    assert!(journal_head(&journal, &exhausted).is_err());

    // A valid snapshot from the wrong side cannot authenticate the inverse.
    let base =
        super::history::encode_head(inner.authored.as_ref().unwrap(), &inner.dsl_source).unwrap();
    let corrupt = format!("{prefix}{base}");
    journal.write_state(0, &corrupt).unwrap();
    assert!(protect_clip_branch(&mut journal, 0).is_err());
    let unchanged = Journal::open(&path).unwrap();
    assert_eq!(unchanged.id_at(0), Some(id));
    assert_eq!(unchanged.head(), Some(corrupt.as_str()));

    journal.write_state(0, &saved).unwrap();
    protect_clip_branch(&mut journal, 0).unwrap();
    journal.truncate(0).unwrap();
    let recovered = Journal::open(&path).unwrap();
    assert_eq!(recovered.len(), 0);
    let cursor = journal_head(&recovered, recovered.head().unwrap()).unwrap();
    assert_eq!(cursor.source, SONG);
    assert_eq!(cursor.document.project.identity_high_water, watermark);
}

#[test]
fn clip_journal_rebuilds_periodic_anchors_on_both_sides_of_the_cursor() {
    let (dir, state) = opened();
    let mut inner = state.lock_inner();
    let path = dir.path().join("Clip.ocp");
    let text = |n| format!("// edit {n}\n{SONG}");
    for i in 1..=2 * CHECKPOINT_DISTANCE + 1 {
        edit_source(&mut inner, text(i));
    }
    assert!(
        inner
            .undo
            .undo
            .iter()
            .all(|e| e.forward.as_slice().starts_with(b"OC-CLIP\x05"))
    );
    for _ in 0..CHECKPOINT_DISTANCE {
        inner.undo_step().unwrap();
    }
    inner.try_sync_history().unwrap();
    let journal = Journal::open(&path).unwrap();
    let current = CHECKPOINT_DISTANCE + 1;
    assert_eq!(
        journal_head(&journal, journal.head().unwrap())
            .unwrap()
            .source,
        text(current)
    );
    for expected in [CHECKPOINT_DISTANCE, CHECKPOINT_DISTANCE * 2] {
        let (anchor, (_, source)) =
            seek_anchor(&journal, 0, expected + 1, || unreachable!()).unwrap();
        assert_eq!(anchor, expected);
        assert_eq!(source, text(expected));
    }
}

#[test]
fn authored_journal_reuses_checkpoints_and_replays_across_window_and_legacy_entries() {
    let (dir, state) = opened();
    let mut inner = state.lock_inner();
    let path = dir.path().join("Clip.ocp");
    let first = format!("// first\n{SONG}");
    let next =
        Candidate::parse_edit(first.clone(), &inner.authored.as_ref().unwrap().project).unwrap();
    let mut legacy = inner
        .undo
        .clip_entry(
            (inner.authored.as_ref().unwrap(), SONG),
            (&next.document, &first),
            edit(),
        )
        .unwrap();
    legacy.inverse = encode(&inner.authored.as_ref().unwrap().project, SONG).unwrap();
    legacy.forward = encode(&next.document.project, &first).unwrap();
    inner.undo.push_clip_entry(legacy);
    inner.install_clip(next, ClipInstallation::default());
    inner.try_sync_history().unwrap();
    let (anchor, _) = checkpoint(inner.undo.journal.as_ref().unwrap().head().unwrap()).unwrap();
    assert!(inner.undo.journal.as_ref().unwrap().head().unwrap().len() < 100);

    inner.undo_step().unwrap();
    inner.try_sync_history().unwrap();
    let opened = Journal::open(&path).unwrap();
    let head = opened.head().unwrap();
    assert!(head.starts_with("oc-clip-history-v1:"));
    assert_eq!(journal_head(&opened, head).unwrap().source, SONG);
    inner.redo_step().unwrap();
    inner.try_sync_history().unwrap();

    let second = format!("// second\n{SONG}");
    edit_source(&mut inner, second.clone());
    inner.try_sync_history().unwrap();
    assert_eq!(
        checkpoint(inner.undo.journal.as_ref().unwrap().head().unwrap())
            .unwrap()
            .0,
        anchor
    );
    let opened = Journal::open(&path).unwrap();
    let restored = journal_head(&opened, opened.head().unwrap()).unwrap();
    assert_eq!(restored.source, second);

    let end = super::super::MAX_UNDO + 8;
    for level in 3..=end {
        edit_source(&mut inner, format!("// history entry {level}\n{SONG}"));
    }
    let tip = inner.dsl_source.clone();
    inner.try_sync_history().unwrap();
    assert!(inner.undo.below > 0);
    let journal = inner.undo.journal.as_ref().unwrap();
    let (anchor, (_, past_source)) = seek_anchor(journal, end, 2, || {
        panic!("a distant replay with a checkpoint does not need a live snapshot")
    })
    .unwrap();
    assert!(anchor.abs_diff(2) <= CHECKPOINT_DISTANCE);
    assert_ne!(past_source, tip);
    let (anchor, (_, nearby_source)) = seek_anchor(journal, end, end - 1, || {
        (
            inner.authored.as_ref().unwrap().project.clone(),
            tip.to_string(),
        )
    })
    .unwrap();
    assert_eq!(anchor, end);
    assert_eq!(nearby_source, tip);
    inner.restore_level(0).unwrap();
    assert_eq!(inner.dsl_source, SONG);
    inner.restore_level(end).unwrap();
    assert_eq!(inner.dsl_source, tip);
    inner.try_sync_history().unwrap();
    assert_eq!(inner.undo.clear_older(2).unwrap(), end - 2);
    let trimmed = Journal::open(&path).unwrap();
    assert_eq!(
        journal_head(&trimmed, trimmed.head().unwrap())
            .unwrap()
            .source,
        tip
    );
    inner.undo_step().unwrap();
    assert_eq!(
        inner.dsl_source,
        format!("// history entry {}\n{SONG}", end - 1)
    );
}

#[test]
fn clip_journal_branches_keep_an_ancestor_checkpoint_durable_before_truncation() {
    let (dir, state) = opened();
    let mut inner = state.lock_inner();
    let path = dir.path().join("Clip.ocp");
    for level in 1..=CHECKPOINT_DISTANCE + 1 {
        edit_source(&mut inner, format!("// level {level}\n{SONG}"));
    }
    inner.try_sync_history().unwrap();
    let old_anchor = checkpoint(inner.undo.journal.as_ref().unwrap().head().unwrap())
        .unwrap()
        .0;
    assert_eq!(
        inner
            .undo
            .journal
            .as_ref()
            .unwrap()
            .id_at(CHECKPOINT_DISTANCE - 1),
        Some(old_anchor)
    );

    let retained = CHECKPOINT_DISTANCE - 1;
    inner.restore_level(retained).unwrap();
    let expected = inner.dsl_source.clone();
    let old_journal = inner.undo.journal.as_ref().unwrap();
    let (_, retained_anchor) = super::history::checkpoints::retained(old_journal, retained)
        .unwrap()
        .unwrap();
    assert_ne!(old_anchor, retained_anchor);
    assert!(ancestor_level(retained, retained_anchor, |index| old_journal.id_at(index)).is_some());

    // Stop after truncation, before the new branch's index and state write.
    let mut interrupted = Journal::open(&path).unwrap();
    protect_clip_branch(&mut interrupted, retained).unwrap();
    interrupted.truncate(retained).unwrap();
    drop(interrupted);
    let recovered = Journal::open(&path).unwrap();
    assert_eq!(recovered.applied(), retained);
    assert_eq!(
        checkpoint(recovered.head().unwrap()).unwrap().0,
        retained_anchor
    );
    assert_eq!(
        journal_head(&recovered, recovered.head().unwrap())
            .unwrap()
            .source,
        expected
    );
}

#[test]
fn clip_branch_reserves_ids_from_the_truncated_tip() {
    let (dir, state) = opened();
    let mut inner = state.lock_inner();
    let path = dir.path().join("Clip.ocp");
    let first = format!("// anchor\n{SONG}");
    edit_source(&mut inner, first.clone());
    inner.try_sync_history().unwrap();
    let initial = inner.authored.as_ref().unwrap().project.identity_high_water;
    edit_source(
        &mut inner,
        SONG.replace("C4 q", "C4 q\n    @1 G4 q\n    @2 E4 q"),
    );
    let high = inner.authored.as_ref().unwrap().project.identity_high_water;
    assert!(high > initial);
    inner.try_sync_history().unwrap();

    let mut journal = Journal::open(&path).unwrap();
    protect_clip_branch(&mut journal, 1).unwrap();
    journal.truncate(1).unwrap();
    drop(journal);
    let recovered = Journal::open(&path).unwrap();
    let cursor = journal_head(&recovered, recovered.head().unwrap()).unwrap();
    assert_eq!(cursor.source, first);
    assert_eq!(cursor.document.project.identity_high_water, high);
}

#[test]
fn fresh_journal_retries_after_rows_reach_disk_before_the_cursor() {
    let (dir, state) = opened();
    let mut inner = state.lock_inner();
    inner.undo = UndoStack::new();
    let path = dir.path().join("Saved.ocp");
    for level in 1..=CHECKPOINT_DISTANCE + 2 {
        edit_source(&mut inner, format!("// edit {level}\n{SONG}"));
    }
    inner.undo_step().unwrap();
    let journal = Journal::open(&path).unwrap();
    let blocker = journal.dir().join("state.json");
    fs::create_dir_all(&blocker).unwrap();
    inner
        .undo
        .adopt_journal(journal, crate::state::JournalHome::Fresh);
    assert!(inner.try_sync_history().is_err());
    assert!(inner.history_due());
    assert_eq!(
        inner.undo.journal.as_ref().unwrap().len(),
        CHECKPOINT_DISTANCE + 2
    );
    fs::remove_dir(&blocker).unwrap();
    inner.try_sync_history().unwrap();
    let reopened = Journal::open(&path).unwrap();
    assert_eq!(reopened.len(), CHECKPOINT_DISTANCE + 2);
    assert_eq!(reopened.applied(), CHECKPOINT_DISTANCE + 1);
    assert_eq!(
        reopened.id_at(CHECKPOINT_DISTANCE - 1),
        Some(checkpoint(reopened.head().unwrap()).unwrap().0)
    );
    assert_eq!(
        journal_head(&reopened, reopened.head().unwrap())
            .unwrap()
            .source,
        inner.dsl_source
    );
    inner.redo_step().unwrap();
    assert_eq!(
        inner.dsl_source,
        format!("// edit {}\n{SONG}", CHECKPOINT_DISTANCE + 2)
    );
}

#[test]
fn clip_journal_uses_one_restart_point_across_repeated_flushes_in_redo() {
    let (dir, state) = opened();
    let mut inner = state.lock_inner();
    for i in 1..=3 {
        for _ in 1..i {
            inner.redo_step().unwrap();
        }
        edit_source(&mut inner, format!("// edit {i}\n{SONG}"));
        for _ in 0..i {
            inner.undo_step().unwrap();
        }
        inner.try_sync_history().unwrap();
    }
    let journal = Journal::open(&dir.path().join("Clip.ocp")).unwrap();
    assert_eq!(
        journal_head(&journal, journal.head().unwrap())
            .unwrap()
            .source,
        SONG
    );
    let rows = journal.read_range(0..3).unwrap();
    assert!(!rows[0].forward.as_slice().starts_with(b"OC-CLIP\x05"));
    assert!(
        rows[1..]
            .iter()
            .all(|e| e.forward.as_slice().starts_with(b"OC-CLIP\x05"))
    );
    inner.undo.reload_window(0).unwrap();
    assert!(
        inner
            .undo
            .redo
            .iter()
            .all(|e| delta::is_reversible(&e.inverse))
    );
    for _ in 0..3 {
        inner.redo_step().unwrap();
    }
    assert_eq!(inner.dsl_source, format!("// edit 3\n{SONG}"));
    inner.try_sync_history().unwrap();
    inner.undo.reload_window(3).unwrap();
    assert!(
        inner
            .undo
            .undo
            .iter()
            .all(|e| e.forward.as_slice().starts_with(b"OC-CLIP\x05"))
    );
}

#[test]
fn clip_inline_cursor_keeps_reserved_ids_when_branching_back_to_zero() {
    let (dir, state) = opened();
    let mut inner = state.lock_inner();
    let path = dir.path().join("Clip.ocp");
    edit_source(&mut inner, SONG.replace("C4 q", "C4 q\n    @1 F4 q"));
    edit_source(
        &mut inner,
        SONG.replace("C4 q", "C4 q\n    @1 F4 q\n    @2 E4 q"),
    );
    let high = inner.authored.as_ref().unwrap().project.identity_high_water;
    inner.try_sync_history().unwrap();
    inner.undo_step().unwrap();
    inner.try_sync_history().unwrap();
    let mut journal = Journal::open(&path).unwrap();
    // Simulate a cursor from a journal with no preceding restart row.
    let inline =
        super::history::encode_head(inner.authored.as_ref().unwrap(), &inner.dsl_source).unwrap();
    journal.write_state(1, &inline).unwrap();
    protect_clip_branch(&mut journal, 0).unwrap();
    journal.truncate(0).unwrap();
    drop(journal);
    let recovered = Journal::open(&path).unwrap();
    let cursor = journal_head(&recovered, recovered.head().unwrap()).unwrap();
    assert_eq!(cursor.source, SONG);
    assert_eq!(cursor.document.project.identity_high_water, high);
}

#[test]
fn clip_checkpoint_failure_keeps_the_previous_branch_and_cursor_on_disk() {
    let (dir, state) = opened();
    let mut inner = state.lock_inner();
    let path = dir.path().join("Clip.ocp");
    let first = format!("// saved\n{SONG}");
    edit_source(&mut inner, first.clone());
    inner.try_sync_history().unwrap();
    let id = inner.undo.undo[0].id;
    inner.undo_step().unwrap();
    edit_source(&mut inner, format!("// alternate\n{SONG}"));
    edit_source(&mut inner, format!("// alternate tip\n{SONG}"));
    // Reconstructing the first restart row requires this inverse.
    inner.undo.undo[1].forward.clear();
    assert!(inner.try_sync_history().is_err());
    let reopened = Journal::open(&path).unwrap();
    assert_eq!(reopened.id_at(0), Some(id));
    assert_eq!(reopened.len(), 1);
    assert_eq!(reopened.applied(), 1);
    assert_eq!(
        journal_head(&reopened, reopened.head().unwrap())
            .unwrap()
            .source,
        first
    );
}

#[test]
fn clip_journal_refuses_a_snapshot_that_disagrees_with_its_delta() {
    let (dir, state) = opened();
    let path = dir.path().join("Clip.ocp");
    let mut inner = state.lock_inner();
    let old = inner.authored.as_ref().unwrap().clone();
    let source = SONG.replace("// étude", "// chorus");
    let next = Candidate::parse_edit(source.clone(), &old.project).unwrap();
    let entry = inner
        .undo
        .clip_entry((&old, SONG), (&next.document, &source), edit())
        .unwrap();
    let mut entry = entry;
    entry.forward = super::history::with_checkpoint(&entry.forward, &old.project, SONG).unwrap();
    inner.undo.push_clip_entry(entry);
    inner.install_clip(next, ClipInstallation::default());
    inner.try_sync_history().unwrap();

    let journal = Journal::open(&path).unwrap();
    let error = journal_head(&journal, journal.head().unwrap()).unwrap_err();
    assert_eq!(error, "Clip history checkpoint disagrees with its edit");
}

#[test]
fn clip_journal_refuses_an_exhausted_identity_watermark_in_state() {
    let (dir, state) = opened();
    let path = dir.path().join("Clip.ocp");
    let mut inner = state.lock_inner();
    edit_source(&mut inner, format!("// authored edit\n{SONG}"));
    inner.try_sync_history().unwrap();

    let mut journal = Journal::open(&path).unwrap();
    let (anchor, _) = checkpoint(journal.head().unwrap()).unwrap();
    let head = format!("oc-clip-history-v3:{anchor}:{}", u64::MAX);
    journal.write_state(1, &head).unwrap();
    let error = journal_head(&journal, journal.head().unwrap()).unwrap_err();
    assert_eq!(error, "Invalid clip history identity watermark");
}

#[test]
fn clip_journal_reanchors_an_older_inline_checkpoint_in_redo() {
    use base64::Engine;

    let (dir, state) = opened();
    let path = dir.path().join("Clip.ocp");
    let mut inner = state.lock_inner();
    for level in 1..=CHECKPOINT_DISTANCE {
        edit_source(&mut inner, format!("// level {level}\n{SONG}"));
    }
    inner.try_sync_history().unwrap();
    let project = &inner.authored.as_ref().unwrap().project;
    let snapshot = encode(project, &inner.dsl_source).unwrap();
    let watermark = project.identity_high_water;
    let retained = CHECKPOINT_DISTANCE - 1;
    let mut journal = Journal::open(&path).unwrap();
    let future = journal.id_at(retained).unwrap();
    let snapshot = base64::engine::general_purpose::STANDARD.encode(snapshot);
    let legacy = format!("oc-clip-history-v2:{future}:{watermark}:oc-clip-history-v1:{snapshot}");
    journal.write_state(retained, &legacy).unwrap();

    protect_clip_branch(&mut journal, retained).unwrap();
    journal.truncate(retained).unwrap();
    let journal = Journal::open(&path).unwrap();
    let (ancestor, _) = checkpoint(journal.head().unwrap()).unwrap();
    assert_ne!(ancestor, future);
    assert_eq!(journal.applied(), retained);
    assert_eq!(
        journal_head(&journal, journal.head().unwrap())
            .unwrap()
            .source,
        format!("// level {retained}\n{SONG}")
    );
}

#[test]
fn clip_history_does_not_clear_dirty_after_external_replacement_or_deletion() {
    for action in ["replace", "remove", "move", "conflict"] {
        let (dir, state) = opened();
        let path = dir.path().join("Clip.ocp");
        let replacement = SONG.replace("C4 q", "A4 q");
        let expected = crate::project_data::content_sha256(&path).unwrap();
        edit_source(&mut state.lock_inner(), SONG.replace("C4 q", "D4 q"));
        fs::write(&path, &replacement).unwrap();
        match action {
            "remove" => fs::remove_file(&path).unwrap(),
            "move" => {
                let target = dir.path().join("new.ocp");
                assert!(matches!(
                    commands::move_project_inner(&state, target.clone()),
                    Err(commands::ProjectError::SaveChanged { .. })
                ));
                assert!(!target.exists());
                assert_eq!(state.lock_inner().file_path.as_ref(), Some(&path));
            }
            "conflict" => {
                crate::project_persist::flush_checked(&mut state.lock_inner(), Some(&expected))
                    .unwrap_err();
            }
            _ => {}
        }
        let mut inner = state.lock_inner();
        inner.undo_step().unwrap();
        assert_eq!(inner.dsl_source, SONG);
        assert!(inner.dirty, "{action} left the restored text unsaved");
        if action != "remove" {
            assert_eq!(
                fs::read_to_string(inner.file_path.as_ref().unwrap()).unwrap(),
                replacement
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn clip_history_does_not_confirm_a_substituted_symlink() {
    let (dir, state) = opened();
    let path = dir.path().join("Clip.ocp");
    let moved = dir.path().join("other.ocp");
    let mut inner = state.lock_inner();
    edit_source(&mut inner, SONG.replace("C4 q", "D4 q"));
    fs::rename(&path, &moved).unwrap();
    std::os::unix::fs::symlink(moved, path).unwrap();
    inner.undo_step().unwrap();
    assert!(inner.dirty);
}

#[test]
fn clip_history_compares_saved_text_including_comments_and_branch_edits() {
    let (dir, state) = opened();
    let mut inner = state.lock_inner();
    let first = SONG.replace("C4 q", "D4 q");
    edit_source(&mut inner, first.clone());
    inner.undo_step().unwrap();
    assert_eq!(inner.dsl_source, SONG);
    assert!(!commands::snapshot(&inner).dirty);
    inner.redo_step().unwrap();
    assert!(inner.dirty);
    drop(inner);

    let target = dir.path().join("copy.ocp");
    let request = commands::snapshot_for_save(Some(target.display().to_string()), &state).unwrap();
    assert!(commands::save_captured(request, &state).unwrap().published);
    let mut inner = state.lock_inner();
    inner.undo_step().unwrap();
    assert!(
        inner.dirty,
        "The original path's clean point no longer applies"
    );
    inner.redo_step().unwrap();
    assert!(!inner.dirty);
    inner.undo_step().unwrap();
    let saved = saved_song();
    let first = saved.replace("C4 q", "D4 q");
    edit_source(&mut inner, first.replace("étude", "Étude"));
    assert_eq!(inner.undo.applied_level(), 1);
    edit_source(&mut inner, saved.replace("C4 q", "F4 q"));
    inner.restore_level(1).unwrap();
    assert!(inner.dirty, "Same level and same notes, different comment");
    assert_eq!(fs::read_to_string(&target).unwrap(), first);
    edit_source(&mut inner, first);
    edit_source(&mut inner, saved);
    inner.undo_step().unwrap();
    assert_eq!(inner.undo.applied_level(), 2);
    assert!(!inner.dirty, "Same saved text on a different branch");
}

#[test]
fn clip_history_refuses_a_stale_save_without_moving_the_clean_point() {
    let (_dir, state) = opened();
    edit_source(&mut state.lock_inner(), SONG.replace("C4 q", "D4 q"));
    let stale = commands::snapshot_for_save(None, &state).unwrap();
    state.lock_inner().undo_step().unwrap();
    assert!(matches!(
        commands::save_captured(stale, &state),
        Err(commands::ProjectError::SaveChanged { .. })
    ));
    let mut inner = state.lock_inner();
    inner.redo_step().unwrap();
    assert!(inner.dirty);
    inner.undo_step().unwrap();
    assert!(!inner.dirty);
}

#[test]
fn clip_history_tracks_the_actual_agent_publication_and_the_renamed_file() {
    let (dir, state) = opened();
    let changed = SONG.replace("C4 q", "D4 q");
    {
        let mut inner = state.lock_inner();
        edit_source(&mut inner, changed.clone());
        crate::project_persist::flush(&mut inner).unwrap();
        assert!(inner.dirty, "An automatic write is not an explicit Save");
        inner.undo_step().unwrap();
        assert!(inner.dirty, "The original text no longer matches the file");
    }
    let target = dir.path().join("renamed.ocp");
    commands::move_project_inner(&state, target.clone()).unwrap();
    assert_eq!(
        fs::read_to_string(&target).unwrap(),
        saved_song().replace("C4 q", "D4 q")
    );
    let mut inner = state.lock_inner();
    assert!(inner.dirty);
    inner.redo_step().unwrap();
    assert!(!inner.dirty);
    inner.undo_step().unwrap();
    drop(inner);
    crate::project_persist::flush_state(&state).unwrap();
    let mut inner = state.lock_inner();
    inner.redo_step().unwrap();
    assert!(inner.dirty);
    inner.undo_step().unwrap();
    assert!(!inner.dirty);
}

#[test]
fn clip_history_cannot_clear_dirty_under_an_unsettled_publication() {
    let (_dir, state) = opened();
    let mut inner = state.lock_inner();
    let path = inner.file_path.clone().unwrap();
    edit_source(&mut inner, SONG.replace("C4 q", "D4 q"));
    inner.saved_clip.start_write();
    inner.undo_step().unwrap();
    assert!(inner.dirty);
    inner.saved_clip.finish_write(None);
    inner.redo_step().unwrap();
    inner.undo_step().unwrap();
    assert!(!inner.dirty, "A failed atomic write leaves the old bytes");
    let hash = crate::project_data::content_sha256(&path).unwrap();
    inner.saved_clip.start_write();
    inner.saved_clip.replace(Some((path.clone(), hash.clone())));
    inner.saved_clip.finish_write(Some((path, hash)));
    inner.redo_step().unwrap();
    inner.undo_step().unwrap();
    assert!(
        inner.dirty,
        "Overlapping publishers need a fresh clean point"
    );
}

#[test]
fn clip_history_replacement_cannot_reuse_an_earlier_installation() {
    let (dir, state) = opened();
    let path = dir.path().join("Clip.ocp");
    let mut inner = state.lock_inner();
    let loaded = Candidate::parse(SONG.into()).unwrap();
    fs::write(&path, SONG.replace("C4 q", "D4 q")).unwrap();
    commands::install_clip_project(&mut inner, path, loaded, false).unwrap();
    edit_source(&mut inner, SONG.replace("C4 q", "E4 q"));
    inner.undo_step().unwrap();
    assert!(
        inner.dirty,
        "The installed source lost its race with a write"
    );
}

#[test]
fn clip_history_never_treats_discard_or_provisional_edits_as_a_save() {
    let (_dir, state) = opened();
    let mut inner = state.lock_inner();
    let changed = SONG.replace("C4 q", "D4 q");
    edit_source(&mut inner, changed.clone());
    crate::quit_intent::discard(&mut inner);
    inner.undo_step().unwrap();
    assert!(!inner.dirty);
    inner.redo_step().unwrap();
    assert!(inner.dirty);
    inner
        .begin_transaction("batch".into(), "owner".into())
        .unwrap();
    let revision = inner.revision;
    inner
        .commit_clip(
            Candidate::parse(SONG.into()).unwrap(),
            edit(),
            revision,
            Some("owner"),
        )
        .unwrap();
    assert!(inner.dirty, "A provisional step keeps its own dirty policy");
    inner.rollback_transaction().unwrap();
    assert!(inner.dirty);
    assert_eq!(inner.dsl_source, changed);
    inner.undo_step().unwrap();
    assert!(!inner.dirty);
}

#[test]
fn discard_revokes_an_authored_save_before_publication() {
    let (dir, state) = opened();
    edit_source(&mut state.lock_inner(), SONG.replace("C4 q", "D4 q"));
    let save = commands::snapshot_for_save(None, &state).unwrap();
    crate::quit_intent::discard_document(&state).unwrap();
    assert!(matches!(
        commands::save_captured(save, &state),
        Err(commands::ProjectError::SaveChanged { .. })
    ));
    assert_eq!(
        fs::read_to_string(dir.path().join("Clip.ocp")).unwrap(),
        SONG
    );
    assert!(state.lock_inner().discard_pending);
}

#[test]
fn stale_clip_save_as_refuses_before_writing() {
    let (dir, state) = opened();
    let target = dir.path().join("copy.ocp");
    let request = commands::snapshot_for_save(Some(target.display().to_string()), &state).unwrap();
    state
        .lock_inner()
        .commit_clip(
            Candidate::parse(SONG.replace("C4 q", "D4 q")).unwrap(),
            edit(),
            request.revision,
            None,
        )
        .unwrap();
    assert!(matches!(
        commands::save_captured(request, &state),
        Err(commands::ProjectError::SaveChanged { .. })
    ));
    assert!(!target.exists());
    let inner = state.lock_inner();
    assert_eq!(inner.file_path.as_ref(), Some(&dir.path().join("Clip.ocp")));
    assert!(inner.dirty);
}

#[test]
fn clip_workspace_keeps_source_and_journal_across_save_reopen_and_rewind() {
    let (dir, state) = opened();
    let path = dir.path().join("Clip.ocp");
    let source = SONG.replace("C4 q", "D4 q");
    {
        let mut inner = state.lock_inner();
        let rev = inner.revision;
        inner
            .commit_clip(Candidate::parse(source.clone()).unwrap(), edit(), rev, None)
            .unwrap();
        assert!(inner.require_playback().is_ok());
        assert_eq!(inner.undo.applied_level(), 1);
        inner.undo_step().unwrap();
        assert_eq!(inner.dsl_source, SONG);
        inner.redo_step().unwrap();
        assert_eq!(inner.dsl_source, source);
    }
    let mut save = commands::snapshot_for_save(None, &state).unwrap();
    commands::write_save_with_library(&mut save, dir.path()).unwrap();
    commands::publish_save(&state, &mut save).unwrap();
    drop(state);
    let state = AppState::new();
    let mut inner = state.lock_inner();
    inner.audio.set_automatic_preload(false);
    let next = Candidate::parse(fs::read_to_string(&path).unwrap()).unwrap();
    commands::install_clip_project(&mut inner, path, next, false).unwrap();
    assert!(super::EditSource::capture_indexed(&inner).is_some());
    let source = saved_song().replace("C4 q", "D4 q");
    assert_eq!(inner.dsl_source, source);
    assert_eq!(inner.undo.applied_level(), 1);
    inner.restore_level(0).unwrap();
    assert_eq!(inner.dsl_source, saved_song());
    assert!(inner.dirty);
    inner.redo_step().unwrap();
    assert_eq!(inner.dsl_source, source);
    assert!(!inner.dirty);
}

#[test]
fn switching_clip_projects_writes_the_outgoing_typed_journal_before_install() {
    let (dir, state) = opened();
    let mut inner = state.lock_inner();
    let first = dir.path().join("Clip.ocp");
    let updated = SONG.replace("C4 q", "E4 q");
    let revision = inner.revision;
    inner
        .commit_clip(
            Candidate::parse(updated.clone()).unwrap(),
            edit(),
            revision,
            None,
        )
        .unwrap();
    fs::write(&first, &updated).unwrap();
    assert!(inner.history_due());
    commands::install_clip_project(
        &mut inner,
        dir.path().join("Other.ocp"),
        Candidate::parse("@project \"Other\"\n".into()).unwrap(),
        true,
    )
    .unwrap();
    assert_eq!(inner.undo.applied_level(), 0);
    let next = Candidate::parse(fs::read_to_string(&first).unwrap()).unwrap();
    commands::install_clip_project(&mut inner, first, next, false).unwrap();
    assert_eq!(inner.undo.applied_level(), 1);
    inner.undo_step().unwrap();
    assert_eq!(inner.dsl_source, SONG);
    inner.redo_step().unwrap();
    assert_eq!(inner.dsl_source, updated);
}

#[test]
fn switching_score_to_clips_and_back_keeps_the_score_journal() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Score.ocp");
    let state = AppState::new();
    let mut inner = state.lock_inner();
    inner.audio.set_automatic_preload(false);
    let source = oc_dsl::serialize(&commands::new_project_document("Score".into()));
    fs::write(&path, &source).unwrap();
    commands::open_project(&mut inner, &source, Some(path.clone())).unwrap();
    let old = inner.project.clone();
    inner.project.name = Some("Renamed".into());
    commands::resync_with_undo(&mut inner, old, edit()).unwrap();
    fs::write(&path, &inner.dsl_source).unwrap();
    assert!(inner.history_due());
    commands::install_clip_project(
        &mut inner,
        dir.path().join("Clip.ocp"),
        Candidate::parse(SONG.into()).unwrap(),
        true,
    )
    .unwrap();
    let saved = fs::read_to_string(&path).unwrap();
    commands::open_project(&mut inner, &saved, Some(path)).unwrap();
    assert!(inner.authored.is_none());
    assert_eq!(inner.undo.applied_level(), 1);
    inner.undo_step().unwrap();
    assert_eq!(inner.project.name.as_deref(), Some("Score"));
}

#[test]
fn clip_workspace_refuses_stale_or_unrecordable_edits_and_score_writers() {
    let (_dir, state) = opened();
    let mut inner = state.lock_inner();
    let revision = inner.revision;
    let candidate = || Candidate::parse(SONG.replace("C4", "D4")).unwrap();
    assert!(
        inner
            .commit_clip(candidate(), edit(), revision + 1, None)
            .is_err()
    );
    assert!(Candidate::parse("@track t | instrument: piano/acoustic_grand".into()).is_err());
    inner.set_history_encoding_failure_for_test(true);
    assert!(
        inner
            .commit_clip(candidate(), edit(), revision, None)
            .is_err()
    );
    let score = inner.project.clone();
    inner.project.tracks.clear();
    assert!(commands::resync_with_undo(&mut inner, score.clone(), edit()).is_err());
    assert_eq!(inner.project, score);
    assert_eq!(inner.revision, revision);
    assert_eq!(inner.dsl_source, SONG);
    assert_eq!(inner.undo.applied_level(), 0);
    assert!(!inner.dirty);
    assert!(clip_command("clip_label"));
    assert!(clip_command("set_clip_audition_focus"));
    assert!(clip_command("clip_replace_preset"));
    assert!(!clip_command("move_clip"));
    assert!(!clip_command("apply_plugin_state"));
    assert!(!clip_command("start_recording"));
    assert!(clip_command("terminal_edit_answer"));
}

#[test]
fn clip_workspace_retains_unplayable_edits_and_rejects_stale_preparation() {
    let (_dir, state) = opened();
    let revision = state.lock_inner().revision;
    let source = SONG.replace("name: second", "name: second, fade_in: 0.1s");
    let next = Candidate::parse(source.clone()).unwrap();
    assert_eq!(
        next.document.playback_gap.as_ref().unwrap().code,
        "project.placement_processing"
    );
    state
        .lock_inner()
        .commit_clip(next, edit(), revision, None)
        .unwrap();
    assert!(!commands::warm_preload_if_current(&state, revision));
    assert!(!commands::warm_preload_if_current(&state, revision + 1));
    assert!(commands::capture_offline_snapshot(&state, None, &Default::default()).is_err());
    let gap = state.lock_inner().require_playback().unwrap_err();
    assert_eq!(commands::play_inner(&state).unwrap_err(), gap);
    assert!(state.lock_inner().audio.render_thread.is_none());
    let mut inner = state.lock_inner();
    assert_eq!(inner.dsl_source, source);
    let formatted = format!("// prefixed comment\n{source}");
    let revision = inner.revision;
    inner
        .commit_clip(
            Candidate::parse(formatted.clone()).unwrap(),
            edit(),
            revision,
            None,
        )
        .unwrap();
    let gap = inner
        .authored
        .as_ref()
        .unwrap()
        .playback_gap
        .as_ref()
        .unwrap();
    let [field] = gap.placement_fields.as_slice() else {
        panic!("{gap:?}");
    };
    assert_eq!(&formatted[field.start..field.end], "fade_in: 0.1s");
    inner.undo_step().unwrap();
    assert_eq!(inner.dsl_source, source);
    inner.undo_step().unwrap();
    assert!(inner.require_playback().is_ok());
}

#[test]
fn transaction_receipts_count_authored_tracks_even_without_playback() {
    let (_dir, state) = opened();
    let revision = state.lock_inner().revision;
    let next =
        Candidate::parse(SONG.replace("name: second", "name: second, fade_in: 0.1s")).unwrap();
    state
        .lock_inner()
        .commit_clip(next, edit(), revision, None)
        .unwrap();
    for finish in [
        crate::agent_api::transaction_commit,
        crate::agent_api::transaction_rollback,
    ] {
        let begin = crate::agent_api::transaction_begin(&state, None, "agent").unwrap();
        let result = finish(&state, "agent").unwrap();
        assert_eq!(result["track_count"], 1);
        assert_eq!(result["content_epoch"], begin["content_epoch"]);
        assert!(result["content_epoch"].is_u64());
    }
}

#[test]
fn clip_workspace_batch_stages_one_entry_checks_owner_and_preserves_redo_on_rollback() {
    let (_dir, state) = opened();
    let mut inner = state.lock_inner();
    let rev = inner
        .begin_transaction("turn".into(), "agent".into())
        .unwrap();
    let candidate = |note: &str| Candidate::parse(SONG.replace("C4", note)).unwrap();
    assert!(
        inner
            .commit_clip(candidate("D4"), edit(), rev, None)
            .is_err()
    );
    for note in ["D4", "F4"] {
        inner
            .commit_clip(candidate(note), edit(), rev, Some("agent"))
            .unwrap();
    }
    assert_eq!(inner.undo.applied_level(), 0);
    inner.commit_transaction().unwrap();
    assert_eq!(inner.undo.applied_level(), 1);
    assert_eq!(inner.revision, rev + 1);
    inner.undo_step().unwrap();
    let rev = inner
        .begin_transaction("turn".into(), "agent".into())
        .unwrap();
    inner
        .commit_clip(candidate("G4"), edit(), rev, Some("agent"))
        .unwrap();
    inner.rollback_transaction().unwrap();
    assert_eq!(inner.dsl_source, SONG);
    inner.redo_step().unwrap();
    assert_eq!(inner.dsl_source, SONG.replace("C4", "F4"));
}

#[test]
fn first_clip_batch_step_shares_reverse_preparation_with_the_journal() {
    use crate::edit_history::Author;

    let (_dir, state) = opened();
    let mut inner = state.lock_inner();
    let revision = inner
        .begin_transaction("turn".into(), "agent".into())
        .unwrap();
    let author = Author::from_caller("agent");
    let source = SONG.replace("C4", "D4");
    let next = Candidate::parse(source.clone()).unwrap();
    let before = inner.authored.as_ref().unwrap();
    let readers = (
        before.integrity().unwrap().reader().unwrap(),
        next.document.integrity().unwrap().reader().unwrap(),
    );
    let forward = delta::edit_with_ranges(
        (&before.project, SONG),
        (&next.document.project, &source),
        &delta::source_edits(SONG, &source),
        Some(readers),
    )
    .unwrap()
    .bytes;
    delta::take_proof_work();

    inner
        .commit_clip(next, edit().by(author.clone()), revision, Some("agent"))
        .unwrap();
    assert_eq!(delta::take_proof_work(), (SONG.len() + source.len(), 0));
    let batch = inner.transaction.as_ref().unwrap();
    let pending = batch.clip_entry.as_ref().unwrap();
    assert_eq!(pending.author, author);
    assert_eq!(pending.forward, forward);
    assert!(pending.inverse.is_empty());
    assert_eq!(batch.clip_steps, [Vec::<u8>::new()]);
    assert_eq!(batch.clip_step_bytes, forward.len());

    inner.undo_clip_step().unwrap();
    let batch = inner.transaction.as_ref().unwrap();
    assert!(batch.clip_steps.is_empty());
    assert_eq!(batch.clip_step_bytes, 0);
    assert_eq!(inner.dsl_source, SONG);

    inner
        .commit_clip(
            Candidate::parse(source.clone()).unwrap(),
            edit().by(author.clone()),
            revision,
            Some("agent"),
        )
        .unwrap();
    inner.commit_transaction().unwrap();
    assert_eq!(inner.undo.undo_entries().last().unwrap().author, author);
    inner.undo_step().unwrap();
    assert_eq!(inner.dsl_source, SONG);
    inner.redo_step().unwrap();
    assert_eq!(inner.dsl_source, source);
}

#[test]
fn waveform_requests_use_only_current_clip_sample_references() {
    assert!(clip_command("audio_clip_peaks"));
    let source = r#"@clip loop1 | sample: "assets/loop.wav"
@clip hit | sample: "assets/hit.wav"

@track row
  clip: loop1 [0 - 1]
  clip: hit [1 - 2]
"#;
    let doc = Candidate::parse(source.into()).unwrap().document;
    assert!(doc.references_sample("assets/loop.wav"));
    assert!(doc.references_sample("assets/hit.wav"));
    assert!(!doc.references_sample("assets/other.wav"));
    assert!(!doc.references_sample("assets/../assets/loop.wav"));
    let replacement = Candidate::parse(SONG.into()).unwrap().document;
    assert!(!replacement.references_sample("assets/loop.wav"));
}

#[test]
fn clip_workspace_save_as_walks_unplaced_definitions_and_rolls_back_assets() {
    let (dir, state) = opened();
    let source = "@clip unused | sample: \"take.wav\", reverse: true\n";
    let next = Candidate::parse(source.into()).unwrap();
    {
        let mut inner = state.lock_inner();
        let revision = inner.revision;
        inner.commit_clip(next, edit(), revision, None).unwrap();
    }
    fs::write(dir.path().join("take.wav"), b"original").unwrap();
    let target = dir.path().join("other");
    fs::create_dir_all(&target).unwrap();
    let file = target.join("song.ocp");
    let mut save = commands::snapshot_for_save(Some(file.display().to_string()), &state).unwrap();
    fs::create_dir(&file).unwrap();
    assert!(commands::write_save_with_library(&mut save, dir.path()).is_err());
    assert!(!target.join("take.wav").exists());
    assert_eq!(
        fs::read_to_string(dir.path().join("Clip.ocp")).unwrap(),
        SONG
    );
    fs::remove_dir(&file).unwrap();
    commands::write_save_with_library(&mut save, dir.path()).unwrap();
    assert_eq!(
        fs::read_to_string(file).unwrap(),
        format!("@ocp \"{}\"\n{source}", oc_dsl::DSL_VERSION)
    );
    assert_eq!(fs::read(target.join("take.wav")).unwrap(), b"original");
}

#[test]
fn clip_workspace_a_failed_tool_cannot_publish_an_unsaved_user_edit() {
    let (dir, state) = opened();
    {
        let mut inner = state.lock_inner();
        let rev = inner.revision;
        inner
            .commit_clip(
                Candidate::parse(SONG.replace("C4", "A4")).unwrap(),
                edit(),
                rev,
                None,
            )
            .unwrap();
    }
    crate::project_persist::after_tool(
        &state,
        "project_edit",
        &mut serde_json::json!({"ok":false}),
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("Clip.ocp")).unwrap(),
        SONG
    );
}

#[test]
fn clip_workspace_save_as_requires_unused_sampler_paths() {
    let (dir, _) = opened();
    let source = r#"@preset s | source: builtin, plugin: "builtin.sampler", params: {sampler.sample_file: "tone.wav"}
"#;
    let project = authored::parse(source).unwrap();
    let old = dir.path().join("Clip.ocp");
    let target = dir.path().join("other");
    fs::create_dir_all(&target).unwrap();
    let file = target.join("song.ocp");
    let save = || crate::project_resources::save_clips(&project, source, Some(&old), &file);
    assert!(save().is_err());
    assert!(!file.exists());
    fs::write(dir.path().join("tone.wav"), b"original").unwrap();
    save().unwrap();
    assert_eq!(fs::read(target.join("tone.wav")).unwrap(), b"original");
}

fn clip_tool(state: &AppState, tool: &str, args: serde_json::Value) -> serde_json::Value {
    let id = crate::tool_registry::ToolId::parse(tool).unwrap();
    crate::agent_tools::clips::dispatch(state, id, &args, "agent").unwrap()
}

#[test]
fn structured_sample_unmute_refuses_a_new_playback_gap_for_gui_and_agent() {
    assert_structured_sample_unmute_refuses("tempo_follow: true", "requires source_tempo");
    assert_structured_sample_unmute_refuses("stretch: 0.5, speed: 4", "stretch ratio 0.1250");
}

fn assert_structured_sample_unmute_refuses(settings: &str, reason: &str) {
    use crate::commands::clip_operation::ClipOperation;
    use serde_json::json;

    let (_dir, state) = opened();
    let muted = format!(
        "{SONG}@clip unsupported | sample: \"a.wav\", {settings}
@track samples
  clip: unsupported [0 - 1], mute
"
    );
    let (args, before) = {
        let mut inner = state.lock_inner();
        let baseline =
            Candidate::parse_edit(muted.clone(), &inner.authored.as_ref().unwrap().project)
                .unwrap();
        let revision = inner.revision;
        inner.commit_clip(baseline, edit(), revision, None).unwrap();
        assert!(inner.require_playback().is_ok());
        let placement = inner.authored.as_ref().unwrap().project.tracks[1].placements[0].id;
        (
            json!({
                "action": "unmute",
                "expected_revision": inner.revision,
                "expected_content_epoch": inner.content_epoch,
                "placement_id": placement.0,
            }),
            (
                inner.revision,
                inner.content_epoch,
                inner.undo.applied_level(),
                inner.dirty,
            ),
        )
    };

    let request: ClipOperation = serde_json::from_value(args.clone()).unwrap();
    let (project, source) = request.capture(&state.lock_inner()).unwrap();
    let replacement = request.stage(project, &source).unwrap();
    let gap = replacement.document.playback_gap.as_ref().unwrap();
    assert_eq!(gap.form.as_deref(), Some("ClipSource"));
    let expected_message = gap.message.clone();
    assert!(expected_message.contains(reason));
    let refused =
        commands::publish_clip_operation(&mut state.lock_inner(), replacement, before.0, before.1);
    assert!(matches!(refused, Err(message) if message == expected_message));

    let refusal = clip_tool(&state, "clip_operation", args.clone());
    assert_eq!(refusal["code"], "clip.playback");
    assert_eq!(refusal["error"], expected_message);
    {
        let inner = state.lock_inner();
        assert_eq!(inner.dsl_source, muted);
        assert_eq!(
            (
                inner.revision,
                inner.content_epoch,
                inner.undo.applied_level(),
                inner.dirty
            ),
            before
        );
        assert!(inner.require_playback().is_ok());
        assert!(inner.authored.as_ref().unwrap().project.tracks[1].placements[0].muted);
    }

    // Raw source tools may keep unsupported text in an undoable document.
    // A root write expands shorthand even on the otherwise unchanged voice.
    let unmuted = muted
        .replace(", mute", "")
        .replace("    C4 q", "    @0 C4 q");
    let published = clip_tool(
        &state,
        "project_edit",
        json!({
            "path": "project",
            "expected_revision": before.0,
            "expected_dsl": muted,
            "dsl": unmuted,
        }),
    );
    assert_eq!(published["ok"], true);
    let repair = {
        let inner = state.lock_inner();
        assert_eq!(inner.dsl_source, unmuted);
        assert!(inner.require_playback().is_err());
        json!({
            "action": "mute",
            "placement_id": args["placement_id"],
            "expected_revision": inner.revision,
            "expected_content_epoch": inner.content_epoch,
        })
    };
    assert_eq!(clip_tool(&state, "clip_operation", repair)["ok"], true);
    let mut inner = state.lock_inner();
    assert!(inner.require_playback().is_ok());
    inner.undo_step().unwrap();
    assert_eq!(inner.dsl_source, unmuted);
    assert!(inner.require_playback().is_err());
    inner.undo_step().unwrap();
    assert_eq!(inner.dsl_source, muted);
    assert!(inner.require_playback().is_ok());
}

#[test]
fn stale_revision_cannot_edit_a_matching_source_after_undo() {
    use serde_json::json;
    let (_dir, state) = opened();
    let stale = state.lock_inner().revision;
    let source = SONG.replace("C4 q", "D4 q");
    let args = json!({"path":"project","expected_revision":stale,"expected_dsl":SONG,"dsl":source});
    assert_eq!(clip_tool(&state, "project_edit", args.clone())["ok"], true);
    let mut inner = state.lock_inner();
    inner.undo_step().unwrap();
    let revision = inner.revision;
    assert_eq!(inner.dsl_source, SONG);
    drop(inner);
    let refusal = clip_tool(&state, "project_edit", args);
    let inner = state.lock_inner();
    assert_eq!(refusal["code"], "clip.stale");
    assert_eq!(inner.revision, revision);
    assert_eq!(inner.undo.applied_level(), 0);
    assert_eq!(inner.dsl_source, SONG);
}

#[test]
fn agent_subtree_replacement_checks_owner_before_semantic_diagnostics() {
    use serde_json::json;
    let (_dir, state) = opened();
    let (revision, clip) = {
        let inner = state.lock_inner();
        (
            inner.revision,
            inner.authored.as_ref().unwrap().project.clips[0].id,
        )
    };
    let path = format!("clip:{}", clip.0);
    for (dsl, code) in [
        ("@track replacement", "clip.scope"),
        (
            "@clip replacement\n  - voice | preset: keys\n    @0 C4 q",
            "authored.missing_clip",
        ),
    ] {
        let refusal = clip_tool(
            &state,
            "project_edit",
            json!({"path":path,"dsl":dsl,"expected_dsl":SONG,"expected_revision":revision}),
        );
        assert_eq!(refusal["code"], code, "{refusal}");
    }
    let inner = state.lock_inner();
    assert_eq!(inner.revision, revision);
    assert_eq!(inner.undo.applied_level(), 0);
    assert_eq!(inner.dsl_source, SONG);
}

#[test]
fn an_isolated_placement_keeps_ids_across_source_edits_history_trim_and_reopen() {
    use serde_json::json;
    let (dir, state) = opened();
    let path = dir.path().join("Clip.ocp");
    let (source, placement, clip) = {
        let inner = state.lock_inner();
        let doc = inner.authored.as_ref().unwrap();
        let placement = doc.project.tracks[0].placements[1].id;
        let shared = doc.project.clips[0].id;
        let revision = inner.revision;
        drop(inner);
        let first = clip_tool(
            &state,
            "project_extract",
            json!({"path":format!("clip:{}",shared.0)}),
        );
        assert_eq!(first["owner"]["affected_placements"], 2);
        let isolated = clip_tool(
            &state,
            "clip_operation",
            json!({
                "action":"make_unique","placement_id":placement.0,"expected_revision":revision,"name":"solo"
            }),
        );
        assert_eq!(isolated["ok"], true, "{isolated}");
        let clip = state
            .lock_inner()
            .authored
            .as_ref()
            .unwrap()
            .project
            .clips
            .last()
            .unwrap()
            .id;
        assert_ne!(clip, shared);
        let path = format!("clip:{}", clip.0);
        let second = clip_tool(&state, "project_extract", json!({"path":path}));
        assert_eq!(second["owner"]["affected_placements"], 1);
        let draft = second["dsl_text"].as_str().unwrap().replace("C4", "D4");
        let (source, revision) = {
            let inner = state.lock_inner();
            (inner.dsl_source.clone(), inner.revision)
        };
        let edited = clip_tool(
            &state,
            "project_edit",
            json!({"path":path,"dsl":draft,"expected_dsl":source,"expected_revision":revision}),
        );
        let mut inner = state.lock_inner();
        assert_eq!(edited["ok"], true, "{edited}");
        assert_eq!(inner.dsl_source.matches("D4").count(), 1);
        assert_eq!(inner.dsl_source.matches("C4").count(), 1);
        let project = &inner.authored.as_ref().unwrap().project;
        assert_eq!(project.tracks[0].placements[1].id, placement);
        assert_eq!(project.clips.last().unwrap().id, clip);
        inner.try_sync_history().unwrap();
        inner.undo.clear_older(0).unwrap();
        crate::project_persist::flush(&mut inner).unwrap();
        (inner.dsl_source.clone(), placement, clip)
    };
    drop(state);
    let state = AppState::new();
    let mut inner = state.lock_inner();
    inner.audio.set_automatic_preload(false);
    commands::install_clip_project(
        &mut inner,
        path.clone(),
        Candidate::parse(fs::read_to_string(path).unwrap()).unwrap(),
        false,
    )
    .unwrap();
    assert_eq!(inner.dsl_source, source);
    let project = &inner.authored.as_ref().unwrap().project;
    assert_eq!(project.tracks[0].placements[1].id, placement);
    assert_eq!(project.clips.last().unwrap().id, clip);
}

#[test]
fn undo_to_transaction_base_restores_the_original_reader_and_text_together() {
    let (_dir, state) = opened();
    let mut inner = state.lock_inner();
    let original = super::EditSource::capture_indexed(&inner).unwrap();
    let revision = inner.revision;
    inner
        .begin_transaction("Change pitch".into(), "agent".into())
        .unwrap();
    inner
        .commit_clip(
            Candidate::parse(SONG.replace("C4", "G4")).unwrap(),
            edit(),
            revision,
            Some("agent"),
        )
        .unwrap();
    assert!(!original.still_installed(&inner));
    inner.undo_step().unwrap();
    assert!(original.still_installed(&inner));
    assert!(std::ptr::eq(&*original, inner.dsl_source.as_str()));
}

#[test]
fn returning_to_the_clip_base_restores_ids_but_retains_provisional_undo() {
    use serde_json::json;
    let (_dir, state) = opened();
    let (placement, revision) = {
        let inner = state.lock_inner();
        (
            inner.authored.as_ref().unwrap().project.tracks[0].placements[1].id,
            inner.revision,
        )
    };
    let unique = clip_tool(
        &state,
        "clip_operation",
        json!({"action":"make_unique","placement_id":placement.0,"expected_revision":revision,"name":"solo"}),
    );
    assert_eq!(unique["ok"], true);
    let mut inner = state.lock_inner();
    let base = inner.dsl_source.clone();
    let typed = inner.authored.as_ref().unwrap().project.clone();
    let parsed = Candidate::parse(base.to_string()).unwrap();
    assert_ne!(
        parsed.document.project.tracks[0].placements[1].id,
        placement
    );
    let rev = inner
        .begin_transaction("turn".into(), "agent".into())
        .unwrap();
    // Distinguish provisional undo from the published step back to SONG.
    let provisional = SONG.replace("C4", "G4");
    inner
        .commit_clip(
            Candidate::parse(provisional.clone()).unwrap(),
            edit(),
            rev,
            Some("agent"),
        )
        .unwrap();
    inner
        .commit_clip(parsed, edit(), rev, Some("agent"))
        .unwrap();
    assert_eq!(inner.authored.as_ref().unwrap().project, typed);
    assert!(!inner.transaction.as_ref().unwrap().changed);
    drop(inner);
    let stale = clip_tool(
        &state,
        "clip_operation",
        json!({"action":"move","track_id":typed.tracks[0].id.0,"placement_id":placement.0,"expected_revision":rev,"start":"3:1"}),
    );
    assert_eq!(stale["code"], "clip.stale");
    let mut inner = state.lock_inner();
    inner.undo_step().unwrap();
    assert_eq!(inner.dsl_source, provisional);
    inner.commit_transaction().unwrap();
    assert_eq!(inner.revision, rev + 1);
    assert_eq!(inner.undo.applied_level(), 2);
    let predecessor = inner
        .undo
        .clip_predecessor(inner.authored.as_ref().unwrap(), &inner.dsl_source)
        .unwrap();
    drop(inner);
    let recovered = Candidate::recover(base.to_string(), Some(&predecessor)).unwrap();
    assert_eq!(recovered.document.project, typed);
    let unrelated = Candidate::recover(SONG.into(), Some(&predecessor)).unwrap();
    assert_eq!(unrelated.source, SONG);
    let mut inner = state.lock_inner();
    inner.undo_step().unwrap();
    assert_eq!(inner.dsl_source, base);
    assert_eq!(
        inner.authored.as_ref().unwrap().project.tracks[0].placements[1].id,
        placement
    );
}

#[test]
fn a_staged_agent_edit_refuses_a_reopened_batch_or_intervening_provisional_change() {
    use crate::agent_tools::clips::ClipInput;
    for reopen in [true, false] {
        let (_dir, state) = opened();
        let input = {
            let mut inner = state.lock_inner();
            inner
                .begin_transaction("one".into(), "agent".into())
                .unwrap();
            ClipInput::capture(&inner).unwrap()
        };
        let next =
            Candidate::parse_edit(SONG.replace("C4", "E4"), &input.document.project).unwrap();
        let mut inner = state.lock_inner();
        let revision = inner.revision;
        if reopen {
            inner.rollback_transaction().unwrap();
            inner
                .begin_transaction("two".into(), "agent".into())
                .unwrap();
        } else {
            inner
                .commit_clip(
                    Candidate::parse(SONG.replace("C4", "D4")).unwrap(),
                    edit(),
                    revision,
                    Some("agent"),
                )
                .unwrap();
            inner.undo_step().unwrap();
        }
        assert_eq!(inner.revision, revision);
        assert_eq!(inner.dsl_source, SONG);
        let refusal = input
            .commit(
                &mut inner,
                next,
                "agent",
                crate::agent_tools::clips::CommitMode::Source,
            )
            .err()
            .expect("a stale candidate must be refused");
        assert_eq!(refusal.code, "clip.stale");
        assert_eq!(inner.dsl_source, SONG);
        assert_eq!(inner.undo.applied_level(), 0);
    }
}

#[test]
fn clip_batch_undo_and_approval_require_the_exact_provisional_document() {
    use crate::ai::agent_loop::Document;
    let (_dir, state) = opened();
    let mut inner = state.lock_inner();
    let before = inner.revision;
    let source = SONG.replace("C4", "D4");
    inner
        .commit_clip(
            Candidate::parse(source.clone()).unwrap(),
            edit(),
            before,
            None,
        )
        .unwrap();
    let base = inner
        .begin_transaction("batch".into(), "agent".into())
        .unwrap();
    let capture = Document {
        dsl: source.clone().into(),
        revision: base,
        epoch: Some(inner.content_epoch),
        transaction_id: inner.transaction.as_ref().map(|tx| tx.id),
        track_count: 1,
    };
    inner
        .commit_clip(
            Candidate::parse(SONG.replace("C4", "G4")).unwrap(),
            edit(),
            base,
            Some("agent"),
        )
        .unwrap();
    inner.undo_step().unwrap();
    assert_eq!(inner.dsl_source, source);
    assert_eq!(inner.revision, base);
    drop(inner);
    assert!(
        crate::agent_tools::clips::apply_proposal(&state, "project", SONG, &capture, "agent")
            .is_err()
    );
    let mut inner = state.lock_inner();
    inner.undo_step().unwrap();
    assert_eq!(inner.dsl_source, SONG);
    inner.rollback_transaction().unwrap();
    assert_eq!(inner.dsl_source, source);
    assert_eq!(inner.undo.applied_level(), 1);
}

#[test]
fn clip_validation_preserves_byte_offsets_separately_from_the_located_message() {
    use serde_json::json;
    let (_dir, state) = opened();
    let result = clip_tool(
        &state,
        "project_validate",
        json!({"path":"project","dsl":"@clip ???"}),
    );
    assert_eq!(result["code"], "authored.expected");
    assert_eq!(result["error"], "Line 1, column 7 — expected a name");
    assert_eq!(result["diagnostic"]["span"], json!({"start":6,"end":9}));
}

#[test]
fn unsupported_clip_position_uses_its_authored_meter() {
    use serde_json::json;
    for beats in [3, 5] {
        let (_dir, state) = opened();
        let mut inner = state.lock_inner();
        let source = SONG
            .replace("@preset", &format!("  time_signature: {beats}/4\n@preset"))
            .replace("name: second", "name: second, fade_in: 0.1s");
        let rev = inner.revision;
        inner
            .commit_clip(Candidate::parse(source).unwrap(), edit(), rev, None)
            .unwrap();
        assert!(inner.require_playback().is_err());
        assert_eq!(inner.project.properties.time_signature.numerator, beats);
        let row = &inner.authored.as_ref().unwrap().project.tracks[0];
        let mut args = json!({"expected_revision":inner.revision,"action":"move","track_id":row.id.0,"placement_id":row.placements[0].id.0,"start":format!("2:{}", beats+1)});
        drop(inner);
        let invalid = clip_tool(&state, "clip_operation", args.clone());
        assert_eq!(invalid["ok"], false, "{invalid}");
        args["start"] = json!(format!("2:{beats}"));
        let moved = clip_tool(&state, "clip_operation", args);
        assert_eq!(moved["ok"], true, "{moved}");
        assert!(state.lock_inner().require_playback().is_err());
    }
}

#[test]
fn clip_workspace_save_as_reopens_with_only_the_copied_assets() {
    let (original, state) = opened();
    let source = r#"@kit drums
  pad kick | note: C2
  layer kick | low: 1, high: 127, sample: "media/kick.wav"
@preset keys | source: vst3, plugin: "keys", create_from: file("media/keys.vstpreset")
  state: "media/keys.ocstate"
  effects:
    - plugin("room"): state_file="media/room.bin"
@clip muted | sample: "media/take.wav"

@track takes
  clip: muted [0 - 1], mute
"#;
    let assets = [
        "media/kick.wav",
        "media/keys.vstpreset",
        "media/keys.ocstate",
        "media/room.bin",
        "media/take.wav",
    ];
    fs::create_dir(original.path().join("media")).unwrap();
    for path in assets {
        fs::write(original.path().join(path), path).unwrap();
    }
    {
        let next = Candidate::parse(source.into()).unwrap();
        let mut inner = state.lock_inner();
        let revision = inner.revision;
        inner.commit_clip(next, edit(), revision, None).unwrap();
    }

    let copy = tempfile::tempdir().unwrap();
    let file = copy.path().join("Copy.ocp");
    let saved = commands::save_document(Some(file.display().to_string()), &state, None).unwrap();
    assert!(saved.repointed);
    drop(state);
    original.close().unwrap();

    let reopened = AppState::new();
    let mut inner = reopened.lock_inner();
    inner.audio.set_automatic_preload(false);
    let candidate = Candidate::parse(fs::read_to_string(&file).unwrap()).unwrap();
    commands::install_clip_project(&mut inner, file, candidate, false).unwrap();
    assert_eq!(
        inner.dsl_source.as_str(),
        format!("@ocp \"{}\"\n{source}", oc_dsl::DSL_VERSION)
    );
    let root = inner.audio.resource_root.as_deref().unwrap();
    assert_eq!(root, copy.path());
    for path in assets {
        assert_eq!(fs::read_to_string(root.join(path)).unwrap(), path);
    }
}

#[test]
fn idle_clip_edits_and_undo_leave_audio_preparation_for_play() {
    let (_dir, state) = opened();
    let mut inner = state.lock_inner();
    inner.audio.enable_simulated_output();
    inner.audio.set_automatic_preload(true);
    let clock = oc_dsl::timing::ProjectClock::new(&inner.project.properties).unwrap();
    inner.audio.seek(0.5, &clock).unwrap();
    let cursor = inner.audio.timeline_cursor_frame();
    assert!(cursor > 0);
    let revision = inner.revision;
    inner
        .commit_clip(
            Candidate::parse(SONG.replace("C4 q", "D4 q")).unwrap(),
            edit(),
            revision,
            None,
        )
        .unwrap();
    assert_eq!(inner.audio.timeline_cursor_frame(), cursor);
    assert!(inner.audio.render_thread.is_none());
    inner.undo_step().unwrap();
    assert_eq!(inner.audio.timeline_cursor_frame(), cursor);
    assert!(inner.audio.render_thread.is_none());
    assert!(inner.audio.render_dirty);
}

#[test]
fn clip_edit_reuses_the_worker_and_rollback_preserves_a_paused_seek() {
    use crate::audio::PlaybackState;
    use std::sync::Arc;
    let (_dir, state) = opened();
    let mut inner = state.lock_inner();
    inner.audio.enable_simulated_output();
    inner.audio.set_automatic_preload(true);
    let project = inner.project.clone();
    inner.audio.play(&project, &mut Default::default()).unwrap();
    let worker = Arc::clone(&inner.audio.render_thread.as_ref().unwrap().playback);
    let revision = inner.revision;
    inner
        .commit_clip(
            Candidate::parse(SONG.replace("C4 q", "D4 q")).unwrap(),
            edit(),
            revision,
            None,
        )
        .unwrap();
    assert_eq!(inner.audio.playback_state, PlaybackState::Playing);
    assert!(Arc::ptr_eq(
        &worker,
        &inner.audio.render_thread.as_ref().unwrap().playback
    ));
    assert!(!inner.audio.render_dirty);
    inner.audio.pause();
    let clock = oc_dsl::timing::ProjectClock::new(&inner.project.properties).unwrap();
    inner.audio.seek(0.5, &clock).unwrap();
    let cursor = inner.audio.timeline_cursor_frame();
    inner
        .begin_transaction("Notes".into(), "editor".into())
        .unwrap();
    let revision = inner.revision;
    inner
        .commit_clip(
            Candidate::parse(SONG.replace("C4 q", "E4 q")).unwrap(),
            edit(),
            revision,
            Some("editor"),
        )
        .unwrap();
    inner.rollback_transaction().unwrap();
    assert!(inner.dsl_source.contains("D4 q"));
    assert!(inner.audio.render_dirty);
    assert_eq!(inner.audio.playback_state, PlaybackState::Paused);
    assert_eq!(inner.audio.timeline_cursor_frame(), cursor);
    assert!(Arc::ptr_eq(
        &worker,
        &inner.audio.render_thread.as_ref().unwrap().playback
    ));
    let project = inner.project.clone();
    inner.audio.play(&project, &mut Default::default()).unwrap();
    assert!(!inner.audio.render_dirty);
}

#[test]
fn a_late_warm_up_cannot_give_a_deferred_clip_edit_an_old_duration() {
    use std::sync::atomic::Ordering;
    let (_dir, state) = opened();
    let mut inner = state.lock_inner();
    inner.audio.enable_simulated_output();
    inner.audio.set_automatic_preload(true);
    let project = inner.project.clone();
    inner.audio.preload_project(&project);
    let revision = inner.revision;
    inner
        .commit_clip(
            Candidate::parse(SONG.replace("[1 - 2]", "[1 - 8]")).unwrap(),
            edit(),
            revision,
            None,
        )
        .unwrap();
    let old = &inner.audio.render_thread.as_ref().unwrap().playback;
    old.warm_state
        .store(crate::render_thread::WARM_READY, Ordering::Release);
    let _late = crate::build_progress::scope(42);
    let clock = oc_dsl::timing::ProjectClock::new(&inner.project.properties).unwrap();
    let expected = crate::project_extent::arrangement_seconds(&inner.project).unwrap();
    let status = inner.audio.transport_snapshot(&clock).unwrap();
    assert!(!status.warming && !status.prepared);
    assert!(status.build.is_none());
    assert!((status.duration_seconds - expected).abs() < 0.0001);
}

#[test]
fn a_staged_exit_flush_cannot_overwrite_a_newer_authored_save() {
    use std::{sync::mpsc, time::Duration};
    for missing in [false, true] {
        let (dir, state) = opened();
        let path = dir.path().join("Clip.ocp");
        let backup = crate::project_persist::backup_path(&path);
        fs::write(&backup, "previous recovery").unwrap();
        if missing {
            fs::remove_file(&path).unwrap();
        }
        {
            let mut inner = state.lock_inner();
            edit_source(&mut inner, SONG.replace("C4 q", "D4 q"));
            crate::quit_intent::arm_exit(&mut inner).unwrap();
        }

        // Stop after the old temporary file is durable, before the first
        // rename. These timeouts only bound deadlocks, never order the calls.
        let (ready, staged) = mpsc::channel();
        let (resume, proceed) = mpsc::channel();
        let limit = Duration::from_secs(15);
        std::thread::scope(|scope| {
            let app = &state;
            let worker = scope.spawn(move || {
                crate::project_resources::AFTER_STAGE.set(Some(Box::new(move || {
                    ready.send(()).unwrap();
                    proceed.recv_timeout(limit).unwrap();
                })));
                crate::project_persist::flush_on_exit_state(app);
            });
            staged.recv_timeout(limit).unwrap();
            edit_source(
                &mut state
                    .try_lock_inner()
                    .expect("staging held the document lock"),
                SONG.replace("C4 q", "E4 q"),
            );
            let save = commands::snapshot_for_save(None, &state).unwrap();
            let saved = commands::save_captured(save, &state);
            resume.send(()).unwrap();
            worker.join().unwrap();
            assert!(saved.unwrap().published);
        });

        let current = saved_song().replace("C4 q", "E4 q");
        assert_eq!(fs::read_to_string(&path).unwrap(), current);
        assert_eq!(fs::read_to_string(&backup).unwrap(), "previous recovery");
        let inner = state.lock_inner();
        assert_eq!(inner.dsl_source, current);
        assert!(!inner.dirty);
        assert_eq!(inner.saved_clip.pending, 0);
        assert!(
            inner.saved_clip.file.is_none(),
            "overlap needs a fresh clean point"
        );
        assert!(!fs::read_dir(dir.path()).unwrap().any(|entry| {
            let name = entry.unwrap().file_name();
            name.to_string_lossy().starts_with(".ocp-")
        }));
    }
}

#[test]
fn a_failed_save_during_shutdown_keeps_the_captured_edit_eligible() {
    use std::{sync::mpsc, time::Duration};
    let (dir, state) = opened();
    let path = dir.path().join("Clip.ocp");
    let blocked = dir.path().join("occupied.ocp");
    let old = SONG.replace("C4 q", "D4 q");
    let latest = SONG.replace("C4 q", "E4 q");
    {
        let mut inner = state.lock_inner();
        edit_source(&mut inner, old.clone());
        crate::quit_intent::arm_exit(&mut inner).unwrap();
    }
    let limit = Duration::from_secs(15);
    let (ready, staged) = mpsc::channel();
    let (resume, proceed) = mpsc::channel();
    std::thread::scope(|scope| {
        let app = &state;
        let worker = scope.spawn(move || {
            crate::project_resources::AFTER_STAGE.set(Some(Box::new(move || {
                ready.send(()).unwrap();
                proceed.recv_timeout(limit).unwrap();
            })));
            crate::project_persist::flush_on_exit_state(app);
        });
        staged.recv_timeout(limit).unwrap();
        edit_source(&mut state.lock_inner(), latest.clone());
        let save =
            commands::snapshot_for_save(Some(blocked.display().to_string()), &state).unwrap();
        // The authored save to the directory fails during publication. It no
        // longer holds the exit publication permit while staging media, so
        // this callback only releases the old exit stage; the failed save must
        // still leave the newer in-memory edit eligible.
        let destination = blocked.clone();
        crate::project_resources::AFTER_STAGE.set(Some(Box::new(move || {
            fs::create_dir(destination).unwrap();
            resume.send(()).unwrap();
        })));
        assert!(commands::save_captured(save, &state).is_err());
        worker.join().unwrap();
    });
    assert!(blocked.is_dir());
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        saved_song().replace("C4 q", "D4 q")
    );
    assert_eq!(
        fs::read_to_string(crate::project_persist::backup_path(&path)).unwrap(),
        SONG
    );
    let inner = state.lock_inner();
    assert_eq!(inner.dsl_source, latest);
    assert!(inner.dirty);
    assert_eq!(inner.saved_clip.pending, 0);
    assert_eq!(
        inner.saved_clip.file.as_ref().unwrap().1,
        crate::project_data::content_sha256(&path).unwrap()
    );
}

#[test]
fn desktop_dispatch_admits_clip_export_commands_without_legacy_score_writes() {
    for name in [
        "clip_set_export_settings",
        "render_audio",
        "midi_export_report",
        "midi_export_write",
        "export_playthrough",
    ] {
        assert!(clip_command(name), "desktop blocked {name}");
    }
    for name in ["set_export_settings", "midi_import_apply"] {
        assert!(!clip_command(name), "desktop admitted {name}");
    }
}

#[test]
fn desktop_dispatch_admits_status_reads_for_clip_projects() {
    for name in ["get_audio_io", "get_midi_activity", "get_undo_state"] {
        assert!(clip_command(name), "desktop blocked {name}");
    }
}

#[test]
fn desktop_dispatch_admits_clip_capture_and_detector_workflows_only_with_their_own_edit_paths() {
    for name in [
        "clip_route_options",
        "clip_detector_ports",
        "clip_read_output_ports",
        "clip_hosted_automation_controls",
        "create_clip_hosted_automation",
        "open_plugin_gui",
        "close_plugin_gui",
        "open_insert_automation_controls",
        "poll_insert_automation_editor",
        "close_insert_automation_editor",
        "create_insert_automation_clip",
        "poll_plugin_host_events",
        "poll_plugin_gui_closed",
        "clip_edit_output",
        "preview_authored",
        "inspect_synth_fx_rack",
        "remove_library_patch",
        "import_external_preset",
        "preview_preset",
        "audition_factory_patch",
        "compare_factory_patches",
        "switch_ab",
    ] {
        assert!(clip_command(name), "desktop blocked {name}");
    }
    for name in [
        "create_native_plugin_automation_clip",
        "create_listed_plugin_automation_clip",
        "set_effect_sidechain",
        "apply_plugin_state",
        "add_automation_point",
        "preview_track",
        "preview_block",
    ] {
        assert!(!clip_command(name), "score operation admitted: {name}");
    }
}

#[test]
fn canonical_receipts_only_reject_differences_and_never_authorize_identity_reuse() {
    let typed = Candidate::from_project(authored::parse(SONG).unwrap())
        .unwrap()
        .document;
    assert!(typed.canonical_digest.is_some());
    let parsed = Candidate::parse(SONG.to_owned()).unwrap().document;
    // Opening a file writes its canonical form once for the receipt.
    assert_eq!(parsed.canonical_digest, typed.canonical_digest);
    assert!(typed.same_content(&parsed));

    let mut project = parsed.project.clone();
    project.tracks[0].make_mut().placements[0].muted = true;
    let muted = SONG.replace("name: first", "name: first, mute");
    let mut changed = Candidate::from_splice(project, muted).unwrap().document;
    assert_ne!(typed.canonical_digest, changed.canonical_digest);
    assert!(!typed.same_content(&changed));
    assert!(!parsed.same_content(&changed));
    changed.canonical_digest = typed.canonical_digest;
    assert!(!typed.same_content(&changed));
    assert!(
        !serde_json::to_value(&typed)
            .unwrap()
            .as_object()
            .unwrap()
            .contains_key("canonical_digest")
    );
}

#[test]
fn shared_declarations_prove_equal_content_without_writing_either_document() {
    use oc_dsl::probe;
    let parsed = Candidate::parse(SONG.to_owned()).unwrap().document;
    let mut copy = parsed.clone();
    copy.project.revision += 1;
    copy.project.identity_high_water += 10;
    let scope = probe::scope();
    assert!(parsed.same_content(&copy));
    if probe::ENABLED {
        assert_eq!(scope.take().renders, 0);
    }
    // An equal value in a new allocation is still equal content.
    let rebuilt = parsed.project.tracks[0].as_ref().clone();
    copy.project.tracks[0] = rebuilt.into();
    assert!(parsed.same_content(&copy));
    // Any changed declaration falls back to comparing the written text.
    copy.project.tracks[0].make_mut().placements[0].muted = true;
    assert!(!parsed.same_content(&copy));
    if probe::ENABLED {
        assert_eq!(scope.take().renders, 2);
    }
}

#[test]
fn edits_keep_comments_crlf_and_history_framing_and_refuse_a_forged_splice() {
    let source = SONG.replace('\n', "\r\n") + "// trailing note\r\n";
    let project = authored::parse(&source).unwrap();
    let before = project.clone();
    let mut edited = project.clone();
    edited.tracks[0].make_mut().placements[0].muted = true;
    // A splice that changes only a declaration keeps the surrounding bytes.
    let spliced = source.replacen("name: first", "name: first, mute", 1);
    let candidate = Candidate::from_splice(edited.clone(), spliced.clone()).unwrap();
    assert_eq!(candidate.source, spliced);
    assert!(candidate.source.contains("\r\n// trailing note\r\n"));
    assert!(candidate.source.contains("// étude\r\n"));
    // History framing keeps the stamp byte and the CRLF source.
    let head = super::history::encode(&candidate.document.project, &candidate.source).unwrap();
    let decoded = super::history::decode(&head).unwrap();
    assert_eq!(decoded.source, spliced);
    assert_eq!(decoded.document.project, candidate.document.project);
    let framed =
        super::delta::pair((&before, &source), (&candidate.document.project, &spliced)).unwrap();
    assert!(delta::is_reversible(&framed.0));
    assert!(framed.1.is_empty());
    // A forged splice whose text disagrees with the staged declarations is refused.
    let forged = spliced.replacen("name: first, mute", "name: first", 1);
    let err = Candidate::from_splice(edited, forged).err().unwrap();
    assert_eq!(err.code, "authored.roundtrip");
}

#[test]
fn scoped_formatting_reuses_playback_and_keeps_fresh_warning_spans() {
    let advisory = "@clip advisory | length: q\n  - voice | preset: keys\n    @0 C4 2q";
    let original = format!("{SONG}{advisory}\n");
    let first = original.replace("    @0 C4 q", "    // entré 🎼\n    @0 C4 q");
    let second = first.replace(advisory, &advisory.replace("length: q", "length:    q"));
    let folder = tempfile::tempdir().unwrap();
    let state = AppState::new();
    let mut inner = state.lock_inner();
    inner.audio.set_automatic_preload(false);
    commands::install_clip_project(
        &mut inner,
        folder.path().join("Formatting.ocp"),
        Candidate::parse(original.clone()).unwrap(),
        true,
    )
    .unwrap();
    let ids = inner.authored.as_ref().unwrap().project.clips.clone();
    let playback = inner.project.clone();

    for (removed, replacement, expected, validations) in [
        (
            "    @0 C4 q",
            "    // entré 🎼\n    @0 C4 q".to_owned(),
            &first,
            0,
        ),
        (
            advisory,
            advisory.replace("length: q", "length:    q"),
            &second,
            1,
        ),
    ] {
        let current = inner.authored.as_ref().unwrap();
        let start = inner.dsl_source.find(removed).unwrap();
        let patch = SourcePatch::new(
            &inner.dsl_source,
            vec![(start..start + removed.len(), replacement)],
        )
        .unwrap();
        let reference = Candidate::parse(expected.to_string()).unwrap();
        assert!(
            reference
                .warnings
                .iter()
                .any(|issue| issue.code == "authored.short_length")
        );
        let stamp = DocumentBase::capture(&inner);
        let work = oc_dsl::probe::scope();
        let candidate = Candidate::parse_edit_in_session(
            patch,
            current,
            &inner.dsl_source,
            |reader, owner| {
                let authored::EditOwner::Clip(slot) = owner else {
                    return None;
                };
                Some((
                    authored::IdentityAnchor::Clip(
                        current.project.clips.get(slot)?.id,
                        reader.project().clips.get(slot)?.id,
                    ),
                    None,
                ))
            },
            |_| Ok(None),
        )
        .unwrap();
        assert!(candidate.score.is_none());
        assert!(candidate.document.local_edit_from(current).is_some());
        assert_eq!(
            serde_json::to_value(&candidate.warnings).unwrap(),
            serde_json::to_value(&reference.warnings).unwrap()
        );
        let previous = inner
            .commit_clip(candidate, edit(), stamp.revision, None)
            .unwrap()
            .unwrap();
        let counts = work.counts();
        assert_eq!(counts.lowerings, 0, "{counts:?}");
        assert_eq!(counts.renders, 0, "{counts:?}");
        assert_eq!(
            counts.validations,
            if oc_dsl::probe::ENABLED {
                validations
            } else {
                0
            },
            "{counts:?}"
        );
        drop(work);
        assert!(previous.source_edits_for(stamp, &inner).is_some());
        assert_eq!(inner.dsl_source, *expected);
        assert_eq!(inner.project, playback);
        let installed = inner.authored.as_ref().unwrap();
        assert!(
            installed
                .project
                .clips
                .iter()
                .zip(&ids)
                .all(|(a, b)| authored::Shared::ptr_eq(a, b))
        );
        assert!(
            installed
                .session
                .as_ref()
                .unwrap()
                .validated_source(&inner.dsl_source)
        );
    }
    let work = oc_dsl::probe::scope();
    inner.undo_step().unwrap();
    assert_eq!(inner.dsl_source, first);
    inner.redo_step().unwrap();
    assert_eq!(inner.dsl_source, second);
    assert_eq!(work.counts().lowerings, 0);
    assert_eq!(inner.project, playback);
}

#[test]
fn seeking_across_equal_canonical_edits_restores_the_historical_note_id() {
    let (_dir, state) = opened();
    let mut inner = state.lock_inner();
    let base_level = inner.undo.applied_level();
    let event_id = |project: &authored::Project| {
        let authored::ClipContent::Instrument(clip) = &project.clips[0].content else {
            panic!("expected instrument clip");
        };
        clip.instruments[0].events[0].id
    };
    let before = inner.authored.as_ref().unwrap();
    let original = event_id(&before.project);
    let mut retake = before.project.clone();
    let replacement = authored::EventId(retake.identity_high_water + 1);
    retake.identity_high_water = replacement.0;
    let authored::ClipContent::Instrument(clip) = &mut retake.clips[0].make_mut().content else {
        panic!("expected instrument clip");
    };
    clip.instruments[0].events[0].id = replacement;

    let start = SONG.find("    @0 C4 q").unwrap();
    let comment = "    // first\n";
    let patch = SourcePatch::new(&inner.dsl_source, vec![(start..start, comment.into())]).unwrap();
    let retake = Candidate::from_subtree(
        &retake,
        before.session.as_ref().unwrap(),
        &patch,
        authored::EditOwner::Clip(0),
        None,
    )
    .unwrap()
    .unwrap();
    let revision = inner.revision;
    inner
        .commit_clip(retake, edit(), revision, None)
        .unwrap()
        .unwrap();

    let current = inner.authored.as_ref().unwrap();
    assert_eq!(event_id(&current.project), replacement);
    let start = start + comment.len();
    let patch = SourcePatch::new(
        &inner.dsl_source,
        vec![(start..start, "    // second\n".into())],
    )
    .unwrap();
    let formatted = Candidate::parse_edit_in_session(
        patch,
        current,
        &inner.dsl_source,
        |reader, owner| {
            (owner == authored::EditOwner::Clip(0)).then_some((
                authored::IdentityAnchor::Clip(
                    current.project.clips[0].id,
                    reader.project().clips[0].id,
                ),
                None,
            ))
        },
        |_| Ok(None),
    )
    .unwrap();
    assert!(formatted.score.is_none());
    let revision = inner.revision;
    inner
        .commit_clip(formatted, edit(), revision, None)
        .unwrap()
        .unwrap();

    inner.restore_with_previous(base_level).unwrap().unwrap();
    let restored = inner.authored.as_ref().unwrap();
    assert_eq!(inner.dsl_source, SONG);
    assert_eq!(event_id(&restored.project), original);
    assert!(restored.project.identity_high_water >= replacement.0);
    inner.redo_step().unwrap();
    assert_eq!(
        event_id(&inner.authored.as_ref().unwrap().project),
        replacement
    );
}

#[test]
fn signed_zero_source_edit_installs_the_value_written_on_reopen() {
    let source = format!("{SONG}@bus a | routes: [master: {{level: -6dB, pan: 0}}]\n");
    let current = Candidate::parse(source.clone()).unwrap().document;
    let edited = source.replace("pan: 0", "pan: -0");
    let next = Candidate::parse_edit(edited.clone(), &current.project)
        .unwrap()
        .document;
    let reopened = Candidate::parse(edited).unwrap().document;
    assert_ne!(
        authored::serialize(&current.project),
        authored::serialize(&reopened.project)
    );
    assert!(!current.same_content(&next));

    let offset = source.find("pan: 0").unwrap() + "pan: ".len();
    let patch = SourcePatch::new(&source, vec![(offset..offset + 1, "-0".into())]).unwrap();
    let scoped = Candidate::parse_edit_in_session(
        patch,
        &current,
        &source,
        |reader, owner| {
            let authored::EditOwner::Bus(slot) = owner else {
                return None;
            };
            Some((
                authored::IdentityAnchor::Bus(
                    current.project.buses.get(slot)?.id,
                    reader.project().buses.get(slot)?.id,
                ),
                None,
            ))
        },
        |_| Ok(None),
    )
    .unwrap();
    assert!(scoped.score.is_some());
    assert!(!current.same_content(&scoped.document));
    assert_eq!(
        authored::serialize(&scoped.document.project),
        authored::serialize(&reopened.project)
    );
}

#[test]
fn local_verification_rejects_a_second_owner_even_when_the_change_is_signed_zero() {
    let source = format!("{SONG}@bus a | routes: [master: {{level: -6dB, pan: 0}}]\n");
    let current = Candidate::parse(source.clone()).unwrap().document;
    let session = current.session.as_ref().unwrap();
    let mut edit = current.project.clone();
    edit.tracks[0].make_mut().placements[0].muted = true;
    let text = source.replace("name: first", "name: first, mute");
    let good = Candidate::from_local_track(&edit, session, text.clone(), 0).unwrap();
    assert!(!current.same_content(&good.document));
    assert!(
        good.document
            .session
            .as_ref()
            .unwrap()
            .readback(&text)
            .is_some()
    );
    assert!(session.readback(&text).is_none());
    assert!(
        Candidate::from_local_track(
            &edit,
            session,
            source.replace("name: second", "name: second, mute"),
            0
        )
        .is_none()
    );
    edit.buses = authored::parse(&source.replace("pan: 0", "pan: -0"))
        .unwrap()
        .buses;
    assert_eq!(current.project.buses, edit.buses);
    assert!(Candidate::from_local_track(&edit, session, text.clone(), 0).is_none());
    edit.name = Some("Forged".into());
    edit.buses.clone_from(&current.project.buses);
    assert!(Candidate::from_local_track(&edit, session, text, 0).is_none());
}

#[test]
fn same_row_history_refreshes_the_published_source_and_keeps_the_local_reader() {
    let (_dir, state) = opened();
    let mut inner = state.lock_inner();
    let revision = inner.revision;
    let current = inner.authored.as_ref().unwrap();
    let text = SONG.replace("name: first", "name: first, mute");
    let mut project = current.project.clone();
    project.tracks[0].make_mut().placements[0].muted = true;
    let next =
        Candidate::from_local_track(&project, current.session.as_ref().unwrap(), text.clone(), 0)
            .unwrap();
    inner.commit_clip(next, edit(), revision, None).unwrap();
    for expected in [SONG, text.as_str()] {
        let counts = oc_dsl::probe::scope();
        if expected == SONG {
            inner.undo_step().unwrap();
        } else {
            inner.redo_step().unwrap();
        }
        let counts = counts.counts();
        assert_eq!(inner.dsl_source, expected);
        let current = inner.authored.as_ref().unwrap();
        assert!(
            current
                .session
                .as_ref()
                .unwrap()
                .readback(expected)
                .is_some()
        );
        assert_eq!(counts.renders, 0, "{counts:?}");
        let full = Candidate::parse(expected.into()).unwrap();
        assert_eq!(full.prepared_score(), &inner.project);
    }
}

#[test]
fn a_forged_history_step_cannot_change_swing_outside_the_refreshed_row() {
    let source = SONG.replace("@project \"Duet\"", "@project \"Duet\" | swing: 0%");
    let doc = Candidate::parse(source.clone()).unwrap().document;
    let mut project = doc.project.clone();
    project.tracks[0].make_mut().placements[0].muted = true;
    let text = source.replace("name: first", "name: first, mute");
    assert!(
        Candidate::replay_local(&doc, &source, &project, &text)
            .unwrap()
            .is_ok()
    );
    assert_eq!(project.clock.swing.unwrap().to_bits(), 0.0f64.to_bits());
    project.clock.swing = Some(-0.0);
    assert!(Candidate::replay_local(&doc, &source, &project, &text).is_none());
    assert!(history::prepare_step(&doc, &source, project, text).is_err());
}

#[test]
fn single_use_clip_note_history_uses_the_same_identity_and_validation_scope_as_editing() {
    let source = SONG
        .replace(
            "@track row",
            "@clip variation\n  - voice | preset: keys\n    @0 E4 q\n@track row",
        )
        .replace(
            "clip: line [1 - 2], name: second",
            "clip: variation [1 - 2], name: second",
        );
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::new();
    let mut inner = state.lock_inner();
    inner.audio.set_automatic_preload(false);
    commands::install_clip_project(
        &mut inner,
        dir.path().join("Variation.ocp"),
        Candidate::parse(source.clone()).unwrap(),
        true,
    )
    .unwrap();
    let current = inner.authored.as_ref().unwrap();
    let mut project = current.project.clone();
    let authored::ClipContent::Instrument(score) = &mut project.clips[1].make_mut().content else {
        panic!("expected an instrument");
    };
    let authored::EventKind::Notes { pitches, .. } = &mut score.instruments[0].events[0].kind
    else {
        panic!("expected a note");
    };
    pitches[0] = oc_dsl::ast::Pitch::from_midi(65).unwrap();
    let note = source.find("E4 q").unwrap();
    let patch = SourcePatch::new(&source, vec![(note..note + 2, "F4".into())]).unwrap();
    let next = Candidate::from_subtree(
        &project,
        current.session.as_ref().unwrap(),
        &patch,
        authored::EditOwner::Clip(1),
        None,
    )
    .unwrap()
    .unwrap();
    let revision = inner.revision;
    inner.commit_clip(next, edit(), revision, None).unwrap();
    let edited = patch.render(&source);
    for (undo, expected) in [(true, &source), (false, &edited)] {
        let work = oc_dsl::probe::scope();
        if undo {
            inner.undo_step().unwrap();
        } else {
            inner.redo_step().unwrap();
        }
        let counts = work.counts();
        assert_eq!(counts.identity_walks, 0, "{counts:?}");
        assert_eq!(counts.validations, 0, "{counts:?}");
        assert_eq!(counts.renders, 0, "{counts:?}");
        drop(work);
        assert_eq!(inner.dsl_source.as_str(), expected.as_str());
        let cold = Candidate::parse(expected.to_owned()).unwrap();
        assert_eq!(&inner.project, cold.prepared_score());
    }
}

#[test]
fn legacy_history_can_use_the_readers_refreshed_bus_owner() {
    use oc_dsl::probe;

    let source = format!("{SONG}@bus utility | vol: -6dB\n");
    let doc = Candidate::parse(source.clone()).unwrap().document;
    let updated = source.replace("-6dB", "-3dB");
    let cold = Candidate::parse(updated.clone()).unwrap();
    let mut project = doc.project.clone();
    project.buses[0] = cold.document.project.buses[0].clone();

    let work = probe::scope();
    let candidate = history::prepare_step(&doc, &source, project, updated).unwrap();
    assert_eq!(work.counts().identity_walks, 0);
    assert_eq!(work.counts().validations, 0);
    assert_eq!(work.counts().renders, 0);
    assert_eq!(candidate.source, cold.source);
    assert_eq!(candidate.prepared_score(), cold.prepared_score());
}

#[test]
fn scoped_move_and_mute_never_diff_or_hash_the_unrelated_source() {
    check_move_and_history(false);
    check_move_and_history(true);
}

fn check_move_and_history(across: bool) {
    use crate::{
        commands::clip_operation::{Action, ClipOperation},
        tool_registry::arguments::ProjectRevision,
    };
    use oc_dsl::probe::{self, Stage};
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::new();
    let mut inner = state.lock_inner();
    inner.audio.set_automatic_preload(false);
    let gap = format!("// {}\n", "🎼".repeat(4096)).repeat(8);
    let text = if across {
        format!("{SONG}@track untouched\n{gap}@track destination\n")
    } else {
        format!("{gap}{SONG}")
    };
    commands::install_clip_project(
        &mut inner,
        dir.path().join("Scoped.ocp"),
        Candidate::parse(text).unwrap(),
        true,
    )
    .unwrap();
    let shared_source = |inner: &AppStateInner| {
        let capture = super::EditSource::capture_indexed(inner).expect("installed reader");
        assert!(std::ptr::eq(&*capture, inner.dsl_source.as_str()));
        let doc = inner.authored.as_ref().unwrap();
        let proof = doc.integrity().unwrap();
        for (row, track) in doc.project.tracks.iter().enumerate() {
            for (slot, placement) in track.placements.iter().enumerate() {
                assert_eq!(
                    proof.placement_slot(&doc.project, placement.id),
                    Some((row, slot))
                );
            }
        }
        assert_eq!(
            proof.placement_slot(&doc.project, authored::PlacementId(u64::MAX)),
            None
        );
    };
    shared_source(&inner);
    for step in 0..6 {
        let base = DocumentBase::capture(&inner);
        let scope = oc_dsl::probe::scope();
        delta::take_proof_work();
        delta::take_diff_bytes();
        let _unchanged = crate::commands::clip_reply::EditReply::published(base, None, &inner);
        assert_eq!(delta::take_diff_bytes(), 0, "unchanged publication");
        history::take_replay_bytes();
        let previous = match step {
            0 | 1 => {
                let current = inner.authored.as_ref().unwrap();
                let row = &current.project.tracks[0];
                let revision = inner.revision;
                let request = ClipOperation {
                    action: if step == 0 {
                        Action::Move
                    } else {
                        Action::Mute
                    },
                    placement_id: row.placements[0].id.0,
                    track_id: (step == 0).then(|| {
                        if across {
                            current.project.tracks[2].id.0
                        } else {
                            row.id.0
                        }
                    }),
                    start: (step == 0).then(|| "3:1".to_owned()),
                    edge: None,
                    position: None,
                    name: None,
                    delta_quarters: None,
                    expected_revision: ProjectRevision(revision),
                    expected_content_epoch: None,
                };
                let next = request
                    .stage_in_session(
                        current.project.clone(),
                        current.session.as_ref(),
                        &inner.dsl_source,
                    )
                    .unwrap()
                    .into_candidate();
                let (owner, _) = next.document.local_edit_from(current).unwrap();
                assert_eq!(
                    matches!(owner, authored::EditOwner::Tracks(0, 2)),
                    across && step == 0
                );
                inner
                    .commit_playable_clip(next, edit(), revision, None, |_, _| false)
                    .unwrap()
                    .unwrap()
            }
            2 | 3 => inner.undo_with_previous().unwrap().1,
            _ => inner.redo_with_previous().unwrap().1,
        };
        shared_source(&inner);
        assert!(
            previous.source_edits_for(base, &inner).is_some(),
            "step {step}"
        );
        let counts = scope.counts();
        let (bytes, leaves) = delta::take_proof_work();
        assert!((1..1024).contains(&bytes), "step {step}: {bytes} bytes");
        let owners = if across && matches!(step, 0 | 3 | 4) {
            2
        } else {
            1
        };
        assert_eq!(leaves, owners, "step {step}: rebuilt identity leaves");
        assert_eq!(delta::take_diff_bytes(), 0, "step {step}");
        assert_eq!(history::take_replay_bytes(), 0, "step {step}");
        assert_eq!(
            (counts.renders, counts.validations),
            (0, 0),
            "step {step}: {counts:?}"
        );
        assert!(scope.parsed_bytes() < 1024, "step {step}: {counts:?}");
        assert_eq!(counts.identity_walks, 0, "step {step}");
        assert_eq!(
            scope.work(Stage::RetainedOwners),
            usize::from(probe::ENABLED && step != 0),
            "step {step}"
        );
        // A cold parse numbers placements in row order. Retain live IDs
        // for the reference lowering so generated performance names match.
        let reference = Candidate::from_splice(
            inner.authored.as_ref().unwrap().project.clone(),
            inner.dsl_source.to_string(),
        )
        .unwrap();
        assert_eq!(reference.prepared_score(), &inner.project);
    }
}
