use oc_dsl::authored::{validation::*, *};

fn syntax(source: &str, code: &str, token: &str) -> Diagnostic {
    let e = parse_document(source).unwrap_err();
    assert_eq!(e.code(), code, "{source}");
    assert_eq!(e.severity(), Severity::Error);
    assert_eq!(e.span.text(source), Some(token));
    assert_eq!(e.subject.supplied, token);
    assert!(!e.hint().is_empty());
    e
}

#[test]
fn lfo_speed() {
    for (fields, token) in [
        ("", "lfo"),
        (", rate: 0Hz", "0Hz"),
        (", rate: 2", "2"),
        (", period: 1s", "1s"),
        (", period: 0q", "0q"),
        (", rate: 1Hz, period: q", "q"),
    ] {
        let error = syntax(
            &format!("@clip wave | automation: master.vol, mode: lfo{fields}\n  @1 80%"),
            "authored.lfo_speed",
            token,
        );
        assert_eq!(error.subject.clip.as_deref(), Some("wave"));
    }
}

#[test]
fn lfo_phase() {
    syntax(
        "@clip wave | automation: master.vol, mode: lfo, rate: 1Hz, phase: 90\n  @1 80%",
        "authored.lfo_phase",
        "90",
    );
}

#[test]
fn lfo_random() {
    for (fields, token) in [
        ("random: fixed", "fixed"),
        ("seed: 42", "42"),
        ("random: occurrence, seed: -1", "-1"),
        ("random: other, seed: 0", "other"),
    ] {
        syntax(
            &format!(
                "@clip wave | automation: master.vol, mode: lfo, period: q, {fields}\n  @1 80%"
            ),
            "authored.lfo_random",
            token,
        );
    }
}

#[test]
fn channels_name_the_entry() {
    for (fragment, token) in [
        (", channel: 17", "17"),
        ("\n    @0 C4 q ch=0", "0"),
        ("\n    @0 cc64 127 ch=19", "19"),
    ] {
        let error = syntax(
            &format!("@clip \"東京\"\n  - keys | preset: p{fragment}"),
            "authored.channel",
            token,
        );
        assert_eq!(error.subject.clip.as_deref(), Some("東京"));
        assert_eq!(error.subject.entry.as_deref(), Some("keys"));
    }
}

#[test]
fn clip_files_require_explicit_timing() {
    for step in ["q", "follow", "0", "-1q", "0q", "1s"] {
        syntax(
            &format!("@clip wave | step: {step}"),
            "authored.expected",
            step,
        );
    }
    for event in ["C4 q", "kick q", "rest q", "cc64 127"] {
        syntax(
            &format!("@clip a\n  - part | preset: p\n    {event}"),
            "authored.expected",
            event,
        );
    }
    syntax(
        "@clip env | automation: master.vol\n  50%",
        "authored.expected",
        "50%",
    );
}

#[test]
fn required_range() {
    syntax("@track t\n  clip: a", "authored.missing_range", "a");
    syntax(
        "@track t\n  @clip a [0 - 1] | length: q",
        "authored.expected",
        "@clip a [0 - 1] | length: q",
    );
}

#[test]
fn ordered_range() {
    for pass in ["[1 - 1]", "[2 - 1]", "[1s - 0.5s]"] {
        syntax(
            &format!("@track t\n  clip: c {pass}"),
            "authored.range",
            pass,
        );
    }
}

#[test]
fn position_bounds() {
    for token in ["-1", "1/1000001q", "1:2", "5+8th", "1/4"] {
        syntax(
            &format!("@clip c\n  - x | preset: p\n    @{token} C4"),
            "authored.position",
            token,
        );
    }
}

#[test]
fn unique_names_and_entries() {
    for (source, token) in [
        ("@clip c | length: q\n@clip c | length: q", "c"),
        (
            "@kit p\n@preset p | source: builtin",
            "@preset p | source: builtin",
        ),
        ("@clip a\n  - x | preset: p\n  - x | preset: p", "x"),
        ("@clip a\n  - x | preset: p\n  - x.out2\n  - x.out2", "out2"),
        (
            "@track r\n  clip: c [0 - 1], name: first\n@track other\n  clip: c [1 - 2], name: first",
            "clip: c [1 - 2], name: first",
        ),
        (
            "@group g | members: []\n@group g | members: []",
            "@group g | members: []",
        ),
    ] {
        syntax(source, "authored.duplicate", token);
    }
}

use oc_dsl::{
    address::{Address, OutputPortDeclaration, OutputSelectorError},
    units::Rational,
};

fn one(source: &str, code: &str, owner: &str, token: &str) -> Finding {
    let doc = parse_document(source).unwrap();
    let findings = validate(&doc);
    let [f] = findings.as_slice() else {
        panic!("{source} {findings:?}")
    };
    assert_eq!(f.owner, owner);
    assert_eq!(f.code(), code);
    let span = f.span.unwrap();
    assert_eq!(span.text(source), Some(token));
    doc.source.utf16_range(span).unwrap();
    assert!(!f.hint().is_empty());
    let severity = match code {
        "authored.short_length"
        | "authored.preset_unused"
        | "authored.hold_superseded"
        | "authored.synth_no_effect"
        | "authored.synth_missing_source" => Severity::Warning,
        _ => Severity::Error,
    };
    assert_eq!(f.severity(), severity);
    let [snapshot] = doc
        .project
        .validate()
        .try_into()
        .unwrap_or_else(|v: Vec<_>| panic!("{v:?}"));
    assert_eq!(snapshot.span, None);
    assert_eq!(snapshot.kind, f.kind);
    f.clone()
}

#[test]
fn duplicate_name() {
    for (source, owner, token) in [
        ("@bus fx\n@bus fx", "fx", "@bus fx"),
        (
            "@kit k\n  pad hat | note: D2\n  pad hat | note: G2",
            "k",
            "pad hat | note: G2",
        ),
    ] {
        one(source, "authored.duplicate_name", owner, token);
    }
}

#[test]
fn missing_clip() {
    one(
        "@track t\n  clip: absent [0 - 4]",
        "authored.missing_clip",
        "t",
        "clip: absent [0 - 4]",
    );
}

#[test]
fn missing_preset() {
    let f = one(
        "@clip \"🎹\"\n  - key\n    preset: nope\n    @0 C4 q",
        "authored.missing_preset",
        "🎹",
        "nope",
    );
    assert_eq!(f.entry.as_deref(), Some("key"));
    assert!(matches!(f.kind,FindingKind::MissingPreset{preset} if preset=="nope"));
}

const KIT: &str = "@kit k\n  pad kick | note: C2\n  pad hat | note: G2\n@clip loop\n  - kit | preset: k\n    @0 kick q";

#[test]
fn unknown_pad() {
    let f = one(
        &format!("{KIT}\n    @0 snare q"),
        "authored.unknown_pad",
        "loop",
        "@0 snare q",
    );
    assert_eq!(f.entry.as_deref(), Some("kit"));
    assert!(
        matches!(f.kind,FindingKind::UnknownPad{preset,pad,available} if preset=="k"&&pad=="snare"&&available==["kick","hat"])
    );
}

#[test]
fn mixed_events() {
    let s = format!("{KIT}\n    @0 C4 q");
    let f = one(&s, "authored.mixed_events", "loop", "@0 C4 q");
    assert_eq!(f.related[0].text(&s), Some("@0 kick q"));
}

#[test]
fn transpose() {
    for shift in ["1st", "0st+1ct", "128st"] {
        let s = format!(
            "@preset p | source: builtin\n@clip c\n  - e | preset: p, transpose: {shift}\n    @0 G9 q"
        );
        one(&s, "authored.transpose", "c", shift);
    }
}

