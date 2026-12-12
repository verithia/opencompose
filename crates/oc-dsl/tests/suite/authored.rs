//! The authored reader has its own language boundary.
use oc_dsl::authored::*;
use oc_dsl::units::Rational;

#[test]
fn removed_owners_are_located_even_in_aliases() {
    for field in [
        "preset",
        "instrument",
        "engine",
        "channel",
        "port",
        "pair",
        "mix",
        "effects",
        "route",
        "send",
        "output",
        "performance",
        "engine_params",
        "gain_automation",
        "playlist_lane",
        "solo",
    ] {
        let item = match field {
            "send" => "send(room: 50%)".into(),
            "output" => "output=main".into(),
            _ => format!("{field}: old"),
        };
        for owner in ["@track", "@clip", "@pattern", "@phrase"] {
            for sep in [" | ", "\n  "] {
                removed(&format!("{owner} \"🌃\"{sep}{item}"), field);
            }
        }
    }
    for keyword in [
        "@audio_clip",
        "@vocal_tune",
        "@vocal_harmony",
        "@automation",
        "@gain_automation",
    ] {
        removed(&format!("{keyword} old"), keyword);
    }
    for (text, field) in [
        ("@track t | automation: old", "automation"),
        ("@project | playlist_rows: []", "playlist_rows"),
        ("@section a [0 - 1] | repeat: 2", "repeat"),
        ("@track t\n  clip: a [0 - 1], id: test", "id"),
        ("@track t\n  @phrase p [0 - 1] | preset: x", "preset"),
        ("@track t\n  effects:\n    - gain: gain=1dB", "effects"),
        ("@pattern p\n  events:\n    C4 q", "events"),
        ("@clip c | sample: \"a\", fade_in: 2ms", "fade_in"),
    ] {
        removed(text, field)
    }
}

fn removed(text: &str, field: &str) {
    let err = parse(text).unwrap_err();
    assert!(
        matches!(err.kind,DiagnosticKind::Removed{ref spelling,replacement} if spelling==field&&!replacement.is_empty()),
        "{text} {err:?}"
    );
    assert_eq!(err.span.text(text), Some(field), "{text}");
}

#[test]
fn spans_comments_utf16_and_limits() {
    let text = "// title\r\n@track \"🌃 // B\" // row\r\n  clip: c [1 - 2], x3";
    let doc = parse_document(text).unwrap();
    let source = doc.source;
    assert_eq!(source.comments.len(), 2);
    assert_eq!(source.comments[1].text(text), Some("// row"));
    let row = &source.blocks[0];
    assert_eq!(row.children[0].span.text(text), Some("clip: c [1 - 2], x3"));
    let range = source.utf16_range(row.span).unwrap();
    assert_eq!(range.end.line, 1);
    assert_eq!(
        range.end.character as usize,
        row.text.encode_utf16().count()
    );
    let limits = oc_dsl::source_map::SourceLimits {
        max_parse_depth: 1,
        ..Default::default()
    };
    assert_eq!(
        parse_with_limits(text, limits).unwrap_err().kind,
        DiagnosticKind::Limit
    );
    assert_eq!(
        parse("@track x | color: \"🎶").unwrap_err().kind,
        DiagnosticKind::Delimiter
    );
}

#[test]
fn parameter_names_depend_on_owner_in_json() {
    let p=parse("@preset tone | source: builtin\n  effects:\n    - chorus: mix=55%\n@clip echo | automation: preset(tone).out(main).fx1.mix\n  @2 50%").unwrap();
    let json = serde_json::to_string(&p).unwrap();
    assert_eq!(serde_json::from_str::<Project>(&json).unwrap(), p);
    assert!(
        serde_json::from_str::<oc_dsl::address::Address>(
            r#"{"ClipParameter":{"clip":"a","instrument":"b","parameter":{"SchemaPath":["mix"]}}}"#
        )
        .is_err()
    );
}

#[test]
fn exact_extent_tracks_the_latest_end_per_instrument() {
    for (events, end) in [
        ("C4 h\n    @0 E4 q\n    rest q~h", 4),
        ("[kick tom] h\n    snare", 3),
        ("C4 w\n    @0 D4 q\n    @8 cc66 127", 4),
    ] {
        let p = parse(&format!(
            "@clip c\n  - a | preset: p\n    {events}\n  - b | preset: p\n    D4 h"
        ))
        .unwrap();
        assert_eq!(
            p.clips[0].extent().unwrap(),
            Extent::Musical(Rational::from_i128(end))
        );
    }
}

