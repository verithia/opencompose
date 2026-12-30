use oc_dsl::{
    ast::{ControllerKind, PitchBendValue},
    authored::{lowering::*, *},
    error::PlaybackGap,
    units::Rational,
};

fn fixture(events: &str, placements: &str) -> Project {
    parse(&format!("@preset p | source: builtin, plugin: \"builtin.open_synth\"\n@clip a\n  - x | preset: p\n    {events}\n@track row\n  clip: a {placements}")).unwrap()
}
fn q(i: i128) -> Rational {
    Rational::from_i128(i)
}

#[test]
fn editor_preparation_keeps_the_checked_watermark_across_playback_gaps() {
    let mut doc = fixture("@0 C4 q", "[0 - 1]");
    doc.tracks[0].make_mut().id = TrackId(900);
    assert_eq!(doc.prepare_playback().unwrap(), doc.lower().unwrap());
    assert_eq!(doc.identity_high_water, 900);
    doc.tracks[0].make_mut().id = TrackId(800);
    doc.prepare_playback().unwrap();
    assert_eq!(doc.identity_high_water, 900);
    doc.tracks[0].make_mut().id = TrackId(doc.tracks[0].placements[0].id.0);
    assert!(matches!(
        doc.prepare_playback(),
        Err(LowerError::InvalidProject)
    ));
    assert_eq!(doc.identity_high_water, 900);

    let mut blocked = fixture("@0 C4 q", "[0 - 1], loop: 1000000q");
    blocked.tracks[0].make_mut().id = TrackId(901);
    assert!(matches!(blocked.prepare_playback(), Err(LowerError::Limit)));
    assert_eq!(blocked.identity_high_water, 901);
}

#[test]
fn windows_intersect_crossing_notes_and_shorten_only_the_final_pass() {
    let doc = fixture(
        "@0 D4 q\n    @2 C4 w\n    @8 G4 h",
        "[2 - 6], offset: 4q, loop: 9q",
    );
    let plan = doc.schedule().unwrap();
    let events = &plan.instances.values().next().unwrap().events;
    assert_eq!(
        events
            .iter()
            .map(|e| (e.pass, e.start, e.end.unwrap()))
            .collect::<Vec<_>>(),
        [(0, q(2), q(4)), (1, q(6), q(8)), (2, q(10), q(11))]
    );
    assert_eq!(doc.clips[0].extent().unwrap(), Extent::Musical(q(10)));
    for (total, n) in [(1, 1), (4, 1), (8, 2)] {
        let doc = fixture("@0 C4 w", &format!("[0 - 4], loop: {total}q"));
        let plan = doc.schedule().unwrap();
        let events = &plan.instances.values().next().unwrap().events;
        assert_eq!(events.len(), n);
        assert_eq!(events.last().unwrap().end, Some(q(total)));
    }
}

#[test]
fn instrument_extent_keeps_a_silent_loop_tail_and_absolute_note_positions() {
    let doc = fixture(
        "@2 C4 q",
        "[2 - 6], offset: q, loop: 9q\n  clip: a [0 - 1]\n  clip: a [15 - 19], mute",
    );
    let score = doc.lower().unwrap();
    let phrase = &score.tracks[0].phrases[0];
    let clock = oc_dsl::timing::ProjectClock::new(&score.properties).unwrap();
    let range = phrase.time_range.as_ref().unwrap();
    assert_eq!(clock.quarter_notes_at(&range.start).unwrap(), 0.0);
    assert_eq!(
        phrase
            .events
            .iter()
            .map(|note| note.start_beat)
            .collect::<Vec<_>>(),
        [3.0, 7.0]
    );
    // The short last pass ends exactly where its first note would start.
    assert_eq!(
        oc_dsl::arrangement::content_end_quarter(&score).unwrap(),
        11.0
    );
}

#[test]
fn ambiguous_symbols_and_percent_escapes_cannot_merge_instances() {
    let keys = [
        instance_key("a.b", "c"),
        instance_key("a", "b.c"),
        instance_key("a%2Eb", "c"),
    ];
    assert_eq!(keys, ["clip.a%2Eb.c", "clip.a.b%2Ec", "clip.a%252Eb.c"]);
}

#[test]
fn equal_time_order_channels_and_bend_domains_survive_preparation() {
    let doc = fixture(
        "@0 C4 q\n    @0 cc66 127\n    @0 E4 h ch=16\n    @0 cc0 4\n    @0 cc32 7\n    @0 bend 50ct\n    @0 bend raw=-2048 ch=8",
        "[0 - 4]",
    );
    let plan = doc.schedule().unwrap();
    let e = &plan.instances.values().next().unwrap().events;
    assert_eq!(
        e.iter().map(|s| s.channel).collect::<Vec<_>>(),
        [1, 1, 16, 1, 1, 1, 8]
    );
    let ClipContent::Instrument(c) = &doc.clips[0].content else {
        panic!()
    };
    for (scheduled, event) in e.iter().zip(&c.instruments[0].events) {
        assert_eq!(scheduled.event, event)
    }
    assert!(matches!(
        e[5].event.kind,
        EventKind::Controller(ControllerKind::PitchBend {
            value: PitchBendValue::Semitones { semitones: 0.5 }
        })
    ));
    assert!(matches!(
        e[6].event.kind,
        EventKind::Controller(ControllerKind::PitchBend {
            value: PitchBendValue::Raw { value: -2048 }
        })
    ));
    assert!(matches!(
        doc.lower(),
        Err(LowerError::NotYetPlayable {
            form: PlaybackGap::ControllerEvent,
            ..
        })
    ));
}

#[test]
fn expansion_bounds_reject_short_huge_repeats() {
    let doc = fixture("@0 C4 q", "[0 - 1], loop: 1000000q");
    assert!(matches!(doc.schedule(), Err(LowerError::Limit)));
    let media = "a".repeat(4096);
    let doc = parse(&format!(
        "@clip s | sample: \"{media}.wav\"\n@track t\n  clip: s [0 - 1], loop: 70000q"
    ))
    .unwrap();
    assert!(matches!(doc.schedule(), Err(LowerError::Limit)));
}

#[test]
fn a_virtual_origin_can_precede_the_project() {
    let doc = fixture("@1 D4 h", "[0 - 2], offset: 1s");
    let plan = doc.schedule().unwrap();
    let e = &plan.instances.values().next().unwrap().events[0];
    assert_eq!((e.start, e.end), (q(0), Some(q(1))));
}
#[test]
fn omitted_pedal_history_cannot_turn_into_a_plain_note() {
    for pedal in [64, 66] {
        let mut doc = fixture(
            &format!("@0 cc{pedal} 127\n    @1 A4 w"),
            "[0 - 2], offset: 2q",
        );
        assert_eq!(
            doc.schedule()
                .unwrap()
                .instances
                .values()
                .next()
                .unwrap()
                .events
                .len(),
            1
        );
        if pedal == 64 {
            let score = doc.lower().unwrap();
            let phrase = &score.tracks[0].phrases[0];
            assert_eq!(phrase.events.len(), 1);
            assert_eq!(phrase.events[0].start_beat, 0.0);
            assert_eq!(sustain_edges(&doc), [(0.0, 1, 127), (2.0, 1, 0)]);
        } else {
            assert!(matches!(
                doc.lower(),
                Err(LowerError::NotYetPlayable {
                    form: PlaybackGap::ControllerEvent,
                    ..
                })
            ));
        }
        doc.tracks[0].make_mut().muted = true;
        assert!(doc.lower().unwrap().tracks.is_empty());
        doc.tracks.clear();
        assert!(doc.lower().unwrap().tracks.is_empty());
    }
}

