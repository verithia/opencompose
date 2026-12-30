//! Trimming one boundary of one placement: the clip it plays, its other uses
//! and the neighbours it overlaps stay as they were, and its notes keep their
//! project time.

use oc_dsl::{
    authored::{ops::*, *},
    position::Position,
    units::Rational,
};

/// One shared clip used twice; its only note sounds at quarters 2 to 6.
const SHARED: &str = "@preset p | source: builtin\n@clip song\n  - x | preset: p\n    @2 A4 w\n@track row\n  clip: song [0 - 8], name: a\n  clip: song [8 - 16], name: b\n";

fn editor(s: &str) -> Editor {
    Editor::new(parse(s).unwrap(), 16).unwrap()
}
fn placement(e: &Editor, track: usize, index: usize) -> &Placement {
    &e.project().tracks[track].placements[index]
}
fn q(n: i128) -> Rational {
    Rational::from_i128(n)
}
fn at(n: i128) -> Position {
    Position::from_quarters(q(n))
}
fn start(id: PlacementId, n: i128) -> Edit {
    Edit::TrimBoundary {
        id,
        boundary: Boundary::Start(at(n)),
    }
}
fn end(id: PlacementId, n: i128) -> Edit {
    Edit::TrimBoundary {
        id,
        boundary: Boundary::End(at(n)),
    }
}
fn apply(e: &mut Editor, edits: Vec<Edit>) {
    let mut g = e.begin();
    for edit in edits {
        g.push(edit).unwrap();
    }
    let prior = e.project().revision;
    assert_eq!(e.commit(g), Ok(prior + 1));
    let text = serialize(e.project());
    assert_eq!(
        serialize(&parse(&text).unwrap()),
        text,
        "the trim round-trips"
    );
}
fn reject(e: &mut Editor, edit: Edit) -> EditError {
    let before = (serialize(e.project()), e.project().clone(), e.undo_len());
    let mut g = e.begin();
    // A gesture may refuse the edit itself or only at commit.
    let error = match g.push(edit) {
        Err(error) => error,
        Ok(()) => e.commit(g).unwrap_err(),
    };
    assert_eq!(
        before,
        (serialize(e.project()), e.project().clone(), e.undo_len())
    );
    error
}
/// Scheduled notes of one placement as (start, end) in project quarters.
fn notes_of(e: &Editor, id: PlacementId) -> Vec<(Rational, Rational)> {
    let plan = e.project().schedule().unwrap();
    let mut notes: Vec<_> = plan
        .instances
        .values()
        .flat_map(|instance| instance.events.iter())
        .filter(|event| event.placement == id)
        .map(|event| (event.start, event.end.unwrap()))
        .collect();
    notes.sort();
    notes
}

#[test]
fn trimming_one_use_of_a_shared_clip_changes_only_that_placement() {
    let mut e = editor(SHARED);
    let (a, b) = (placement(&e, 0, 0).id, placement(&e, 0, 1).id);
    let clips = e.project().clips.clone();
    let other = placement(&e, 0, 1).clone();
    assert_eq!(notes_of(&e, a), [(q(2), q(6))]);

    apply(&mut e, vec![start(a, 1)]);
    let trimmed = placement(&e, 0, 0);
    assert_eq!(trimmed.pass.start, at(1));
    assert_eq!(trimmed.pass.end, at(8));
    assert_eq!(trimmed.offset, Some(ClipOffset::Quarters(q(1))));
    assert_eq!(notes_of(&e, a), [(q(2), q(6))], "the note keeps its time");

    apply(&mut e, vec![end(a, 5)]);
    let trimmed = placement(&e, 0, 0);
    assert_eq!(
        (trimmed.pass.start.clone(), trimmed.pass.end.clone()),
        (at(1), at(5))
    );
    assert_eq!(trimmed.offset, Some(ClipOffset::Quarters(q(1))));
    assert_eq!(notes_of(&e, a), [(q(2), q(5))], "the end cuts the note");

    assert_eq!(e.project().clips, clips, "the shared clip is untouched");
    assert_eq!(placement(&e, 0, 1), &other);
    assert_eq!(notes_of(&e, b), [(q(10), q(14))]);
}

#[test]
fn each_trim_is_one_undo_step_that_restores_the_exact_document() {
    let mut e = editor(SHARED);
    let a = placement(&e, 0, 0).id;
    let original = e.project().tracks.clone();
    apply(&mut e, vec![start(a, 3)]);
    let after_start = e.project().tracks.clone();
    apply(&mut e, vec![end(a, 7)]);
    let after_end = e.project().tracks.clone();
    assert_eq!(e.undo_len(), 2);

    e.undo().unwrap();
    assert_eq!(e.project().tracks, after_start);
    e.undo().unwrap();
    assert_eq!(e.project().tracks, original);
    e.redo().unwrap();
    assert_eq!(e.project().tracks, after_start);
    e.redo().unwrap();
    assert_eq!(e.project().tracks, after_end);
}

#[test]
fn a_sample_start_trim_advances_its_seconds_offset_through_the_tempo_map() {
    let mut e = editor(
        "@project\n  tempo: 120\n    @2 60\n@clip a | sample: \"v.wav\"\n\n@track t\n  clip: a [0 - 8], offset: 1s",
    );
    let id = placement(&e, 0, 0).id;
    apply(&mut e, vec![start(id, 4)]);
    // Two quarters at 120 BPM and two at 60 BPM add three seconds.
    let Some(ClipOffset::Seconds(offset)) = placement(&e, 0, 0).offset else {
        panic!("a seconds offset stays in seconds")
    };
    assert_eq!(offset.to_f64(), 4.0);
    apply(&mut e, vec![end(id, 6)]);
    let trimmed = placement(&e, 0, 0);
    assert_eq!(trimmed.pass.end, at(6));
    let Some(ClipOffset::Seconds(offset)) = trimmed.offset else {
        panic!("an end trim keeps the offset")
    };
    assert_eq!(offset.to_f64(), 4.0);
}

