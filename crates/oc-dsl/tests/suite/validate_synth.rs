use super::*;
use oc_dsl::authored::validation::Severity;

const SYNTH: &str = r#"builtin, plugin: "builtin.open_synth""#;

fn valid(source: &str) -> Project {
    let doc = parse_document(source).unwrap();
    assert!(validate(&doc).is_empty(), "{source}");
    assert!(doc.project.validate().is_empty());
    assert_eq!(parse(&serialize(&doc.project)).unwrap(), doc.project);
    doc.project
}

fn writers(device: &str, a: &str, b: &str, value: &str) -> String {
    format!(
        "@preset p | source: {device}\n@clip c\n  - x | preset: p\n    @0 C4\n  - y | preset: p\n    @0 E4\n@clip a | automation: clip(c).x.{a}\n  @1 {value}\n@clip b | automation: clip(c).x.{b}\n  @1 {value}\n@track t\n  clip: c [0 - 2]\n  clip: a [0 - 1]\n  clip: b [0 - 1]"
    )
}

#[test]
fn aliases_collide_only_on_the_same_active_receiver() {
    for (device, a, b, value) in [
        (SYNTH, "sustain", "amp.sustain", "50%"),
        ("builtin", "osc.waveform", "waveform", "1"),
        (SYNTH, "mod.01.amount", "mod.1.amount", "0.2"),
        (SYNTH, "macro.008", "macro.8", "20%"),
        ("soundfont, program: 0", "bend", "pitch_bend", "1st"),
    ] {
        let s = writers(device, a, b, value);
        one(&s, "authored.automation_overlap", "b", "clip: b [0 - 1]");
        valid(&s.replace("clip: b [0 - 1]", "clip: b [1 - 2]"));
        valid(&s.replace(&format!("x.{b}"), &format!("y.{b}")));
        let shared = s.replace("clip(c).x.", "preset(p).");
        one(
            &shared,
            "authored.automation_overlap",
            "b",
            "clip: b [0 - 1]",
        );
    }
    for (a, b) in [
        ("env3.sustain", "env4.sustain"),
        ("waveform", "osc.b.waveform"),
        ("mod.1.amount", "mod.2.amount"),
    ] {
        valid(&writers(SYNTH, a, b, "1"));
    }
    for device in ["vst3", "builtin, plugin: \"other\""] {
        valid(&writers(device, "sustain", "amp.sustain", "1"));
        valid(&writers(device, "mod.01.amount", "mod.1.amount", "99"));
    }
}

#[test]
fn duplicate_patch_assignments_use_the_schema_key() {
    for (a, b) in [
        ("sustain", "amp.sustain"),
        ("waveform", "osc.waveform"),
        ("mod.01.amount", "mod.1.amount"),
    ] {
        let s = format!("@preset p | source: {SYNTH}\n  params: {{{a}: 0, {b}: 1}}");
        let f = one(&s, "authored.duplicate", "p", b);
        assert!(matches!(f.kind, FindingKind::DuplicateParameter { .. }));
        valid(&s.replace(SYNTH, "vst3"));
    }
    valid(&format!(
        "@preset p | source: {SYNTH}\n  params: {{env3.sustain: 0, env4.sustain: 1, mod.1.amount: 0, mod.2.amount: 1}}"
    ));
}