fn sustain_edges(doc: &Project) -> Vec<(f64, u8, u8)> {
    let score = doc.lower().unwrap();
    let track = &score.tracks[0];
    track.phrases[0]
        .controllers
        .iter()
        .map(|e| {
            (
                e.start_beat,
                e.resolved_channel(track.channel),
                e.kind.binary_sustain().unwrap(),
            )
        })
        .collect()
}

fn sustain_streams(doc: &Project) -> Vec<Vec<(f64, u8, u8)>> {
    let score = doc.lower().unwrap();
    score
        .tracks
        .iter()
        .map(|track| {
            track.phrases[0]
                .controllers
                .iter()
                .map(|e| {
                    (
                        e.start_beat,
                        e.resolved_channel(track.channel),
                        e.kind.binary_sustain().unwrap(),
                    )
                })
                .collect()
        })
        .collect()
}

#[test]
fn authored_sustain_restores_each_pass_and_cleans_only_the_last_edge() {
    let doc = fixture("@3 cc64 127\n    @0 C4 w", "[1 - 5], loop: 12q");
    assert_eq!(
        sustain_edges(&doc),
        [
            (4.0, 1, 127),
            (5.0, 1, 0),
            (8.0, 1, 127),
            (9.0, 1, 0),
            (12.0, 1, 127),
            (13.0, 1, 0)
        ]
    );
    let held = fixture(
        "@0 cc64 127\n    @1 C4 w\n    @6 cc64 0",
        "[1 - 5], offset: 2q, loop: 9q",
    );
    // Down throughout, including at both internal seams. The authored up
    // is exactly at the excluded edge. The last partial pass still lifts.
    let source = serialize_checked(&held).unwrap();
    assert_eq!(sustain_edges(&held), [(1.0, 1, 127), (10.0, 1, 0)]);
    assert_eq!(
        sustain_edges(&parse(&source).unwrap()),
        sustain_edges(&held)
    );
    assert_eq!(serialize_checked(&held).unwrap(), source);
    let extended = fixture(
        "@0 cc64 127\n    @1 C4 w\n    @6 cc64 0",
        "[1 - 6], offset: 2q",
    );
    assert_eq!(sustain_edges(&extended), [(1.0, 1, 127), (5.0, 1, 0)]);
}

#[test]
fn authored_sustain_chases_latest_time_per_channel_and_preserves_exact_entry() {
    let ordered = fixture(
        "@0 cc64 127 ch=16\n    @0 cc64 0\n    @0 C4 q ch=16",
        "[0 - 1]",
    );
    assert_eq!(
        sustain_edges(&ordered),
        [(0.0, 16, 127), (0.0, 1, 0), (1.0, 16, 0)]
    );
    let doc = fixture(
        "@3 cc64 127 ch=16\n    @1 cc64 0 ch=16\n    @4 cc64 127\n    @2 D4 w ch=16\n    @6 cc64 0",
        "[0 - 4], offset: 4q",
    );
    assert_eq!(
        sustain_edges(&doc),
        [(0.0, 1, 127), (0.0, 16, 127), (2.0, 1, 0), (4.0, 16, 0)]
    );
    let repeated = fixture("@0 cc64 127\n    @0 C4 q", "[0 - 1], loop: 2q");
    assert_eq!(
        sustain_edges(&repeated),
        [(0.0, 1, 127), (1.0, 1, 127), (2.0, 1, 0)]
    );
}

#[test]
fn linked_sampler_chases_each_placement_without_reusing_a_public_channel_override() {
    let song = |placement: &str| {
        parse(&format!(
            r#"@preset p | source: builtin, plugin: "builtin.sampler"
  params: {{sampler.sample_file: "tone.wav"}}
@clip a
  - x | preset: p, ch: 16
    @0 cc64 127 ch=1
    @1 C4 q ch=1
    @1 E4 q
    @3 cc64 127
@track later
  clip: a {placement}
@track earlier
  clip: a [0 - 4], loop: 6q"#
        ))
        .unwrap()
    };
    let doc = song("[8 - 10], offset: 1q");
    let source = serialize_checked(&doc).unwrap();
    let later = doc.tracks[0].placements[0].id;
    let earlier = doc.tracks[1].placements[0].id;
    let score = doc.lower().unwrap();
    let track = |placement| {
        let name = performance_key("a", "x", placement);
        score
            .tracks
            .iter()
            .find(|track| track.name == name)
            .unwrap()
    };
    let edges = |placement| -> Vec<(f64, u8, u8)> {
        let track = track(placement);
        track.phrases[0]
            .controllers
            .iter()
            .map(|e| {
                (
                    e.start_beat,
                    e.resolved_channel(track.channel),
                    e.kind.binary_sustain().unwrap(),
                )
            })
            .collect()
    };
    assert_eq!(edges(later), [(8.0, 1, 127), (10.0, 1, 0)]);
    assert_eq!(
        edges(earlier),
        [
            (0.0, 1, 127),
            (3.0, 16, 127),
            (4.0, 1, 127),
            (4.0, 16, 0),
            (6.0, 1, 0),
        ]
    );
    assert_eq!(
        sustain_streams(&doc),
        sustain_streams(&parse(&source).unwrap())
    );
    assert_eq!(track(later).channel, Some(16));
    let channels = |placement| {
        track(placement).phrases[0]
            .events
            .iter()
            .map(|e| e.channel)
            .collect::<Vec<_>>()
    };
    assert_eq!(channels(later), [Some(1), None]);
    assert_eq!(channels(earlier), [Some(1), None, Some(1), None]);
    assert_eq!(serialize_checked(&doc).unwrap(), source);
    // An overlapping later placement is a separate performance. It no longer
    // claims the earlier placement's sampler receiver or pedal history.
    for placement in ["[5 - 8]", "[6 - 8]"] {
        assert!(song(placement).lower().is_ok(), "{placement}");
    }
}

#[test]
fn authored_sustain_refuses_unowned_or_unrepresentable_controls() {
    for (events, placement) in [
        ("@0 cc64 100\n    @0 C4 q", "[0 - 2]"),
        ("@0 cc64 127\n    @3 cc66 127\n    @0 C4 q", "[0 - 2]"),
        ("@0 cc64 127\n    @0 cc64 0\n    @0 C4 q", "[0 - 2]"),
        ("@1 C4 q\n    @1 cc64 127", "[0 - 2]"),
    ] {
        assert!(
            matches!(
                fixture(events, placement).lower(),
                Err(LowerError::NotYetPlayable {
                    form: PlaybackGap::ControllerEvent,
                    ..
                })
            ),
            "{events}"
        );
    }
    let hosted = parse("@preset p | source: clap, plugin: \"instrument\"\n@clip a\n  - x | preset: p\n    @0 cc64 127\n    @0 C4 q\n@track t\n  clip: a [0 - 1]").unwrap();
    assert!(matches!(
        hosted.lower(),
        Err(LowerError::NotYetPlayable {
            form: PlaybackGap::ControllerEvent,
            ..
        })
    ));
    // Customized OpenSynth and SoundFont presets support binary CC64 sustain.
    let custom_synth = parse(
        "@preset p | source: builtin, plugin: \"builtin.open_synth\"\n  params: {osc.a.waveform: 1, amp.release: 0.25}\n@clip a\n  - x | preset: p\n    @0 cc64 127\n    @0 C4 q\n@track t\n  clip: a [0 - 1]",
    )
    .unwrap();
    assert_eq!(sustain_edges(&custom_synth), [(0.0, 1, 127), (1.0, 1, 0)]);
    let soundfont = parse(
        "@preset p | source: soundfont, file: \"piano.sf2\", program: 0\n@clip a\n  - x | preset: p\n    @0 cc64 127\n    @0 C4 q\n@track t\n  clip: a [0 - 1]",
    )
    .unwrap();
    assert_eq!(sustain_edges(&soundfont), [(0.0, 1, 127), (1.0, 1, 0)]);
}