#[test]
fn an_automation_placement_trims_like_any_other_without_moving_its_points() {
    let source = r#"@preset keys | source: builtin, plugin: "builtin.open_synth"
@clip a
  - lead | preset: keys
    @0 C4 q
@clip fade | automation: clip(a).lead.mix.vol
  @0 50%
  @1 25%
  @3 75%
@track top
  clip: a [0 - 4]
@track rest
  clip: fade [0 - 4]
  clip: fade [4 - 8]"#;
    let mut e = editor(source);
    let id = placement(&e, 1, 0).id;
    let clips = e.project().clips.clone();
    let other = placement(&e, 1, 1).clone();
    apply(&mut e, vec![start(id, 1), end(id, 3)]);
    let trimmed = placement(&e, 1, 0);
    assert_eq!(
        (trimmed.pass.start.clone(), trimmed.pass.end.clone()),
        (at(1), at(3))
    );
    assert_eq!(trimmed.offset, Some(ClipOffset::Quarters(q(1))));
    assert_eq!(e.project().clips, clips, "the curve's points are unchanged");
    assert_eq!(placement(&e, 1, 1), &other);
    e.project().schedule().unwrap();
}

#[test]
fn a_trim_may_overlap_a_neighbour_without_changing_it() {
    let mut e = editor(SHARED);
    let (a, b) = (placement(&e, 0, 0).id, placement(&e, 0, 1).id);
    let second = placement(&e, 0, 1).clone();
    apply(&mut e, vec![end(a, 12)]);
    assert_eq!(placement(&e, 0, 0).pass.end, at(12));
    assert_eq!(placement(&e, 0, 1), &second);
    let first = placement(&e, 0, 0).clone();
    apply(&mut e, vec![start(b, 9)]);
    assert_eq!(placement(&e, 0, 0), &first);
    let trimmed = placement(&e, 0, 1);
    assert_eq!(trimmed.pass.start, at(9));
    assert_eq!(trimmed.offset, Some(ClipOffset::Quarters(q(1))));
    assert_eq!(notes_of(&e, a), [(q(2), q(6))]);
    assert_eq!(notes_of(&e, b), [(q(10), q(14))]);
}

#[test]
fn a_split_after_a_trim_keeps_each_note_at_its_time() {
    let mut e = editor(SHARED);
    let a = placement(&e, 0, 0).id;
    apply(&mut e, vec![start(a, 1), end(a, 7)]);
    apply(
        &mut e,
        vec![Edit::Split {
            id: a,
            at: at(4),
            right_name: None,
        }],
    );
    let (left, right) = (placement(&e, 0, 0), placement(&e, 0, 1));
    assert_eq!(
        (left.pass.start.clone(), left.pass.end.clone()),
        (at(1), at(4))
    );
    assert_eq!(left.offset, Some(ClipOffset::Quarters(q(1))));
    assert_eq!(
        (right.pass.start.clone(), right.pass.end.clone()),
        (at(4), at(7))
    );
    assert_eq!(right.offset, Some(ClipOffset::Quarters(q(4))));
    let (left, right) = (left.id, right.id);
    assert_eq!(notes_of(&e, left), [(q(2), q(4))]);
    assert_eq!(notes_of(&e, right), [(q(4), q(6))]);
}

#[test]
fn a_looped_placement_trims_whole_passes_and_refuses_a_shifted_wrap() {
    let mut e = editor(
        "@preset p | source: builtin\n@clip a\n  - x | preset: p\n    @0 C4 q\n\n@track t\n  clip: a [0 - 4], loop: 9q",
    );
    let id = placement(&e, 0, 0).id;
    apply(&mut e, vec![end(id, 6)]);
    assert_eq!(
        placement(&e, 0, 0).loop_length,
        Some(PlaybackLength::Quarters(q(6)))
    );
    // A start on a pass boundary keeps the loop over what remains.
    apply(&mut e, vec![start(id, 4)]);
    let trimmed = placement(&e, 0, 0);
    assert_eq!(trimmed.pass.start, at(4));
    assert_eq!(trimmed.loop_length, Some(PlaybackLength::Quarters(q(2))));
    e.undo().unwrap();
    // Inside a pass, a span longer than the rest of that pass would need a
    // second offset at the wrap.
    assert_eq!(reject(&mut e, start(id, 1)), EditError::LoopWindow);
}

#[test]
fn an_empty_or_negative_span_is_refused_and_changes_nothing() {
    let mut e = editor(SHARED);
    let a = placement(&e, 0, 0).id;
    assert_eq!(reject(&mut e, end(a, 0)), EditError::Invalid);
    assert_eq!(reject(&mut e, start(a, 8)), EditError::Invalid);
    assert_eq!(reject(&mut e, start(a, 9)), EditError::Invalid);
    // A start before the clip's own beginning would need a negative offset.
    let b = placement(&e, 0, 1).id;
    assert_eq!(reject(&mut e, start(b, 4)), EditError::Invalid);
    assert_eq!(
        reject(
            &mut e,
            Edit::TrimBoundary {
                id: a,
                boundary: Boundary::Start(Position::from_quarters(q(-1))),
            }
        ),
        EditError::Invalid
    );
}