#[test]
fn patches_and_points_share_native_units_and_ranges() {
    for (key, good, bad) in [
        ("mod.1.amount", ["-1", "1"], ["440Hz", "99", "-1.01"]),
        ("amp.release", ["0s", "20s"], ["21s", "1Hz", "20.001"]),
        ("release", ["0", "20000ms"], ["21", "440Hz", "100.1%"]),
        ("sustain", ["0%", "100%"], ["1.01", "-0.01", "3dB"]),
        ("cutoff", ["20Hz", "20kHz"], ["19Hz", "21kHz", "20s"]),
        ("sub.fine_cents", ["-100ct", "1st"], ["101ct", "2st", "1s"]),
        ("waveform", ["0", "6"], ["7", "-1", "1s"]),
        ("lfo.rate_x10", ["0", "1"], ["2", "-1", "1Hz"]),
    ] {
        let patch = format!("@preset p | source: {SYNTH}\n  params: {{{key}: VALUE}}");
        let lane = format!(
            "@preset p | source: {SYNTH}\n@clip c\n  - x | preset: p\n    @0 C4\n@clip lane | automation: clip(c).x.{key}\n  @1 VALUE\n@track t\n  clip: c [0 - 2]"
        );
        for (source, owner) in [
            (patch, "p"),
            (lane.clone(), "lane"),
            (lane.replace("clip(c).x.", "preset(p)."), "lane"),
        ] {
            for v in good.into_iter().chain(["0%", "100%"]) {
                let source = source.replace("VALUE", v);
                if key == "waveform" && matches!(v, "6" | "100%") {
                    let finding = one(&source, "authored.synth_missing_source", owner, v);
                    assert_eq!(finding.severity(), Severity::Warning);
                } else {
                    valid(&source);
                }
            }
            for v in bad {
                let s = source.replace("VALUE", v);
                let f = one(&s, "authored.invalid_value", owner, v);
                assert!(matches!(
                    f.kind,
                    FindingKind::InvalidValue {
                        domain: ValueDomain::Synth,
                        ..
                    }
                ));
                valid(&s.replace(SYNTH, "clap"));
            }
        }
    }
    valid(&format!(
        "@preset p | source: {SYNTH}\n  params: {{waveform: saw, osc.b.waveform: \"sine\", lfo.rate_x10: true, lfo.rate: 0.005Hz}}"
    ));
}

#[test]
fn named_synth_choices_lower_to_their_numeric_controls() {
    let preset = format!("@preset p | source: {SYNTH}");
    let project = format!(
        r#"{preset}
  params: {{waveform: sine, osc.b.waveform: "sQuAre", sub.waveform: "Round Rect", fx.1.type: "delay"}}
@clip line
  - inst | preset: p
    @0 C4 q
@track row
  clip: line [0 - 2]"#
    );
    let score = valid(&project).lower().unwrap();
    let params = &score.presets[0].params;
    for (key, value) in [
        ("osc.a.waveform", 0.),
        ("osc.b.waveform", 2.),
        ("sub.waveform", 1.),
        ("fx.1.type", 3.),
    ] {
        assert!(
            params
                .iter()
                .any(|(k, v)| k == key && v.as_f64() == Some(value))
        );
    }
    one(
        &project.replace("sine", "invalid_mode"),
        "authored.invalid_value",
        "p",
        "invalid_mode",
    );
    one(
        &project.replace("sine", "granular"),
        "authored.synth_missing_source",
        "p",
        "granular",
    );
}