#[test]
fn short_length() {
    let s = "@preset p | source: builtin\n@clip c | length: 2q\n  - e | preset: p\n    @3 rest q\n    @0 C4";
    one(s, "authored.short_length", "c", "2q");
    let before = parse(s).unwrap();
    assert_eq!(before, parse(&serialize(&before)).unwrap());
    one(
        "@clip ride | automation: master.vol, length: 2q\n  @4 10%",
        "authored.short_length",
        "ride",
        "2q",
    );
}

#[test]
fn placement_range() {
    let s = "@clip c | sample: \"vox.wav\"\n\n@track t\n  clip: c [0 - 4], x2";
    let d = parse_document(s).unwrap();
    assert!(validate(&d).is_empty());
    let caps = Capabilities {
        song_end: Some(Rational::from_i128(7)),
        ..Default::default()
    };
    let f = validate_with(&d, &caps).pop().unwrap();
    assert_eq!(f.code(), "authored.placement_range");
    assert_eq!(f.owner, "t");
    assert_eq!(f.severity(), Severity::Error);
    assert!(!f.hint().is_empty());
    assert_eq!(f.span.unwrap().text(s), Some("clip: c [0 - 4], x2"));
}

#[test]
fn local_position() {
    one(
        "@clip ride | automation: master.vol\n  @2 80%\n  @1 30%",
        "authored.local_position",
        "ride",
        "@1 30%",
    );
    one(
        "@clip c | sample: \"a.wav\"\n  gain_envelope:\n    @1s 0dB\n    @0s -6dB",
        "authored.local_position",
        "c",
        "@0s -6dB",
    );
}

#[test]
fn invalid_output() {
    let f = one(
        &format!("{KIT}\n  - kit.out4"),
        "authored.invalid_output",
        "loop",
        "- kit.out4",
    );
    assert!(
        matches!(f.kind,FindingKind::InvalidOutput{cause:OutputSelectorError::UnknownPort{number:4,available},..} if available==[1,2,3])
    );
    let doc = parse_document(
        "@preset p | source: vst3\n@clip c\n  - x | preset: p\n    @0 C4\n  - x.room",
    )
    .unwrap();
    assert!(validate(&doc).is_empty());
    let mut caps = Capabilities::default();
    caps.outputs.insert(
        doc.project.presets[0].id,
        (1..=3)
            .map(|number| OutputPortDeclaration {
                number,
                name: (number > 1).then(|| "room".into()),
            })
            .collect(),
    );
    assert!(
        matches!(&validate_with(&doc,&caps)[0].kind,FindingKind::InvalidOutput{cause:OutputSelectorError::DuplicateName{ports,..},..} if ports==&[2,3])
    );
}

#[test]
fn duplicate_output() {
    let s = format!("{KIT}\n  - kit.kick\n  - kit.out2");
    let f = one(&s, "authored.duplicate_output", "loop", "- kit.out2");
    assert!(
        matches!(f.kind,FindingKind::DuplicateOutput{first:OutputSelector::Port(ref n),second:OutputSelector::Output(2),port:2,..} if n=="kick")
    );
    assert_eq!(f.related[0].text(&s), Some("- kit.kick"));
}

#[test]
fn graph_configuration_has_a_specific_diagnostic_and_requires_a_static_value() {
    for (device, control) in [
        ("de_esser", "band_processing"),
        ("multiband", "phase_mode"),
        ("multiband", "band_count"),
        ("multiband", "slope"),
        ("tuner", "mode"),
        ("limiter", "true_peak"),
        ("dynamic_eq", "oversample_fir"),
    ] {
        let target = format!("master.fx1.{control}");
        let s = format!(
            "@master\n  effects:\n    - {device}:\n@clip lane | automation: {target}\n  @1 1"
        );
        one(&s, "authored.static_effect_parameter", "lane", &target);
    }
}

#[test]
fn multiband_crossover_frequencies_accept_authored_automation() {
    for control in ["crossover_1", "crossover_2", "crossover_3"] {
        for (mapping, points) in [
            ("", "  @0 200Hz\n  @1 2kHz"),
            (
                ", mapping(linear, offset=200, scale=1800)",
                "  @0 0\n  @1 1",
            ),
        ] {
            let source = format!(
                "@master\n  effects:\n    - multiband: band_count=four_bands\n@clip sweep | automation: master.fx1.{control}{mapping}\n{points}\n@track controls\n  clip: sweep [0 - 1]"
            );
            let document = parse_document(&source).unwrap();
            assert!(validate(&document).is_empty(), "{source}");
            oc_dsl::validate(&document.project.lower().unwrap()).unwrap();
        }
        let source = format!(
            "@bus routed\n  effects:\n    - multiband: band_count=four_bands\n@control_link sweep | from: cc(74, 1)\n  -> target: bus(routed).fx1.{control}, formula: linear"
        );
        let document = parse_document(&source).unwrap();
        assert!(validate(&document).is_empty(), "{source}");
        oc_dsl::validate(&document.project.lower().unwrap()).unwrap();
        assert_eq!(
            parse(&serialize(&document.project)).unwrap(),
            document.project
        );
    }
}

#[test]
fn unknown_target() {
    for target in [
        "bus(no).vol",
        "clip(c).z.mix.vol",
        "clip(c).x.mix.to(b)",
        "master.fx1.mix",
        "clip(c).x.not_a_knob",
        "bus(b).fx1.nonsense",
    ] {
        let s = format!(
            "@bus b\n  effects:\n    - gain: factor=1\n@preset p | source: builtin\n@clip c\n  - x | preset: p\n    @0 C4\n@clip lane | automation: {target}\n  @1 20%"
        );
        one(&s, "authored.unknown_target", "lane", target);
    }
}

#[test]
fn missing_parameter() {
    let s = "@preset p | source: vst3\n  params: {\"Cutoff\"#27: 0.5}\n@clip c\n  - x | preset: p\n    @0 C4\n@clip lane | automation: clip(c).x.\"Cutoff\"#41\n  @1 20%";
    let d = parse_document(s).unwrap();
    assert!(validate(&d).is_empty());
    let mut caps = Capabilities::default();
    let device = Device::Preset(d.project.presets[0].id);
    caps.hosted_parameters.insert(device, [27].into());
    let f = validate_with(&d, &caps).pop().unwrap();
    assert_eq!(f.code(), "authored.missing_parameter");
    assert_eq!(f.owner, "lane");
    assert_eq!(f.severity(), Severity::Error);
    assert!(!f.hint().is_empty());
    assert_eq!(f.span.unwrap().text(s), Some("clip(c).x.\"Cutoff\"#41"));
    assert!(matches!(
        f.kind,
        FindingKind::MissingParameter { id: 41, .. }
    ));
    caps.hosted_parameters.insert(device, [41].into());
    assert!(matches!(
        validate_with(&d, &caps)[0].kind,
        FindingKind::MissingParameter { id: 27, .. }
    ));
}

#[test]
fn preset_unused() {
    let target = "preset(p).filter.cutoff";
    let s = format!(
        "@preset p | source: builtin\n@clip c\n  - x | preset: p\n    @0 C4\n@clip lane | automation: {target}\n  @1 20%\n@clip local | automation: clip(c).x.amp.release\n  @1 30%\n@track r\n  clip: lane [0 - 1]\n  clip: c [0 - 1]\n  clip: local [0 - 1], mute"
    );
    one(&s, "authored.preset_unused", "lane", target);
    assert!(validate(&parse_document(&s.replace("amp.release", "mix.vol")).unwrap()).is_empty());
}

