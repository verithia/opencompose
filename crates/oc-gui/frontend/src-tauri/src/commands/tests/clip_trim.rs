//! Placement trims through the desktop's clip operation: one placement's
//! boundary changes, the clip it shares and every other placement stay, and
//! the result survives undo, redo, save and reopen.

use oc_dsl::{
    authored::{
        ClipOffset, Placement, PlacementId, Project,
        ops::{Edit, Editor},
    },
    position::Position,
    units::Rational,
};
use serde_json::json;

use crate::commands;
use crate::commands::clip_operation::ClipOperation;
use crate::state::{AppState, UndoEdit, UndoScope, clip_document::Candidate};

const SONG: &str = r#"@preset keys | source: builtin, plugin: "builtin.open_synth"
@clip line
  - voice | preset: keys
    @1 C4 h
@clip fade | automation: clip(line).voice.mix.vol
  @0 50%
  @2 25%
@clip take | sample: "take.wav"

@track row
  clip: line [0 - 4], name: first
  clip: line [4 - 8], name: second
@track lanes
  clip: fade [0 - 4]
@track audio
  clip: take [0 - 8], offset: 1s
"#;

fn write_wav(path: &std::path::Path) {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: 48_000,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(path, spec).unwrap();
    for _ in 0..48_000 * 8 {
        writer.write_sample(0i16).unwrap();
    }
    writer.finalize().unwrap();
}

fn open(path: &std::path::Path, source: &str, create: bool) -> AppState {
    let state = AppState::new();
    {
        let mut inner = state.lock_inner();
        inner.audio.set_automatic_preload(false);
        commands::install_clip_project(
            &mut inner,
            path.to_owned(),
            Candidate::parse(source.into()).unwrap(),
            create,
        )
        .unwrap();
    }
    state
}

fn project(state: &AppState) -> Project {
    state
        .lock_inner()
        .authored
        .as_ref()
        .unwrap()
        .project
        .clone()
}

fn placement(project: &Project, track: usize, index: usize) -> &Placement {
    &project.tracks[track].placements[index]
}

fn q(n: i128) -> Position {
    Position::from_quarters(Rational::from_i128(n))
}

/// Trim through the same capture, stage and publication as `clip_operation`.
fn trim(state: &AppState, id: PlacementId, edge: &str, position: &str) {
    let request: ClipOperation = {
        let inner = state.lock_inner();
        serde_json::from_value(json!({
            "action": "trim",
            "placement_id": id.0,
            "edge": edge,
            "position": position,
            "expected_revision": inner.revision,
            "expected_content_epoch": inner.content_epoch,
        }))
        .unwrap()
    };
    let (stamp, (document, source)) = {
        let inner = state.lock_inner();
        (
            (inner.revision, inner.content_epoch),
            request.capture(&inner).unwrap(),
        )
    };
    let next = request.stage(document, &source).unwrap();
    let mut inner = state.lock_inner();
    let level = inner.undo.applied_level();
    commands::publish_clip_operation(&mut inner, next, stamp.0, stamp.1).unwrap();
    assert_eq!(
        inner.undo.applied_level(),
        level + 1,
        "one undo step per trim"
    );
}

/// What a trim may change, per placement, in document order.
fn spans(project: &Project) -> Vec<(Position, Position, Option<ClipOffset>)> {
    project
        .tracks
        .iter()
        .flat_map(|row| &row.placements)
        .map(|p| (p.pass.start.clone(), p.pass.end.clone(), p.offset))
        .collect()
}

#[test]
fn desktop_trims_change_one_placement_and_survive_undo_redo_save_and_reopen() {
    let dir = tempfile::tempdir().unwrap();
    write_wav(&dir.path().join("take.wav"));
    let path = dir.path().join("Trim.ocp");
    let state = open(&path, SONG, true);
    let original = project(&state);
    let original_source = state.lock_inner().dsl_source.clone();
    let id = |track, index| placement(&original, track, index).id;

    // A shared clip: only the trimmed use changes.
    trim(&state, id(0, 0), "start", "1q");
    let after = project(&state);
    assert_eq!(placement(&after, 0, 0).pass.start, q(1));
    assert_eq!(
        placement(&after, 0, 0).offset,
        Some(ClipOffset::Quarters(Rational::from_i128(1)))
    );
    assert_eq!(placement(&after, 0, 1), placement(&original, 0, 1));
    assert_eq!(after.clips, original.clips);

    // Extending the end over the next use overlaps it without moving it.
    trim(&state, id(0, 0), "end", "6q");
    let after = project(&state);
    assert_eq!(placement(&after, 0, 0).pass.end, q(6));
    assert_eq!(placement(&after, 0, 1), placement(&original, 0, 1));

    // An automation placement trims at both ends; its points stay.
    trim(&state, id(1, 0), "start", "1q");
    trim(&state, id(1, 0), "end", "3q");
    let after = project(&state);
    let lane = placement(&after, 1, 0);
    assert_eq!(
        (lane.pass.start.clone(), lane.pass.end.clone()),
        (q(1), q(3))
    );
    assert_eq!(after.clips, original.clips);

    // A sample's offset stays in seconds: four quarters at 120 BPM add two.
    trim(&state, id(2, 0), "start", "4q");
    let after = project(&state);
    let Some(ClipOffset::Seconds(offset)) = placement(&after, 2, 0).offset else {
        panic!("a seconds offset stays in seconds")
    };
    assert_eq!(offset.to_f64(), 3.0);
    let trimmed = spans(&after);
    let trimmed_source = state.lock_inner().dsl_source.clone();

    {
        let mut inner = state.lock_inner();
        for _ in 0..5 {
            inner.undo_step().unwrap();
        }
        assert_eq!(inner.dsl_source, original_source);
        assert_eq!(
            spans(&inner.authored.as_ref().unwrap().project),
            spans(&original)
        );
        for _ in 0..5 {
            inner.redo_step().unwrap();
        }
        assert_eq!(inner.dsl_source, trimmed_source);
        assert_eq!(spans(&inner.authored.as_ref().unwrap().project), trimmed);
    }

    commands::project::save_document(None, &state, None).unwrap();
    let saved = std::fs::read_to_string(&path).unwrap();
    assert_eq!(saved, format!("@ocp \"0.1.0\"\n{trimmed_source}"));
    drop(state);
    let reopened = open(&path, &saved, false);
    let reopened = project(&reopened);
    assert_eq!(spans(&reopened), trimmed);
    assert_eq!(reopened.clips.len(), original.clips.len());
}