#[test]
fn concrete_fx_slot_units_validate_and_lower_identically_to_bare_values() {
    let project = |rack: &str| {
        format!(
            r#"@preset p | source: {SYNTH}
  params: {{{rack}}}
@clip line
  - inst | preset: p
    @0 C4 q
@track row
  clip: line [0 - 2]"#
        )
    };

    // Delay time in seconds, milliseconds, bare number, and declared before fx.1.type
    // must all validate cleanly and lower to identical playback parameters.
    let seconds = valid(&project(
        "fx.1.type: delay, fx.1.time: 0.375s, fx.1.mix: 20%",
    ))
    .lower()
    .unwrap();
    let millis = valid(&project(
        "fx.1.time: 375ms, fx.1.type: delay, fx.1.mix: 0.2",
    ))
    .lower()
    .unwrap();
    let bare = valid(&project(
        "fx.1.type: delay, fx.1.time: 0.375, fx.1.mix: 0.2",
    ))
    .lower()
    .unwrap();
    let param = |score: &oc_dsl::ast::Project, name: &str| {
        score.presets[0]
            .params
            .iter()
            .find(|(k, _)| k == name)
            .and_then(|(_, v)| v.as_f64())
    };
    for score in [&seconds, &millis, &bare] {
        assert_eq!(param(score, "fx.1.time"), Some(0.375));
        assert!((param(score, "fx.1.mix").unwrap() - 0.2).abs() < 1e-12);
    }

    // Other dimensioned rack units: ms (compressor attack), bare ratio (compressor ratio),
    // kHz/dB (eq3), percent (bode output_width), and string path (conv ir_file).
    let mixed = valid(&project(concat!(
        "fx.1.type: compressor, fx.1.attack: 10ms, fx.1.ratio: 4, ",
        "fx.2.type: eq3, fx.2.low_freq: 0.25kHz, fx.2.low: -3dB, ",
        "fx.3.type: bode, fx.3.output_width: 150%, ",
        "fx.4.type: conv, fx.4.predelay: 20ms, fx.4.ir_file: \"assets/Impulse.wav\"",
    )))
    .lower()
    .unwrap();
    assert!((param(&mixed, "fx.1.attack").unwrap() - 10.0).abs() < 1e-9);
    assert!((param(&mixed, "fx.1.ratio").unwrap() - 4.0).abs() < 1e-9);
    assert!((param(&mixed, "fx.2.low_freq").unwrap() - 250.0).abs() < 1e-9);
    assert!((param(&mixed, "fx.2.low").unwrap() - (-3.0)).abs() < 1e-9);
    assert!((param(&mixed, "fx.3.output_width").unwrap() - 150.0).abs() < 1e-9);
    assert!((param(&mixed, "fx.4.predelay").unwrap() - 0.02).abs() < 1e-9);
    assert!(mixed.presets[0].params.iter().any(|(k, v)| {
        k == "fx.4.ir_file"
            && matches!(v, oc_dsl::ast::ParamValue::String(s) if s == "assets/Impulse.wav")
    }));

    // Wrong units and out-of-range values fail at validation time as well as lowering.
    one(
        &project("fx.1.type: delay, fx.1.time: 440Hz"),
        "authored.invalid_value",
        "p",
        "440Hz",
    );
    one(
        &project("fx.1.type: delay, fx.1.time: 99s"),
        "authored.invalid_value",
        "p",
        "99s",
    );

    // State-backed OpenSynth presets inherit rack slot types from the state file:
    // keep dimensioned overrides typed through lowering so the loader resolves
    // seconds/milliseconds against the concrete slot schema, while still refusing
    // units that no FX parameter accepts.
    let file_seconds = valid(&project(
        "open_synth_state_file: \"delay.json\", fx.1.time: 0.375s",
    ))
    .lower()
    .unwrap();
    let file_millis = valid(&project(
        "open_synth_state_file: \"delay.json\", fx.1.time: 375ms",
    ))
    .lower()
    .unwrap();
    let file_bare = valid(&project(
        "open_synth_state_file: \"delay.json\", fx.1.time: 0.375",
    ))
    .lower()
    .unwrap();
    let raw_param = |score: &oc_dsl::ast::Project, name: &str| {
        score.presets[0]
            .params
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.clone())
    };
    assert_eq!(
        raw_param(&file_seconds, "fx.1.time"),
        Some(oc_dsl::ast::ParamValue::Time(0.375))
    );
    assert_eq!(
        raw_param(&file_millis, "fx.1.time"),
        Some(oc_dsl::ast::ParamValue::Time(0.375))
    );
    assert_eq!(
        raw_param(&file_bare, "fx.1.time"),
        Some(oc_dsl::ast::ParamValue::Number(0.375))
    );
    one(
        &project("open_synth_state_file: \"delay.json\", fx.1.time: 440Hz"),
        "authored.invalid_value",
        "p",
        "440Hz",
    );
}

#[test]
fn synth_invalid_values_name_the_owner_key_units_and_range() {
    let preset = format!("@preset p | source: {SYNTH}");
    let patch = format!("{preset}\n  params: {{cutoff: 20s}}");
    let lane = format!(
        "{preset}\n@clip c\n  - x | preset: p\n    @0 C4\n@clip lane | automation: preset(p).output.gain\n  @1 -6dB\n@track t\n  clip: c [0 - 2]"
    );
    for (source, owner, token, target, range) in [
        (
            &patch,
            "p",
            "20s",
            "preset 'p' parameter 'filter.cutoff'",
            "20Hz to 20000Hz",
        ),
        (
            &lane,
            "lane",
            "-6dB",
            "automation target preset(p).output.gain",
            "a bare number from",
        ),
    ] {
        let finding = one(source, "authored.invalid_value", owner, token);
        let message = finding.to_string();
        assert!(
            message.contains(target) && message.contains(range),
            "{message}"
        );
        assert!(finding.hint().contains("range"));
    }
}