fn cycle(text: &str) -> (Project, String) {
    let project = parse(text).unwrap_or_else(|e| panic!("{e} {text}"));
    let json = serde_json::to_string(&project).unwrap();
    assert_eq!(serde_json::from_str::<Project>(&json).unwrap(), project);
    let canonical = serialize(&project);
    let reopened = parse(&canonical).unwrap_or_else(|e| panic!("{e} {canonical}"));
    assert_eq!(project, reopened);
    assert_eq!(canonical, serialize(&reopened));
    (project, canonical)
}
fn instrument(c: &ClipDefinition) -> &InstrumentClip {
    let ClipContent::Instrument(i) = &c.content else {
        panic!()
    };
    i
}
#[test]
fn equal_time_order_includes_hits_and_both_pedal_orders() {
    for (a, b) in [("cc66 127 ch=16", "D4 q"), ("D4 q", "cc66 127 ch=16")] {
        let (p, text) = cycle(&format!(
            "@pattern jam | step: follow\n  - k | preset: keys, channel: 1\n    C4 w ch=1\n    @1 {a}\n    @1 [tap roll] 8th f\n    @1 {b}\n    @2 pressure 25%\n    @2 poly D4 40\n    @2 bend -23ct\n    @3 bend raw=-8192"
        ));
        assert!(text.contains("@clip jam"));
        assert!(!text.contains("@pattern") && !text.contains("channel:"));
        let i = instrument(&p.clips[0]);
        assert_eq!(i.step, StepMode::Follow);
        let e = &i.instruments[0].events;
        assert_eq!(e.len(), 8);
        assert!(
            matches!(e[0].kind, EventKind::Notes { .. })
                && matches!(e[2].kind, EventKind::Hits { .. })
        );
        let index = if a.starts_with("cc") { 1 } else { 3 };
        assert!(matches!(
            e[index].kind,
            EventKind::Controller(oc_dsl::ast::ControllerKind::ControlChange {
                controller: 66,
                value: 127
            })
        ));
        assert_eq!(e[index].channel.unwrap().get(), 16);
        assert!(matches!(e[4 - index].kind, EventKind::Notes { .. }));
    }
}
#[test]
fn owners_clocks_lanes_and_samples_round_trip() {
    let (p, text) = cycle(
        r##"@ocp "0.1.0"
@project "☀" | swing: 60%, swing_subdivision: 8th
  tempo: 125
    @3:1 92
  time_signature: 6/8
    @4:1 3/4
  key: F major
    @5:1 C minor
  export: {container: wav, sample_rate: 44100}
@section head [1:1 - 2:1] | label: "start"
@marker "new part" @3:1
@phrase arp | step: 8th
  - r | preset: r, transpose: 1st-2ct
    [G3 B3] h mf articulation=legato expression={dynamics: mf->p}
    C4 q v=110
@clip tape | sample: "a // b.wav", routes: []
  source_range: [1s - 6s]
  gain: 30%
  gain_envelope:
    @0s 30%
    @250ms -2dB
  speed: 2
  reverse: true
  keep_pitch: false
  pitch: -3st+22ct
  preserve_formants: false
  tune: | scale: G major, snap: scale, retune: 12ms
    @2s +3st amount=60%
    @3s E5 bypass=true
  harmony: | interval: 3, level: -4dB, pan: -0.3
@clip lane | hold, automation: clip(arp).r.mix.vol, mode: lfo, amount: 0.5, period: q, step: 1
  @0 20%
  32% curve=smooth tension=0.5
  @2 -3dB curve=exponential curvature=-2
@track "Arr" | mute, color: "#fff"
  clip: arp [1:1 - 2:1], x2, name: one, offset: 0
  @phrase break [3:1 - 4:1], name: two, fade_in: q, fade_out: 50ms, fade_out_curve: bezier(0, 0.2, 1, 1), crossfade: 3ms, take_group: "set", take: 1, offset: 0s, trim: -3dB, stereo_offset: -2ms, mute | sample: "b.wav"
    bypass_processing: true
@group g | members: [one, two], link: [range]
"##,
    );
    assert!(text.contains("@clip arp") && !text.contains("@phrase"));
    assert_eq!(
        p.clips[1].extent().unwrap(),
        Extent::Seconds(Rational::new(5, 2).unwrap())
    );
    assert_eq!(
        p.clips[2].extent().unwrap(),
        Extent::Musical(Rational::from_i128(2))
    );
    let placements = &p.tracks[0].placements;
    assert!(matches!(placements[0].content, PlacedContent::Shared(_)));
    assert!(matches!(
        placements[0].offset,
        Some(ClipOffset::Quarters(_))
    ));
    assert!(matches!(placements[1].offset, Some(ClipOffset::Seconds(_))));
    let PlacedContent::Inline(inline) = &placements[1].content else {
        panic!()
    };
    assert_eq!(inline.extent().unwrap(), Extent::Media);
    assert!(placements[1].muted && p.tracks[0].muted);
    assert_eq!(
        placements[0].loop_length,
        Some(PlaybackLength::Quarters(Rational::from_i128(6)))
    );
    assert_eq!(
        p.placement_groups[0].members,
        vec![placements[0].id, placements[1].id]
    );
    assert_eq!(
        p.placement_groups[0]
            .linked_operations
            .iter()
            .copied()
            .collect::<Vec<_>>(),
        [GroupOperation::Selection, GroupOperation::Range]
    );
}
#[test]
fn loop_domains_aliases_meter_and_bad_counts() {
    let base = "@project\n  tempo: 110\n    @2:1 80\n  time_signature: 4/4\n    @3:1 7/8\n@track t\n  clip: c [1:1 - 2:1]";
    let (_, first) = cycle(&format!("{base}, x2"));
    assert!(first.contains("loop: 8q"));
    for equivalent in ["loop: x2", "loop: 8", "loop: 8q"] {
        assert_eq!(cycle(&format!("{base}, {equivalent}")).1, first)
    }
    let (p, _) = cycle(&format!(
        "{base}\n  clip: c [2:1 - 4:1], x2\n  clip: c [1:1+1/11q - 2:1], loop: 0.3s"
    ));
    let rows = &p.tracks[0].placements;
    assert_eq!(rows[0].loop_length, None);
    assert_eq!(
        rows[1].loop_length,
        Some(PlaybackLength::Quarters(Rational::from_i128(15)))
    );
    assert!(matches!(
        rows[2].loop_length,
        Some(PlaybackLength::Seconds(_))
    ));
    for rejected in [
        "x0",
        "x-1",
        "x1.5",
        "x2, loop: x2",
        "loop: 0ms",
        "loop: -2q",
        "loop: 1/2",
        "loop: NaN",
        "loop: inf",
        "loop: x99999999999999999999999",
        "loop: 4q, loop: 4q",
        "x2, x3",
    ] {
        let s = format!("{base}, {rejected}");
        let e = parse(&s).unwrap_err();
        assert!(e.span.start() > base.len(), "{s}");
    }
}
#[test]
fn presets_kit_effects_and_graph_fields() {
    let (p, t) = cycle(
        r##"@preset r | source: clap, plugin: "sine"
  create_from: native("Soft, 2")
  state: "tones/a.ocstate"
  params: {"Soft tone"#2: 0.2, filter.cutoff: 12kHz}
  effects:
    out(main):
      - label | plugin("test"): mix=42%
    out(2):
      - eq: high_shelf=3dB@4kHz
    out("Hi Hat"):
      - compression: ratio=2:1
@preset z | source: vst3, create_from: file("a.vstpreset")
@kit d | max_voices: 4
  pad tap | note: A3, gain: -1dB, one_shot: false, choke: 2
  layer tap | low: 1, high: 120, sample: "a.wav"
@control_source e | from: clip(a).i.out("Hi Hat"), attack: 3ms
@control_link l | from: e
  -> target: bus(room).vol, formula: inverse, amount: 30%, smoothing: 0.02s
@bus room | mute, volume: -3dB, routes: [master, room.fx(a).sidechain1: {level: -4dB, tap: pre, pan: 0.25, scope: placement(wet), name: send, layout: pair}]
  effects:
    - a | compression: ratio=3:1
@master | loudness: -13LUFS, vol: 70%
  effects:
    - limiter: ceiling=-2dBTP
"##,
    );
    assert!(t.contains("out(2):"));
    assert_eq!(p.presets[0].effects.len(), 3);
    assert!(p.presets[0].state.is_some() && p.presets[0].create_from.is_some());
    assert!(matches!(
        p.presets[1].create_from,
        Some(oc_dsl::ast::CreateFrom::File(_))
    ));
    assert!(matches!(p.presets[2].source, PresetSource::Kit { .. }));
    assert!(p.buses[0].muted);
}