#[test]
fn hosted_extra_outputs_keep_their_source_and_exclude_implicit_main() {
    let doc = parse(
        r#"@preset p | source: clap, plugin: "instrument"
@bus room
@clip a
  - x | preset: p
    @0 C4 q
  - x.out2 | routes: [room]
  - x.out3 | routes: [master]
@track row
  clip: a [0 - 1]"#,
    )
    .unwrap();
    let score = doc.lower().unwrap();
    let t = &score.tracks[0];
    let sources = t
        .mix
        .sends
        .iter()
        .map(|s| s.source.as_ref().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        sources
            .iter()
            .map(|s| (s.owner.as_str(), s.output))
            .collect::<Vec<_>>(),
        [
            (score.tracks[0].name.as_str(), 2),
            (score.tracks[0].name.as_str(), 3)
        ]
    );
    assert!(
        score
            .buses
            .iter()
            .any(|b| Some(&b.name) == t.mix.output.as_ref() && b.mute)
    );
}

#[test]
fn unknown_routes_and_invalid_detectors_never_fall_through() {
    let doc = fixture("@0 A4 q", "[0 - 1]");
    for route in [
        "missing",
        "bus(room).fx1.sidechain1",
        "bus(room).fx1.sidechain2",
    ] {
        let text = serialize(&doc).replace("preset: p", &format!("preset: p, routes: [{route}]"));
        let doc = parse(&format!(
            "{text}\n@bus room\n  effects:\n    - gain: factor=1"
        ))
        .unwrap();
        assert!(matches!(
            doc.lower(),
            Err(LowerError::UnknownBus(_)
                | LowerError::NotYetPlayable {
                    form: PlaybackGap::SidechainSend,
                    ..
                })
        ));
    }
}
#[test]
fn local_automation_is_an_authored_switch_including_muted_bindings() {
    let doc = parse(
        r#"@preset p | source: builtin, plugin: "builtin.open_synth"
@clip a
  - x | preset: p
    @0 C4 q
  - y | preset: p
    @0 E4 q
@clip shared | automation: preset(p).filter.cutoff, hold
  @0 200Hz
  @1 300Hz
@clip local | automation: clip(a).x.amp.sustain, hold
  @1 50%
@track row
  clip: a [0 - 4]
  clip: shared [0 - 1]
  clip: local [2 - 3], mute"#,
    )
    .unwrap();
    let score = doc.lower().unwrap();
    assert_eq!(score.tracks[0].automation_count(), 0);
    let lane = score.tracks[1].automation_lane(0).unwrap();
    assert_eq!(
        oc_dsl::automation::decode_plugin_automation_param(&lane.param).as_deref(),
        Some("filter.cutoff")
    );
    assert_eq!(
        lane.time_range
            .as_ref()
            .unwrap()
            .end
            .exact()
            .unwrap()
            .musical,
        q(4)
    );
}

fn bus_lane(options: &str, ranges: &str) -> Project {
    parse(&format!("@bus b\n  effects:\n    - amp | gain: factor=1\n@clip a | automation: bus(b).fx(amp).factor{options}\n  @0 0.2\n  @1 0.7\n@track row\n  clip: a {ranges}")).unwrap()
}

#[test]
fn overlap_reports_both_writers_and_lfo_settings_never_disappear() {
    let doc = bus_lane("", "[0 - 3]\n  clip: a [1 - 2]");
    let p = &doc.tracks[0].placements;
    assert!(
        matches!(doc.lower(),Err(LowerError::Overlap{first,second,..}) if first==p[0].id&&second==p[1].id)
    );
    for (option, expected) in [
        ("clock: free", PlaybackGap::LfoClock),
        ("retrigger: note", PlaybackGap::LfoRetrigger),
        ("random: occurrence, seed: 42", PlaybackGap::LfoRandom),
    ] {
        let doc = bus_lane(&format!(", mode: lfo, rate: 2Hz, {option}"), "[0 - 1]");
        assert!(matches!(
            doc.lower(),
            Err(LowerError::NotYetPlayable { form, .. }) if form == expected
        ));
    }
    let doc = bus_lane(", mode: lfo, period: h", "[0 - 4], x3");
    let score = doc.lower().unwrap();
    assert_eq!(score.buses[0].automation.len(), 1);
    let lane = &score.buses[0].automation[0];
    assert_eq!(lane.lfo.speed.cycle_quarters(), Some(2.0));
    assert_eq!(
        lane.time_range
            .as_ref()
            .unwrap()
            .end
            .exact()
            .unwrap()
            .musical,
        q(12)
    );
}

#[test]
fn gain_and_extended_hold_project_to_the_receiver_and_stop_at_takeover() {
    let doc=parse("@bus b\n@clip a | automation: bus(b).vol, hold\n  @0 50%\n  @1 25%\n@track row\n  clip: a [0 - 1]\n  clip: a [3 - 4]").unwrap();
    let score = doc.lower().unwrap();
    assert!(score.tracks.is_empty());
    let clips = &score.buses[0].gain_automation;
    assert_eq!(clips.len(), 2);
    assert_eq!(clips[0].time_range.end.exact().unwrap().musical, q(3));
    assert_eq!(clips[0].points[1].value.as_f64(), Some(0.25));
}
#[test]
fn pad_maps_use_the_preset_and_reject_missing_hits() {
    let score = |hit: &str| {
        parse(&format!("@kit k\n  pad tap | note: A3\n  layer tap | low: 1, high: 120, sample: \"a.wav\"\n@clip a\n  - x | preset: k\n    @0 {hit} q\n@track row\n  clip: a [0 - 1]")).unwrap().lower()
    };
    let out = score("tap").unwrap();
    assert_eq!(out.tracks[0].channel, Some(1));
    assert_eq!(out.tracks[0].phrases[0].events[0].pitch.to_midi(), 57);
    assert!(matches!(
        score("snare"),
        Err(LowerError::NotYetPlayable {
            form: PlaybackGap::ClipSource,
            ..
        })
    ));
}

#[test]
fn sample_lowering_refuses_out_of_range_effective_stretch() {
    let lower = |settings: &str| {
        parse(&format!(
            "@project\n  tempo: 120\n@clip beat | sample: \"beat.wav\", {settings}\n@track row\n  clip: beat [0 - 2]"
        ))
        .unwrap()
        .lower()
    };
    for settings in [
        "stretch: 0.5, speed: 4",
        "stretch: 0.5, speed: 4, keep_pitch: false, pitch: 12st",
        "speed: 4, tempo_follow: true, source_tempo: 60",
    ] {
        let err = lower(settings).unwrap_err();
        assert!(matches!(
            err,
            LowerError::NotYetPlayable {
                form: PlaybackGap::ClipSource,
                ..
            }
        ));
        assert!(
            err.to_string()
                .contains("stretch ratio 0.1250 is outside 0.25..=4")
        );
    }
    for settings in [
        "stretch: 0.5, speed: 2",
        "stretch: 0.5, speed: 4, bypass_processing: true",
        // Musical pitch compensation at normal render rates restores 0.25.
        "stretch: 0.5, speed: 4, pitch: 12st",
    ] {
        assert!(lower(settings).is_ok(), "{settings}");
    }
}