#[test]
fn synth_capability_warnings_use_the_authored_assignment_or_point() {
    let preset = format!("@preset p | source: {SYNTH}");
    for (key, value, code, label) in [
        ("waveform", "5", "authored.synth_missing_source", "Granular"),
        (
            "osc.b.waveform",
            "6",
            "authored.synth_missing_source",
            "Spectral",
        ),
    ] {
        let source = format!("{preset}\n  params: {{{key}: {value}}}");
        let finding = one(&source, code, "p", value);
        assert_eq!(finding.severity(), Severity::Warning);
        let message = finding.to_string();
        assert!(message.contains(label), "{message}");
        if key == "waveform" {
            assert!(message.contains("osc.a.waveform"));
        }
    }

    let lane = format!(
        "{preset}\n@clip c\n  - x | preset: p\n    @0 C4\n@clip lane | automation: preset(p).osc.a.waveform\n  @0 1\n  @1 5\n  @2 2\n@track t\n  clip: c [0 - 4]"
    );
    let warning = one(&lane, "authored.synth_missing_source", "lane", "5");
    assert_eq!(warning.severity(), Severity::Warning);

    valid(&format!(
        "{preset}\n  params: {{osc.a.warp_mode: 1, osc.b.warp_mode: 39, waveform: 4}}"
    ));
    valid(&format!(
        "{preset}\n  state: \"patch.ocpatch\"\n  params: {{waveform: 5}}"
    ));
    valid(&format!(
        "{preset}\n  create_from: file(\"patch.ocpatch\")\n  params: {{waveform: 6}}"
    ));
    valid(&format!(
        "{preset}\n  params: {{open_synth_state_file: \"patch.ocpatch\", waveform: 5}}"
    ));
    valid("@preset p | source: clap\n  params: {waveform: 5, osc.a.warp_mode: 17}");
}

#[test]
fn authored_open_synth_can_pin_loudness_trim_in_native_db() {
    let source = format!(
        "@preset p | source: {SYNTH}\n  params: {{output.gain: 0.4, output.loudness_trim_db: 0}}\n@clip c\n  - x | preset: p\n    @0 C4\n@track t\n  clip: c [0 - 2]"
    );
    let lowered = valid(&source).lower().unwrap();
    let params = &lowered.presets[0].params;
    assert!(
        params.iter().any(|(name, value)| {
            name == "output.loudness_trim_db" && value.as_f64() == Some(0.0)
        })
    );
}

#[test]
fn authored_aliases_keep_their_spelling_and_lower_to_one_reset_key() {
    for (base, lane, canonical) in [
        ("sustain", "amp.sustain", "amp.sustain"),
        ("amp.sustain", "sustain", "amp.sustain"),
        ("mod.01.amount", "mod.1.amount", "mod.1.amount"),
        ("detune", "unison.detune", "osc.a.detune"),
        ("unison.width", "stereo_width", "osc.a.width"),
    ] {
        let s = format!(
            "@preset p | source: {SYNTH}\n  params: {{{base}: 0.5}}\n@clip c\n  - x | preset: p\n    @0 C4 w\n@clip a | automation: clip(c).x.{lane}\n  @0 0.25\n  @1 0.75\n@track t\n  clip: c [0 - 4]\n  clip: a [0 - 2]"
        );
        let p = valid(&s);
        let text = serialize(&p);
        assert!(text.contains(&format!("{base}: 0.5")));
        assert!(text.contains(&format!("clip(c).x.{lane}")));
        let score = p.lower().unwrap();
        assert_eq!(score.presets[0].params[0].0, canonical);
        assert_eq!(score.tracks[0].automation_count(), 2);
        for i in 0..2 {
            let lane = score.tracks[0].automation_lane(i).unwrap();
            assert_eq!(
                oc_dsl::automation::decode_plugin_automation_param(&lane.param).as_deref(),
                Some(canonical)
            );
        }
    }
}