#[test]
fn automation_overlap() {
    let s = "@bus b\n  effects:\n    - tone | compression: ratio=3:1\n@clip a | automation: bus(b).fx1.ratio\n  @1 40%\n@clip b | automation: bus(b).fx(tone).ratio\n  @1 30%\n@track row\n  clip: a [0 - 1], x2, name: first\n  clip: b [1 - 3], name: second";
    let f = one(
        s,
        "authored.automation_overlap",
        "b",
        "clip: b [1 - 3], name: second",
    );
    assert_eq!(
        f.related[0].text(s),
        Some("clip: a [0 - 1], x2, name: first")
    );
    assert!(
        matches!(f.kind,FindingKind::AutomationOverlap{first,second,target:Address::BusEffect{bus,..}} if first.name.as_deref()==Some("first")&&second.name.as_deref()==Some("second")&&first.placement!=second.placement&&bus=="b")
    );
    for clean in [s.replace(", x2", ""), format!("{s}, mute")] {
        assert!(validate(&parse_document(&clean).unwrap()).is_empty());
    }
}

#[test]
fn hosted_id_and_elapsed_loop() {
    let s = r##"@project
  tempo: 120
    @2 60
@preset p | source: vst3
@clip c
  - x | preset: p
    @0 C4
@clip a | automation: clip(c).x."a"#4
  @1 20%
@clip b | automation: clip(c).x."b"#4
  @1 30%
@track t
  clip: c [0 - 4]
  clip: a [0 - 1], loop: 2s
  clip: b [3 - 4]"##;
    assert!(validate(&parse_document(s).unwrap()).is_empty());
    one(
        &s.replace("2s", "2.1s"),
        "authored.automation_overlap",
        "b",
        "clip: b [3 - 4]",
    );
}

#[test]
fn hold_superseded() {
    let s = "@clip a | automation: master.vol, hold\n  @1 40%\n@clip b | automation: master.vol\n  @1 30%\n@track t\n  clip: a [0 - 1]\n  clip: b [2 - 3]\n  clip: b [4 - 5]";
    one(s, "authored.hold_superseded", "b", "clip: b [2 - 3]");
}

#[test]
fn unknown_route() {
    one(
        "@bus b | routes: [master, wrong: 20%]",
        "authored.unknown_route",
        "b",
        "wrong: 20%",
    );
}

#[test]
fn duplicate_route() {
    one(
        "@bus a | routes: [b, bus(b)]\n@bus b",
        "authored.duplicate_route",
        "a",
        "bus(b)",
    );
    assert!(
        validate(&parse_document("@bus a | routes: [b, b: {name: parallel}]\n@bus b").unwrap())
            .is_empty()
    );
}

#[test]
fn sidechain_input() {
    let s = "@bus a | routes: [b.fx1.sidechain1]\n@bus b\n  effects:\n    - gain: factor=1";
    let f = one(s, "authored.sidechain_input", "a", "b.fx1.sidechain1");
    assert!(matches!(
        f.kind,
        FindingKind::SidechainInput { available: 0, .. }
    ));
}

#[test]
fn unknown_source() {
    one(
        "@control_link duck | from: missing\n  -> target: master.vol, formula: linear",
        "authored.unknown_source",
        "duck",
        "missing",
    );
}

#[test]
fn routing_cycle() {
    let s = "@bus a | routes: [b]\n  effects:\n    - compression: ratio=2:1\n@bus b | routes: [a.fx1.sidechain1]";
    let f = one(s, "authored.routing_cycle", "b", "a.fx1.sidechain1");
    assert!(
        matches!(f.kind,FindingKind::RoutingCycle{cycle} if cycle.len()==2 && cycle[1].kind==DependencyKind::Sidechain && cycle[0].from==cycle[1].to)
    );
}

#[test]
fn control_feedback() {
    let s = r#"@preset p | source: builtin
  effects:
    - compression: ratio=2:1
@clip c
  - x | preset: p, routes: [clip(d).y.out(main).fx1.sidechain1]
    @0 C4
@clip d
  - y | preset: p
    @0 D4
@control_source env | from: clip(d).y.out(main)
@control_link modulate | from: env
  -> target: clip(c).x.mix.vol, formula: linear"#;
    let f = one(s, "authored.routing_cycle", "modulate", "clip(c).x.mix.vol");
    assert!(
        matches!(f.kind,FindingKind::RoutingCycle{cycle} if cycle.len()==2 && cycle[1].kind==DependencyKind::Control)
    );
}

#[test]
fn diagnostic_budget() {
    let mut s = "@track row\n".to_owned();
    for i in 0..=MAX_DIAGNOSTICS {
        s.push_str(&format!("  clip: missing{i} [0 - 1]\n"));
    }
    let v = validate(&parse_document(&s).unwrap());
    assert_eq!(v.len(), 1);
    assert_eq!(v[0].code(), "authored.limit");
    assert_eq!(v[0].severity(), Severity::Error);
    assert!(v[0].span.is_some());
}

#[test]
fn parser_catalogue_preserves_specific_tokens() {
    for (s, code, token) in [
        ("@track t | solo", "authored.removed", "solo"),
        ("  @track t", "authored.indentation", "@track t"),
        ("@track t]", "authored.delimiter", "]"),
        ("@clip c | color: blue", "authored.expected", "blue"),
        ("@not_a_block", "authored.unknown", "@not_a_block"),
        (
            "@group g | members: [ghost]",
            "authored.unresolved",
            "ghost",
        ),
        (
            "@clip a | automation: nope.vol",
            "authored.address",
            "nope.vol",
        ),
        (
            "@clip a\n  - x | preset: p\n    @0 bend 7",
            "authored.controller",
            "7",
        ),
        (
            "@control_link l | from: cc(12, 0)\n  -> target: master.vol, formula: linear",
            "authored.cc_argument",
            "0",
        ),
        ("@track t\n  clip: c [0 - 1], x0", "authored.loop", "x0"),
        (
            "@clip c\n  - x | preset: p\n  - x.main",
            "authored.main_entry",
            "main",
        ),
        (
            "@clip c\n  - x | preset: p\n  - x.out2\n    @0 C4 q",
            "authored.output_entry",
            "@0 C4 q",
        ),
        ("@clip c", "authored.missing_extent", "c"),
    ] {
        let e = syntax(s, code, token);
        assert!(serde_json::to_value(&e).is_ok());
    }
}

#[test]
fn valid_lfo_has_only_its_source_precision_warning() {
    let s = "@clip a | automation: master.vol, mode: lfo, rate: 2Hz, phase: 0.25cycles, random: fixed, seed: 0\n  @1/129q 20%";
    let d = parse_document(s).unwrap();
    assert!(validate(&d).is_empty());
    assert_eq!(d.warnings.len(), 1);
    assert_eq!(d.warnings[0].span.text(s), Some("1/129q"));
}

#[test]
fn port_and_effect_aliases_share_one_writer_scope() {
    let s = format!(
        "{KIT}\n  - kit.kick\n@clip a | automation: clip(loop).kit.out(kick).mix.vol\n  @1 30%\n@clip b | automation: clip(loop).kit.out(out2).mix.vol\n  @1 50%\n@track t\n  clip: loop [0 - 1]\n  clip: a [0 - 1]\n  clip: b [0 - 1]"
    );
    one(&s, "authored.automation_overlap", "b", "clip: b [0 - 1]");
}