#[test]
fn repeated_audio_uses_the_integrated_media_offset_and_only_outer_fades() {
    let doc=parse("@project\n  tempo: 120\n    @2 60\n@clip a | sample: \"media.wav\", gain: -1dB\n@track row\n  clip: a [2 - 4], x2, offset: q, trim: -2dB, fade_in: q, fade_out: q").unwrap();
    let score = doc.lower().unwrap();
    let clips = score.audio_clips();
    assert_eq!(clips.len(), 2);
    assert_eq!(
        (clips[0].offset_seconds, clips[1].offset_seconds),
        (0.5, 1.0)
    );
    assert_eq!(
        (clips[0].fade_in_seconds, clips[1].fade_out_seconds),
        (1.0, 1.0)
    );
    assert_eq!(
        (clips[0].fade_out_seconds, clips[1].fade_in_seconds),
        (0.0, 0.0)
    );
    assert_eq!(clips[1].gain_db, -3.0);
    let transformed =
        parse("@clip a | sample: \"a.wav\", tempo_follow: true\n\n@track row\n  clip: a [0 - 2]")
            .unwrap();
    assert!(matches!(
        transformed.lower(),
        Err(LowerError::NotYetPlayable {
            form: PlaybackGap::ClipSource,
            ..
        })
    ));
}

#[test]
fn authored_sample_crop_and_direction_precede_processed_offsets() {
    use oc_dsl::ast::StretchMode;
    let source = r#"@project
  tempo: 120
@clip a | sample: "a.wav", source_range: [1s - 5s], reverse: true, speed: 2, gain: -3dB, invert: true
@track row
  clip: a [1q - 2q], offset: 250ms, trim: -2dB, x2"#;
    let doc = parse(source).unwrap();
    assert_eq!(doc.clips[0].extent().unwrap(), Extent::Seconds(q(2)));
    let score = doc.lower().unwrap();
    assert_eq!(score.audio_clips().len(), 2);
    for clip in score.audio_clips() {
        let slice = clip.source_slice.unwrap();
        assert!(slice.reverse && !clip.reverse);
        let range = slice.range.unwrap();
        assert_eq!((range.start.to_f64(), range.end.to_f64()), (1.0, 5.0));
        assert_eq!((clip.offset_seconds, clip.stretch), (0.25, 0.5));
        assert_eq!(clip.stretch_mode, StretchMode::Musical);
        assert!(clip.invert);
        assert_eq!(clip.gain_db, -5.0);
    }
    let bypass = parse(&source.replace("speed: 2", "speed: 2, bypass_processing: true")).unwrap();
    assert_eq!(bypass.clips[0].extent().unwrap(), Extent::Seconds(q(4)));
    let score = bypass.lower().unwrap();
    let clip = score.audio_clip(0).unwrap();
    let slice = clip.source_slice.unwrap();
    assert!(slice.range.is_some() && !slice.reverse);
    assert!(!clip.invert && clip.bypass_processing);
    assert_eq!((clip.offset_seconds, clip.gain_db), (0.25, -2.0));
}

#[test]
fn continuous_pitch_ramp_lowers_with_curves_reset_and_range_validation() {
    let text = r#"@preset p | source: builtin, plugin: "builtin.open_synth"
@clip tone
  - x | preset: p
    @0 C4 w
@clip a | automation: clip(tone).x.pitch_bend
  @0 1st curve=linear
  @1 2st
@track t
  clip: tone [0 - 4]
  clip: a [1 - 2]"#;
    let score = parse(text).unwrap().lower().unwrap();
    let bend_lanes: Vec<_> = score.tracks[0]
        .automation()
        .filter(|lane| oc_dsl::automation::is_pitch_bend_lane(&lane.param))
        .collect();
    assert_eq!(
        bend_lanes.len(),
        2,
        "non-hold pitch ramp must emit its scoped ramp lane plus a 0ct reset lane"
    );
    assert_eq!(bend_lanes[0].points.len(), 2);
    assert_eq!(bend_lanes[0].points[0].curve, oc_dsl::ast::Curve::Linear);
    assert_eq!(bend_lanes[1].points.len(), 1);
    assert_eq!(
        bend_lanes[1].points[0].value,
        oc_dsl::ast::ParamValue::Cents(0.0)
    );

    // Wide ramp within explicit bend_range lowers cleanly; exceeding default ±2st
    // still reports BendRange rather than refusing ramps categorically.
    let wide = "@preset p | source: builtin, plugin: \"builtin.open_synth\", bend_range: 12\n@clip tone\n  - x | preset: p\n    @0 B5 12q\n@clip bend | automation: clip(tone).x.pitch_bend\n  @0 -18ct curve=linear\n  @12 499ct\n@track t\n  clip: tone [0 - 12]\n  clip: bend [0 - 12]";
    parse(wide).unwrap().lower().unwrap();
    let default_range = wide.replace(", bend_range: 12", "");
    assert!(matches!(
        parse(&default_range).unwrap().lower(),
        Err(LowerError::NotYetPlayable {
            form: PlaybackGap::BendRange,
            ..
        })
    ));

    // MPE combined note + continuous ramp range check catches mid-ramp overflow.
    let mpe_overflow = "@preset p | source: builtin, plugin: \"builtin.open_synth\"\n@clip a\n  - x | preset: p\n    @1 A4 h bend=50ct\n@clip ramp | automation: clip(a).x.pitch_bend\n  @0 0st curve=linear\n  @4 2st\n@track t\n  clip: a [0 - 4]\n  clip: ramp [0 - 4]";
    let zone = oc_dsl::ast::MpeConfig {
        lower: Some(oc_dsl::ast::MpeMemberRange { first: 2, last: 3 }),
        upper: None,
        bend_range: Some(2.0),
    };
    // At t=3 (note end), ramp reaches 1.5st; +0.5st note bend = 2.0st (fits).
    parse(mpe_overflow)
        .unwrap()
        .lower_with_mpe(Some(zone))
        .unwrap();
    // With bend=75ct, at t=3 combined = 2.25st > 2.0st -> BendRange.
    assert!(matches!(
        parse(&mpe_overflow.replace("bend=50ct", "bend=75ct"))
            .unwrap()
            .lower_with_mpe(Some(zone)),
        Err(LowerError::NotYetPlayable {
            form: PlaybackGap::BendRange,
            ..
        })
    ));
}

#[test]
fn unresolved_symbols_cannot_become_bound_by_renaming_or_copying() {
    use oc_dsl::authored::ops::*;
    let p=parse("@preset p | source: builtin\n@clip a\n  - x | preset: p\n    @0 C4 q\n  - y | preset: other\n    @0 D4 q\n@track row\n  clip: a [0 - 1]\n  clip: absent [2 - 3]").unwrap();
    let ClipContent::Instrument(c) = &p.clips[0].content else {
        panic!()
    };
    let edits = [
        Edit::MakeClipUnique {
            id: p.tracks[0].placements[0].id,
            name: "absent".into(),
        },
        Edit::MakePresetUnique {
            id: c.instruments[0].id,
            name: "other".into(),
            copy_automation: false,
        },
        Edit::Rename {
            target: Target::Definition(Definition::Preset(p.presets[0].id)),
            name: "other".into(),
        },
    ];
    let mut editor = Editor::new(p.clone(), 3).unwrap();
    for edit in edits {
        let mut g = editor.begin();
        g.push(edit).unwrap();
        assert_eq!(
            editor.commit(g),
            Err(EditError::Rename(RenameError::Duplicate))
        );
        assert_eq!(editor.project(), &p);
        assert_eq!(editor.undo_len(), 0);
    }
}

