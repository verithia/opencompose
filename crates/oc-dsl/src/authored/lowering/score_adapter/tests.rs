use super::*;
use crate::probe::{self, Stage};

#[test]
fn warm_trim_rebuilds_a_window_when_the_meter_distinguishes_aliased_passes() {
    use crate::authored::ops::{Boundary, Edit, Editor};

    let project = parse(concat!(
        "@project\n  time_signature: 3/4\n",
        "@preset p | source: builtin\n@clip c\n  - x | preset: p\n",
        "    @0q D4 q\n    @7/2q C4 q\n",
        "@track row\n  clip: c [1:1 - 2:1]",
    ))
    .unwrap();
    let original = Checked::new(project).unwrap().prepare();
    assert_eq!(original.score.unwrap().tracks[0].phrases[0].events.len(), 1);
    let editor = Editor::with_proof(original.project, 1, Some(&original.proof)).unwrap();
    let placement = &editor.project().tracks[0].placements[0];
    let end = Position::from_quarters(Rational::from_i128(4));
    assert_eq!(placement.pass.end, end);
    assert!(!placement.pass.end.same_spelling(&end));
    let mut gesture = editor.begin();
    gesture
        .push(Edit::TrimBoundary {
            id: placement.id,
            boundary: Boundary::End(end),
        })
        .unwrap();
    let deferred = editor
        .defer_placement(&gesture, &original.proof, 0, 0)
        .unwrap()
        .unwrap();
    deferred.validate().unwrap();
    let trimmed = deferred
        .into_validated()
        .reusing(Some(&original.proof))
        .prepare();
    let warm = trimmed.score.unwrap();
    let cold = trimmed
        .project
        .checked_for_lowering()
        .unwrap()
        .playback()
        .unwrap();
    assert_eq!(warm.tracks[0].phrases[0].events.len(), 2);
    assert_eq!(warm, cold);
}

#[test]
fn warm_lowering_rebuilds_after_a_value_equal_tempo_position_moves() {
    let project = parse(concat!(
        "@project\n  time_signature: 3/4\n  tempo: 120\n    @2:1 60\n",
        "@preset p | source: builtin\n@clip c\n  - x | preset: p\n",
        "    @0q D4 q\n    @15/4q C4 q\n",
        "@track row\n  clip: c [0s - 2s]",
    ))
    .unwrap();
    let (original, cache) = project
        .checked_for_lowering()
        .unwrap()
        .playback_reusing(&LoweringCache::default());
    assert_eq!(original.unwrap().tracks[0].phrases[0].events.len(), 1);

    let mut changed = project.clone();
    changed.clock.tempo_map[0].position = Position::from_quarters(Rational::from_i128(4));
    assert_eq!(changed.clock, project.clock);
    let checked = changed.checked_for_lowering().unwrap();
    let work = probe::scope();
    let warm = checked.playback_reusing(&cache).0.unwrap();
    assert_eq!(work.work(Stage::LoweringClock), usize::from(probe::ENABLED));
    assert_eq!(work.work(Stage::InferredExtent), 0);
    assert_eq!(warm.tracks[0].phrases[0].events.len(), 2);
    assert_eq!(warm, checked.playback().unwrap());
}

