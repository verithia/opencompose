//! Exercise the same lowering and source planning used for offline playback.
use oc_dsl::{ast::Project, authored};
use oc_engine::interpret::{InterpretSettings, MidiMessage, try_interpret};

const SOURCE: &str = r#"@preset p | source: builtin, plugin: "builtin.open_synth"
  params: {osc.a.waveform: 0, osc.a.unison: 1, osc.a.detune: 0, osc.a.level: 1, osc.b.level: 0, osc.c.level: 0, amp.attack: 0.005s, amp.sustain: 1, amp.release: 0.005s, filter.cutoff: 6000Hz, output.loudness_trim_db: 0}
"#;

fn lower(body: &str) -> Project {
    authored::parse(&format!("{SOURCE}{body}"))
        .unwrap()
        .lower()
        .unwrap()
}

#[test]
fn nonadjacent_uses_share_one_source_across_rows_without_sharing_another_clip() {
    let score = lower(
        "@clip a\n  - voice | preset: p\n    C4 q\n@clip b\n  - voice | preset: p\n    G4 q\n@track one\n  clip: a [0 - 1]\n  clip: b [1 - 2]\n@track two\n  clip: a [2 - 3]",
    );
    let plan = oc_engine::source_lanes::plan(&score).unwrap();
    assert_eq!(plan.targets, [0, 1]);
    let tracks = &plan.tracks().tracks;
    assert_eq!(tracks.len(), 2);
    for (i, (key, starts)) in [
        ("clip.a.voice", vec![0.0, 2.0]),
        ("clip.b.voice", vec![1.0]),
    ]
    .into_iter()
    .enumerate()
    {
        let t = &tracks[i];
        assert_eq!(t.name, key);
        assert_eq!(t.preset.as_deref(), Some(key));
        assert_eq!(score.presets[i].name, key);
        assert_eq!(
            t.phrases[0]
                .events
                .iter()
                .map(|n| n.start_beat)
                .collect::<Vec<_>>(),
            starts
        );
    }
}

#[test]
fn moving_between_rows_keeps_note_ownership_and_channel_setup() {
    let mut doc=authored::parse(&format!("{SOURCE}@clip a\n  - x | preset: p\n    C4 q\n    D4 q ch=2\n    E4 q\n@track one\n  clip: a [0 - 3], x2\n@track two")).unwrap();
    let events = |p: &authored::Project| {
        try_interpret(&p.lower().unwrap(), &InterpretSettings::default()).unwrap()
    };
    let first = events(&doc);
    let p = doc.tracks[0].placements.remove(0);
    doc.tracks[1].placements.push(p);
    assert_eq!(events(&doc), first);
    let mut notes = Vec::new();
    for e in first {
        match e.event {
            MidiMessage::ProgramChange { channel, .. }
            | MidiMessage::ControlChange {
                channel,
                controller: 7 | 10,
                ..
            } => assert_eq!(channel, 0),
            MidiMessage::NoteOn { channel, note, .. } => notes.push((true, channel, note)),
            MidiMessage::NoteOff { channel, note } => notes.push((false, channel, note)),
            _ => {}
        }
    }
    assert_eq!(
        notes,
        [
            (true, 0, 60),
            (false, 0, 60),
            (true, 1, 62),
            (false, 1, 62),
            (true, 0, 64),
            (false, 0, 64)
        ]
        .repeat(2)
    );
}

#[cfg(feature = "plugin-host")]
fn render(project: &Project) -> Vec<f32> {
    oc_engine::render_cache::RenderCache::new()
        .render_full(
            project,
            std::path::Path::new("unused.sf2"),
            48000,
            &mut Default::default(),
        )
        .unwrap()
}

#[cfg(feature = "plugin-host")]
#[test]
fn slipped_partial_loop_matches_score_audio_bit_for_bit() {
    let score = lower(
        "@clip a\n  - x | preset: p\n    @2 A4 w\n@track row\n  clip: a [0 - 4], offset: 4q, loop: 5q",
    );
    let reference=oc_dsl::parse(&format!("@project\n{SOURCE}@track voice | preset: p, instrument: synth/lead, ch: 1\n  @phrase notes [1:1 - 2:2]\n    @0 A4 h\n    @4 A4 q\n")).unwrap();
    let actual = render(&score);
    let expected = render(&reference);
    assert!(actual.iter().any(|x| x.abs() > 0.01));
    assert_eq!(actual.len(), expected.len());
    assert_eq!(
        actual
            .iter()
            .zip(expected)
            .position(|(a, b)| a.to_bits() != b.to_bits()),
        None
    );
}