#[test]
fn muted_receiver_excludes_shared_writers() {
    let s = r#"@preset p | source: builtin
@clip c
  - x | preset: p
    @0 C4 q
@clip a | automation: preset(p).filter.cutoff
  @1 20%
@track t
  clip: c [0 - 1], mute
  clip: a [0 - 1]
  clip: a [0 - 1]"#;
    one(s, "authored.preset_unused", "a", "preset(p).filter.cutoff");
    one(
        &s.replace(", mute", ""),
        "authored.automation_overlap",
        "a",
        "clip: a [0 - 1]",
    );
}

#[test]
fn mixed_time_positions_use_each_pass_clock() {
    let s = "@project\n  tempo: 60\n    @2 120\n@preset p | source: builtin\n@clip c\n  - x | preset: p\n    @1q-750ms C4\n@track r\n  clip: c [0 - 2], x2";
    one(s, "authored.local_position", "c", "@1q-750ms C4");
    assert!(validate(&parse_document(&s.replace(", x2", "")).unwrap()).is_empty());
    one(
        &s.replace("@clip c", "@clip c | length: 2q")
            .replace("1q-750ms", "750ms"),
        "authored.short_length",
        "c",
        "2q",
    );
}

#[test]
fn same_row_placement_overlap_emits_warning_only_for_active_non_automation_clips() {
    let overlapping = "@preset p | source: builtin\n@clip a | length: 4q\n  - v | preset: p\n    @0 C4 w\n@track lead\n  clip: a [1:1 - 3:1]\n  clip: a [2:1 - 4:1]\n";
    let findings = validate(&parse_document(overlapping).unwrap());
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert_eq!(findings[0].code(), "authored.placement_overlap");
    assert_eq!(findings[0].severity(), Severity::Warning);
    assert!(!findings[0].related.is_empty());

    // Muting one placement or separating them clears the warning.
    let muted = overlapping.replace("clip: a [2:1 - 4:1]", "clip: a [2:1 - 4:1], mute");
    assert!(validate(&parse_document(&muted).unwrap()).is_empty());
    let separate = overlapping.replace("clip: a [2:1 - 4:1]", "clip: a [3:1 - 5:1]");
    assert!(validate(&parse_document(&separate).unwrap()).is_empty());
}

#[test]
fn native_effect_inputs_and_ids_come_from_loaded_capabilities() {
    let s = "@bus a | routes: [b.fx1.sidechain2]\n@bus b\n  effects:\n    - plugin(\"hosted\"): \"Gain\"#7=0.5";
    let doc = parse_document(s).unwrap();
    assert!(validate(&doc).is_empty());
    let id = doc.project.buses[1].effects[0].id;
    let mut caps = Capabilities::default();
    caps.sidechain_inputs.insert(id, 1);
    caps.hosted_parameters
        .insert(Device::Effect(id), [8].into());
    let findings = validate_with(&doc, &caps);
    assert_eq!(findings.len(), 2);
    assert!(matches!(
        findings[0].kind,
        FindingKind::SidechainInput { available: 1, .. }
    ));
    assert!(matches!(
        findings[1].kind,
        FindingKind::MissingParameter { id: 7, .. }
    ));
}

#[test]
fn shared_payload_budget_covers_typed_and_located_receivers() {
    let key = "a".repeat(4096);
    for binding in [
        format!("@clip lane | automation: preset(p).{key}\n  @1 50%\n"),
        format!(
            "@control_source sensor | from: clip(song).key.out(main)\n@control_link follow | from: sensor\n  -> target: preset(p).{key}, formula: linear\n"
        ),
    ] {
        let prefix = "@preset p | source: vst3\n@preset mic | source: builtin\n@clip song\n  - key | preset: mic\n    @0 C4 q\n";
        let entries = (0..8)
            .map(|i| format!("  - e{i} | preset: p\n    @0 C4 q\n"))
            .collect::<String>();
        let source = format!("{prefix}{entries}@track row\n  clip: song [0 - 1]\n{binding}");
        let doc = parse_document(&source).unwrap();
        let caps = Capabilities {
            max_expansion_bytes: Some(16000),
            ..Default::default()
        };
        assert!(validate(&doc).is_empty());
        for (findings, located) in [
            (validate_with(&doc, &caps), true),
            (doc.project.validate_with(&caps), false),
        ] {
            assert_eq!(findings.len(), 1);
            assert_eq!(findings[0].code(), "authored.limit");
            assert_eq!(findings[0].span.is_some(), located);
        }
        if binding.contains("@control_link") {
            // CC links have no audio-source edge. Preview still has to expand
            // the preset receivers within the same allocation limit.
            let cc = source.replace("from: sensor", "from: cc(74)");
            let cc = parse_document(&cc).unwrap();
            assert!(cc.project.validate_with(&caps).is_empty());
            let tracks = [cc.project.tracks[0].id];
            assert!(matches!(
                preview::resolve_with(&cc.project, &tracks, &[], &caps),
                Err(preview::PreviewError::Invalid)
            ));
            assert!(matches!(
                preview::resolve(&cc.project, &tracks, &[]),
                Err(preview::PreviewError::Control)
            ));
        }
        let short = source.replace(&key, "small");
        let d = parse_document(&short).unwrap();
        assert!(validate_with(&d, &caps).is_empty());
        assert!(d.project.validate_with(&caps).is_empty());
    }
}

#[test]
fn warning_budget_combines_source_and_semantic_diagnostics() {
    let source = "@clip exact | automation: master.vol\n  @1/129q 30%";
    let mut doc = parse_document(source).unwrap();
    let warning = doc.warnings[0].clone();
    doc.warnings.resize(MAX_DIAGNOSTICS, warning.clone());
    assert!(validate(&doc).is_empty());
    doc.warnings.push(warning.clone());
    let excess = validate(&doc);
    assert_eq!(excess.len(), 1);
    assert!(matches!(excess[0].kind, FindingKind::Limit));
    assert_eq!(excess[0].span, Some(warning.span));
    let mixed = format!("{source}\n@track row\n  clip: missing [0 - 1]");
    let mut doc = parse_document(&mixed).unwrap();
    doc.warnings.resize(MAX_DIAGNOSTICS - 1, warning.clone());
    assert!(matches!(
        validate(&doc)[0].kind,
        FindingKind::MissingClip { .. }
    ));
    doc.warnings.push(warning);
    let findings = validate(&doc);
    assert_eq!(findings.len(), 1);
    assert!(matches!(findings[0].kind, FindingKind::Limit));
    assert_eq!(
        findings[0].span.unwrap().text(&mixed),
        Some("clip: missing [0 - 1]")
    );
}