#[test]
fn a_desktop_trim_to_an_empty_span_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    write_wav(&dir.path().join("take.wav"));
    let state = open(&dir.path().join("Trim.ocp"), SONG, true);
    let before = {
        let inner = state.lock_inner();
        (
            inner.dsl_source.clone(),
            inner.revision,
            inner.undo.applied_level(),
        )
    };
    let id = placement(&project(&state), 0, 0).id;
    let request: ClipOperation = serde_json::from_value(json!({
        "action": "trim",
        "placement_id": id.0,
        "edge": "end",
        "position": "0q",
        "expected_revision": before.1,
        "expected_content_epoch": state.lock_inner().content_epoch,
    }))
    .unwrap();
    let (document, source) = request.capture(&state.lock_inner()).unwrap();
    assert!(request.stage(document, &source).is_err());
    let inner = state.lock_inner();
    assert_eq!(
        (
            inner.dsl_source.clone(),
            inner.revision,
            inner.undo.applied_level()
        ),
        before
    );
}

#[test]
fn authored_split_after_desktop_trim_round_trips_through_source_history() {
    const SOURCE: &str = r#"@preset keys | source: builtin, plugin: "builtin.open_synth"
@clip line
  - voice | preset: keys
    @1 C4 h
@track row
  clip: line [0 - 4], name: first
  clip: line [4 - 8], name: second
"#;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Trim then split.ocp");
    let state = open(&path, SOURCE, true);
    let id = placement(&project(&state), 0, 0).id;
    trim(&state, id, "start", "1q");
    let trimmed = project(&state);
    let trimmed_source = state.lock_inner().dsl_source.clone();

    // Authored split belongs to the domain editor. Publish its source using
    // the same parse-edit and history path as the desktop source editor.
    let editor = Editor::new(trimmed.clone(), 1).unwrap();
    let mut gesture = editor.begin();
    gesture
        .push(Edit::Split {
            id,
            at: q(2),
            right_name: Some("right".into()),
        })
        .unwrap();
    let (_, split_source) = editor.preview_with_source(&gesture).unwrap().into_parts();
    let candidate = Candidate::parse_edit(split_source.clone(), &trimmed).unwrap();
    {
        let mut inner = state.lock_inner();
        let revision = inner.revision;
        let level = inner.undo.applied_level();
        inner
            .commit_clip(
                candidate,
                UndoEdit::new("Clip source", UndoScope::Project),
                revision,
                None,
            )
            .unwrap();
        assert_eq!(inner.undo.applied_level(), level + 1);
    }

    let split = project(&state);
    let offset = |value| Some(ClipOffset::Quarters(Rational::from_i128(value)));
    let halves = [(q(1), q(2), offset(1)), (q(2), q(4), offset(2))];
    assert_eq!(&spans(&split)[..2], &halves);
    assert_eq!(split.tracks[0].placements.len(), 3);
    assert_eq!(placement(&split, 0, 0).id, id);
    assert_eq!(
        placement(&split, 0, 0).content,
        placement(&split, 0, 1).content
    );
    assert_eq!(placement(&split, 0, 2), placement(&trimmed, 0, 1));
    assert_eq!(split.clips, trimmed.clips);
    {
        let mut inner = state.lock_inner();
        inner.undo_step().unwrap();
        assert_eq!(inner.dsl_source, trimmed_source);
        assert_eq!(
            inner.authored.as_ref().unwrap().project.tracks,
            trimmed.tracks
        );
        inner.redo_step().unwrap();
        assert_eq!(inner.dsl_source, split_source);
        assert_eq!(
            inner.authored.as_ref().unwrap().project.tracks,
            split.tracks
        );
    }

    commands::project::save_document(None, &state, None).unwrap();
    let saved = std::fs::read_to_string(&path).unwrap();
    assert_eq!(saved, format!("@ocp \"0.1.0\"\n{split_source}"));
    drop(state);
    let reopened = project(&open(&path, &saved, false));
    assert_eq!(spans(&reopened), spans(&split));
}
