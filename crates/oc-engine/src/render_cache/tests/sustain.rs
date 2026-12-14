//! The key and pedal have different lifetimes in every playback path.
use super::*;
use crate::interpret::{self, InterpretSettings, MidiMessage};
use crate::midi::{ExportOptions, export_smf};

fn score(events: &str, placements: &str) -> Project {
    oc_dsl::authored::parse(&format!(
        "@project\n  tempo: 120\n@preset p | source: builtin, plugin: \"builtin.open_synth\"\n@clip a\n  - keys | preset: p\n    {events}\n@track row\n  clip: a {placements}"
    )).unwrap().lower().unwrap()
}

fn messages(project: &Project) -> Vec<(u64, u8, u8)> {
    let events = interpret::try_interpret(
        project,
        &InterpretSettings {
            sample_rate: 8000,
            ..Default::default()
        },
    )
    .unwrap();
    events
        .iter()
        .filter_map(|e| {
            let (ch, command) = match e.event {
                MidiMessage::NoteOn { channel, .. } => (channel, 128),
                MidiMessage::NoteOff { channel, .. } => (channel, 129),
                MidiMessage::ControlChange {
                    controller: 64,
                    channel,
                    value,
                } => (channel, value),
                _ => return None,
            };
            Some((e.time_samples, ch, command))
        })
        .collect()
}

#[test]
fn authored_sustain_orders_key_up_entry_and_retrigger_on_the_wire_and_in_smf() {
    let project = score(
        "@0 cc64 127 ch=16\n    @0 C4 h ch=16\n    @1 cc64 0 ch=16",
        "[0 - 2], loop: 4q",
    );
    let expected = [
        (0, 15, 127),
        (0, 15, 128),
        (4000, 15, 0),
        (8000, 15, 129),
        (8000, 15, 127),
        (8000, 15, 128),
        (12000, 15, 0),
        (16000, 15, 129),
    ];
    assert_eq!(messages(&project), expected);
    let exported = export_smf(
        &project,
        &ExportOptions {
            ppq: 4000,
            ..Default::default()
        },
    )
    .unwrap();
    let file = midly::Smf::parse(&exported.bytes).unwrap();
    let mut actual = Vec::new();
    for track in file.tracks {
        let mut tick = 0u64;
        for e in track {
            tick += u64::from(e.delta.as_int());
            if let midly::TrackEventKind::Midi { channel, message } = e.kind {
                let command = match message {
                    midly::MidiMessage::NoteOn { .. } => 128,
                    midly::MidiMessage::NoteOff { .. } => 129,
                    midly::MidiMessage::Controller { controller, value }
                        if controller.as_int() == 64 =>
                    {
                        value.as_int()
                    }
                    _ => continue,
                };
                actual.push((tick, channel.as_int(), command));
            }
        }
    }
    assert_eq!(actual, expected);
}

#[test]
fn authored_sustain_preserves_distinct_changes_inside_one_sample() {
    // At 8 kHz, 4097/4096q is frame 4000 + 125/128. The pedal was
    // pressed before key-up even though both boundaries floor to 4000.
    let p = score("@0 C4 4097/4096q\n    @1 cc64 127", "[0 - 3]");
    assert_eq!(
        messages(&p),
        [(0, 0, 128), (4000, 0, 127), (4000, 0, 129), (12000, 0, 0)]
    );

    // At the later instant the exact tie still means off, lift, on.
    let p = score(
        "@0 C4 4097/4096q\n    @1 cc64 127\n    @4097/4096q cc64 0\n    @4097/4096q C4 q",
        "[0 - 3]",
    );
    assert_eq!(
        messages(&p),
        [
            (0, 0, 128),
            (4000, 0, 127),
            (4000, 0, 129),
            (4000, 0, 0),
            (4000, 0, 128),
            (8000, 0, 129)
        ]
    );
}

