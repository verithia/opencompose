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
    assert_eq!(
        work.work(Stage::SchedulePlacement),
        usize::from(probe::ENABLED)
    );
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
    assert_eq!(
        work.work(Stage::ScheduledPass),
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
    assert_eq!(work.work(Stage::ScheduledPass), usize::from(probe::ENABLED));
    assert_eq!(
        work.work(Stage::SchedulePlacement),
        2 * usize::from(probe::ENABLED)
    );
    assert_eq!(work.work(Stage::LoweringClock), usize::from(probe::ENABLED));
    assert_eq!(work.work(Stage::AutomationTargets), 0);
    assert_eq!(
        work.work(Stage::ScheduleDefinition),
        moved.project.clips.len() * usize::from(probe::ENABLED)
    );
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

    let work = probe::scope();
    let restored = Checked::from_subtree(original.project.clone(), &moved.proof, owner)
        .unwrap()
        .reusing(Some(&moved.proof))
        .prepare();
    assert_eq!(restored.score.unwrap(), original.score.unwrap());
    assert_eq!(work.work(Stage::ScheduledPass), usize::from(probe::ENABLED));
    assert_eq!(
        work.work(Stage::SchedulePlacement),
        2 * usize::from(probe::ENABLED)
    );
    drop(work);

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
    assert_eq!(work.work(Stage::ScheduledPass), usize::from(probe::ENABLED));
    assert_eq!(
        work.work(Stage::SchedulePlacement),
        2 * usize::from(probe::ENABLED)
    );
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
fn warm_schedule_resolves_only_placements_that_read_a_changed_definition() {
    use std::fmt::Write;

    let mut source = String::from(
        r#"@preset p | source: builtin, plugin: "builtin.open_synth"
@clip linked
  - v | preset: p
    @0 C4 q
@clip other
  - v | preset: p
    @0 C5 q
@clip fade | automation: clip(linked).v.mix.vol, hold, length: q
  @0 50%
@clip take
  - v | preset: p
    @0 C6 q

@track first
  clip: linked [0 - 2]
  clip: fade [0 - 1]
  clip: take [1 - 2]
"#,
    );
    for start in 2..1026 {
        writeln!(source, "  clip: other [{start} - {}]", start + 1).unwrap();
    }
    source.push_str(concat!(
        "  clip: linked [2000 - 2001], mute\n",
        "@track second\n  clip: linked [1 - 2]\n",
        "@track independent\n  clip: other [2 - 3]\n",
        "@track silent | mute\n  clip: linked [3000 - 3001]\n",
    ));
    let project = parse(&source).unwrap();
    let original = Checked::new(project).unwrap().prepare();
    let mut edited = original.project.clone();
    let ClipContent::Instrument(clip) = &mut edited.clips[0].make_mut().content else {
        panic!("expected linked instrument clip");
    };
    clip.instruments[0].events[0].position =
        Some(Position::from_quarters(Rational::new(1, 2).unwrap()));

    let work = probe::scope();
    let edited = Checked::from_subtree(edited, &original.proof, EditOwner::Clip(0))
        .unwrap()
        .reusing(Some(&original.proof))
        .prepare();
    let warm = edited.score.unwrap();
    assert_eq!(
        work.work(Stage::SchedulePlacement),
        2 * usize::from(probe::ENABLED)
    );
    assert_eq!(
        work.work(Stage::ScheduleDefinition),
        edited.project.clips.len() * usize::from(probe::ENABLED)
    );
    assert_eq!(
        work.work(Stage::InferredExtent),
        usize::from(probe::ENABLED)
    );
    drop(work);
    assert_ne!(warm, original.score.unwrap());
    let linked = warm
        .tracks
        .iter()
        .find(|track| !track.gain_automation.is_empty())
        .expect("the held lane on the edited clip");
    assert_eq!(
        linked.gain_automation[0].time_range.end,
        Position::from_quarters(Rational::from_i128(1026))
    );
    assert_eq!(
        warm,
        edited
            .project
            .checked_for_lowering()
            .unwrap()
            .playback()
            .unwrap()
    );
    let checked = edited.project.checked_for_lowering().unwrap();
    let work = probe::scope();
    let (second, _) = checked.playback_reusing(&edited.proof.lowering);
    assert_eq!(second.unwrap(), warm);
    assert_eq!(work.work(Stage::SchedulePlacement), 0);
    assert_eq!(work.work(Stage::ScheduledPass), usize::from(probe::ENABLED));
}

#[test]
fn a_missing_muted_dependency_still_fails_on_an_immutable_row() {
    let project = parse("@preset p | source: builtin\n@clip kept\n  - v | preset: p\n    @0 C4 q\n@clip removed\n  - v | preset: p\n    @0 C5 q\n@track row\n  clip: kept [0 - 1]\n  clip: removed [1 - 2], mute\n")
    .unwrap();
    let (baseline, cache) = project
        .checked_for_lowering()
        .unwrap()
        .playback_reusing(&LoweringCache::default());
    assert!(baseline.is_ok());
    let muted = project.tracks[0].placements[1].id;
    let mut edited = project;
    edited.clips.remove(1);
    let clock = Clock::new(&edited.properties()).unwrap();
    let mut fill = cache::Refill::new(&cache, &edited.clock);
    for reuse in [Some(&mut fill), None] {
        assert!(matches!(
            edited.resolve_schedule(&clock, None, None, None, reuse),
            Err(LowerError::MissingClip(id)) if id == muted
        ));
    }
}

#[test]
fn ordered_mixing_preserves_performance_ports_and_the_sample_suffix() {
    let project = parse(
        r#"@preset p | source: builtin, plugin: "builtin.open_synth"
@bus mix
@clip motif
  - disconnected | preset: p, routes: []
    @0 C4 q
  - sent | preset: p, vol: 0%, routes: [mix: {tap: pre, name: key}, mix: {name: post}]
    @0 E4 q
@clip beat | sample: "beat.wav", vol: -6dB, routes: [mix]
@track first
  clip: beat [4 - 5]
  clip: motif [2 - 3]
@track second
  clip: motif [0 - 1]
  clip: beat [1 - 2]
"#,
    )
    .unwrap();
    let schedule = project.schedule().unwrap();
    let output = project.lower().unwrap();
    let [
        first_off,
        first_sent,
        second_off,
        second_sent,
        first_sample,
        second_sample,
    ] = output.tracks.as_slice()
    else {
        panic!("expected two performances per motif placement and one sample tap per row");
    };
    for (placement, off, sent) in [
        (&project.tracks[0].placements[1], first_off, first_sent),
        (&project.tracks[1].placements[0], second_off, second_sent),
    ] {
        assert_eq!(
            off.name,
            performance_key("motif", "disconnected", placement.id)
        );
        assert_eq!(sent.name, performance_key("motif", "sent", placement.id));
        assert_eq!(
            schedule.instance_by_name(&off.name).unwrap().events.len(),
            1
        );
        assert_eq!(
            schedule.performance_id(&sent.name).unwrap().placement,
            placement.id
        );
        assert!(off.phrases[0].events.is_empty());
        assert!(
            output
                .buses
                .iter()
                .any(|bus| Some(&bus.name) == off.mix.output.as_ref() && bus.mute)
        );
        assert_eq!(sent.phrases[0].events.len(), 1);
        let [key, post] = sent.mix.sends.as_slice() else {
            panic!("expected a pre-fader key and a silent post-fader send");
        };
        assert_eq!(
            (key.target.as_str(), key.pre_fader, key.amount),
            ("mix", true, 1.0)
        );
        assert_eq!(
            (post.target.as_str(), post.pre_fader, post.amount),
            ("mix", false, 0.0)
        );
    }
    let map = project.lower_with_contributions().unwrap().contributions;
    assert_eq!(first_sample.name, instance_key("beat", "sample"));
    assert_ne!(first_sample.name, second_sample.name);
    for (index, sample) in [first_sample, second_sample].into_iter().enumerate() {
        assert_eq!(map.sources()[index + 4].row, project.tracks[index].id);
        assert!(schedule.instance_by_name(&sample.name).is_none());
        assert_eq!(sample.mix.volume_db, -6.0);
        assert_eq!(sample.mix.sends[0].target, "mix");
        assert_eq!(sample.clips.audio_count(), 1);
    }
}

#[test]
fn changed_placement_work_is_charged_on_an_immutable_row() {
    let project = parse("@preset p | source: builtin\n@clip other\n  - v | preset: p\n    @0 C5 q\n@clip linked\n  - v | preset: p\n    @0 C4 q\n@track row\n  clip: other [0 - 1], x2\n  clip: linked [2 - 3], x1000\n")
    .unwrap();
    let original = Checked::new(project).unwrap().prepare();
    assert!(original.score.is_ok());
    let last = original.proof.last_id_for(&original.project).unwrap();
    let mut edited = original.project.clone();
    let ClipContent::Instrument(clip) = &mut edited.clips[1].make_mut().content else {
        panic!("expected an instrument clip");
    };
    let count = crate::source_map::SourceLimits::default().max_index_entries / 1000;
    clip.instruments[0]
        .events
        .extend((1..=count).map(|offset| InstrumentEvent {
            id: EventId(last + offset as u64),
            position: Some(crate::position::Position::from_quarters(
                Rational::from_i128(offset as i128),
            )),
            channel: None,
            kind: EventKind::Rest {
                duration: Some(Rational::from_i128(1)),
            },
        }));
    let work = probe::scope();
    let edited = Checked::from_subtree(edited, &original.proof, EditOwner::Clip(1))
        .unwrap()
        .reusing(Some(&original.proof))
        .prepare();
    assert!(matches!(edited.score, Err(LowerError::Limit)));
    assert_eq!(work.work(Stage::ScheduledPass), 0);
    assert_eq!(
        work.work(Stage::SchedulePlacement),
        usize::from(probe::ENABLED)
    );
    drop(work);
    assert!(matches!(
        edited.project.checked_for_lowering().unwrap().playback(),
        Err(LowerError::Limit)
    ));
}

#[test]
fn warm_mixer_lane_points_only_index_performances_when_targeting_a_clip() {
    let project = parse(concat!(
        "@preset p | source: builtin, plugin: \"builtin.open_synth\"\n",
        "@bus mix\n@master | vol: -1dB\n",
        "@clip c\n  - x | preset: p, routes: [mix]\n    @0 C4 q\n",
        "@clip fade | automation: bus(mix).vol, hold, length: q\n  @0 50%\n",
        "@clip main | automation: master.vol, hold, length: q\n  @0 80%\n",
        "@track row\n  clip: c [0 - 4], x32\n",
        "@track controls\n  clip: fade [0 - 1]\n  clip: main [0 - 1]",
    ))
    .unwrap();
    let original = Checked::new(project).unwrap().prepare();
    let before = original.score.as_ref().unwrap();
    let mut project = original.project.clone();
    let ClipContent::Automation(fade) = &mut project.clips[1].make_mut().content else {
        panic!("expected fade lane");
    };
    fade.points[0].value = Value::Level(Level::Percent(65.0));

    let work = probe::scope();
    let edited = Checked::from_subtree(project, &original.proof, EditOwner::Clip(1))
        .unwrap()
        .reusing(Some(&original.proof))
        .prepare();
    let warm = edited.score.unwrap();
    assert_eq!(work.work(Stage::AutomationTargets), 0);
    assert_eq!(work.work(Stage::InstrumentWindow), 0);
    assert_eq!(
        work.work(Stage::ScheduledPass),
        2 * usize::from(probe::ENABLED)
    );
    drop(work);
    assert_eq!(warm.tracks, before.tracks);
    assert_eq!(warm.master, before.master);
    assert_ne!(warm.buses, before.buses);
    assert_eq!(
        warm,
        edited
            .project
            .checked_for_lowering()
            .unwrap()
            .playback()
            .unwrap()
    );

    let mut project = edited.project;
    let ClipContent::Automation(fade) = &mut project.clips[1].make_mut().content else {
        panic!("expected fade lane");
    };
    fade.target = crate::address::parse_address("clip(c).x.mix.vol").unwrap();
    let work = probe::scope();
    let retargeted = Checked::from_subtree(project, &edited.proof, EditOwner::Clip(1))
        .unwrap()
        .reusing(Some(&edited.proof))
        .prepare();
    let warm = retargeted.score.unwrap();
    assert_eq!(
        work.work(Stage::AutomationTargets),
        usize::from(probe::ENABLED)
    );
    assert_eq!(work.work(Stage::InstrumentWindow), 0);
    drop(work);
    assert_ne!(warm.tracks, before.tracks);
    assert_eq!(
        warm,
        retargeted
            .project
            .checked_for_lowering()
            .unwrap()
            .playback()
            .unwrap()
    );
}

#[test]
fn warm_preset_output_lane_does_not_index_clip_fanout() {
    let project = parse(concat!(
        "@preset p | source: builtin, plugin: \"builtin.open_synth\"\n",
        "  effects:\n    - amp | gain: factor=1\n",
        "@clip c\n  - x | preset: p\n    @0 C4 q\n",
        "@clip fade | automation: preset(p).out(main).fx(amp).factor, length: q\n",
        "  @0 0.75\n  @1 1\n",
        "@track first\n  clip: c [0 - 4], x32\n",
        "@track second\n  clip: c [4 - 8]\n",
        "@track controls\n  clip: fade [0 - 1]",
    ))
    .unwrap();
    let original = Checked::new(project).unwrap().prepare();
    let before = original.score.as_ref().unwrap();
    let mut project = original.project.clone();
    let ClipContent::Automation(fade) = &mut project.clips[1].make_mut().content else {
        panic!("expected fade lane");
    };
    fade.points[0].value = Value::Number(0.5);

    let work = probe::scope();
    let edited = Checked::from_subtree(project, &original.proof, EditOwner::Clip(1))
        .unwrap()
        .reusing(Some(&original.proof))
        .prepare();
    let warm = edited.score.unwrap();
    assert_eq!(
        work.work(Stage::AutomationTargets),
        usize::from(probe::ENABLED)
    );
    assert_eq!(work.work(Stage::InstrumentWindow), 0);
    drop(work);
    assert_eq!(warm.tracks, before.tracks);
    assert_ne!(warm.buses, before.buses);
    assert_eq!(
        warm,
        edited
            .project
            .checked_for_lowering()
            .unwrap()
            .playback()
            .unwrap()
    );
}

#[test]
fn a_partial_instrument_hit_reconstructs_exact_passes_with_an_elapsed_offset() {
    let mut project = parse(concat!(
        "@project\n  tempo: 120\n    @2:1 90\n",
        "@preset p | source: builtin, plugin: \"builtin.open_synth\"\n",
        "@preset q | source: builtin, plugin: \"builtin.open_synth\"\n",
        "@clip song\n  - lead | preset: p\n    @0 C4 q\n    @1 D4 q\n",
        "  - bass | preset: q\n    @0 C3 q\n    @1 D3 q\n",
        "@track row\n  clip: song [0 - 4], offset: 0.125s",
    ))
    .unwrap();
    project.tracks[0].make_mut().placements[0].loop_length =
        Some(PlaybackLength::Quarters(Rational::from_i128(9)));
    let checked = project.checked_for_lowering().unwrap();
    let (first, cache) = checked.playback_reusing(&LoweringCache::default());
    let first = first.unwrap();
    let one = usize::from(probe::ENABLED);

    let work = probe::scope();
    let (retained, _) = checked.playback_reusing(&cache);
    assert_eq!(retained.unwrap(), first);
    assert_eq!(work.work(Stage::ScheduledPass), 0);
    drop(work);

    project.presets[0] = Shared::new((*project.presets[0]).clone());
    let checked = project.checked_for_lowering().unwrap();
    let work = probe::scope();
    let (partial, _) = checked.playback_reusing(&cache);
    assert_eq!(partial.unwrap(), first);
    assert_eq!(work.counts().fragments, one);
    assert_eq!(work.work(Stage::ScheduledPass), 3 * one);
    drop(work);
    assert_eq!(checked.playback().unwrap(), first);
}

#[test]
fn retained_placement_passes_still_use_the_document_expansion_budget() {
    let mut project = parse("@preset p | source: builtin, plugin: \"builtin.open_synth\"\n@clip note\n  - v | preset: p\n    @0 C4 q\n@track earlier\n  clip: note [0 - 1], x2\n@track later\n  clip: note [2 - 3], mute")
    .unwrap();
    let (base, cache) = project
        .checked_for_lowering()
        .unwrap()
        .playback_reusing(&LoweringCache::default());
    assert!(base.is_ok());
    let limit = crate::source_map::SourceLimits::default().max_index_entries;
    let second = &mut project.tracks[1].make_mut().placements[0];
    second.muted = false;
    second.loop_length = Some(PlaybackLength::Quarters(Rational::from_i128(
        (limit / 3) as i128,
    )));
    let checked = project.checked_for_lowering().unwrap();
    let work = probe::scope();
    assert!(matches!(
        checked.playback_reusing(&cache).0,
        Err(LowerError::Limit)
    ));
    assert_eq!(work.work(Stage::ScheduledPass), 0);
    assert_eq!(
        work.work(Stage::SchedulePlacement),
        usize::from(probe::ENABLED)
    );
    drop(work);
    assert!(matches!(checked.playback(), Err(LowerError::Limit)));
}

#[test]
fn placement_trim_scales_every_instrument_port_once_before_faders() {
    let project = parse(
        r#"@preset p | source: clap, plugin: "instrument"
@clip a
  - x | preset: p, vol: -3dB
    @0 A4 q
  - x.out2 | vol: -1dB
@track row
  clip: a [0 - 1], trim: 50%, x2
  clip: a [2 - 3], trim: 0dB"#,
    )
    .unwrap();
    let checked = project.checked_for_lowering().unwrap();
    let (cold, cache) = checked.playback_reusing(&LoweringCache::default());
    let score = cold.unwrap();
    assert_eq!(score, checked.playback_reusing(&cache).0.unwrap());
    assert_eq!(score, project.lower_with_contributions().unwrap().score);
    let [first, second] = score.tracks.as_slice() else {
        panic!("one performance per placement")
    };
    assert_eq!(first.mix.volume_db, -3.0);
    assert_eq!(first.effects.len(), 1);
    assert_eq!(first.effects[0].effect_type, EffectType::Gain);
    assert_eq!(first.effects[0].params[0].1, ParamValue::Number(0.5));
    assert_eq!(first.mix.sends[0].amount, 0.5);
    assert!(second.effects.is_empty());
    assert_eq!(second.mix.volume_db, -3.0);
    assert_eq!(second.mix.sends[0].amount, 1.0);
}

#[test]
fn placement_processing_report_bounds_repeated_placement_details() {
    let mut source = String::from(
        r#"@preset p | source: builtin, plugin: "builtin.open_synth"
@clip held
  - part | preset: p
    @0 C4 q
@track row
"#,
    );
    for i in 0..40 {
        use std::fmt::Write as _;
        writeln!(source, "  clip: held [{i} - {}], fade_in: 1s", i + 1).unwrap();
    }
    let project = parse(&source).unwrap();
    let Err(LowerError::PlacementProcessing(report)) = project.lower() else {
        panic!("expected placement capability report");
    };
    assert_eq!(report.placements.len(), 32);
    assert_eq!(report.omitted, 8);
    for (item, placement) in report.placements.iter().zip(&project.tracks[0].placements) {
        assert_eq!(item.placement_id, placement.id);
        assert_eq!(item.fields, [PlacementProcessingField::FadeIn]);
    }
}

#[test]
fn cached_instruments_keep_schedule_errors_ahead_of_placement_processing_gaps() {
    let mut project = parse(
        r#"@preset p | source: builtin, plugin: "builtin.open_synth"
@clip retained
  - v | preset: p
    @0 C4 q
@clip processed
  - v | preset: p
    @0 E4 q
@clip later
  - v | preset: p
    @0 G4 q
@track row
  clip: retained [0 - 1], x2
  clip: processed [2 - 3], fade_in: 0.1s, mute
  clip: later [3 - 4], mute"#,
    )
    .unwrap();
    let (base, cache) = project
        .checked_for_lowering()
        .unwrap()
        .playback_reusing(&LoweringCache::default());
    assert!(base.is_ok());
    project.tracks[0].make_mut().placements[1].muted = false;
    let checked = project.checked_for_lowering().unwrap();
    for result in [checked.playback_reusing(&cache).0, checked.playback()] {
        assert!(matches!(
            result,
            Err(LowerError::PlacementProcessing(gaps))
                if gaps.placements.len() == 1 && gaps.placements[0].clip == "processed"
        ));
    }
    project.tracks[0].make_mut().placements[2].muted = false;
    let ClipContent::Instrument(later) = &mut project.clips[2].make_mut().content else {
        panic!("expected an instrument clip");
    };
    later.instruments[0].preset = "missing".into();
    let checked = project.checked_for_lowering().unwrap();
    for result in [checked.playback_reusing(&cache).0, checked.playback()] {
        assert!(matches!(result, Err(LowerError::MissingPreset(_))));
    }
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

#[test]
fn sample_routing_modes_lower_implicit_bus_parallel_and_disconnected_distinctly() {
    let project = parse(concat!(
        "@bus room\n",
        "@clip implicit | sample: \"a.wav\"\n",
        "@clip bus_only | sample: \"b.wav\", routes: [room]\n",
        "@clip parallel | sample: \"c.wav\", routes: [master, room: -6dB]\n",
        "@clip off | sample: \"d.wav\", routes: []\n",
        "@track row\n",
        "  clip: implicit [0 - 1]\n",
        "  clip: bus_only [1 - 2]\n",
        "  clip: parallel [2 - 3]\n",
        "  clip: off [3 - 4]\n",
    ))
    .unwrap();
    let lowered = project.lower().unwrap();
    let track = |clip: &str| {
        lowered
            .tracks
            .iter()
            .find(|t| t.name == instance_key(clip, "sample"))
            .unwrap()
    };
    let implicit = track("implicit");
    assert_eq!(implicit.mix.output, None);
    assert!(implicit.mix.sends.is_empty());

    let bus_only = track("bus_only");
    assert_eq!(bus_only.mix.sends.len(), 1);
    assert_eq!(bus_only.mix.sends[0].target, "room");
    assert!(
        lowered
            .buses
            .iter()
            .any(|b| Some(&b.name) == bus_only.mix.output.as_ref() && b.mute)
    );

    let parallel = track("parallel");
    assert_eq!(parallel.mix.sends.len(), 2);
    assert!(parallel.mix.sends.iter().any(|s| s.target == "room"));
    assert!(
        parallel
            .mix
            .sends
            .iter()
            .any(|s| s.target != "room"
                && lowered.buses.iter().any(|b| b.name == s.target && !b.mute))
    );

    let off = track("off");
    assert!(off.mix.sends.is_empty());
    assert!(
        lowered
            .buses
            .iter()
            .any(|b| Some(&b.name) == off.mix.output.as_ref() && b.mute)
    );
}