#[test]
fn unison_ids_share_only_oscillator_a_controls() {
    for (field, aliases) in [
        ("unison", &["unison.voices"][..]),
        ("detune", &["unison.detune", "detune"]),
        ("width", &["unison.width", "stereo_width"]),
    ] {
        let canonical = format!("osc.a.{field}");
        let descriptor = oc_device_schema::synth::find_param(&canonical).unwrap();
        assert_eq!(descriptor.canonical(), canonical);
        assert!(
            descriptor.ids[1..]
                .iter()
                .chain(descriptor.aliases)
                .eq(aliases.iter())
        );
        let b = format!("osc.b.{field}");
        let c = format!("osc.c.{field}");
        valid(&writers(SYNTH, &b, &c, "1"));
        for alias in aliases {
            let conflict = writers(SYNTH, alias, &canonical, "1");
            one(
                &conflict,
                "authored.automation_overlap",
                "b",
                "clip: b [0 - 1]",
            );
            valid(&conflict.replace("clip: b [0 - 1]", "clip: b [1 - 2]"));
            valid(&writers(SYNTH, alias, &b, "1"));
            let patch =
                format!("@preset p | source: {SYNTH}\n  params: {{{alias}: 1, {canonical}: 1}}");
            one(&patch, "authored.duplicate", "p", &canonical);
            valid(&patch.replace(&canonical, &format!("{b}: 1, {c}")));
        }
    }
}

#[test]
fn unison_voice_count_keeps_the_existing_playback_boundary() {
    let s = format!(
        r#"@preset p | source: {SYNTH}
  params: {{unison.voices: 2}}
@clip c
  - x | preset: p
    @0 C4 w
@clip a | automation: clip(c).x.osc.a.unison
  @0 1
  @1 2
@track t
  clip: c [0 - 4]
  clip: a [0 - 2]"#
    );
    let p = valid(&s);
    assert!(matches!(
        p.lower(),
        Err(lowering::LowerError::NotYetPlayable {
            form: oc_dsl::error::PlaybackGap::ParameterValue,
            ..
        })
    ));
    let patch = valid(&s.replace("  clip: a [0 - 2]", ""));
    assert_eq!(
        patch.lower().unwrap().presets[0].params[0].0,
        "osc.a.unison"
    );
}

#[test]
fn synth_receiver_keys_resolve_only_declared_identities() {
    for (alias, key) in [
        ("sustain", "amp.sustain"),
        ("unison.detune", "osc.a.detune"),
        ("osc.b.detune", "osc.b.detune"),
        ("osc.c.detune", "osc.c.detune"),
        ("mod.01.amount", "mod.1.amount"),
        ("mpe_first_channel", "mpe.lower_first"),
    ] {
        assert_eq!(synth_receiver_key(alias).as_deref(), Some(key));
        assert_eq!(synth_receiver_key(key).as_deref(), Some(key));
    }
    for unknown in ["foreign.gain", "mod.65.amount", "pitch_bend"] {
        assert_eq!(synth_receiver_key(unknown), None);
    }
}

