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
fn windows_intersect_crossing_notes_and_shorten_only_the_final_pass() {
    let doc = fixture(
        "@0 D4 q\n    @2 C4 w\n    @8 G4 h",
        "[2 - 6], offset: 4q, loop: 9q",
    );
    let plan = doc.schedule().unwrap();
    let events = &plan.instances["clip.a.x"].events;
    assert_eq!(
        events
            .iter()
            .map(|e| (e.pass, e.start, e.end.unwrap()))
            .collect::<Vec<_>>(),
        [(0, q(2), q(4)), (1, q(6), q(8)), (2, q(10), q(11))]
    );
    assert_eq!(doc.clips[0].extent().unwrap(), Extent::Musical(q(10)));
    for (total, n) in [(1, 1), (4, 1), (8, 2)] {
        let doc = fixture("C4 w", &format!("[0 - 4], loop: {total}q"));
        let plan = doc.schedule().unwrap();
        let events = &plan.instances["clip.a.x"].events;
        assert_eq!(events.len(), n);
        assert_eq!(events.last().unwrap().end, Some(q(total)));
    }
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
    let e = &plan.instances["clip.a.x"].events;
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
    let doc = fixture("C4 q", "[0 - 1], loop: 1000000q");
    assert!(matches!(doc.schedule(), Err(LowerError::Limit)));
}

#[test]
fn a_virtual_origin_can_precede_the_project() {
    let doc = fixture("@1 D4 h", "[0 - 2], offset: 1s");
    let plan = doc.schedule().unwrap();
    let e = &plan.instances["clip.a.x"].events[0];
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
            doc.schedule().unwrap().instances["clip.a.x"].events.len(),
            1
        );
        assert!(matches!(
            doc.lower(),
            Err(LowerError::NotYetPlayable {
                form: PlaybackGap::ControllerEvent,
                ..
            })
        ));
        doc.tracks[0].muted = true;
        assert!(doc.lower().unwrap().tracks.is_empty());
        doc.tracks.clear();
        assert!(doc.lower().unwrap().tracks.is_empty());
    }
}
#[test]
fn hosted_extra_outputs_keep_their_source_and_exclude_implicit_main() {
    let doc=parse("@preset p | source: clap, plugin: \"instrument\"\n@bus room\n@clip a\n  - x | preset: p\n    C4 q\n  - x.out2 | routes: [room]\n  - x.out3 | routes: [master]\n@track row\n  clip: a [0 - 1]").unwrap();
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
        [("clip.a.x", 2), ("clip.a.x", 3)]
    );
    assert!(
        score
            .buses
            .iter()
            .any(|b| Some(&b.name) == t.mix.output.as_ref() && b.mute)
    );
}

#[test]
fn unknown_routes_invalid_detectors_and_swing_never_fall_through() {
    let doc = fixture("A4 q", "[0 - 1]");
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
    let mut swung = doc;
    swung.clock.swing = Some(66.0);
    assert!(matches!(
        swung.lower(),
        Err(LowerError::NotYetPlayable {
            form: PlaybackGap::PlacementProcessing,
            ..
        })
    ));
}