#[test]
fn separate_placements_own_independent_instrument_instances() {
    let doc = fixture("@0 A4 h", "[0 - 2]\n  clip: a [1 - 3]");
    let plan = doc.schedule().unwrap();
    assert_eq!(plan.instances.len(), 2);
    let ids: std::collections::BTreeSet<_> = plan.instances.values().map(|i| i.id).collect();
    assert_eq!(ids.len(), 2);
    let score = doc.lower().unwrap();
    assert_eq!(score.tracks.len(), 2);
    for track in &score.tracks {
        assert_eq!(track.phrases[0].events.len(), 1);
        assert!(track.phrases[0].events[0].pitch.checked_to_midi() == Some(69));
    }
    // A channel and key pair inside one performance still owns one release
    // destination; the split above is across performances, not channels.
    let channels = fixture("@0 A4 h ch=1\n    @1 A4 h ch=3", "[0 - 3]");
    assert_eq!(channels.lower().unwrap().tracks.len(), 1);
    let mpe = oc_dsl::ast::MpeConfig {
        lower: Some(oc_dsl::ast::MpeMemberRange { first: 2, last: 3 }),
        ..Default::default()
    };
    assert_eq!(doc.lower_with_mpe(Some(mpe)).unwrap().tracks.len(), 2);
}

#[test]
fn repeated_passes_stay_on_one_performance() {
    let doc = fixture("@0 C4 q", "[0 - 2], loop: 4q");
    let plan = doc.schedule().unwrap();
    assert_eq!(plan.instances.len(), 1);
    let instance = plan.instances.values().next().unwrap();
    assert_eq!(instance.events.len(), 2);
    assert_eq!(
        instance
            .events
            .iter()
            .map(|event| event.pass)
            .collect::<Vec<_>>(),
        [0, 1]
    );
    let score = doc.lower().unwrap();
    assert_eq!(score.tracks.len(), 1);
    assert_eq!(score.presets.len(), 1);
    assert_eq!(score.tracks[0].phrases[0].events.len(), 2);
}

#[test]
fn separate_controlled_placements_keep_independent_sustain_streams() {
    let doc = fixture(
        "@0 cc64 127\n    @1 C4 q",
        "[3 - 5], offset: 1q, loop: 5q\n  clip: a [0 - 2], offset: 1q",
    );
    let mut streams = sustain_streams(&doc);
    streams.sort_by(|a, b| a[0].0.total_cmp(&b[0].0));
    assert_eq!(
        streams,
        [
            vec![(0.0, 1, 127), (2.0, 1, 0)],
            vec![(3.0, 1, 127), (8.0, 1, 0)]
        ]
    );
    // The refusal remains for a receiver whose controller behavior is not
    // representable, not because another placement uses the same clip.
    let hosted = parse("@preset p | source: clap, plugin: \"instrument\"\n@clip a\n  - x | preset: p\n    @0 cc64 127\n    @0 C4 q\n@track t\n  clip: a [0 - 1]\n  clip: a [3 - 4]").unwrap();
    assert!(matches!(
        hosted.lower(),
        Err(LowerError::NotYetPlayable {
            form: PlaybackGap::ControllerEvent,
            ..
        })
    ));
}

#[test]
fn disconnected_voice_keeps_its_schedule_and_automation_but_emits_no_notes() {
    let source = r#"@preset p | source: clap, plugin: "instrument"
@clip a
  - x | preset: p, routes: []
    @0 A4 h
    @1 A4 h
  - y | preset: p
    @0 E4 q
@clip env | automation: clip(a).x.mix.vol
  @0 25%
  @3 100%
@track t
  clip: a [0 - 3]
  clip: env [0 - 3]"#;
    let doc = parse(source).unwrap();
    let before = serialize(&doc);
    let score = doc.lower().unwrap();
    let silent = &score.tracks[0];
    assert_eq!(
        silent.name,
        performance_key("a", "x", doc.tracks[0].placements[0].id)
    );
    assert!(silent.phrases[0].events.is_empty());
    assert_eq!(silent.gain_automation.len(), 1);
    assert!(silent.mix.sends.is_empty());
    assert!(
        score
            .buses
            .iter()
            .any(|b| Some(&b.name) == silent.mix.output.as_ref() && b.mute)
    );
    assert_eq!(score.tracks[1].phrases[0].events.len(), 1);
    assert_eq!(
        doc.schedule()
            .unwrap()
            .instances
            .values()
            .next()
            .unwrap()
            .events
            .len(),
        2
    );
    assert_eq!(serialize(&doc), before);
    assert!(matches!(
        doc.lower_for(ScorePurpose::FullPerformance),
        Err(LowerError::NotYetPlayable {
            form: PlaybackGap::OverlappingKey,
            ..
        })
    ));

    let single = source.replace("    @1 A4 h\n", "");
    let disconnected = parse(&single).unwrap();
    assert!(
        disconnected.lower().unwrap().tracks[0].phrases[0]
            .events
            .is_empty()
    );
    let reconnected = parse(&single.replace("routes: []", "routes: [master]")).unwrap();
    assert_eq!(
        reconnected.lower().unwrap().tracks[0].phrases[0]
            .events
            .len(),
        1
    );
}

#[test]
fn every_selected_output_must_be_disconnected_to_prune_an_instrument() {
    let project = |main: &str, outputs: &str| {
        parse(&format!(
            r#"@preset p | source: clap, plugin: "instrument"
@bus glue
  effects:
    - compression: ratio=4:1
@clip a
  - x | preset: p{main}
    @0 A4 h
    @1 A4 h{outputs}
@track t
  clip: a [0 - 3]"#
        ))
        .unwrap()
    };
    let off = ", routes: []";
    let aux_off = "\n  - x.out2 | routes: []";
    for main in ["", off] {
        let score = project(main, aux_off).lower().unwrap();
        let track = &score.tracks[0];
        assert!(track.phrases[0].events.is_empty());
        assert!(
            score
                .buses
                .iter()
                .any(|b| Some(&b.name) == track.mix.output.as_ref() && b.mute)
        );
    }
    for (main, outputs) in [
        ("", ""),
        (", routes: [master]", ""),
        (", routes: [glue.fx1.sidechain1]", ""),
        (", vol: 0%", ""),
        (", vol: -1dB", aux_off),
        (off, "\n  - x.out2 | vol: -1dB"),
        (
            off,
            "\n  - x.out2 | routes: []\n  - x.out3 | routes: [glue]",
        ),
    ] {
        assert!(
            matches!(
                project(main, outputs).lower(),
                Err(LowerError::NotYetPlayable {
                    form: PlaybackGap::OverlappingKey,
                    ..
                })
            ),
            "{main}{outputs}"
        );
    }
}