#[test]
fn complete_port_inventory_controls_main_selection() {
    use oc_dsl::address::resolve_output_selector;
    for selector in [OutputSelector::Main, OutputSelector::Output(1)] {
        assert!(matches!(
            resolve_output_selector(&selector, &[]),
            Err(OutputSelectorError::UnknownPort { number: 1, .. })
        ));
    }
    let main = OutputPortDeclaration {
        number: 1,
        name: None,
    };
    let aux = OutputPortDeclaration {
        number: 2,
        name: Some("room".into()),
    };
    for settings in ["", ", vol: 0dB", ", routes: []"] {
        let s =
            format!("@preset p | source: clap\n@clip song\n  - x | preset: p{settings}\n    @0 C4");
        let doc = parse_document(&s).unwrap();
        let ClipContent::Instrument(c) = &doc.project.clips[0].content else {
            panic!()
        };
        let id = c.instruments[0].id;
        let mut caps = Capabilities::default();
        assert!(validate(&doc).is_empty());
        for ports in [vec![], vec![aux.clone()], vec![main.clone()]] {
            let valid = ports.iter().any(|p| p.number == 1);
            assert_eq!(c.selected_outputs(id, &ports).is_ok(), valid);
            caps.outputs.insert(doc.project.presets[0].id, ports);
            let findings = validate_with(&doc, &caps);
            assert_eq!(doc.project.validate_with(&caps).is_empty(), valid);
            if valid {
                assert!(findings.is_empty());
                continue;
            }
            assert!(matches!(
                &findings[..],
                [Finding {
                    kind: FindingKind::InvalidOutput {
                        selector: OutputSelector::Main,
                        ..
                    },
                    ..
                }]
            ));
            assert_eq!(
                findings[0].span.unwrap().text(&s),
                Some(s.lines().nth(2).unwrap().trim())
            );
        }
    }
    let doc = parse_document(
        "@preset p | source: clap\n@clip song\n  - x | preset: p\n    @0 C4\n  - x.room",
    )
    .unwrap();
    let mut caps = Capabilities::default();
    caps.outputs.insert(doc.project.presets[0].id, vec![aux]);
    assert!(validate_with(&doc, &caps).is_empty());
}

#[test]
fn preset_output_diagnostics_locate_selectors() {
    let source = "@preset \"響\" | source: clap\r\n  effects:\r\n    out(main):\r\n      - gain: factor=1\r\n    out(\"部屋\"):\r\n      - gain: factor=1\r\n    out(2):\r\n      - gain: factor=1";
    let doc = parse_document(source).unwrap();
    let id = doc.project.presets[0].id;
    let mut caps = Capabilities::default();
    caps.outputs.insert(
        id,
        vec![OutputPortDeclaration {
            number: 2,
            name: Some("部屋".into()),
        }],
    );
    let findings = validate_with(&doc, &caps);
    assert_eq!(findings.len(), 2);
    assert_eq!(findings[0].span.unwrap().text(source), Some("out(main)"));
    assert!(matches!(
        findings[0].kind,
        FindingKind::InvalidOutput { .. }
    ));
    assert_eq!(findings[1].span.unwrap().text(source), Some("out(2)"));
    assert_eq!(findings[1].related[0].text(source), Some("out(\"部屋\")"));
    assert_eq!(
        doc.source
            .utf16_range(findings[1].related[0])
            .unwrap()
            .start
            .line,
        4
    );
    assert!(matches!(
        findings[1].kind,
        FindingKind::DuplicateOutput { port: 2, .. }
    ));
    let doc = parse_document("@preset p | source: clap\n  effects:\n    - gain: factor=1").unwrap();
    caps.outputs.insert(doc.project.presets[0].id, vec![]);
    let f = validate_with(&doc, &caps).pop().unwrap();
    assert_eq!(f.span.unwrap().text(doc.source.text), Some("effects:"));
}

#[test]
fn transposed_kit_hits_use_the_mapped_midi_pitch() {
    for (pitch, delta, valid) in [
        ("G9", "1st", false),
        ("C-1", "-1st", false),
        ("F#9", "1st", true),
        ("C#-1", "-1st", true),
    ] {
        for hit in ["edge", "[middle edge]"] {
            let s = format!(
                "@kit drums\n  pad middle | note: C4\n  pad edge | note: {pitch}\n@clip beat\n  - k | preset: drums, transpose: {delta}\n    @0 {hit} q"
            );
            if valid {
                assert!(validate(&parse_document(&s).unwrap()).is_empty());
            } else {
                let f = one(&s, "authored.transpose", "beat", delta);
                assert_eq!(f.entry.as_deref(), Some("k"));
            }
        }
    }
}

#[test]
fn hosted_assignments_bind_by_native_id_per_device() {
    use oc_dsl::address::ParameterIdentity;
    for body in [
        "@preset p | source: clap\n  params: {\"A\"#7: 0, \"B\"#7: 1}",
        "@bus b\n  effects:\n    - plugin(\"example\"): \"A\"#7=0, \"B\"#7=1",
    ] {
        syntax(body, "authored.duplicate", "\"B\"#7");
        let mut valid = parse(&body.replace("\"B\"#7", "\"B\"#8")).unwrap();
        assert!(valid.validate().is_empty());
        let assignments = if let Some(p) = valid.presets.first_mut() {
            &mut p.make_mut().params
        } else {
            &mut valid.buses[0].make_mut().effects[0].attributes
        };
        let ParameterIdentity::Hosted { id, .. } = &mut assignments[1].0 else {
            panic!()
        };
        *id = 7;
        assert!(matches!(
            valid.validate()[0].kind,
            FindingKind::DuplicateParameter { .. }
        ));
        let wire = serde_json::to_vec(&valid).unwrap();
        assert!(serde_json::from_slice::<Project>(&wire).is_err());
    }
    let s = "@preset p | source: vst3\n  params: {\"A\"#7: 0}\n  effects:\n    - plugin(\"example\"): \"B\"#7=1";
    assert!(validate(&parse_document(s).unwrap()).is_empty());
}

#[test]
fn controller_aliases_are_scoped_to_their_receiver() {
    let source = r#"@preset p | source: builtin
@clip c
  - x | preset: p
    @0 C4
  - y | preset: p
    @0 D4
@clip a | automation: clip(c).x.mod
  @1 50%
@clip b | automation: clip(c).x.modulation
  @1 50%
@track t
  clip: c [0 - 2]
  clip: a [0 - 1]
  clip: b [0 - 1]"#;
    one(
        source,
        "authored.automation_overlap",
        "b",
        "clip: b [0 - 1]",
    );
    for clean in [
        source.replace("clip: b [0 - 1]", "clip: b [1 - 2]"),
        source.replace("x.modulation", "y.modulation"),
        source.replace("source: builtin", "source: vst3"),
        source
            .replace("x.modulation", "x.damper")
            .replace("x.mod", "x.sustain"),
        source
            .replace("x.modulation", "x.\"A\"#8")
            .replace("x.mod", "x.\"A\"#7")
            .replace("source: builtin", "source: clap"),
    ] {
        let doc = parse_document(&clean).unwrap();
        assert!(validate(&doc).is_empty(), "{clean}");
        assert!(doc.project.validate().is_empty());
        assert_eq!(parse(&serialize(&doc.project)).unwrap(), doc.project);
    }
}

#[test]
fn mix_points_use_the_target_unit_domain() {
    for (target, valid, bad, domain) in [
        (
            "bus(b).pan",
            ["-1", "1", "0.999"],
            ["-1.01", "2", "50%"],
            ValueDomain::Pan,
        ),
        (
            "master.vol",
            ["-3dB", "0%", "-inf"],
            ["440Hz", "-1%", "1s"],
            ValueDomain::Level,
        ),
        (
            "bus(b).to(master)",
            ["0dB", "100%", "120%"],
            ["1st", "-2%", "-0.5"],
            ValueDomain::Level,
        ),
    ] {
        let source =
            |n: &str| format!("@bus b\n@clip lane | automation: {target}\n  @1 {n} curve=linear");
        for n in valid {
            assert!(
                validate(&parse_document(&source(n)).unwrap()).is_empty(),
                "{target} {n}"
            );
        }
        for n in bad {
            let f = one(&source(n), "authored.invalid_value", "lane", n);
            assert!(
                matches!(f.kind,FindingKind::InvalidValue{domain:actual,subject:ValueSubject::Automation{..},..} if actual==domain)
            );
        }
    }
}