#[test]
fn warm_move_and_mute_collect_windows_only_for_rebuilt_performances() {
    let project = parse(concat!(
        "@preset p | source: builtin, plugin: \"builtin.open_synth\"\n",
        "@clip c\n  - x | preset: p\n    @0 cc64 127\n    @1 C4 q\n    @3 cc64 0\n",
        "@clip fade | automation: clip(c).x.mix.vol, hold, length: q\n  @0 50%\n",
        "@track retained\n  clip: c [0 - 4], x32\n",
        "@track row\n  clip: c [128 - 132]\n  clip: fade [0 - 1], mute",
    ))
    .unwrap();
    let work = probe::scope();
    let original = Checked::new(project).unwrap().prepare();
    assert!(original.score.is_ok());
    assert_eq!(
        work.work(Stage::InstrumentWindow),
        33 * usize::from(probe::ENABLED)
    );
    drop(work);

    let owner = EditOwner::Track(1);
    let mut moved = original.project.clone();
    let pass = &mut moved.tracks[1].make_mut().placements[0].pass;
    pass.start = Position::from_quarters(Rational::from_i128(132));
    pass.end = Position::from_quarters(Rational::from_i128(136));
    let work = probe::scope();
    let moved = Checked::from_subtree(moved, &original.proof, owner)
        .unwrap()
        .reusing(Some(&original.proof))
        .prepare();
    let warm = moved.score.unwrap();
    assert_eq!(
        work.work(Stage::InstrumentWindow),
        usize::from(probe::ENABLED)
    );
    assert_eq!(work.work(Stage::LoweringClock), usize::from(probe::ENABLED));
    assert_eq!(work.work(Stage::AutomationTargets), 0);
    drop(work);
    assert_eq!(
        warm,
        moved
            .project
            .checked_for_lowering()
            .unwrap()
            .playback()
            .unwrap()
    );

    let mut muted = moved.project;
    let row = muted.tracks[1].make_mut();
    row.placements[0].muted = true;
    row.placements[1].muted = false;
    let work = probe::scope();
    let muted = Checked::from_subtree(muted, &moved.proof, owner)
        .unwrap()
        .reusing(Some(&moved.proof))
        .prepare();
    let warm = muted.score.unwrap();
    assert_eq!(work.work(Stage::InstrumentWindow), 0);
    assert_eq!(work.work(Stage::LoweringClock), usize::from(probe::ENABLED));
    assert_eq!(
        work.work(Stage::AutomationTargets),
        usize::from(probe::ENABLED)
    );
    drop(work);
    assert_eq!(
        warm.tracks[0].gain_automation[0].time_range.end,
        Position::from_quarters(Rational::from_i128(128)),
    );
    assert_eq!(
        warm,
        muted
            .project
            .checked_for_lowering()
            .unwrap()
            .playback()
            .unwrap()
    );
}

#[test]
fn warm_lowering_shares_phrase_payloads_and_preserves_score_wire_parity() {
    let project = crate::authored::parse(concat!(
        "@preset p | source: builtin, plugin: \"builtin.open_synth\"\n",
        "@clip a\n  - x | preset: p\n    @0 cc64 127\n    @1 C4 q\n    @3 cc64 0\n",
        "@track row\n  clip: a [0 - 2]",
    ))
    .unwrap();
    let checked = project.checked_for_lowering().unwrap();
    let (cold, cache) = checked.playback_reusing(&LoweringCache::default());
    let (warm, _) = checked.playback_reusing(&cache);
    let cold = cold.unwrap();
    let mut warm = warm.unwrap();
    assert_eq!(warm, checked.playback().unwrap());

    let mut exported = project.clone();
    let settings = score::ExportSettings {
        sample_rate: Some(48_000),
        ..Default::default()
    };
    exported.export = Some(settings);
    let checked = exported.checked_for_lowering().unwrap();
    let work = probe::scope();
    let refreshed = checked.playback_reusing(&cache).0.unwrap();
    assert_eq!(work.counts().fragments, 0);
    assert_eq!(refreshed.properties.export, Some(settings));
    drop(work);
    assert_eq!(refreshed, checked.playback().unwrap());
    exported.export.as_mut().unwrap().sample_rate = Some(1);
    let checked = exported.checked_for_lowering().unwrap();
    assert!(matches!(
        checked.playback_reusing(&cache).0,
        Err(LowerError::Score(_))
    ));

    let before = &cold.tracks[0].phrases[0];
    let after = &mut warm.tracks[0].phrases[0];
    assert!(!before.events.is_empty());
    assert!(!before.controllers.is_empty());
    assert_eq!(before.events.as_ptr(), after.events.as_ptr());
    assert_eq!(before.controllers.as_ptr(), after.controllers.as_ptr());

    let wire = serde_json::to_value(&*after).unwrap();
    assert!(wire["events"].is_array());
    assert!(wire["controllers"].is_array());
    let reopened: score::Phrase = serde_json::from_value(wire).unwrap();
    assert_eq!(&reopened, before);

    after.events[0].start_beat = f64::NAN;
    assert_ne!(before.events.as_ptr(), after.events.as_ptr());
    assert_ne!(after.events, after.events.clone());
    assert!(before.events[0].start_beat.is_finite());
    after.controllers[0].channel = Some(16);
    assert_ne!(before.controllers.as_ptr(), after.controllers.as_ptr());
    assert_ne!(before.controllers[0].channel, Some(16));
}