#[test]
fn wheel_range_and_ownership_are_checked_before_publication() {
    for (events, expected) in [
        ("@0 A4 q bend=6st", PlaybackGap::BendRange),
        ("@0 A4 q bend=-250ct ch=3", PlaybackGap::BendRange),
        ("@0 A4 h bend=1st\n    @1 C4 h", PlaybackGap::WheelOwnership),
        (
            "@0 D4 h\n    @1 E4 q bend=1st ch=1",
            PlaybackGap::WheelOwnership,
        ),
    ] {
        let doc = fixture(events, "[0 - 3]");
        assert!(
            matches!(doc.lower(), Err(LowerError::NotYetPlayable { form,.. }) if form==expected),
            "{events}"
        );
    }
    fixture("@0 A4 h bend=1st\n    @1 C4 h ch=2", "[0 - 3]")
        .lower()
        .unwrap();
}

#[test]
fn held_wheel_uses_combined_member_range_and_respects_direct_notes() {
    let doc = |events: &str| {
        parse(&format!("@preset p | source: builtin, plugin: \"builtin.open_synth\"\n@clip a\n  - x | preset: p\n    {events}\n@clip lane | automation: clip(a).x.pitch_bend, hold\n  @0 1st curve=stairs\n  @2 2st\n@track t\n  clip: a [0 - 4]\n  clip: lane [0 - 2]")).unwrap()
    };
    let zone = oc_dsl::ast::MpeConfig {
        lower: Some(oc_dsl::ast::MpeMemberRange { first: 2, last: 3 }),
        upper: None,
        bend_range: Some(2.),
    };
    assert!(matches!(
        doc("@1 A4 h bend=50ct").lower_with_mpe(Some(zone)),
        Err(LowerError::NotYetPlayable {
            form: PlaybackGap::BendRange,
            ..
        })
    ));
    assert!(matches!(
        doc("@2 A4 q bend=25ct").lower_with_mpe(Some(zone)),
        Err(LowerError::NotYetPlayable {
            form: PlaybackGap::BendRange,
            ..
        })
    ));
    assert!(matches!(
        doc("@1 A4 h bend=50ct").lower(),
        Err(LowerError::NotYetPlayable {
            form: PlaybackGap::WheelOwnership,
            ..
        })
    ));
    for events in ["@1 A4 h bend=50ct ch=1", "@0 C4 w\n    @1 D4 q ch=2"] {
        assert!(matches!(
            doc(events).lower_with_mpe(Some(zone)),
            Err(LowerError::NotYetPlayable {
                form: PlaybackGap::WheelOwnership,
                ..
            })
        ));
    }
    let one = oc_dsl::ast::MpeConfig {
        lower: Some(oc_dsl::ast::MpeMemberRange { first: 2, last: 2 }),
        ..zone
    };
    assert!(matches!(
        doc("@0 C4 h bend=25ct\n    @1 D4 q").lower_with_mpe(Some(one)),
        Err(LowerError::NotYetPlayable {
            form: PlaybackGap::WheelOwnership,
            ..
        })
    ));
    doc("@1 A4 h bend=1st ch=7").lower().unwrap();
    doc("@1 A4 h bend=1st ch=7")
        .lower_with_mpe(Some(zone))
        .unwrap();
}

#[test]
fn gain_binding_distinguishes_instrument_bus_and_insert_stages() {
    for fx in ["", "  effects:\n    - gain: factor=0.5\n"] {
        let doc=parse(&format!("@bus \"clip.a.x\"\n@preset p | source: builtin, plugin: \"builtin.open_synth\"\n{fx}@clip a\n  - x | preset: p\n    @0 C4 q\n@clip env | automation: clip(a).x.mix.vol\n  @0 25%\n  @1 25%\n@track t\n  clip: a [0 - 1]\n  clip: env [0 - 1]")).unwrap();
        let score = doc.lower().unwrap();
        let bus = score.buses.iter().find(|b| b.name == "clip.a.x").unwrap();
        assert!(bus.gain_automation.is_empty());
        assert_eq!(
            score.tracks[0].gain_automation.len(),
            usize::from(fx.is_empty())
        );
        assert_eq!(
            score
                .buses
                .iter()
                .map(|b| b.gain_automation.len())
                .sum::<usize>(),
            usize::from(!fx.is_empty())
        );
    }
}

#[test]
fn repeated_effect_lanes_stop_before_score_validation() {
    let doc = bus_lane("", "[0 - 1], x100000");
    assert!(matches!(doc.schedule(), Err(LowerError::Limit)));
    let doc = bus_lane("", "[0 - 1], x400\n  clip: a [400 - 401], x400");
    assert!(matches!(doc.lower(), Err(LowerError::Limit)));
}

#[test]
fn dormant_receivers_still_require_a_valid_slot_and_scope() {
    for (target, scope) in [
        ("clip(absent).x.out(main).fx1.sidechain1", ""),
        ("clip(a).wrong.out(main).fx1.sidechain1", ""),
        ("clip(a).x.out(out2).fx1.sidechain1", ""),
        ("clip(a).x.out(main).fx2.sidechain1", ""),
        ("clip(a).x.out(main).fx1.sidechain2", ""),
        (
            "clip(a).x.out(main).fx1.sidechain1",
            ": {scope: placement(missing)}",
        ),
    ] {
        let doc = parse(&format!(
            r#"@preset p | source: builtin, plugin: "builtin.open_synth"
  effects:
    - compression: ratio=4:1
@clip a
  - x | preset: p
    @0 C4 q
@bus b | routes: [{target}{scope}]
@track t
  clip: a [0 - 1], name: one, mute"#
        ))
        .unwrap();
        assert!(
            matches!(doc.lower(), Err(LowerError::NotYetPlayable { .. })),
            "{target}{scope}"
        );
    }
}

#[test]
fn db_fader_anchors_interpolate_as_linear_amplitude() {
    let score=parse("@project\n  tempo: 120\n@bus b\n@clip a | automation: bus(b).vol\n  @0 -12dB\n  @2 0dB\n@track t\n  clip: a [0 - 2]").unwrap().lower().unwrap();
    let clock = oc_dsl::timing::ProjectClock::new(&score.properties).unwrap();
    let curve = oc_dsl::gain_automation::compile_segments(
        &score.buses[0].gain_automation[0],
        &clock,
        48000,
    )
    .unwrap();
    let expected = (10f64.powf(-12. / 20.) + 1.) * 0.5;
    assert!((curve.envelope_value(24000.).unwrap() - expected).abs() < 1e-6);
}

#[test]
fn same_named_inserts_bind_their_own_detector_and_automation() {
    let score = parse(
        r#"@preset p | source: builtin, plugin: "builtin.open_synth"
  effects:
    - duck | compression: ratio=4:1
@bus "clip.a.x"
  effects:
    - duck | compression: ratio=4:1
@bus key | routes: [clip(a).x.out(main).fx(duck).sidechain1]
@clip a
  - x | preset: p
    @0 C4 q
@clip env | automation: clip(a).x.out(main).fx(duck).threshold
  @0 -20dB
  @1 -10dB
@track t
  clip: a [0 - 1]
  clip: env [0 - 1]"#,
    )
    .unwrap()
    .lower()
    .unwrap();
    let bus = score.buses.iter().find(|b| b.name == "clip.a.x").unwrap();
    assert!(bus.automation.is_empty() && bus.effects[0].sidechain_source.is_none());
    let insert = score
        .buses
        .iter()
        .find(|b| Some(&b.name) == score.tracks[0].mix.output.as_ref())
        .unwrap();
    assert_eq!(insert.automation.len(), 1);
    assert!(insert.effects[0].sidechain_source.is_some());
}