#[test]
fn hosted_values_use_normalized_numbers_or_physical_units() {
    for (template, owner) in [
        (
            "@preset p | source: clap\n  params: {\"A\"#2: 1, \"B\"#7: VALUE}",
            "p",
        ),
        (
            "@bus b\n  effects:\n    - x | plugin(\"test\"): ratio=2:1, \"Gain\"#7=VALUE",
            "b",
        ),
        (
            "@preset p | source: vst3\n@clip c\n  - x | preset: p\n    @0 C4\n@clip lane | automation: clip(c).x.\"Gain\"#7\n  @1 VALUE",
            "lane",
        ),
    ] {
        for value in ["0", "0.999", "1", "0%", "100%", "440Hz", "4s", "3dB"] {
            let s = template.replace("VALUE", value);
            let doc = parse_document(&s).unwrap();
            assert!(validate(&doc).is_empty(), "{s}");
            assert!(doc.project.validate().is_empty());
        }
        for value in ["1.5", "1.0001", "-0.01", "-1%", "100.01%"] {
            let f = one(
                &template.replace("VALUE", value),
                "authored.invalid_value",
                owner,
                value,
            );
            assert!(matches!(
                f.kind,
                FindingKind::InvalidValue {
                    domain: ValueDomain::Hosted,
                    ..
                }
            ));
        }
    }
}

#[test]
fn zero_elapsed_points_require_extent() {
    for at in ["0s", "0ms", "1s-1000ms", "0q+0s"] {
        let s = format!("@clip lane | automation: master.vol\n  @{at} 10%");
        syntax(&s, "authored.missing_extent", "lane");
        let explicit = s.replace("lane |", "lane | length: 1q,");
        let mut d = parse_document(&explicit).unwrap();
        assert!(validate(&d).is_empty());
        d.project.clips[0].make_mut().authored_length = None;
        assert!(matches!(
            d.project.validate()[0].kind,
            FindingKind::MissingExtent
        ));
    }
}

#[test]
fn elapsed_points_are_ordered_before_and_after_placement() {
    for (first, next) in [
        ("2s", "1s"),
        ("1s", "1000ms"),
        ("2q+1s", "2q+0.5s"),
        ("3q+1s", "2q+1s"),
    ] {
        for placement in ["", "\n@track row\n  clip: lane [0 - 4]"] {
            let bad = format!("@{next} 20%");
            let s =
                format!("@clip lane | automation: master.vol\n  @{first} 10%\n  {bad}{placement}");
            one(&s, "authored.local_position", "lane", &bad);
        }
    }
    let s = "@clip lane | automation: master.vol\n  @1s 10%\n  @1.5q 20%";
    assert!(validate(&parse_document(s).unwrap()).is_empty());
    let placed =
        |tempo| format!("@project | tempo: {tempo}\n{s}\n@track row\n  clip: lane [0 - 4]");
    one(&placed(120), "authored.local_position", "lane", "@1.5q 20%");
    assert!(validate(&parse_document(&placed(60)).unwrap()).is_empty());
    for s in [
        "@clip lane | automation: master.vol\n  @0s 10%\n  @1ms 20%",
        "@clip lane | automation: master.vol\n  @0.5s 10%\n  @q+0.5s 20%\n  @3s 30%",
        "@clip lane | automation: master.vol, length: q\n  @0s 10%",
    ] {
        let d = parse_document(s).unwrap();
        assert!(validate(&d).is_empty());
        assert!(d.project.validate().is_empty());
    }
}

#[test]
fn indexed_synth_paths_bind_in_patches_and_automation() {
    let source = r#"@preset p | source: builtin, plugin: "builtin.open_synth"
  params: {mod.1.source: 2, mod.1.destination: 10, mod.1.amount: 0.3}
@clip a
  - x | preset: p
    @0 A4 w
@clip env | automation: clip(a).x.mod.1.amount
  @0 0.3
  @1 0.4
@track t
  clip: a [0 - 4]
  clip: env [0 - 2]"#;
    let doc = parse_document(source).unwrap();
    assert!(validate(&doc).is_empty());
    let text = serialize(&doc.project);
    assert_eq!(parse(&text).unwrap(), doc.project);
    let score = doc.project.lower().unwrap();
    for key in ["mod.1.source", "mod.1.destination", "mod.1.amount"] {
        assert!(score.presets[0].params.iter().any(|(k, _)| k == key));
    }
    let lane = score.tracks[0].automation_lane(0).unwrap();
    assert_eq!(
        oc_dsl::automation::decode_plugin_automation_param(&lane.param).as_deref(),
        Some("mod.1.amount")
    );
    for address in [
        "clip(a).1.mod.1.amount",
        "clip(a).x.out(1).mix.vol",
        "preset(p).1",
        "preset(p).mod.0.amount",
        "preset(p).other.1.name",
    ] {
        assert!(
            oc_dsl::address::parse_address(address).is_err(),
            "{address}"
        );
    }
}

#[path = "validate_synth.rs"]
mod synth;

#[test]
fn duplicate_pads_preserve_the_first_mapping_per_kit() {
    let text = "@kit drums\n  pad kick | note: C4\n  pad kick | note: G9\n@kit other\n  pad kick | note: G9\n@clip beat\n  - d | preset: drums, transpose: 1st\n    @0 kick q";
    one(
        text,
        "authored.duplicate_name",
        "drums",
        "pad kick | note: G9",
    );
}

#[test]
fn route_scope_resolves_the_named_placement_and_its_clip() {
    let prefix = r#"@preset p | source: builtin
  effects:
    - compression: ratio=2:1
@clip c
  - i | preset: p
    @0 C4 q
@clip d | sample: "sample.wav"
@track t
  clip: d [0 - 1], name: wrong
  clip: c [1 - 2], name: right
"#;
    for scope in ["wrong", "missing", "right"] {
        let route = format!("clip(c).i.out(main).fx1.sidechain1: {{scope: placement({scope})}}");
        let text = format!("{prefix}@bus b | routes: [{route}]");
        if scope == "right" {
            let doc = parse_document(&text).unwrap();
            assert!(validate(&doc).is_empty());
            assert!(doc.project.validate().is_empty());
        } else {
            one(&text, "authored.unknown_route", "b", &route);
        }
    }
}

#[test]
fn repeated_port_queries_match_the_declared_inventory() {
    use oc_dsl::address::resolve_output_selector;
    let text = "@preset p | source: vst3\n@clip c\n  - d | preset: p\n    @0 C4 q\n  - d.room\n  - d.missing\n  - d.out12";
    let doc = parse_document(text).unwrap();
    assert!(validate(&doc).is_empty());
    let ClipContent::Instrument(content) = &doc.project.clips[0].content else {
        panic!()
    };
    let preset = doc.project.presets[0].id;
    let mut caps = Capabilities::default();
    let ports = [(0, "missing"), (20, "room"), (7, "room"), (3, "other")].map(|(number, name)| {
        OutputPortDeclaration {
            number,
            name: Some(name.into()),
        }
    });
    caps.outputs.insert(preset, ports.to_vec());
    let findings = validate_with(&doc, &caps);
    assert_eq!(findings.len(), content.outputs.len());
    for (finding, output) in findings.iter().zip(&content.outputs) {
        let FindingKind::InvalidOutput { cause, .. } = &finding.kind else {
            panic!("{finding:?}")
        };
        assert_eq!(
            cause,
            &resolve_output_selector(&output.selector, &ports).unwrap_err()
        );
    }
    caps.outputs.insert(preset, vec![]);
    let empty = validate_with(&doc, &caps);
    assert_eq!(empty.len(), content.outputs.len());
    assert!(
        empty
            .iter()
            .all(|f| matches!(f.kind, FindingKind::InvalidOutput { .. }))
    );
    caps.outputs.insert(
        preset,
        [(2, "room"), (3, "missing"), (12, "other")]
            .map(|(number, name)| OutputPortDeclaration {
                number,
                name: Some(name.into()),
            })
            .to_vec(),
    );
    assert!(validate_with(&doc, &caps).is_empty());
}