#[test]
fn authored_sustain_does_not_split_a_rational_tie_by_adding_rounded_quarters() {
    // In f64, 0.1 + 0.2 > 0.3. The authored off is exactly at 3/10q.
    let p = score(
        "@1/10q C4 1/5q\n    @3/10q cc64 127\n    @3/10q C4 q",
        "[0 - 2]",
    );
    assert_eq!(
        messages(&p),
        [
            (400, 0, 128),
            (1200, 0, 129),
            (1200, 0, 127),
            (1200, 0, 128),
            (5200, 0, 129),
            (8000, 0, 0)
        ]
    );
}

#[test]
fn authored_sustain_does_not_move_the_pedal_or_following_notes_to_an_override() {
    let project = oc_dsl::authored::parse(
        r#"@project
  tempo: 120
@preset p | source: builtin, plugin: "builtin.open_synth"
@clip test
  - keys | preset: p, ch: 16
    @0 cc64 127 ch=1
    @0 C4 q ch=1
    @1 E4 q
    @2 cc64 127
@track row
  clip: test [0 - 3]"#,
    )
    .unwrap()
    .lower()
    .unwrap();
    assert_eq!(
        messages(&project),
        [
            (0, 0, 127),
            (0, 0, 128),
            (4000, 0, 129),
            (4000, 15, 128),
            (8000, 15, 129),
            (8000, 15, 127),
            (12000, 0, 0),
            (12000, 15, 0)
        ]
    );
}

#[test]
fn authored_sustain_lifts_the_pedal_without_a_second_note_off_or_hard_cut() {
    let project = score("@0 C4 h\n    @1 cc64 127", "[0 - 4]");
    assert_eq!(
        messages(&project),
        [(0, 0, 128), (4000, 0, 127), (8000, 0, 129), (16000, 0, 0)]
    );
    let render = |p: &Project| {
        RenderCache::new()
            .render_full(p, Path::new("unused.sf2"), 8000, &mut HashMap::new())
            .unwrap()
    };
    let actual = render(&project);
    let dry = render(&score("@0 C4 h", "[0 - 4]"));
    assert_eq!(actual[..4000 * 2], dry[..4000 * 2]);
    let energy = |s: &[f32]| s.iter().map(|v| v * v).sum::<f32>();
    let before_lift = 14000 * 2..16000 * 2;
    let held = energy(&actual[before_lift.clone()]);
    assert!(held > 1e-5 && held > 2.0 * energy(&dry[before_lift]));
    assert!(energy(&actual[16000 * 2..16200 * 2]) > 1e-6);
    assert!(energy(&actual[actual.len() - 4000..]) < held * 0.01);
}

#[test]
fn authored_sustain_preserves_independent_instances_and_refuses_a_shared_wire() {
    let project = score(
        "@0 cc64 127\n    @0 C4 q",
        "[0 - 2]\n@clip b\n  - other | preset: p\n    @0 cc64 127\n    @0 D4 h\n@track also\n  clip: b [0 - 4]",
    );
    let events = interpret::try_interpret(
        &project,
        &InterpretSettings {
            sample_rate: 8000,
            ..Default::default()
        },
    )
    .unwrap();
    let lifts: Vec<_> = events
        .iter()
        .filter_map(|e| {
            matches!(
                e.event,
                MidiMessage::ControlChange {
                    controller: 64,
                    value: 0,
                    ..
                }
            )
            .then_some((e.track_index, e.time_samples))
        })
        .collect();
    assert_eq!(lifts, [(0, 8000), (1, 16000)]);
    assert!(export_smf(&project, &ExportOptions::default()).is_err());
}

fn loop_sample() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    let mut wave = hound::WavWriter::create(
        root.path().join("tone.wav"),
        hound::WavSpec {
            channels: 1,
            sample_rate: 8000,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        },
    )
    .unwrap();
    for frame in 0..1024 {
        wave.write_sample((frame as f32 * 0.19).sin() * 0.25)
            .unwrap();
    }
    wave.finalize().unwrap();
    std::fs::write(root.path().join("tone.sfz"),"<region> sample=tone.wav key=60 loop_mode=loop_continuous loop_start=0 loop_end=1023 ampeg_release=0.05\n").unwrap();
    root
}