#[test]
fn master_notes_must_not_compete_with_their_zone_members() {
    use oc_dsl::ast::{MpeConfig, MpeMemberRange};
    for (master, member, lower) in [(1, 2, true), (16, 15, false)] {
        let range = MpeMemberRange {
            first: member,
            last: member,
        };
        let zone = MpeConfig {
            lower: lower.then_some(range),
            upper: (!lower).then_some(range),
            bend_range: None,
        };
        for (other, reason) in [
            ("A4 h", PlaybackGap::OverlappingKey),
            ("C4 h bend=1st", PlaybackGap::WheelOwnership),
        ] {
            for (a, b) in [(0, 1), (1, 0)] {
                let doc = fixture(
                    &format!("@{a} A4 h ch={master}\n    @{b} {other} ch={member}"),
                    "[0 - 3]",
                );
                doc.lower().unwrap();
                assert!(
                    matches!(doc.lower_with_mpe(Some(zone)),Err(LowerError::NotYetPlayable{form,..}) if form==reason)
                );
            }
        }
        fixture(
            &format!("@0 A4 q ch={master}\n    @1 A4 h ch={member}"),
            "[0 - 3]",
        )
        .lower_with_mpe(Some(zone))
        .unwrap();
        fixture(
            &format!("@0 A4 h ch={master}\n    @1 C4 h ch={member}"),
            "[0 - 3]",
        )
        .lower_with_mpe(Some(zone))
        .unwrap();
    }
}

#[test]
fn patch_dimensions_and_unreachable_automation_values_fail_before_render() {
    for (name, base, point) in [
        ("amp.attack", "1Hz", "1s"),
        ("amp.attack", "1s", "1Hz"),
        ("lfo.rate", "1Hz", "0.005Hz"),
        ("lfo.rate", "0.005Hz", "1Hz"),
    ] {
        let doc=parse(&format!("@preset p | source: builtin, plugin: \"builtin.open_synth\"\n  params: {{{name}: {base}}}\n@clip a\n  - x | preset: p\n    @0 A4 w\n@clip env | automation: clip(a).x.{name}\n  @0 {point}\n  @1 {point}\n@track t\n  clip: a [0 - 4]\n  clip: env [0 - 2]")).unwrap();
        assert!(
            matches!(
                doc.lower(),
                Err(LowerError::NotYetPlayable {
                    form: PlaybackGap::ParameterValue,
                    ..
                })
            ),
            "{name} {base} {point}"
        );
    }
    // The static patch can express sub-floor rates without a normalized write.
    let doc=parse("@preset p | source: builtin, plugin: \"builtin.open_synth\"\n  params: {lfo.rate: 0.005Hz}\n@clip a\n  - x | preset: p\n    @0 A4 q\n@track t\n  clip: a [0 - 1]").unwrap();
    assert_eq!(
        doc.lower().unwrap().presets[0].params[0].1.as_f64(),
        Some(0.005)
    );
}

#[test]
fn hosted_detector_feeds_sum_only_within_one_selected_native_port() {
    let source = r#"@bus duck
  effects:
    - plugin("clap:org.opencompose.test"): mix=100%
@bus kick | routes: [duck.fx1.sidechain2]
@bus snare | routes: [duck.fx1.sidechain2]
"#;
    let score = parse(source).unwrap().lower().unwrap();
    let effect = score
        .buses
        .iter()
        .flat_map(|b| &b.effects)
        .find(|e| matches!(e.effect_type, oc_dsl::ast::EffectType::Plugin(_)))
        .unwrap();
    assert!(effect.sidechain_source.is_some());
    assert_eq!(
        effect.params,
        [
            ("mix".into(), oc_dsl::ast::ParamValue::Percentage(100.0)),
            (
                "sidechain_input".into(),
                oc_dsl::ast::ParamValue::Number(1.0)
            )
        ]
    );
    let split = source.replacen("sidechain2", "sidechain1", 1);
    assert!(parse(&split).unwrap().lower().is_err());
}

#[test]
fn authored_vocal_decisions_bind_to_the_emitted_sample_and_reference() {
    use oc_dsl::ast::{VocalSnapPolicy, VocalTarget, VocalVibratoMode};

    let doc = parse(
        r#"@project
  key: D minor
@clip "guide.one" | sample: "guide.wav"
@clip lead | sample: "lead.wav"
  tune: | scale: inherit, snap: reference, reference: "guide.one", cap: 50ct, window: 32ct, max_move: 90ms, amount: 70%, retune: 40ms, formant: 15ct, vibrato: scale
    @0.480s +2st amount=65% retune=10ms formant=-20ct start=-30ms length=1.08 vibrato=flatten
    @2s bypass=true
  harmony: | interval: 2, vol: 50%, pan: -0.35
@track voices
  clip: lead [1q - 9q]
  clip: "guide.one" [1q - 9q]
"#,
    )
    .unwrap();
    let score = doc.lower().unwrap();
    let clips = score.audio_clips();
    let lead = clips.iter().find(|clip| clip.file == "lead.wav").unwrap();
    let guide = clips.iter().find(|clip| clip.file == "guide.wav").unwrap();
    let [tune] = score.properties.vocal_tunes.as_slice() else {
        panic!("expected one tuned playback window");
    };
    assert_eq!(tune.clip.as_deref(), Some(lead.name.as_str()));
    assert_eq!(tune.reference.as_deref(), Some(guide.name.as_str()));
    assert_eq!(tune.scale, None);
    assert_eq!(tune.snap, VocalSnapPolicy::Reference);
    assert_eq!(tune.snap_cap_cents, 50.0);
    assert_eq!(tune.snap_window_cents, 32.0);
    assert_eq!(tune.max_move_seconds, 0.09);
    assert_eq!(tune.amount, 70.0);
    assert_eq!(tune.retune_seconds, 0.04);
    assert_eq!(tune.formant_cents, 15.0);
    assert_eq!(tune.vibrato, VocalVibratoMode::Scale);
    let [first, second] = tune.notes.as_slice() else {
        panic!("expected two sparse decisions");
    };
    assert_eq!(first.at, 0.480);
    assert!(first.authored_position.is_some());
    assert_eq!(first.target, Some(VocalTarget::Semitones(2.0)));
    assert_eq!(first.amount, Some(65.0));
    assert_eq!(first.retune_seconds, Some(0.01));
    assert_eq!(first.formant_cents, Some(-20.0));
    assert_eq!(first.start_seconds, Some(-0.03));
    assert_eq!(first.length, Some(1.08));
    assert_eq!(first.vibrato, Some(VocalVibratoMode::Flatten));
    assert!(!first.bypass && second.bypass);
    let [harmony] = score.properties.vocal_harmonies.as_slice() else {
        panic!("expected one harmony voice");
    };
    assert_eq!(harmony.clip.as_deref(), Some(lead.name.as_str()));
    assert_eq!(harmony.interval, 2);
    assert!((harmony.level_db - 20.0_f64 * 0.5_f64.log10()).abs() < 1e-12);
    assert_eq!(harmony.pan, -0.35);
}