#[test]
fn invalid_port_list_is_charged_before_copying_its_inventory() {
    let text = "@preset p | source: clap\n@clip c\n  - d | preset: p\n    @0 C4 q\n  - d.missing\n  - d.another";
    let doc = parse_document(text).unwrap();
    let mut caps = Capabilities::default();
    caps.outputs.insert(
        doc.project.presets[0].id,
        (1..=64)
            .map(|number| OutputPortDeclaration {
                number,
                name: Some(format!("p{number}")),
            })
            .collect(),
    );
    let findings = validate_with(&doc, &caps);
    assert_eq!(findings.len(), 2);
    assert!(
        findings
            .iter()
            .all(|f| f.code() == "authored.invalid_output")
    );
    caps.max_expansion_bytes = Some(1024);
    let findings = validate_with(&doc, &caps);
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0].code(), "authored.limit");
    assert_eq!(findings[0].span.unwrap().text(text), Some("- d.missing"));
    let detached = doc.project.validate_with(&caps);
    assert_eq!(detached.len(), 1);
    assert_eq!(detached[0].code(), "authored.limit");
    assert_eq!(detached[0].span, None);
}

#[test]
fn missing_layer_and_hit_charge_the_pad_inventory_before_cloning() {
    use std::fmt::Write;
    let mut kit = String::from("@kit k\n");
    for i in 0..64 {
        writeln!(kit, "  pad k{i} | note: C4").unwrap();
    }
    let caps = Capabilities {
        max_expansion_bytes: Some(64 * size_of::<String>() - 1),
        ..Default::default()
    };
    for (entry, token) in [
        ("", "layer missing | low: 1, high: 127, sample: \"a.wav\""),
        ("@clip c\n  - drums | preset: k\n  ", "@0 missing q"),
    ] {
        let text = format!("{kit}{entry}  {token}");
        let doc = parse_document(&text).unwrap();
        let findings = validate(&doc);
        let FindingKind::UnknownPad { available, .. } = &findings[0].kind else {
            panic!("{findings:?}")
        };
        assert_eq!(available.len(), 64);
        let findings = validate_with(&doc, &caps);
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].code(), "authored.limit");
        assert_eq!(findings[0].span.unwrap().text(&text), Some(token));
        let detached = doc.project.validate_with(&caps);
        assert_eq!(detached.len(), 1);
        assert_eq!(detached[0].code(), "authored.limit");
        assert_eq!(detached[0].span, None);
    }
}

fn short_clips(count: usize) -> String {
    // The second onset equals 1/129q without producing a second precision warning.
    use std::fmt::Write;
    let mut text = String::from("@preset p | source: builtin\n");
    for i in 0..count {
        writeln!(
            text,
            "@clip c{i} | length: q\n  - d | preset: p\n    @0 C4 1/129q\n    @1/3q-14/43q D4 2q"
        )
        .unwrap();
    }
    text
}

#[test]
fn advisory_reports_account_for_both_warning_kinds_at_the_last_slot() {
    use oc_dsl::ParseWarningKind::Omitted;
    for n in [
        MAX_DIAGNOSTICS - MAX_AUTHORING_WARNINGS + 1,
        MAX_DIAGNOSTICS - 1,
        MAX_DIAGNOSTICS,
    ] {
        let text = short_clips(n);
        let doc = parse_document(&text).unwrap();
        assert_eq!(validate(&doc).len(), n);
        assert_eq!(doc.project.validate().len(), n);
        let Diagnostics {
            hints, findings, ..
        } = diagnostics(&doc);
        assert_eq!(hints.len() + findings.len(), MAX_DIAGNOSTICS);
        assert_eq!(findings.len(), n.min(MAX_DIAGNOSTICS - 1));
        assert!(findings.iter().all(|f| f.kind == FindingKind::ShortLength));
        let index = hints.len() - 1;
        let count = n - index;
        assert_eq!(hints[index].kind, Omitted { count });
        assert_eq!(
            hints[index].span.start(),
            text.match_indices("1/129q").nth(index).unwrap().0
        );
        assert_eq!(
            hints[index].hint.contains("1 semantic warning"),
            n == MAX_DIAGNOSTICS
        );
        assert_eq!(doc.warnings.len(), MAX_AUTHORING_WARNINGS);
    }
    let text = short_clips(MAX_DIAGNOSTICS + 1);
    let doc = parse_document(&text).unwrap();
    let Diagnostics {
        hints, findings, ..
    } = diagnostics(&doc);
    assert!(hints.len() + findings.len() <= MAX_DIAGNOSTICS);
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0].kind, FindingKind::Limit);
    assert_eq!(
        findings[0].span.unwrap().start(),
        text.rfind("length: q").unwrap() + "length: ".len()
    );
    assert_eq!(doc.project.validate()[0].kind, FindingKind::Limit);
}

#[test]
fn warnings_never_hide_an_error_or_move_the_first_excess_site() {
    let room = MAX_DIAGNOSTICS - MAX_AUTHORING_WARNINGS;
    let missing = "@track row\n  clip: missing [0 - 1]";
    for n in [room - 1, room, room + 1, MAX_DIAGNOSTICS] {
        let mut text = short_clips(n);
        if n < room {
            // Fill the authoring budget while leaving one semantic slot free.
            text.push_str("    @0 C4 1/129q\n");
        }
        text.push_str(missing);
        let doc = parse_document(&text).unwrap();
        let Diagnostics {
            hints, findings, ..
        } = diagnostics(&doc);
        assert!(hints.len() + findings.len() <= MAX_DIAGNOSTICS);
        let error = findings.last().unwrap();
        assert_eq!(error.severity(), Severity::Error);
        if n < room {
            assert_eq!(hints.len() + findings.len(), MAX_DIAGNOSTICS);
            assert_eq!(error.code(), "authored.missing_clip");
        } else {
            assert_eq!(findings.len(), 1);
            assert_eq!(error.code(), "authored.limit");
        }
        let token = if n > room {
            "q"
        } else {
            "clip: missing [0 - 1]"
        };
        assert_eq!(error.span.unwrap().text(&text), Some(token));
        let detached = doc.project.validate();
        if n == MAX_DIAGNOSTICS {
            assert_eq!(detached[0].kind, FindingKind::Limit);
        } else {
            assert!(detached.iter().any(|f| f.code() == "authored.missing_clip"));
        }
    }
}

#[test]
fn authored_dynamic_eq_reports_dormant_modes_and_accepts_crossing_zero() {
    let diagnostics = |settings: &str, lanes: &str| {
        let text = format!("@bus wet\n  effects:\n    - dynamic_eq: {settings}\n{lanes}");
        let doc = parse_document(&text).unwrap();
        validate(&doc)
    };
    let q = "@clip q | automation: bus(wet).fx1.band1_q\n  @1 2\n";
    assert!(
        diagnostics("band1_width=1", q)
            .iter()
            .any(|issue| issue.code() == "authored.inactive_dynamic_eq")
    );
    let width = "@clip width | automation: bus(wet).fx1.band1_width\n  @1 1\n  @2 0\n";
    assert!(
        diagnostics("band1_type=low_shelf", width)
            .iter()
            .any(|issue| issue.code() == "authored.inactive_dynamic_eq")
    );
    assert!(
        !diagnostics("band1_width=1", &format!("{q}{width}"))
            .iter()
            .any(|issue| issue.code() == "authored.inactive_dynamic_eq")
    );
}