#[test]
fn lfo_custom_contour_arrays_and_new_mod_fields_validate_round_trip_and_lower() {
    let source = format!(
        r#"@preset contour | source: {SYNTH}
  params: {{lfo.shape: 1, lfo.shape.points: 3, lfo.shape.x: [0, 0.25, 1], lfo.shape.y: [0.1, 1, 0.2], lfo.shape.curve: [0.5, 0.2, 0.8], mod.1.source: 0, mod.1.destination: 36, mod.1.amount: 0.8, mod.2.source: 20, mod.2.destination: 1, mod.2.amount: 1, mod.2.pitch_range: 36}}
@clip c
  - x | preset: contour
    @0 C4 w
@track t
  clip: c [0 - 4]"#
    );
    let project = valid(&source);
    let serialized = serialize(&project);
    assert!(serialized.contains("lfo.shape.x: [0, 0.25, 1]"));
    assert!(serialized.contains("lfo.shape.y: [0.1, 1, 0.2]"));
    assert!(serialized.contains("lfo.shape.curve: [0.5, 0.2, 0.8]"));
    assert!(serialized.contains("mod.1.destination: 36"));
    assert!(serialized.contains("mod.2.pitch_range: 36"));

    let lowered = project.lower().expect("lower custom contour preset");
    let params = &lowered.presets[0].params;
    assert!(params.iter().any(|(k, v)| k == "lfo.shape.x"
        && matches!(v, oc_dsl::ast::ParamValue::Array(a) if a == &[0.0, 0.25, 1.0])));
    assert!(params.iter().any(|(k, v)| k == "lfo.shape.y"
        && matches!(v, oc_dsl::ast::ParamValue::Array(a) if a == &[0.1, 1.0, 0.2])));
    assert!(params.iter().any(|(k, v)| k == "lfo.shape.curve"
        && matches!(v, oc_dsl::ast::ParamValue::Array(a) if a == &[0.5, 0.2, 0.8])));

    // Out-of-range array elements and destination IDs beyond the catalog are still rejected.
    let bad_array =
        format!("@preset bad | source: {SYNTH}\n  params: {{lfo.shape.y: [0, 1.5, 0.2]}}");
    one(&bad_array, "authored.invalid_value", "bad", "[0, 1.5, 0.2]");

    let next = oc_device_schema::synth::synth_catalog()
        .mod_destinations
        .options
        .len();
    let bad_dest =
        format!("@preset bad | source: {SYNTH}\n  params: {{mod.1.destination: {next}}}");
    one(
        &bad_dest,
        "authored.invalid_value",
        "bad",
        &next.to_string(),
    );
}

#[test]
fn authored_fx_type_labels_unknown_fields_and_implicit_builtin_opensynth() {
    // Canonical FX type ids and aliases resolve in validation and lowering.
    for label in [
        "split_ms", "split3", "parallel", "hyperd", "comp", "\"dist\"", "verb", "eq",
    ] {
        let source = format!(
            "@preset p | source: {SYNTH}\n  params: {{fx.count: 1, fx.1.type: {label}}}\n@clip c\n  - x | preset: p\n    @0 C4 w\n@track t\n  clip: c [0 - 4]"
        );
        let lowered = valid(&source).lower().expect("fx label must lower");
        assert!(
            lowered.presets[0]
                .params
                .iter()
                .any(|(k, v)| k == "fx.1.type" && v.as_f64().is_some()),
            "fx.1.type: {label} should lower to a numeric type index"
        );
    }

    // Wrong-module and unknown FX fields are rejected during validation.
    let wrong_field = format!(
        "@preset bad | source: {SYNTH}\n  params: {{fx.count: 1, fx.1.type: compressor, fx.1.time: 375ms}}"
    );
    one(&wrong_field, "authored.invalid_value", "bad", "375ms");

    let non_string_ir = format!(
        "@preset bad | source: {SYNTH}\n  params: {{fx.count: 1, fx.1.type: conv, fx.1.ir_file: 123}}"
    );
    one(&non_string_ir, "authored.invalid_value", "bad", "123");

    let unknown_deferred = format!(
        "@preset bad | source: {SYNTH}\n  params: {{open_synth_state_file: \"delay.json\", fx.1.nonexistent: 1}}"
    );
    one(&unknown_deferred, "authored.invalid_value", "bad", "1");

    // Inline untyped FX slots without a backing state file are rejected at validate time.
    let untyped_field = format!("@preset bad | source: {SYNTH}\n  params: {{fx.1.time: 375ms}}");
    one(&untyped_field, "authored.invalid_value", "bad", "375ms");

    let untyped_enabled =
        format!("@preset bad | source: {SYNTH}\n  params: {{fx.1.enabled: false}}");
    one(&untyped_enabled, "authored.invalid_value", "bad", "false");

    // Implicit `source: builtin` without an explicit `plugin:` lowers as OpenSynth.
    let implicit = r#"@preset p | source: builtin
  params: {osc.a.waveform: saw, filter.cutoff: 1200Hz}
@clip c
  - x | preset: p
    @0 C4 w
@track t
  clip: c [0 - 4]"#;
    let lowered = valid(implicit)
        .lower()
        .expect("implicit builtin must lower");
    assert_eq!(
        lowered.presets[0].plugin.as_deref(),
        Some(oc_device_schema::synth::SYNTH_PLUGIN_ID)
    );
}
