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
    crate::authored_edits::check_blocks(text);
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
    for (a, b) in [
        ("cc66 127", "D4 q"),
        ("D4 q", "cc66 127"),
        ("cc66 127 ch=16", "D4 q ch=16"),
        ("D4 q ch=16", "cc66 127 ch=16"),
    ] {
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
        let ch = e[index]
            .channel
            .unwrap_or(i.instruments[0].midi_channel.unwrap());
        assert_eq!(
            ch,
            e[4 - index]
                .channel
                .unwrap_or(i.instruments[0].midi_channel.unwrap())
        );
        assert_eq!(ch.get(), if a.contains("ch=") { 16 } else { 1 });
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
      - dynamic_eq: band4_freq=4kHz, band4_gain=3dB, band4_q=0.707, band4_type=high_shelf, band4_enabled=true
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

#[test]
fn cc_link_sources_share_public_domains() {
    for (source, cc, ch) in [
        ("cc(0)", 0, 1),
        ("cc(127, 16)", 127, 16),
        ("cc(00001, 0002)", 1, 2),
    ] {
        let (p, _) = cycle(&format!(
            "@control_link l | from: {source}\n  -> target: master.vol, formula: midi_unit"
        ));
        assert_eq!(
            p.controls.links[0].from,
            LinkSource::MidiCc {
                controller: cc,
                channel: MidiChannel::try_from(ch).unwrap()
            }
        );
    }
    for bad in ["00000128", "-1", "256", "9999999999999999999999999"] {
        for input in [format!("cc({bad})"), format!("cc(7, {bad})")] {
            let s = format!(
                "@control_link l | from: {input}\n  -> target: master.vol, formula: midi_unit"
            );
            let e = parse(&s).unwrap_err();
            assert!(matches!(e.kind, DiagnosticKind::CcArgument(_)));
            assert_eq!(e.span.text(&s), Some(bad));
        }
    }
    assert!(parse("@control_source env | from: track(t)").is_err());
}

#[test]
fn output_selection_preserves_authorship_and_routes() {
    use oc_dsl::address::{OutputPortDeclaration, OutputSelectorError};
    let port = |number, n: &str| OutputPortDeclaration {
        number,
        name: Some(n.into()),
    };
    let ports = [
        port(1, "main"),
        port(2, "kick"),
        port(3, "snare"),
        port(4, "room"),
        port(5, "room"),
    ];
    for (main, entries, expected) in [
        ("", "", vec![(1, true)]),
        (", routes: [mixbus]", "", vec![(1, false)]),
        (
            "",
            "\n  - kit.kick\n  - kit.out3 | pan: 0",
            vec![(2, true), (3, true)],
        ),
        (
            ", vol: 0dB",
            "\n  - kit.out2 | routes: [room]",
            vec![(1, true), (2, false)],
        ),
        ("", "\n  - kit.snare | routes: []", vec![(3, false)]),
        (", routes: []", "", vec![(1, false)]),
        (
            "",
            "\n  - kit.out4\n  - kit.out5",
            vec![(4, true), (5, true)],
        ),
    ] {
        let s = format!(
            "@preset p | source: builtin\n  effects:\n    out(2):\n      - gain: gain=2dB\n@clip c\n  - kit | preset: p{main}\n    tap{entries}"
        );
        let (p, _) = cycle(&s);
        let i = instrument(&p.clips[0]);
        let d = &i.instruments[0];
        assert_eq!(d.main_mix.is_some(), !main.is_empty());
        let selected = i.selected_outputs(d.id, &ports).unwrap();
        assert_eq!(
            selected
                .iter()
                .map(|s| (s.port, s.defaults_to_master()))
                .collect::<Vec<_>>(),
            expected
        );
        if s.ends_with("routes: []") {
            assert_eq!(
                selected[0].mix.unwrap().routes,
                AuthoredRoutes::Explicit(vec![])
            )
        }
    }
    for (selector, ambiguous) in [("room", true), ("kick\n  - kit.out2", false)] {
        let (p, _) = cycle(&format!(
            "@clip c\n  - kit | preset: p\n    kick\n  - kit.{selector}"
        ));
        let i = instrument(&p.clips[0]);
        let error = i.selected_outputs(i.instruments[0].id, &ports).unwrap_err();
        if ambiguous {
            assert!(matches!(
                error,
                OutputError::Selector(OutputSelectorError::DuplicateName { .. })
            ))
        } else {
            assert!(matches!(error, OutputError::Duplicate { port: 2, .. }))
        }
    }
    for entry in [
        "main",
        "out1",
        "out0",
        "kick | preset: p",
        "kick\n    kick",
        "out2\n    effects:\n      - gain: gain=0dB",
        "kick\n  - kit.kick",
    ] {
        assert!(
            parse(&format!(
                "@clip c\n  - kit | preset: p\n    kick\n  - kit.{entry}"
            ))
            .is_err()
        );
    }
}

#[test]
fn malformed_forms_are_refused() {
    for text in [
        "@clip c",
        "@clip c | step: 0",
        "@clip c | automation: master.vol\n  @0 50%",
        "@clip c | automation: master.vol\n  50%",
        "@clip c | automation: clip(c).i.pitch_bend\n  @2 0",
        "@clip c | sample: \"a\", source_range: [1q - 2q]",
        "@clip c | sample: \"a\"\n  tune:\n    @0q A4",
        "@clip c | sample: \"a\", gain: 1",
        "@clip c | sample: \"a\", pitch: 1",
        "@clip c | length: 4q\n@track t\n  @clip c [0 - 2] | length: 2q",
        "@kit k\n@preset k | source: clap",
        "@preset p | source: clap, extends: other",
        "@preset p | source: clap\n  effects:\n    - gain: gain=2dB\n    out(main):\n      - gain: gain=1dB",
        "@clip c | length: 2q\n  - k | preset: p\n  - k | preset: q",
        "@group g | members: [missing]",
        "@group g | members: []\n@group g | members: []",
        "@track a\n  clip: c [0 - 1], name: x\n@track b\n  clip: c [0 - 1], name: x",
        "@track t\n  @clip c | length: 1q",
        "@clip c [1:1 - 2:1] | length: 1q",
        "@bus b | routes: [room: {level: 5}]",
        "@master | loudness: NaNLUFS",
    ] {
        assert!(parse(text).is_err(), "{text}")
    }
    for event in [
        "C4 q ch=17",
        "C4 q v=0",
        "A9 q",
        "kick q ch=0",
        "@1:1 A4 q",
        "cc1 128",
        "bend 0",
        "pressure 1 ch=17",
    ] {
        assert!(
            parse(&format!(
                "@clip c | length: 1q\n  - k | preset: p\n    {event}"
            ))
            .is_err(),
            "{event}"
        );
    }
}

#[test]
fn sparse_port_table_never_fabricates_a_port() {
    use oc_dsl::address::{OutputPortDeclaration, OutputSelectorError};
    let table =
        [(0, "invalid"), (1, "sum"), (3, "third")].map(|(number, n)| OutputPortDeclaration {
            number,
            name: Some(n.into()),
        });
    for name in ["out2", "invalid"] {
        let (p, _) = cycle(&format!("@clip c\n  - i | preset: p\n    C4\n  - i.{name}"));
        let i = instrument(&p.clips[0]);
        assert!(matches!(
            i.selected_outputs(i.instruments[0].id, &table),
            Err(OutputError::Selector(
                OutputSelectorError::UnknownPort { .. } | OutputSelectorError::UnknownName { .. }
            ))
        ));
    }
}

#[test]
fn rename_by_identity_updates_references_and_rejects_atomically() {
    let (mut p, _) = cycle(
        r#"@clip motif
  - i | preset: p
    C4
@clip fader | automation: clip(motif).i.mix.vol
  @1 -2dB
@clip senders
  - s | preset: p, routes: [clip(motif).i.out(main).fx1.sidechain1: {scope: placement(first)}]
    G4 q
  - s.out2 | routes: [clip(motif).i.out(main).fx1.sidechain1: {scope: placement(first)}]
@track t
  clip: motif [1:1 - 2:1], name: first
  @clip inline [2:1 - 3:1], name: second | sample: "t.wav", routes: [clip(motif).i.out(main).fx1.sidechain1: {scope: placement(first)}]
    tune: | reference: motif
@group g | members: [first, second]
@bus b | routes: [clip(motif).i.out(main).fx1.sidechain1: {scope: placement(first)}]
@control_source src | from: clip(motif).i.out(main)
@control_link link | from: src
  -> target: clip(motif).i.mix.pan, formula: linear
"#,
    );
    let clip = p.clips[0].id;
    let id = p.tracks[0].placements[0].id;
    let before = p.clone();
    assert_eq!(p.rename_clip(clip, "inline"), Err(RenameError::Duplicate));
    assert_eq!(
        p.rename_placement(id, "second"),
        Err(RenameError::Duplicate)
    );
    assert_eq!(
        p.rename_placement(PlacementId(999), "stale"),
        Err(RenameError::Missing)
    );
    assert_eq!(p, before);
    p.rename_clip(clip, "refrain, one").unwrap();
    p.rename_placement(id, "first, 🌃").unwrap();
    assert_eq!(p.revision, 2);
    assert_eq!(p.clips[0].id, clip);
    assert_eq!(p.placement_groups[0], before.placement_groups[0]);
    assert_eq!(p.placement_groups[0].members[0], id);
    let text = serialize(&p);
    assert!(!text.contains("motif"));
    assert_eq!(text.matches("placement(\"first, 🌃\")").count(), 4);
    let (fresh, _) = cycle(&text);
    assert_eq!(fresh.placement_groups, p.placement_groups);
    assert_eq!(fresh.controls, p.controls);
    assert_eq!(fresh.tracks, p.tracks);
    let json = serde_json::to_string(&p).unwrap();
    assert_eq!(serde_json::from_str::<Project>(&json).unwrap(), p);
}

#[test]
fn placement_rename_only_copies_its_row_and_bound_route_owners() {
    let (mut project, _) = cycle(
        r#"@clip line | length: 1q
@track target
  clip: line [0 - 1], name: first
  @clip same_row [1 - 2] | sample: "one.wav"
@track untouched
  clip: line [0 - 1], name: second
  @clip other_row [1 - 2] | sample: "two.wav"
@bus bound | routes: [receiver.fx1.sidechain1: {scope: placement(first)}]
@bus reserved | routes: [receiver.fx1.sidechain1: {scope: placement(unresolved)}]
@bus untouched | routes: [receiver.fx1.sidechain1: {scope: placement(second)}]
"#,
    );
    let before = project.clone();
    let id = project.tracks[0].placements[0].id;
    assert_eq!(
        project.rename_placement(id, "unresolved"),
        Err(RenameError::Duplicate)
    );
    assert_eq!(project, before);
    assert!(Shared::ptr_eq(&project.tracks[0], &before.tracks[0]));
    assert!(Shared::ptr_eq(&project.buses[0], &before.buses[0]));
    assert!(Shared::ptr_eq(&project.buses[1], &before.buses[1]));
    project.rename_placement(id, "first").unwrap();
    assert_eq!(project, before);
    project.rename_placement(id, "selected 🌃").unwrap();
    assert!(!Shared::ptr_eq(&project.tracks[0], &before.tracks[0]));
    assert!(Shared::ptr_eq(&project.tracks[1], &before.tracks[1]));
    assert!(Shared::ptr_eq(&project.clips[0], &before.clips[0]));
    assert!(!Shared::ptr_eq(&project.buses[0], &before.buses[0]));
    assert!(Shared::ptr_eq(&project.buses[1], &before.buses[1]));
    assert!(Shared::ptr_eq(&project.buses[2], &before.buses[2]));
    let inline = |project: &Project| match &project.tracks[0].placements[1].content {
        PlacedContent::Inline(clip) => clip.clone(),
        _ => panic!("expected the inline clip"),
    };
    assert!(Shared::ptr_eq(&inline(&project), &inline(&before)));
    let text = serialize(&project);
    assert!(text.contains("scope: placement(\"selected 🌃\")"));
    assert!(text.contains("scope: placement(second)"));
    assert!(text.contains("scope: placement(unresolved)"));
    cycle(&text);
}

#[test]
fn reject_invalid_snapshot_references_and_lengths() {
    let (p, _) = cycle(
        "@clip s\n  - i | preset: p\n    C4\n  - i.out2\n@track r\n  clip: s [0 - 1], name: a, x3\n@group g | members: [a]",
    );
    let original = serde_json::to_value(&p).unwrap();
    for (pointer, value) in [
        ("/clips/0/id", 0),
        ("/clips/0/content/Instrument/outputs/0/selector/Output", 0),
        ("/clips/0/content/Instrument/outputs/0/instrument", 999),
        ("/placement_groups/0/members/0", 999),
        ("/tracks/0/placements/0/loop_length/Quarters/den", 0),
        ("/tracks/0/placements/0/loop_length/Quarters/num", -1),
        ("/tracks/0/placements/0/content/Shared/id", 999),
    ] {
        let mut json = original.clone();
        *json.pointer_mut(pointer).unwrap() = serde_json::json!(value);
        assert!(
            serde_json::from_value::<Project>(json).is_err(),
            "{pointer}"
        );
    }
}

#[test]
fn unqualified_main_and_named_fx_keep_their_ids() {
    let (p, _) = cycle(
        "@preset z | source: builtin\n  effects:\n    - gain: gain=2dB\n    out(front):\n      - gain: gain=0dB",
    );
    assert_eq!(p.presets[0].effects[0].selector, OutputSelector::Main);
}

#[test]
fn quoted_address_parts_and_output_names_stay_quoted() {
    let (mut p, _) = cycle(
        r#"@clip "rack//1"
  - "k, l" | preset: p, routes: ["b//c"]
    tap
  - "k, l"."port//2"
@clip lane | automation: clip("rack//1")."k, l".out("port//2").mix.vol
  @1 40%
"#,
    );
    p.rename_clip(p.clips[0].id, "x//y").unwrap();
    cycle(&serialize(&p));
    let (p, _) = cycle(
        r##"@clip "rack\"1"
  - i | preset: p
    kick
@clip lane | automation: clip("rack\"1").i."a\\b\"c"#4
  @1 50%
"##,
    );
    let ClipContent::Automation(a) = &p.clips[1].content else {
        panic!()
    };
    assert_eq!(a.target.clip_name(), Some("rack\"1"));
}

#[test]
fn rename_cannot_capture_an_unresolved_shared_reference() {
    let (mut p, _) =
        cycle("@clip live | length: 4q\n@track r\n  clip: live [0 - 2]\n  clip: missing [2 - 4]");
    let before = p.clone();
    assert_eq!(
        p.rename_clip(p.clips[0].id, "missing"),
        Err(RenameError::Duplicate)
    );
    assert_eq!(p, before);
    p.rename_clip(p.clips[0].id, "active").unwrap();
    let loaded: Project = serde_json::from_str(&serde_json::to_string(&p).unwrap()).unwrap();
    assert_eq!(p, loaded);
    let PlacedContent::Shared(unresolved) = &p.tracks[0].placements[1].content else {
        panic!()
    };
    assert_eq!(unresolved.id, None);
}

#[test]
fn clip_rename_only_copies_owners_that_change_and_matches_cold_lowering() {
    let (mut project, _) = cycle(
        r#"@preset p | source: builtin, plugin: "builtin.open_synth"
@clip motif
  - i | preset: p
    C4 q
@clip untouched
  - i | preset: p
    E4 q
@track first
  clip: motif [0 - 1]
  @clip in_row [1 - 2]
    - i | preset: p
      F4 q
@track second
  clip: untouched [0 - 1]
  @clip elsewhere [1 - 2]
    - i | preset: p
      G4 q
@bus reverb
"#,
    );
    let before = project.clone();
    let id = project.clips[0].id;
    project.rename_clip(id, "refrain 🎹").unwrap();
    assert!(!Shared::ptr_eq(&project.clips[0], &before.clips[0]));
    assert!(Shared::ptr_eq(&project.clips[1], &before.clips[1]));
    assert!(!Shared::ptr_eq(&project.tracks[0], &before.tracks[0]));
    assert!(Shared::ptr_eq(&project.tracks[1], &before.tracks[1]));
    assert!(Shared::ptr_eq(&project.buses[0], &before.buses[0]));
    let inline = |project: &Project| match &project.tracks[0].placements[1].content {
        PlacedContent::Inline(clip) => clip.clone(),
        _ => panic!("expected the inline clip"),
    };
    assert!(Shared::ptr_eq(&inline(&project), &inline(&before)));
    assert_eq!(project.clips[0].id, id);
    let text = serialize(&project);
    assert!(text.contains("clip: \"refrain 🎹\""));
    let (cold, _) = cycle(&text);
    assert_eq!(project.lower().unwrap(), cold.lower().unwrap());
}

#[test]
fn refused_clip_rename_keeps_shared_owners_even_after_reference_discovery() {
    let (mut project, _) = cycle(
        r#"@clip motif | length: 1q
@clip sample | sample: "voice.wav"
  tune: | reference: unresolved
@track t
  clip: motif [0 - 1]
@bus b
"#,
    );
    let before = project.clone();
    assert_eq!(
        project.rename_clip(project.clips[0].id, "unresolved"),
        Err(RenameError::Duplicate)
    );
    assert_eq!(project, before);
    assert!(
        project
            .clips
            .iter()
            .zip(&before.clips)
            .all(|(a, b)| Shared::ptr_eq(a, b))
    );
    assert!(Shared::ptr_eq(&project.buses[0], &before.buses[0]));
}

#[test]
fn portable_synth_capture_refuses_authored_sidechain_receivers() {
    let source = r#"@project
@preset Voice | source: builtin, plugin: "builtin.open_synth"
  effects:
    - duck | compression: ratio=2:1
@clip target | length: 1q
  - receiver | preset: Voice
@bus trigger | routes: [clip(target).receiver.out(main).fx(duck).sidechain1]
"#;
    let project = oc_dsl::authored::parse(source).unwrap();
    let error = project.portable_synth_preset("Voice").unwrap_err();
    assert!(
        error.contains("Voice") && error.contains("sidechain") && error.contains("target"),
        "{error}"
    );
}