#[test]
fn dynamic_eq_width_checks_authored_fields_before_defaults() {
    let source = |params: &str| format!("@bus wet\n  effects:\n    - dynamic_eq: {params}");
    for params in [
        "band1_q=2",
        "band1_width=1.25oct, band2_q=2",
        "band1_type=notch, band1_width=\"1.25oct\"",
        "band12_width=8, band12_type=band_pass",
        "band2_q=2, band2_width=0",
    ] {
        let text = source(params);
        let doc = parse_document(&text).unwrap();
        assert!(validate(&doc).is_empty(), "{params}");
        assert!(doc.project.validate().is_empty(), "{params}");
        assert_eq!(parse(&serialize(&doc.project)).unwrap(), doc.project);
        parse(&text).unwrap().lower().unwrap();
    }
    for (params, token, domain) in [
        (
            "band1_width=1oct, band1_q=1",
            "1oct",
            ValueDomain::DynamicEqWidthWithQ,
        ),
        (
            "band1_q=2, band1_width=2",
            "2",
            ValueDomain::DynamicEqWidthWithQ,
        ),
        (
            "band1_width=8.01oct",
            "8.01oct",
            ValueDomain::DynamicEqWidth,
        ),
        ("band1_width=-1", "-1", ValueDomain::DynamicEqWidth),
        ("band1_width=1Hz", "1Hz", ValueDomain::DynamicEqWidth),
        (
            "band1_width=1, band1_type=low_cut",
            "1",
            ValueDomain::DynamicEqWidth,
        ),
        ("low_cut_width=1", "1", ValueDomain::DynamicEqWidth),
        ("band13_width=1", "1", ValueDomain::DynamicEqWidth),
    ] {
        let f = one(&source(params), "authored.invalid_value", "wet", token);
        assert!(
            matches!(
                parse(&source(params)).unwrap().lower(),
                Err(lowering::LowerError::InvalidProject)
            ),
            "{params}"
        );
        assert!(matches!(f.kind, FindingKind::InvalidValue {domain: d, ..} if d == domain));
    }
}

#[test]
fn sample_route_options_report_master_buses_duplicates_and_detectors() {
    let source = r#"@preset p | source: builtin, plugin: "builtin.open_synth"
  effects:
    - duck | compression: ratio=4:1
@bus "Master"
@bus room
  effects:
    - key | compression: ratio=4:1
@clip bed | sample: "bed.wav"
@clip lead
  - keys | preset: p
    @0 C4 q
@clip spot | sample: "spot.wav", routes: [room: {name: wet}, room]

@track row
  clip: bed [0 - 1]
  clip: lead [0 - 1]
  clip: spot [1 - 2]
"#;
    let project = parse(source).unwrap();
    let caps = Capabilities::default();
    let bed = project.clips[0].id;
    let lead = project.clips[1].id;
    let spot = project.clips[2].id;

    // Instrument clip is not a sample source.
    assert!(
        project
            .sample_route_options(lead, None, &caps)
            .unwrap()
            .is_none()
    );

    // Top-level sample with implicit Master: Master is Duplicate on add, allowed when replacing index 0.
    let add = project
        .sample_route_options(bed, None, &caps)
        .unwrap()
        .unwrap();
    assert_eq!(add.choices.len(), 3);
    assert_eq!(add.choices[0].to, BusRouteTarget::Master);
    assert_eq!(add.choices[0].refusal, Some(RouteRefusal::Duplicate));
    assert_eq!(add.choices[1].refusal, None); // bus named "Master" stays distinct from Master sink
    assert_eq!(add.choices[2].refusal, None);
    assert!(add.detectors.iter().any(|d| d.label == "key"));
    assert!(add.detectors.iter().any(|d| d.label == "duck"));

    let replace = project
        .sample_route_options(bed, Some(0), &caps)
        .unwrap()
        .unwrap();
    assert_eq!(replace.choices[0].refusal, None);

    // Sample with named and unnamed routes to room: adding another unnamed route to room is Duplicate,
    // replacing the unnamed route (index 1) keeps room available, and replacing the named route (index 0) keeps room available.
    let spot_add = project
        .sample_route_options(spot, None, &caps)
        .unwrap()
        .unwrap();
    let room_id = project.buses[1].id;
    assert_eq!(
        spot_add
            .choices
            .iter()
            .find(|c| c.to == BusRouteTarget::Bus { bus_id: room_id })
            .unwrap()
            .refusal,
        Some(RouteRefusal::Duplicate)
    );
    let spot_replace_named = project
        .sample_route_options(spot, Some(0), &caps)
        .unwrap()
        .unwrap();
    assert_eq!(
        spot_replace_named
            .choices
            .iter()
            .find(|c| c.to == BusRouteTarget::Bus { bus_id: room_id })
            .unwrap()
            .refusal,
        None
    );
}

#[test]
fn exciter_checks_the_authored_insert_before_rendering() {
    for (owner, chain) in [
        ("Tone", "@preset Tone | source: builtin\n  effects:\n    "),
        (
            "Kit",
            "@preset Kit | source: clap\n  effects:\n    out(2):\n      ",
        ),
        ("air", "@bus air\n  effects:\n    "),
        ("master", "@master\n  effects:\n    "),
    ] {
        let text = format!(
            "{chain}- texture | exciter: amount=27%, drive=7dB, character=54%, low_freq=6200Hz, high_freq=14800Hz, output=-0.15dB"
        );
        let f = one(&text, "authored.invalid_value", owner, "6200Hz");
        for word in ["texture", "low_freq", "9000", "12000", "Hz"] {
            assert!(f.to_string().contains(word), "{f}");
        }
    }
}

#[test]
fn exciter_checks_units_and_limits_including_both_frequency_edges() {
    let source = |params: &str| format!("@bus air\n  effects:\n    - exciter: {params}");
    for params in [
        "low_freq=9kHz, high_freq=14kHz, amount=0%, character=100%, drive=0dB, output=-12dB",
        "low_freq=12000Hz, high_freq=20000Hz, amount=100%, character=0%, drive=24dB, output=12dB",
        "low_freq=9300, amount=0.5, character=1, bypass=true",
    ] {
        let text = source(params);
        let doc = parse_document(&text).unwrap();
        assert_eq!(validate(&doc), vec![], "{params}");
        doc.project.lower().unwrap();
    }
    for (key, token) in [
        ("low_freq", "12.01kHz"),
        ("high_freq", "13999Hz"),
        ("high_freq", "20001Hz"),
        ("low_freq", "9500dB"),
        ("drive", "7%"),
        ("character", "110%"),
        ("amount", "1.1"),
        ("drive", "25dB"),
        ("output", "-13dB"),
    ] {
        let text = source(&format!("{key}={token}"));
        one(&text, "authored.invalid_value", "air", token);
        assert!(parse(&text).unwrap().lower().is_err(), "{text}");
    }
}

#[test]
fn exciter_automation_checks_the_control_at_the_point() {
    let text = "@bus air\n  effects:\n    - texture | exciter: drive=6dB\n@clip sweep | automation: bus(air).fx(texture).low_freq\n  @0 9kHz\n  @1 6200Hz";
    one(text, "authored.invalid_value", "sweep", "6200Hz");
    let valid = text.replace("6200Hz", "12000Hz");
    assert!(parse(&valid).unwrap().validate().is_empty());
}