#[test]
fn authored_vocal_projection_refuses_unclear_clocks_and_multiple_voices() {
    let song = r#"@clip guide | sample: "guide.wav"
@clip lead | sample: "lead.wav"
  tune: | reference: guide
    @0.4s A4
  harmony: | interval: 2
@track voices
  clip: lead [1q - 5q]
  clip: guide [1q - 5q]
"#;
    for (from, to, owner) in [
        ("lead [1q - 5q]", "lead [1q - 5q], offset: 10ms", "lead"),
        (
            "lead [1q - 5q]",
            "lead [1q - 5q], stereo_offset: 5ms",
            "lead",
        ),
        ("lead [1q - 5q]", "lead [1q - 5q], x2", "lead"),
        ("guide [1q - 5q]", "guide [1q - 5q], offset: 10ms", "guide"),
        (
            "guide [1q - 5q]",
            "guide [1q - 5q]\n  clip: guide [5q - 9q]",
            "guide",
        ),
        ("reference: guide", "reference: lead", "lead"),
        ("reference: guide", "reference: absent", "absent"),
        (
            "sample: \"lead.wav\"",
            "sample: \"lead.wav\", reverse: true",
            "lead",
        ),
        (
            "  harmony: | interval: 2",
            "  harmony: | interval: 2\n  harmony: | interval: 3",
            "lead",
        ),
    ] {
        let doc = parse(&song.replace(from, to)).unwrap();
        assert!(
            matches!(
                doc.lower(),
                Err(LowerError::NotYetPlayable { owner: actual, form: PlaybackGap::VocalSourceWindow }) if actual == owner
            ),
            "expected a vocal window refusal for {to}",
        );
    }
    let invalid = parse(&song.replace("interval: 2", "interval: 0")).unwrap();
    assert!(matches!(invalid.lower(), Err(LowerError::Score(_))));
    let bypassed = parse(&song.replace(
        "sample: \"lead.wav\"",
        "sample: \"lead.wav\", reverse: true, bypass_processing: true",
    ))
    .unwrap()
    .lower()
    .unwrap();
    assert!(bypassed.properties.vocal_tunes.is_empty());
    assert!(bypassed.properties.vocal_harmonies.is_empty());
}

#[test]
fn authored_vocal_harmony_has_score_defaults_without_requiring_tuning() {
    let doc = parse(
        r#"@clip lead | sample: "lead.wav"
  harmony: | interval: -2

@track row
  clip: lead [1q - 5q]
"#,
    )
    .unwrap();
    let score = doc.lower().unwrap();
    assert!(score.properties.vocal_tunes.is_empty());
    let [harmony] = score.properties.vocal_harmonies.as_slice() else {
        panic!("expected one harmony");
    };
    assert_eq!(harmony.interval, -2);
    assert_eq!(harmony.level_db, -6.0);
    assert_eq!(harmony.pan, 0.0);
}

#[test]
fn implicit_master_accepts_the_same_gain_lane_as_an_explicit_unity_master() {
    let source = "@clip fade | automation: master.vol\n  @0 70%\n  @2 90%\n@track control\n  clip: fade [0 - 2]";
    let implicit = parse(source).unwrap().lower().unwrap();
    let explicit = parse(&format!("@master\n{source}"))
        .unwrap()
        .lower()
        .unwrap();
    assert!(!implicit.master.as_ref().unwrap().gain_automation.is_empty());
    assert_eq!(implicit.master, explicit.master);
}

#[test]
fn controller_chase_is_per_channel_per_kind_and_releases_only_the_pedal() {
    use oc_dsl::controller::HeldControl::*;
    let doc = fixture(
        "@0 cc1 15\n    @0 cc1 18 ch=16\n    @0 pressure 21\n    @0 cc74 9\n    @0 cc64 127\n    @1 pressure 27\n    @1 C4 q\n    @2 cc1 75\n    @2 cc74 80\n    @2 pressure 60",
        "[0 - 2], offset: 1q, x2",
    );
    let score = doc.lower().unwrap();
    let writes = score.tracks[0].phrases[0]
        .controllers
        .iter()
        .map(|c| {
            let (kind, value) = c.kind.held_control().unwrap();
            (c.start_beat, c.channel.unwrap_or(1), kind, value)
        })
        .collect::<Vec<_>>();
    assert_eq!(
        writes,
        [
            (0., 1, Pressure, 27),
            (0., 1, Sustain, 127),
            (0., 1, ModWheel, 15),
            (0., 1, Timbre, 9),
            (0., 16, ModWheel, 18),
            (1., 1, ModWheel, 75),
            (1., 1, Timbre, 80),
            (1., 1, Pressure, 60),
            (2., 1, Pressure, 27),
            (2., 1, ModWheel, 15),
            (2., 1, Timbre, 9),
            (3., 1, ModWheel, 75),
            (3., 1, Timbre, 80),
            (3., 1, Pressure, 60),
            (4., 1, Sustain, 0),
        ]
    );
}

#[test]
fn repeated_modulation_returns_to_entry_without_resetting_the_final_release() {
    use oc_dsl::controller::HeldControl::*;
    let doc = fixture(
        "@0 C4 h\n    @1 cc74 95\n    @1 cc1 63\n    @1 pressure 104",
        "[0 - 2], x2",
    );
    let score = doc.lower().unwrap();
    let events = &score.tracks[0].phrases[0].controllers;
    let entry: Vec<_> = events
        .iter()
        .filter(|e| e.start_beat == 2.)
        .map(|e| e.kind.held_control().unwrap())
        .collect();
    assert_eq!(entry, [(ModWheel, 0), (Timbre, 64), (Pressure, 0)]);
    assert_eq!(events.len(), 9);
    assert!(events.iter().all(|e| e.start_beat < 4.));
}

#[test]
fn unsupported_receiver_and_duplicate_control_writes_cannot_disappear() {
    for events in [
        "@0 cc1 40\n    @0 cc1 50",
        "@0 pressure 20\n    @0 pressure 60",
        "@0 cc11 60",
        "@0 poly C4 60",
    ] {
        assert!(
            matches!(
                fixture(&format!("{events}\n    @0 C4 q"), "[0 - 2]").lower(),
                Err(LowerError::NotYetPlayable {
                    form: PlaybackGap::ControllerEvent,
                    ..
                })
            ),
            "{events}"
        );
    }
    let doc=parse("@preset p | source: builtin, plugin: \"builtin.sampler\"\n  params: {sample: \"kit.wav\"}\n@clip a\n  - keys | preset: p\n    @0 cc74 50\n    @0 C4 q\n@track first\n  clip: a [0 - 2]").unwrap();
    assert!(matches!(
        doc.lower(),
        Err(LowerError::NotYetPlayable {
            form: PlaybackGap::ControllerEvent,
            ..
        })
    ));
}

#[test]
fn native_release_ownership_does_not_escape_to_midi_or_mono() {
    let source = r#"@preset p | source: builtin, plugin: "builtin.open_synth"
@clip a
  - x | preset: p
    @0 [C4 E4] h
    @1 C4 q
@track t
  clip: a [0 - 2]"#;
    let doc = parse(source).unwrap();
    let score = doc.lower().unwrap();
    let track = &score.tracks[0];
    assert_eq!(
        track.phrases[0].identified_notes.as_slice(),
        [true, false, true]
    );
    let mono = parse(&source.replace("@clip a", "  params: {voice.mono: 1}\n@clip a")).unwrap();
    for result in [doc.lower_for(ScorePurpose::Midi), mono.lower()] {
        assert!(matches!(
            result,
            Err(LowerError::NotYetPlayable {
                form: PlaybackGap::OverlappingKey,
                ..
            })
        ));
    }
}
