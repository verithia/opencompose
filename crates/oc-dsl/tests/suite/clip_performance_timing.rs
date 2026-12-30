use oc_dsl::{
    authored::{
        lowering::{LowerError, ScorePurpose},
        parse,
    },
    automation::{decode_plugin_automation_param, is_pitch_bend_lane},
    error::PlaybackGap,
    units::Rational,
};

fn song(project: &str, events: &str, placement: &str, lanes: &str) -> String {
    format!(
        "{project}\n@preset p | source: builtin, plugin: \"builtin.open_synth\"\n@clip a\n  - x | preset: p\n    {events}\n@track row\n  clip: a {placement}\n{lanes}"
    )
}

#[test]
fn authored_swing_uses_one_grid_and_keeps_each_gate_inside_its_pass() {
    let doc = parse(&song(
        "@project\n  tempo: 120\n  swing: 66%",
        "@0.5q C4 0.5q",
        "[0q - 1q], x2",
        "",
    ))
    .unwrap();
    let written = doc.schedule().unwrap();
    let instance = written.instances.values().next().unwrap();
    assert_eq!(instance.events[0].start, Rational::new(1, 2).unwrap());
    for purpose in [
        ScorePurpose::Playback,
        ScorePurpose::Midi,
        ScorePurpose::FullPerformance,
    ] {
        let score = doc.lower_for(purpose).unwrap();
        assert_eq!(score.properties.swing, None);
        let notes = &score.tracks[0].phrases[0].events;
        assert_eq!(notes.len(), 2);
        assert_eq!(notes[0].start_beat, 0.66);
        assert_eq!(notes[1].start_beat, 1.66);
        for note in notes {
            assert_eq!(
                note.duration.exact_quarters(),
                Rational::new(17, 50).unwrap()
            );
        }
    }

    let sixteenth = parse(&song(
        "@project\n  swing: 66%\n  swing_subdivision: 16th",
        "@0.25q E4 0.25q\n    @0.5q G4 0.25q",
        "[0q - 1q]",
        "",
    ))
    .unwrap()
    .lower()
    .unwrap();
    assert_eq!(sixteenth.tracks[0].phrases[0].events[0].start_beat, 0.33);
    assert_eq!(sixteenth.tracks[0].phrases[0].events[1].start_beat, 0.5);
}

#[test]
fn authored_swing_refuses_unrepresentable_windows_and_checks_shifted_ownership() {
    let check = |percent, events, placement, expected| {
        let doc = parse(&song(
            &format!("@project\n  swing: {percent}%"),
            events,
            placement,
            "",
        ))
        .unwrap();
        assert!(
            matches!(doc.lower(), Err(LowerError::NotYetPlayable { form, .. }) if form == expected),
            "{events} in {placement}",
        );
    };
    let shifted = song(
        "@project\n  swing: 66%",
        "@0.5q A4 0.2q\n    @0.75q A4 0.2q",
        "[0q - 1q]",
        "",
    );
    let score = parse(&shifted).unwrap().lower().unwrap();
    assert_eq!(
        score.tracks[0].phrases[0].identified_notes.as_slice(),
        [true, true]
    );
    let hosted = shifted.replace(
        r#"source: builtin, plugin: "builtin.open_synth""#,
        r#"source: clap, plugin: "instrument""#,
    );
    assert!(matches!(
        parse(&hosted).unwrap().lower(),
        Err(LowerError::NotYetPlayable {
            form: PlaybackGap::OverlappingKey,
            ..
        })
    ));
    check(33, "@0 A4 0.5q", "[0.5q - 1q]", PlaybackGap::SwingWindow);
    check(
        66,
        "@0 A4 q",
        "[0q - 2q], offset: 0.5q",
        PlaybackGap::SwingWindow,
    );
    check(
        66,
        "@0 cc64 127\n    @0.5q A4 0.5q",
        "[0q - 2q]",
        PlaybackGap::SwingPerformance,
    );
    check(
        66,
        "@0.5q A4 0.5q articulation=legato",
        "[0q - 2q]",
        PlaybackGap::SwingPerformance,
    );
}

#[test]
fn binary_sustain_keeps_ordered_edges_with_independent_automation() {
    let events = "@0 cc64 127\n    @0 A4 q\n    @1q cc64 0";
    let with_lane = |parameter, points| {
        let lane = format!(
            "  clip: lane [0q - 2q]\n@clip lane | automation: clip(a).x.{parameter}, hold\n{points}"
        );
        parse(&song("", events, "[0q - 2q]", &lane)).unwrap()
    };
    for (parameter, points) in [
        ("filter.cutoff", "  @0q 200Hz\n  @1q 300Hz"),
        ("pitch_bend", "  @0q 1st curve=stairs\n  @1q 0st"),
    ] {
        let score = with_lane(parameter, points).lower().unwrap();
        let track = &score.tracks[0];
        let controls = &track.phrases[0].controllers;
        assert_eq!(controls.len(), 2);
        assert_eq!(controls[0].kind.binary_sustain(), Some(127));
        assert_eq!(controls[1].kind.binary_sustain(), Some(0));
        assert_eq!((controls[0].start_beat, controls[1].start_beat), (0.0, 1.0));
        assert!(track.automation().any(|lane| {
            decode_plugin_automation_param(&lane.param).as_deref() == Some(parameter)
                || (parameter == "pitch_bend" && is_pitch_bend_lane(&lane.param))
        }));
    }
    assert!(matches!(
        with_lane("filter.model", "  @0q 0 curve=stairs\n  @1q 1").lower(),
        Err(LowerError::NotYetPlayable {
            form: PlaybackGap::SustainAutomation,
            ..
        }),
    ));
}