#[test]
fn authored_sustain_linked_sampler_releases_then_chases_the_next_entry() {
    let root = loop_sample();
    let project = oc_dsl::authored::parse(
        r#"@project
  tempo: 120
@preset p | source: builtin, plugin: "builtin.sampler"
  params: {sampler.sfz_file: "tone.sfz"}
@clip a
  - keys | preset: p, ch: 16
    @0 cc64 127 ch=1
    @1 C4 q ch=1
@track row
  clip: a [6 - 9], offset: 1q
  clip: a [0 - 3]"#,
    )
    .unwrap()
    .lower()
    .unwrap();
    assert_eq!(
        messages(&project),
        [
            (0, 0, 127),
            (4000, 0, 128),
            (8000, 0, 129),
            (12000, 0, 0),
            (24000, 0, 127),
            (24000, 0, 128),
            (28000, 0, 129),
            (36000, 0, 0),
        ]
    );
    let mut cache = RenderCache::new();
    cache.set_resource_root(Some(root.path().into()));
    let full = cache
        .render_full(&project, Path::new("unused.sf2"), 8000, &mut HashMap::new())
        .unwrap();
    let sounding = |start: usize, end: usize| {
        full[start * 2..end * 2]
            .iter()
            .any(|sample| sample.abs() > 0.01)
    };
    assert!(sounding(10000, 11500));
    assert!(!sounding(16000, 22500));
    assert!(sounding(31000, 35000));
}

#[test]
fn authored_sustain_sampler_restores_controls_before_the_first_audible_block() {
    let root = loop_sample();
    let project = oc_dsl::authored::parse(
        r#"@project
  tempo: 120
@preset p | source: builtin, plugin: "builtin.sampler"
  params: {sampler.sfz_file: "tone.sfz"}
@clip a
  - keys | preset: p
    @0 cc64 127
    @9 C4 q
@track row
  clip: a [0 - 16]"#,
    )
    .unwrap()
    .lower()
    .unwrap();
    let mut cache = RenderCache::new();
    cache.set_resource_root(Some(root.path().into()));
    let actual = cache
        .render_range(
            &project,
            Path::new("unused.sf2"),
            8000,
            &mut HashMap::new(),
            RangeRenderRequest {
                start_sample: 45000,
                end_sample: 47000,
                tracks: None,
                stems: false,
            },
        )
        .unwrap();
    assert!(actual.audio.iter().any(|s| s.abs() > 0.01));
    let full = cache
        .render_full(&project, Path::new("unused.sf2"), 8000, &mut HashMap::new())
        .unwrap();
    assert_eq!(actual.audio, full[45000 * 2..47000 * 2]);
}

#[test]
fn authored_sustain_refuses_tick_rounding_across_a_key_release() {
    // At one tick per quarter, rounding 5/8q onset and duration separately
    // ends this note at tick 2, after the pedal has gone down at tick 1.
    let p = score("@5/8q C4 5/8q\n    @5/4q cc64 127", "[0 - 2]");
    let export = |ppq| {
        export_smf(
            &p,
            &ExportOptions {
                ppq,
                ..Default::default()
            },
        )
    };
    assert!(export(1).is_err());
    assert!(export(8).is_ok());
}

#[test]
fn authored_sustain_uses_the_project_clock_for_final_cleanup() {
    let project = oc_dsl::authored::parse(
        r#"@project
  tempo: 120
    @2 60
@preset p | source: builtin, plugin: "builtin.open_synth"
@clip a
  - keys | preset: p
    @0 cc64 127
    @1 C4 q
@track row
  clip: a [0 - 2], loop: 6q"#,
    )
    .unwrap()
    .lower()
    .unwrap();
    let pedal: Vec<_> = messages(&project)
        .into_iter()
        .filter(|e| e.2 < 128)
        .collect();
    // Two quarters at 120 BPM, four at 60 BPM. No lift on internal seams.
    assert_eq!(
        pedal,
        [(0, 0, 127), (8000, 0, 127), (24000, 0, 127), (40000, 0, 0)]
    );
}
