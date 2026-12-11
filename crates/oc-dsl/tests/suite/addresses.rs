//! Typed address, route-map, control-link and automation-target behaviour.

use oc_dsl::address::{
    Address, AddressErrorKind, AddressParseErrorKind, EffectSelector, MixControl,
    OutputPortDeclaration, OutputSelector, OutputSelectorError, ParameterIdentity,
    RouteDestination, RouteScope, RouteTap, SchemaPath, SchemaPathError, SidechainOwner,
    parse_address, resolve_output_selector,
};
use oc_dsl::ast::{EffectType, LinkFormula, Project};
use oc_dsl::automation::SlotLaneError;
use oc_dsl::diagnostics::{ValidationDiagnostic, ValidationReport, ValidationWarningKind};
use oc_dsl::error::{
    ParseError, PlaybackGap, RouteMapErrorKind, RouteTargetErrorKind, ValidationError,
};
use oc_dsl::source_map::{
    ParsedDocument, ReferenceKind, SourceLimits, SourceOwner, SourcePart, SourceSubject,
};
use oc_dsl::validator::{validate_report, validate_with_warnings};
use oc_dsl::{parse, parse_document, serialize};

fn source_document(source: &str) -> ParsedDocument {
    parse_document(source, SourceLimits::default())
        .unwrap_or_else(|error| panic!("{error}\n{source}"))
}

fn semantic_round_trip(source: &str) -> (Project, String) {
    let project = parse(source).unwrap_or_else(|error| panic!("{error}\n{source}"));
    let text = serialize(&project);
    let reopened = parse(&text).unwrap_or_else(|error| panic!("{error}\n{text}"));
    assert_eq!(reopened, project, "round trip\n{text}");
    assert_eq!(serialize(&reopened), text, "byte stable\n{text}");
    (project, text)
}

fn syntax_error(source: &str) -> (usize, usize, String) {
    match parse(source) {
        Ok(_) => panic!("expected syntax error for {source:?}"),
        Err(ParseError::Syntax { line, col, message }) => (line, col, message),
        Err(error) => panic!("expected syntax error, got {error}"),
    }
}

/// One-based line and UTF-16 column of the first occurrence of `needle`.
fn marker_position(source: &str, needle: &str) -> (u32, u32) {
    marker_position_nth(source, needle, 0)
}

fn marker_position_nth(source: &str, needle: &str, occurrence: usize) -> (u32, u32) {
    let byte = source
        .match_indices(needle)
        .nth(occurrence)
        .map(|(index, _)| index)
        .unwrap_or_else(|| panic!("missing needle {needle:?} occurrence {occurrence}"));
    let before = &source[..byte];
    let line = before.matches('\n').count() as u32 + 1;
    let line_start = before.rfind('\n').map(|index| index + 1).unwrap_or(0);
    let col = source[line_start..byte]
        .chars()
        .map(char::len_utf16)
        .sum::<usize>() as u32
        + 1;
    (line, col)
}

fn assert_located_error(source: &str, needle: &str, predicate: impl Fn(&ValidationError) -> bool) {
    assert_located_error_nth(source, needle, 0, predicate);
}

fn assert_located_error_nth(
    source: &str,
    needle: &str,
    occurrence: usize,
    predicate: impl Fn(&ValidationError) -> bool,
) {
    let document = source_document(source);
    let diagnostics = document.validation_diagnostics();
    let diagnostic = diagnostics
        .iter()
        .find(|diagnostic| predicate(&diagnostic.error))
        .unwrap_or_else(|| {
            panic!(
                "missing diagnostic for {needle:?}: {:?}",
                diagnostics
                    .iter()
                    .map(|diagnostic| &diagnostic.error)
                    .collect::<Vec<_>>()
            )
        });
    assert_eq!(
        diagnostic.locate(&document),
        Some(marker_position_nth(source, needle, occurrence)),
        "{diagnostic:?}"
    );
}

fn not_yet_playable(report: &ValidationReport, form: PlaybackGap) -> usize {
    report
        .errors
        .iter()
        .filter(|error| {
            matches!(
                error,
                ValidationError::NotYetPlayable { form: found, .. } if *found == form
            )
        })
        .count()
}

fn only_typed_automation_gaps(report: &ValidationReport) {
    assert!(
        report.errors.iter().all(|error| matches!(
            error,
            ValidationError::NotYetPlayable {
                form: PlaybackGap::TypedAutomationLane,
                ..
            }
        )),
        "{:?}",
        report.errors
    );
}

#[test]
fn canonical_address_rows_resolve_round_trip_and_keep_hosted_label_separate_from_id() {
    type AddressMatcher = fn(&Address) -> bool;
    let rows: &[(&str, AddressMatcher)] = &[
        ("preset(p).filter.cutoff", |a| {
            matches!(a, Address::PresetParameter { .. })
        }),
        ("preset(p).\"Cutoff\"#41", |a| {
            matches!(a, Address::PresetParameter { .. })
        }),
        ("preset(p).out(main).fx(duck).ratio", |a| {
            matches!(a, Address::PresetOutputEffect { .. })
        }),
        ("clip(c).lead.filter.cutoff", |a| {
            matches!(a, Address::ClipParameter { .. })
        }),
        ("clip(c).lead.\"Cutoff\"#41", |a| {
            matches!(a, Address::ClipParameter { .. })
        }),
        ("clip(c).lead.mix.vol", |a| {
            matches!(a, Address::ClipMix { .. })
        }),
        ("clip(c).lead.mix.pan", |a| {
            matches!(a, Address::ClipMix { .. })
        }),
        ("clip(c).lead.mix.to(hall)", |a| {
            matches!(a, Address::ClipMix { .. })
        }),
        ("clip(c).kit.out(kick).mix.vol", |a| {
            matches!(
                a,
                Address::ClipMix {
                    output: Some(_),
                    ..
                }
            )
        }),
        ("clip(c).kit.out(kick).fx(duck).ratio", |a| {
            matches!(a, Address::ClipOutputEffect { .. })
        }),
        ("clip(c).mix.vol", |a| {
            matches!(
                a,
                Address::ClipMix {
                    instrument: None,
                    ..
                }
            )
        }),
        ("bus(b).vol", |a| {
            matches!(
                a,
                Address::BusMix {
                    control: MixControl::Vol,
                    ..
                }
            )
        }),
        ("bus(b).pan", |a| {
            matches!(
                a,
                Address::BusMix {
                    control: MixControl::Pan,
                    ..
                }
            )
        }),
        ("bus(b).to(master)", |a| {
            matches!(
                a,
                Address::BusMix {
                    control: MixControl::To { .. },
                    ..
                }
            )
        }),
        ("bus(b).fx(duck).ratio", |a| {
            matches!(a, Address::BusEffect { .. })
        }),
        ("master.vol", |a| matches!(a, Address::MasterMix { .. })),
        ("master.fx1.mix", |a| {
            matches!(a, Address::MasterEffect { .. })
        }),
    ];
    for (text, matches_expected) in rows {
        let address = parse_address(text).unwrap_or_else(|error| panic!("{text}: {error:?}"));
        assert!(matches_expected(&address), "{text}: {address:?}");
        assert_eq!(address.canonical_text(), *text, "{text}");
        assert_eq!(
            parse_address(&address.canonical_text()).unwrap(),
            address,
            "{text}"
        );
    }

    // Every row also survives a project document round trip at the offending text.
    for (text, _) in rows {
        let source = format!(
            "@project\n@preset p\n  source: builtin\n  plugin: \"builtin.open_synth\"\n@bus b\n  effects:\n    - duck | gain: factor=1\n  automation: {text} {{1:1=0.5}}\n"
        );
        let project = parse(&source).unwrap_or_else(|error| panic!("{text}: {error}\n{source}"));
        let serialized = serialize(&project);
        let reopened = parse(&serialized).unwrap();
        assert_eq!(reopened, project, "{text}");
        assert_eq!(serialize(&reopened), serialized, "{text}");
    }
}

#[test]
fn reserved_mix_segment_and_schema_paths_are_typed_errors() {
    let fader = parse_address("clip(c).lead.mix.vol").unwrap();
    let parameter = parse_address("clip(c).lead.vol").unwrap();
    let hosted = parse_address("clip(c).lead.\"mix.vol\"#41").unwrap();
    assert!(matches!(
        fader,
        Address::ClipMix {
            control: MixControl::Vol,
            ..
        }
    ));
    assert!(matches!(
        parameter,
        Address::ClipParameter {
            parameter: ParameterIdentity::SchemaPath(ref path),
            ..
        } if path.parts() == ["vol"]
    ));
    assert!(matches!(
        hosted,
        Address::ClipParameter {
            parameter: ParameterIdentity::Hosted { id: 41, .. },
            ..
        }
    ));
    assert_ne!(fader.canonical_target(), parameter.canonical_target());
    assert_ne!(fader.canonical_target(), hosted.canonical_target());
    assert_ne!(parameter.canonical_target(), hosted.canonical_target());

    let error = parse_address("clip(c).lead.mix.wobble").unwrap_err();
    assert_eq!(error.kind, AddressParseErrorKind::ReservedMixSegment);
    assert_eq!(error.byte_offset, "clip(c).lead.mix.".len());
    assert_eq!(
        error.message,
        "reserved mixer segment: use `vol`, `pan` or `to(<bus>)`; a colliding parameter uses `\"Label\"#<id>`"
    );

    assert!(matches!(
        SchemaPath::new(vec!["mix".into(), "vol".into()]),
        Err(SchemaPathError::ReservedSegment { segment }) if segment == "mix"
    ));
    assert!(matches!(
        SchemaPath::new(vec!["fx1".into(), "ratio".into()]),
        Err(SchemaPathError::ReservedSegment { segment }) if segment == "fx1"
    ));
    assert!(matches!(
        SchemaPath::new(Vec::new()),
        Err(SchemaPathError::Empty)
    ));
    // An effect parameter after an effect selector may be named mix.
    assert!(parse_address("master.fx1.mix").is_ok());
}

#[test]
fn hosted_identity_ignores_display_label_but_formatting_preserves_it() {
    let a = parse_address("preset(p).\"Cutoff\"#41").unwrap();
    let b = parse_address("preset(p).\"Frequency\"#41").unwrap();
    assert_ne!(a, b);
    assert_eq!(a.canonical_target(), b.canonical_target());
    assert_ne!(a.canonical_text(), b.canonical_text());
    assert_eq!(
        a.canonical_target(),
        parse_address("preset(p).\"Other\"#41")
            .unwrap()
            .canonical_target()
    );
    assert_ne!(
        a.canonical_target(),
        parse_address("preset(p).\"Cutoff\"#42")
            .unwrap()
            .canonical_target()
    );
}

#[test]
fn output_selectors_resolve_aliases_and_refuse_undefined_outputs() {
    let ports = vec![
        OutputPortDeclaration {
            number: 1,
            name: None,
        },
        OutputPortDeclaration {
            number: 2,
            name: Some("kick".into()),
        },
        OutputPortDeclaration {
            number: 3,
            name: Some("Snare Top".into()),
        },
    ];
    assert_eq!(
        resolve_output_selector(&OutputSelector::Main, &ports).unwrap(),
        1
    );
    assert_eq!(
        resolve_output_selector(&OutputSelector::Output(1), &ports).unwrap(),
        1
    );
    assert_eq!(
        resolve_output_selector(&OutputSelector::Port("kick".into()), &ports).unwrap(),
        2
    );
    assert_eq!(
        resolve_output_selector(&OutputSelector::Port("Snare Top".into()), &ports).unwrap(),
        3
    );
    assert!(matches!(
        resolve_output_selector(&OutputSelector::Port("missing".into()), &ports),
        Err(OutputSelectorError::UnknownName { .. })
    ));
    let duplicate = vec![
        OutputPortDeclaration {
            number: 1,
            name: None,
        },
        OutputPortDeclaration {
            number: 2,
            name: Some("kick".into()),
        },
        OutputPortDeclaration {
            number: 3,
            name: Some("kick".into()),
        },
    ];
    match resolve_output_selector(&OutputSelector::Port("kick".into()), &duplicate) {
        Err(OutputSelectorError::DuplicateName { name, ports }) => {
            assert_eq!(name, "kick");
            assert_eq!(ports, vec![2, 3]);
        }
        other => panic!("expected duplicate diagnostic, got {other:?}"),
    }
    assert_eq!(
        resolve_output_selector(&OutputSelector::Output(2), &duplicate).unwrap(),
        2
    );
    assert!(matches!(
        resolve_output_selector(&OutputSelector::Output(4), &duplicate),
        Err(OutputSelectorError::UnknownPort { .. })
    ));

    // Quoted selector names preserve spaces and canonicalize stably.
    let (project, text) = semantic_round_trip(
        "@project\n@bus b\n  routes: [master]\n  automation: clip(c).kit.out(\"Snare Top\").mix.vol {1:1=0.5}\n",
    );
    assert!(text.contains("clip(c).kit.out(\"Snare Top\").mix.vol"));
    assert_eq!(
        project.buses[0].automation[0]
            .address
            .as_ref()
            .unwrap()
            .canonical_text(),
        "clip(c).kit.out(\"Snare Top\").mix.vol"
    );

    // `out(out1)` names the main port and resolves as main, not as a gap.
    let main = parse_address("preset(p).out(main).fx1.factor").unwrap();
    let out1 = parse_address("preset(p).out(out1).fx1.factor").unwrap();
    assert_eq!(main.canonical_target(), out1.canonical_target());
    assert!(!out1.selects_non_main_output());
    let out1_source = "@project\n@preset p | source: builtin, plugin: \"builtin.open_synth\"\n  effects:\n    - gain: factor=1\n@bus b\n  automation: preset(p).out(out1).fx1.factor {1:1=0.5}\n";
    let document = source_document(out1_source);
    let diagnostics = document.validation_diagnostics();
    assert!(
        !diagnostics.iter().any(|diagnostic| matches!(
            diagnostic.error,
            ValidationError::NotYetPlayable {
                form: PlaybackGap::OutputSelector,
                ..
            } | ValidationError::InvalidAddress { .. }
        )),
        "{diagnostics:?}"
    );
    assert!(diagnostics.iter().any(|diagnostic| matches!(
        diagnostic.error,
        ValidationError::NotYetPlayable {
            form: PlaybackGap::TypedAutomationLane,
            ..
        }
    )));
}

#[test]
fn kit_output_selectors_are_refused_until_the_port_model_exists() {
    for selector in ["out(kick)", "out(out2)"] {
        let source = format!(
            "@project\n@preset kitx | source: builtin, plugin: \"builtin.drumkit\"\n  params: {{pad.kick.note: 36}}\n  effects:\n    - gain: factor=1\n@bus hall\n  automation: preset(kitx).{selector}.fx1.factor {{1:1=0.5}}\n"
        );
        let document = source_document(&source);
        let diagnostic = document
            .validation_diagnostics()
            .into_iter()
            .find(|diagnostic| {
                matches!(
                    diagnostic.error,
                    ValidationError::NotYetPlayable {
                        form: PlaybackGap::OutputSelector,
                        ..
                    }
                )
            })
            .unwrap_or_else(|| panic!("{selector}: missing output gap"));
        let target = format!("preset(kitx).{selector}.fx1.factor");
        assert_eq!(
            diagnostic.locate(&document),
            Some(marker_position(&source, &target)),
            "{selector}: {diagnostic:?}"
        );
    }
}

#[test]
fn undefined_and_replaced_forms_are_refused_with_typed_errors() {
    let cases: &[(&str, AddressParseErrorKind, usize)] = &[
        (
            "clip(c).lead.out(2).mix.vol",
            AddressParseErrorKind::UnsupportedOutputNumber,
            "clip(c).lead.out(".len(),
        ),
        (
            "clip(c).lead.fx(duck).ratio",
            AddressParseErrorKind::UndefinedClipEffect,
            "clip(c).lead.".len(),
        ),
        (
            "bus(b).to(hall#lead)",
            AddressParseErrorKind::NamedRouteNotDefined,
            "bus(b).to(hall".len(),
        ),
    ];
    for (text, kind, offset) in cases {
        let error = parse_address(text).unwrap_err();
        assert_eq!(error.kind, kind.clone(), "{text}: {error:?}");
        assert_eq!(error.byte_offset, *offset, "{text}: {error:?}");
    }

    // DSL errors locate the offending address segment.
    let fx_source = "@project\n@bus b\n  automation: clip(c).lead.fx(duck).ratio {1:1=0.5}\n";
    let (line, col, message) = syntax_error(fx_source);
    let (expected_line, expected_col) = marker_position(fx_source, "fx(duck)");
    assert_eq!(
        (line, col),
        (expected_line as usize, expected_col as usize),
        "{message}"
    );
    assert!(
        message.contains("effect parameters after an instrument"),
        "{message}"
    );
    let out_source = "@project\n@bus b\n  automation: clip(c).lead.out(2).mix.vol {1:1=0.5}\n";
    let (line, col, message) = syntax_error(out_source);
    let (expected_line, expected_col) = marker_position(out_source, "2");
    assert_eq!(
        (line, col),
        (expected_line as usize, expected_col as usize),
        "{message}"
    );
    assert!(message.contains("write `out(outN)`"), "{message}");
    let to_source = "@project\n@bus b\n  automation: bus(b).to(hall#lead) {1:1=0.5}\n";
    let (line, col, message) = syntax_error(to_source);
    let (expected_line, expected_col) = marker_position(to_source, "#lead");
    assert_eq!(
        (line, col),
        (expected_line as usize, expected_col as usize),
        "{message}"
    );
    assert!(
        message.contains("named route targets are undefined"),
        "{message}"
    );

    // Bare-number route levels, repeated automation commas and legacy hold are refused.
    let (line, _, message) = syntax_error("@project\n@bus hall\n@bus b\n  routes: [hall: 50]\n");
    assert_eq!(line, 4);
    assert!(message.contains("expected"), "{message}");
    let (line, col, message) =
        syntax_error("@project\n@bus b\n  automation: bus(b).vol,, hold {1:1=0}\n");
    assert_eq!((line, col), (3, 26), "{message}");
    let legacy_hold_classic = "@project\n@bus hall\n  automation: vol hold {1:1=0}\n";
    let (line, col, message) = syntax_error(legacy_hold_classic);
    let (expected_line, expected_col) = marker_position(legacy_hold_classic, "hold");
    assert_eq!(
        (line, col),
        (expected_line as usize, expected_col as usize),
        "{message}"
    );
    assert!(message.contains("typed address"), "{message}");

    // Legacy send extras, repeated properties and map+extra are gone.
    let legacy_send =
        "@project\n@track t | instrument: synth/lead\n  mix: | send(bus: 100%, pre)\n@bus bus\n";
    let (line, _, _) = syntax_error(legacy_send);
    assert_eq!(line, 3);
    let map_extra = "@project\n@bus bus\n@track t | instrument: synth/lead\n  mix: | send(bus: {level: 100%, tap: post}, pan: 0)\n";
    assert_eq!(syntax_error(map_extra).0, 4);
    let repeated_send = "@project\n@bus bus\n@track t | instrument: synth/lead\n  mix: | send(bus: {level: 50%, pan: 0, pan: 1})\n";
    let (line, col, message) = syntax_error(repeated_send);
    assert_eq!((line, col), (4, 41), "{col}: {message}");
    assert!(message.contains("duplicate property `pan`"), "{message}");
    let (line, col, message) = syntax_error(
        "@project\n@control_link l | from: cc(1)\n  -> track: t, param: cutoff, formula: inverted\n@track t\n",
    );
    assert_eq!((line, col), (3, 40), "{message}");
    assert!(message.contains("control_link_formula"), "{message}");
}

fn link_formula_variant_name(formula: LinkFormula) -> &'static str {
    match formula {
        LinkFormula::Linear => "linear",
        LinkFormula::Inverted => "inverse",
        LinkFormula::Exponential => "exponential",
        LinkFormula::Logarithmic => "logarithmic",
        LinkFormula::MidiUnit => "midi_unit",
        LinkFormula::MidiCentered => "midi_centered",
    }
}

#[test]
fn link_formula_wire_names_match_the_gui_catalog_fixture() {
    let fixture: Vec<String> =
        serde_json::from_str(include_str!("../fixtures/link-formulas.json")).unwrap();
    let wire_names: Vec<String> = LinkFormula::ALL
        .iter()
        .map(|&formula| {
            assert_eq!(
                serde_json::to_value(formula).unwrap(),
                serde_json::json!(link_formula_variant_name(formula))
            );
            link_formula_variant_name(formula).to_string()
        })
        .collect();
    assert_eq!(fixture, wire_names);
}

#[test]
fn link_formula_serializes_inverse_and_loads_the_legacy_alias_in_project_json() {
    assert_eq!(
        serde_json::to_value(LinkFormula::Inverted).unwrap(),
        serde_json::json!("inverse")
    );
    assert_eq!(
        serde_json::from_value::<LinkFormula>(serde_json::json!("inverse")).unwrap(),
        LinkFormula::Inverted
    );
    assert_eq!(
        serde_json::from_value::<LinkFormula>(serde_json::json!("inverted")).unwrap(),
        LinkFormula::Inverted
    );

    let source = "@project\n@bus hall\n@control_link l | from: cc(1)\n  -> target: bus(hall).vol, formula: inverse\n";
    let project = parse(source).unwrap();
    let mut json = serde_json::to_value(&project).unwrap();
    json["properties"]["control_links"][0]["targets"][0]["formula"] = serde_json::json!("inverted");
    let restored: Project = serde_json::from_value(json).unwrap();
    assert_eq!(
        restored.properties.control_links[0].targets[0].formula,
        LinkFormula::Inverted
    );
    let written = serde_json::to_value(&restored).unwrap();
    assert_eq!(
        written["properties"]["control_links"][0]["targets"][0]["formula"],
        serde_json::json!("inverse")
    );
}

#[test]
fn legacy_control_link_rows_migrate_bus_and_master_but_keep_track_owner() {
    let bus_source = "@project\n@bus Return\n  effects:\n    - gain: factor=1\n@control_link l | from: cc(74)\n  -> track: Return, param: fx1.factor, formula: linear\n";
    let bus_document = source_document(bus_source);
    let report = bus_document.validation_report();
    assert!(
        report.errors.iter().any(|error| matches!(
            error,
            ValidationError::InvalidAddress {
                kind: AddressErrorKind::LegacyControlLinkRowReplaced,
                ..
            }
        )),
        "{:?}",
        report.errors
    );
    let diagnostic = bus_document
        .validation_diagnostics()
        .into_iter()
        .find(|diagnostic| {
            matches!(
                diagnostic.error,
                ValidationError::InvalidAddress {
                    kind: AddressErrorKind::LegacyControlLinkRowReplaced,
                    ..
                }
            )
        })
        .unwrap();
    assert_eq!(
        diagnostic.locate(&bus_document),
        Some(marker_position(bus_source, "track: Return")),
        "{diagnostic:?}"
    );

    let track_row = parse(
        "@project\n@track Lead | instrument: synth/lead\n  effects:\n    - gain: factor=1\n@control_link l | from: cc(74)\n  -> track: Lead, param: fx1.factor, formula: inverse\n",
    )
    .unwrap();
    assert!(validate_report(&track_row).errors.is_empty());
    let migrated = parse(
        "@project\n@bus Return\n  effects:\n    - gain: factor=1\n@control_link l | from: cc(74)\n  -> target: bus(Return).fx1.factor, formula: inverse\n",
    )
    .unwrap();
    assert!(validate_report(&migrated).errors.is_empty());
    assert_eq!(parse(&serialize(&migrated)).unwrap(), migrated);
}

#[test]
fn route_maps_parse_validate_and_format_canonically() {
    let source = r#"@project "Routes"
  tempo: 120
@bus hall
@bus glue
  routes: [master]
  effects:
    - duck | compression: ratio=2:1
@bus verb
@bus send
  routes: [master, hall: 25%, bus(glue).fx(duck).sidechain1: {level: 0dB, scope: placement(lead_a)}, verb: {level: -6dB, tap: pre_fx, pan: 0.2, layout: "Mono to Stereo", scope: all, name: tail}]
"#;
    let project = parse(source).expect("route maps parse");
    let bus = &project.buses[3];
    assert_eq!(bus.route_entries.len(), 4);
    assert_eq!(bus.route_entries[0].destination, RouteDestination::Master);
    assert_eq!(bus.route_entries[1].level.amount, 0.25);
    assert_eq!(bus.route_entries[1].level.percent, Some(25.0));
    assert!(matches!(
        bus.route_entries[2].destination,
        RouteDestination::Sidechain {
            owner: SidechainOwner::Bus(ref name),
            input: 1,
            ..
        } if name == "glue"
    ));
    assert_eq!(
        bus.route_entries[2].scope,
        RouteScope::Placement("lead_a".into())
    );
    assert_eq!(bus.route_entries[3].tap, RouteTap::PreFx);
    assert!((bus.route_entries[3].pan - 0.2).abs() < 1e-12);
    assert_eq!(
        bus.route_entries[3].layout.as_deref(),
        Some("Mono to Stereo")
    );
    assert_eq!(bus.route_entries[3].name.as_deref(), Some("tail"));
    let text = serialize(&project);
    assert!(
        text.lines().any(|line| line.contains(
            "routes: [master, hall: 25%, bus(glue).fx(duck).sidechain1: {scope: placement(lead_a)}, verb: {level: -6dB, tap: pre_fx, pan: 0.2, layout: \"Mono to Stereo\", name: tail}]"
        )),
        "{text}"
    );
    let reopened = parse(&text).expect("canonical route map reparses");
    assert_eq!(reopened, project);
    assert_eq!(serialize(&reopened), text);
    let report = validate_report(&project);
    assert_eq!(not_yet_playable(&report, PlaybackGap::SidechainRoute), 1);
    assert_eq!(not_yet_playable(&report, PlaybackGap::BusRouteLevel), 2);
    assert_eq!(not_yet_playable(&report, PlaybackGap::BusRouteTap), 1);
    assert_eq!(not_yet_playable(&report, PlaybackGap::BusRoutePan), 1);
    assert_eq!(not_yet_playable(&report, PlaybackGap::BusRouteLayout), 1);
    assert_eq!(not_yet_playable(&report, PlaybackGap::BusRouteScope), 1);

    // Default map controls collapse to the compact spelling.
    let (_, compact) = semantic_round_trip(
        "@project\n@bus hall\n@bus b\n  routes: [master: 0dB, hall: {level: 25%, tap: post, pan: 0, scope: all}]\n",
    );
    assert!(compact.contains("routes: [master, hall: 25%]"), "{compact}");
    // Omitted and explicit empty route lists stay distinct.
    let (distinct, distinct_text) = semantic_round_trip("@project\n@bus a\n@bus b\n  routes: []\n");
    assert_ne!(distinct.buses[0], distinct.buses[1]);
    assert!(
        distinct_text.contains("@bus b | routes: []"),
        "{distinct_text}"
    );

    // A plain master/bus route is playable.
    let playable = parse("@project\n@bus hall\n@bus b\n  routes: [master, hall]\n").unwrap();
    assert!(validate_report(&playable).errors.is_empty());
}

#[test]
fn route_names_duplicates_and_route_map_values_are_typed() {
    let named =
        parse("@project\n@bus hall\n@bus b\n  routes: [hall: {name: one}, hall: {name: two}]\n")
            .unwrap();
    assert!(validate_report(&named).errors.is_empty());
    assert_ne!(
        named.buses[1].route_entries[0].identity(),
        named.buses[1].route_entries[1].identity()
    );

    let unnamed_source = "@project\n@bus hall\n@bus b\n  routes: [hall: {name: one}, hall]\n";
    let unnamed = parse(unnamed_source).unwrap();
    let report = validate_report(&unnamed);
    assert!(
        report.errors.iter().any(|error| matches!(
            error,
            ValidationError::DuplicateRouteDestination { destination, .. } if destination == "hall"
        )),
        "{:?}",
        report.errors
    );
    assert_located_error(unnamed_source, "hall: {name: one}", |error| {
        matches!(
            error,
            ValidationError::DuplicateRouteDestination { destination, .. } if destination == "hall"
        )
    });

    let duplicate_name_source =
        "@project\n@bus hall\n@bus b\n  routes: [hall: {name: same}, hall: {name: same}]\n";
    let duplicate_doc = source_document(duplicate_name_source);
    let diagnostics = duplicate_doc.validation_diagnostics();
    let diagnostic = diagnostics
        .iter()
        .find(|diagnostic| matches!(diagnostic.error, ValidationError::DuplicateRouteName { .. }))
        .unwrap();
    assert_eq!(
        diagnostic.locate(&duplicate_doc),
        Some(marker_position_nth(duplicate_name_source, "name: same}", 1)),
        "{diagnostic:?}"
    );

    let invalid_value_source = "@project\n@bus hall\n@bus b\n  routes: [hall: {level: -6dB, pan: 2.0, scope: placement(x), name: \"\"}]\n";
    let invalid_doc = source_document(invalid_value_source);
    let report = validate_report(invalid_doc.project());
    assert!(
        report.errors.iter().any(|error| matches!(
            error,
            ValidationError::InvalidRouteMap {
                kind: RouteMapErrorKind::PanOutOfRange,
                ..
            }
        )),
        "{:?}",
        report.errors
    );
    assert!(
        report.errors.iter().any(|error| matches!(
            error,
            ValidationError::InvalidRouteMap {
                kind: RouteMapErrorKind::PlacementNotSidechain,
                ..
            }
        )),
        "{:?}",
        report.errors
    );
    assert!(
        report.errors.iter().any(|error| matches!(
            error,
            ValidationError::InvalidRouteMap {
                kind: RouteMapErrorKind::EmptyName,
                ..
            }
        )),
        "{:?}",
        report.errors
    );
    assert_located_error(invalid_value_source, "scope: placement(x)", |error| {
        matches!(
            error,
            ValidationError::InvalidRouteMap {
                kind: RouteMapErrorKind::PlacementNotSidechain,
                ..
            }
        )
    });
    assert_located_error(invalid_value_source, "name: \"\"", |error| {
        matches!(
            error,
            ValidationError::InvalidRouteMap {
                kind: RouteMapErrorKind::EmptyName,
                ..
            }
        )
    });
    let pan_diag = invalid_doc
        .validation_diagnostics()
        .into_iter()
        .find(|diagnostic| {
            matches!(
                diagnostic.error,
                ValidationError::InvalidRouteMap {
                    kind: RouteMapErrorKind::PanOutOfRange,
                    ..
                }
            )
        })
        .unwrap();
    assert_eq!(
        pan_diag.locate(&invalid_doc),
        Some(marker_position(invalid_value_source, "pan: 2.0")),
        "{pan_diag:?}"
    );
}

#[test]
fn sidechain_capability_and_alias_destinations_are_checked() {
    let good_source = "@project\n@bus glue\n  routes: [master]\n  effects:\n    - duck | compression: ratio=2:1\n@bus key\n  routes: [bus(glue).fx(duck).sidechain1]\n";
    let good = parse(good_source).unwrap();
    let report = validate_report(&good);
    assert!(
        !report
            .errors
            .iter()
            .any(|error| matches!(error, ValidationError::InvalidRouteTarget { .. })),
        "{:?}",
        report.errors
    );
    assert_eq!(not_yet_playable(&report, PlaybackGap::SidechainRoute), 1);

    let bad_source = "@project\n@bus glue\n  routes: [master]\n  effects:\n    - duck | compression: ratio=2:1\n@bus key\n  routes: [bus(glue).fx1.sidechain2]\n";
    let bad = parse(bad_source).unwrap();
    let report = validate_report(&bad);
    assert!(
        report.errors.iter().any(|error| matches!(
            error,
            ValidationError::InvalidRouteTarget {
                target,
                kind: RouteTargetErrorKind::AuxiliaryInputOutOfRange,
                ..
            } if target == "bus(glue).fx1.sidechain2"
        )),
        "{:?}",
        report.errors
    );
    assert_located_error(bad_source, "bus(glue).fx1.sidechain2", |error| {
        matches!(
            error,
            ValidationError::InvalidRouteTarget {
                kind: RouteTargetErrorKind::AuxiliaryInputOutOfRange,
                ..
            }
        )
    });

    let no_aux_source = "@project\n@bus glue\n  routes: [master]\n  effects:\n    - gain: factor=1\n@bus key\n  routes: [bus(glue).fx1.sidechain1]\n";
    let no_aux = parse(no_aux_source).unwrap();
    let report = validate_report(&no_aux);
    assert!(
        report.errors.iter().any(|error| matches!(
            error,
            ValidationError::InvalidRouteTarget {
                target,
                kind: RouteTargetErrorKind::AuxiliaryInputMissing,
                ..
            } if target == "bus(glue).fx1.sidechain1"
        )),
        "{:?}",
        report.errors
    );
    assert_located_error(no_aux_source, "bus(glue).fx1.sidechain1", |error| {
        matches!(
            error,
            ValidationError::InvalidRouteTarget {
                kind: RouteTargetErrorKind::AuxiliaryInputMissing,
                ..
            }
        )
    });

    let alias_source = "@project\n@bus glue\n  routes: [master]\n  effects:\n    - duck | compression: ratio=2:1\n@bus key\n  routes: [glue.fx1.sidechain1, bus(glue).fx(duck).sidechain1]\n";
    let alias_duplicate = parse(alias_source).unwrap();
    let report = validate_report(&alias_duplicate);
    assert!(
        report
            .errors
            .iter()
            .any(|error| matches!(error, ValidationError::DuplicateRouteDestination { .. })),
        "{:?}",
        report.errors
    );
    assert_located_error(alias_source, "glue.fx1.sidechain1", |error| {
        matches!(error, ValidationError::DuplicateRouteDestination { .. })
    });

    let clip_source = "@project\n@audio_clip c [1:1 - 2:1] | track: t, file: \"a.wav\"\n@track t | instrument: audio/clip\n@bus key\n  routes: [clip(c).kit.out(kick).fx(duck).sidechain1: {level: -6dB, scope: placement(main)}]\n";
    let clip = parse(clip_source).unwrap();
    assert_eq!(
        clip.buses[0].route_entries[0].destination.canonical_text(),
        "clip(c).kit.out(kick).fx(duck).sidechain1"
    );
    let report = validate_report(&clip);
    assert_eq!(not_yet_playable(&report, PlaybackGap::SidechainRoute), 1);
    assert_eq!(not_yet_playable(&report, PlaybackGap::BusRouteLevel), 1);
    assert_eq!(not_yet_playable(&report, PlaybackGap::BusRouteScope), 1);
    assert!(
        !report
            .errors
            .iter()
            .any(|error| matches!(error, ValidationError::InvalidRouteTarget { .. })),
        "{:?}",
        report.errors
    );
}

#[test]
fn send_route_maps_round_trip_and_drop_defaults() {
    let source = r#"@project "Send maps"
  tempo: 120
@bus space
  routes: [master]
@bus hall
  routes: [master]
  effects:
    - duck | compression: ratio=2:1
@track keys | instrument: synth/lead_square
  mix: | send(space: {level: 25%, tap: pre_fx, pan: -0.35, layout: "Mono to Stereo", name: send_a}), send(bus(hall).fx(duck).sidechain1: {level: 50%, scope: placement(lead), name: sidechain_send})
"#;
    let (project, text) = semantic_round_trip(source);
    let sends = &project.tracks[0].mix.sends;
    assert_eq!(sends.len(), 2);
    assert_eq!(sends[0].effective_tap(), RouteTap::PreFx);
    assert!(!sends[0].pre_fader);
    assert_eq!(sends[0].layout.as_deref(), Some("Mono to Stereo"));
    assert_eq!(sends[0].name.as_deref(), Some("send_a"));
    assert_eq!(sends[1].scope, RouteScope::Placement("lead".into()));
    assert!(matches!(
        sends[1].destination,
        Some(RouteDestination::Sidechain { .. })
    ));
    assert!(
        text.contains("send(space: {level: 25%, tap: pre_fx, pan: -0.35, layout: \"Mono to Stereo\", name: send_a})"),
        "{text}"
    );
    let report = validate_report(&project);
    assert_eq!(not_yet_playable(&report, PlaybackGap::SidechainSend), 1);
    assert_eq!(not_yet_playable(&report, PlaybackGap::SendPreFxTap), 1);
    assert_eq!(not_yet_playable(&report, PlaybackGap::SendRouteLayout), 1);

    // Defaults are dropped: a plain send stays short.
    let plain = parse(
        "@project\n@track keys | instrument: synth/lead_square\n  mix: | send(space: {level: 50%, tap: post, pan: 0, scope: all})\n@bus space\n",
    )
    .unwrap();
    let plain_text = serialize(&plain);
    assert!(plain_text.contains("send(space: 50%)"), "{plain_text}");
    assert_eq!(parse(&plain_text).unwrap(), plain);

    // A map with only a non-default tap keeps its default level at unity.
    let tap_only = parse(
        "@project\n@track keys | instrument: synth/lead_square\n  mix: | send(space: {tap: pre_fx})\n@bus space\n",
    )
    .unwrap();
    let send = &tap_only.tracks[0].mix.sends[0];
    assert_eq!(send.amount.to_bits(), 1.0_f64.to_bits());
    assert_eq!(send.effective_tap(), RouteTap::PreFx);
    let tap_text = serialize(&tap_only);
    assert_eq!(
        tap_text
            .lines()
            .find(|line| line.contains("send("))
            .unwrap()
            .trim(),
        "mix: | send(space: {tap: pre_fx})"
    );

    // Track sends use the same duplicate-destination and name rules.
    let unnamed_duplicate_source = "@project\n@track t | instrument: synth/lead_square\n  mix: | send(space: 25%), send(space: 50%)\n@bus space\n";
    let unnamed_duplicate = parse(unnamed_duplicate_source).unwrap();
    assert!(
        validate_report(&unnamed_duplicate)
            .errors
            .iter()
            .any(|error| matches!(error, ValidationError::DuplicateRouteDestination { .. }))
    );
    assert_located_error_nth(unnamed_duplicate_source, "space", 1, |error| {
        matches!(error, ValidationError::DuplicateRouteDestination { .. })
    });
    let named_duplicate = parse(
        "@project\n@track t | instrument: synth/lead_square\n  mix: | send(space: {level: 25%, name: a}), send(space: {level: 50%, name: b})\n@bus space\n",
    )
    .unwrap();
    assert!(validate_report(&named_duplicate).errors.is_empty());
    let duplicate_name_source = "@project\n@track t | instrument: synth/lead_square\n  mix: | send(space: {level: 25%, name: same}), send(hall: {level: 50%, name: same})\n@bus space\n@bus hall\n";
    let duplicate_name = parse(duplicate_name_source).unwrap();
    assert!(
        validate_report(&duplicate_name)
            .errors
            .iter()
            .any(|error| matches!(error, ValidationError::DuplicateRouteName { .. }))
    );
    assert_located_error_nth(duplicate_name_source, "name: same}", 1, |error| {
        matches!(error, ValidationError::DuplicateRouteName { .. })
    });
}

#[test]
fn playback_gaps_round_trip_byte_stably_and_refuse_at_the_offending_text() {
    struct GapCase {
        name: &'static str,
        form: PlaybackGap,
        source: &'static str,
        needle: &'static str,
    }
    let cases = [
        GapCase {
            name: "sidechain send",
            form: PlaybackGap::SidechainSend,
            source: "@project\n@bus glue\n  routes: [master]\n  effects:\n    - duck | compression: ratio=2:1\n@track t | instrument: synth/lead_square\n  mix: | send(bus(glue).fx(duck).sidechain1: 25%)\n",
            needle: "bus(glue).fx(duck).sidechain1",
        },
        GapCase {
            name: "send pre_fx",
            form: PlaybackGap::SendPreFxTap,
            source: "@project\n@bus hall\n@track t | instrument: synth/lead_square\n  mix: | send(hall: {tap: pre_fx})\n",
            needle: "tap: pre_fx",
        },
        GapCase {
            name: "send layout",
            form: PlaybackGap::SendRouteLayout,
            source: "@project\n@bus hall\n@track t | instrument: synth/lead_square\n  mix: | send(hall: {layout: \"Mono to Stereo\"})\n",
            needle: "layout: \"Mono to Stereo\"",
        },
        GapCase {
            name: "send master destination",
            form: PlaybackGap::SendMasterDestination,
            source: "@project\n@track t | instrument: synth/lead_square\n  mix: | send(master: 25%)\n",
            needle: "master: 25%",
        },
        GapCase {
            name: "bus routed only to a sidechain",
            form: PlaybackGap::SidechainRoute,
            source: "@project\n@bus glue\n  routes: [master]\n  effects:\n    - duck | compression: ratio=2:1\n@bus key\n  routes: [bus(glue).fx(duck).sidechain1]\n",
            needle: "bus(glue).fx(duck).sidechain1",
        },
        GapCase {
            name: "bus route level",
            form: PlaybackGap::BusRouteLevel,
            source: "@project\n@bus hall\n@bus b\n  routes: [hall: -6dB]\n",
            needle: "-6dB",
        },
        GapCase {
            name: "bus route tap",
            form: PlaybackGap::BusRouteTap,
            source: "@project\n@bus hall\n@bus b\n  routes: [hall: {tap: pre}]\n",
            needle: "tap: pre",
        },
        GapCase {
            name: "bus route pan",
            form: PlaybackGap::BusRoutePan,
            source: "@project\n@bus hall\n@bus b\n  routes: [hall: {pan: 0.2}]\n",
            needle: "pan: 0.2",
        },
        GapCase {
            name: "bus route layout",
            form: PlaybackGap::BusRouteLayout,
            source: "@project\n@bus hall\n@bus b\n  routes: [hall: {layout: \"Mono to Stereo\"}]\n",
            needle: "layout: \"Mono to Stereo\"",
        },
        GapCase {
            name: "bus route scope",
            form: PlaybackGap::BusRouteScope,
            source: "@project\n@bus glue\n  routes: [master]\n  effects:\n    - duck | compression: ratio=2:1\n@bus b\n  routes: [bus(glue).fx(duck).sidechain1: {scope: placement(lead)}]\n",
            needle: "scope: placement(lead)",
        },
        GapCase {
            name: "typed automation lane",
            form: PlaybackGap::TypedAutomationLane,
            source: "@project\n@bus hall\n  routes: [master]\n  effects:\n    - duck | gain: factor=1\n  automation: bus(hall).fx(duck).factor [1:1 - 2:1] {1:1=0.5}\n",
            needle: "bus(hall).fx(duck).factor",
        },
        GapCase {
            name: "clip control tap",
            form: PlaybackGap::ClipControlTap,
            source: "@project\n@audio_clip drums_main [1:1 - 2:1] | track: tape, file: \"a.wav\"\n@track tape | instrument: audio/clip\n@control_source env | from: clip(drums_main).kit.out(kick), attack: 5ms, release: 10ms\n",
            needle: "clip(drums_main).kit.out(kick)",
        },
        GapCase {
            name: "declared control-source link",
            form: PlaybackGap::DeclaredControlSourceLink,
            source: "@project\n@track t | instrument: audio/clip\n@control_source env | from: track(t), attack: 5ms, release: 10ms\n@bus hall\n  effects:\n    - gain: factor=1\n@control_link l | from: env\n  -> target: bus(hall).fx1.factor, formula: linear\n",
            needle: "env",
        },
        GapCase {
            name: "control-link amount",
            form: PlaybackGap::ControlLinkAmount,
            source: "@project\n@bus hall\n  effects:\n    - gain: factor=1\n@control_link l | from: cc(74)\n  -> target: bus(hall).fx1.factor, formula: linear, amount: 60%\n",
            needle: "amount: 60%",
        },
        GapCase {
            name: "unsupported control-link target",
            form: PlaybackGap::UnsupportedControlLinkTarget,
            source: "@project\n@bus hall\n@control_link l | from: cc(74)\n  -> target: bus(hall).vol, formula: linear\n",
            needle: "bus(hall).vol",
        },
        GapCase {
            name: "non-main output selector",
            form: PlaybackGap::OutputSelector,
            source: "@project\n@preset p | source: builtin, plugin: \"builtin.open_synth\"\n  effects:\n    - gain: factor=1\n@bus b\n  automation: preset(p).out(kick).fx1.factor {1:1=0.5}\n",
            needle: "preset(p).out(kick).fx1.factor",
        },
        GapCase {
            name: "effect label with projection dot",
            form: PlaybackGap::EffectLabelProjection,
            source: "@project\n@bus r\n  routes: [master]\n  effects:\n    - \"a.b\" | gain: factor=1\n@control_link l | from: cc(1)\n  -> target: bus(r).fx(\"a.b\").factor, formula: linear\n",
            needle: "bus(r).fx(\"a.b\").factor",
        },
    ];
    for case in cases {
        let document = source_document(case.source);
        let project = document.project();
        let diagnostics: Vec<ValidationDiagnostic> = document.validation_diagnostics();
        let report = document.validation_report();
        assert_eq!(report.errors.len(), diagnostics.len(), "{}", case.name);
        assert!(
            not_yet_playable(&report, case.form) > 0,
            "{} missing {:?}: {:?}",
            case.name,
            case.form,
            report.errors
        );
        let diagnostic = diagnostics
            .iter()
            .find(|diagnostic| {
                matches!(
                    diagnostic.error,
                    ValidationError::NotYetPlayable { form, .. } if form == case.form
                )
            })
            .unwrap_or_else(|| panic!("{} missing located gap", case.name));
        let expected = if case.name == "declared control-source link" {
            marker_position_nth(case.source, case.needle, 1)
        } else {
            marker_position(case.source, case.needle)
        };
        assert_eq!(
            diagnostic.locate(&document),
            Some(expected),
            "{} at {:?}",
            case.name,
            diagnostic
        );
        let text = serialize(project);
        let reopened =
            parse(&text).unwrap_or_else(|error| panic!("{}: {error}\n{text}", case.name));
        assert_eq!(&reopened, project, "{}", case.name);
        assert_eq!(serialize(&reopened), text, "{} byte stable", case.name);
    }
}

#[test]
fn control_source_clip_names_are_validated_without_pretending_to_be_tracks() {
    let source = "@project\n@bus b\n@control_source env | from: clip(missing).kit.out(kick), attack: 5ms, release: 10ms\n";
    let document = source_document(source);
    let diagnostics = document.validation_diagnostics();
    let issue = diagnostics
        .iter()
        .find(|diagnostic| {
            matches!(
                diagnostic.error,
                ValidationError::InvalidAddress {
                    kind: AddressErrorKind::UnknownClip,
                    ..
                }
            )
        })
        .unwrap_or_else(|| panic!("{:?}", document.validation_report().errors));
    assert_eq!(
        issue.locate(&document),
        Some(marker_position(source, "clip(missing).kit.out(kick)"))
    );
    assert!(
        document.project().properties.control_sources[0]
            .source_track
            .is_empty(),
        "a clip tap must not be projected as a track name"
    );
    assert!(not_yet_playable(&document.validation_report(), PlaybackGap::ClipControlTap) > 0);

    // Unknown declared control source remains a located diagnostic.
    let unknown_source = "@project\n@control_link l | from: missing\n  -> target: bus(hall).vol, formula: linear\n@bus hall\n";
    let unknown = parse(unknown_source).unwrap();
    assert!(
        validate_report(&unknown)
            .errors
            .iter()
            .any(|error| matches!(
                error,
                ValidationError::UnknownControlLinkSource { link, control_source }
                    if link == "l" && control_source == "missing"
            ))
    );
    assert_located_error(unknown_source, "missing", |error| {
        matches!(
            error,
            ValidationError::UnknownControlLinkSource { link, control_source }
                if link == "l" && control_source == "missing"
        )
    });
}

#[test]
fn clip_mix_to_route_ambiguity_is_checked() {
    let source = "@project\n@audio_clip c [1:1 - 2:1] | track: t, file: \"a.wav\"\n@track t | instrument: audio/clip\n  mix: | send(hall: {level: 25%, name: a}), send(hall: {level: 50%, name: b})\n@bus hall\n@bus glue\n  automation: clip(c).lead.mix.to(hall) {1:1=0.5}\n";
    let project = parse(source).unwrap();
    let report = validate_report(&project);
    assert!(
        report.errors.iter().any(|error| matches!(
            error,
            ValidationError::InvalidAddress {
                kind: AddressErrorKind::RouteTargetAmbiguous,
                ..
            }
        )),
        "{:?}",
        report.errors
    );
    assert_located_error(source, "clip(c).lead.mix.to(hall)", |error| {
        matches!(
            error,
            ValidationError::InvalidAddress {
                kind: AddressErrorKind::RouteTargetAmbiguous,
                ..
            }
        )
    });
    let missing_source = "@project\n@audio_clip c [1:1 - 2:1] | track: t, file: \"a.wav\"\n@track t | instrument: audio/clip\n@bus hall\n  automation: clip(c).lead.mix.to(hall) {1:1=0.5}\n";
    let missing = parse(missing_source).unwrap();
    assert!(
        validate_report(&missing)
            .errors
            .iter()
            .any(|error| matches!(
                error,
                ValidationError::InvalidAddress {
                    kind: AddressErrorKind::RouteTargetUnknown,
                    ..
                }
            ))
    );
    assert_located_error(missing_source, "clip(c).lead.mix.to(hall)", |error| {
        matches!(
            error,
            ValidationError::InvalidAddress {
                kind: AddressErrorKind::RouteTargetUnknown,
                ..
            }
        )
    });
}

#[test]
fn canonical_overlap_groups_aliases_and_reports_typed_kinds() {
    let source = r#"@project "Overlap"
  tempo: 120
@bus hall
  routes: [master]
  effects:
    - duck | gain: factor=1
  automation: bus(hall).fx(duck).factor [1:1 - 3:1] {1:1=1}
  automation: bus(hall).fx1.factor [2:1 - 4:1] {2:1=0.5}
"#;
    let document = source_document(source);
    let project = document.project();
    let before = project.clone();
    let before_text = serialize(project);
    let report = document.validation_report();
    assert_eq!(*project, before);
    assert_eq!(serialize(project), before_text);
    let overlap = report
        .errors
        .iter()
        .find_map(|error| match error {
            ValidationError::AutomationOverlap { path, .. } => Some((error, path)),
            _ => None,
        })
        .unwrap_or_else(|| panic!("missing overlap: {:?}", report.errors));
    assert_eq!(overlap.1, "bus:hall");
    let text = overlap.0.to_string();
    assert!(
        text.contains("lanes [1:1 - 3:1] and [2:1 - 4:1] overlap"),
        "{text}"
    );
    assert!(text.contains("fx(duck)") && text.contains("fx1"), "{text}");
    assert!(
        report.errors.iter().all(|error| matches!(
            error,
            ValidationError::NotYetPlayable {
                form: PlaybackGap::TypedAutomationLane,
                ..
            } | ValidationError::AutomationOverlap { .. }
        )),
        "{:?}",
        report.errors
    );

    // Adjacent typed occurrences only carry the playback gap, not an overlap.
    let adjacent = parse(
        "@project\n  tempo: 120\n@bus hall\n  effects:\n    - duck | gain: factor=1\n  automation: bus(hall).fx(duck).factor [1:1 - 3:1] {1:1=1}\n  automation: bus(hall).fx1.factor [3:1 - 5:1] {3:1=0.5}\n",
    )
    .unwrap();
    let report = validate_report(&adjacent);
    only_typed_automation_gaps(&report);

    // Legacy aliases inside one owner scope resolve to the same parameter and
    // remain playable with no typed-lane gap.
    let legacy_alias_source = "@project\n  tempo: 120\n@bus hall\n  effects:\n    - gain: factor=1\n  automation: gain.factor [1:1 - 3:1] {1:1=1}\n  automation: fx1.factor [2:1 - 4:1] {2:1=0.5}\n";
    let legacy_alias = parse(legacy_alias_source).unwrap();
    assert!(
        validate_report(&legacy_alias)
            .errors
            .iter()
            .any(|error| matches!(error, ValidationError::AutomationOverlap { .. }))
    );
    assert_located_error(legacy_alias_source, "gain.factor", |error| {
        matches!(error, ValidationError::AutomationOverlap { .. })
    });

    // clip(c).mix.vol and out(main) names the same target.
    let main_alias_source = "@project\n@audio_clip c [1:1 - 2:1] | track: t, file: \"a.wav\"\n@track t | instrument: audio/clip\n  automation: clip(c).lead.mix.vol [1:1 - 3:1] {1:1=0.5}\n  automation: clip(c).lead.out(main).mix.vol [2:1 - 4:1] {2:1=0.5}\n";
    let main_alias = parse(main_alias_source).unwrap();
    assert!(
        validate_report(&main_alias)
            .errors
            .iter()
            .any(|error| matches!(error, ValidationError::AutomationOverlap { .. }))
    );
    assert_located_error(main_alias_source, "clip(c).lead.mix.vol", |error| {
        matches!(error, ValidationError::AutomationOverlap { .. })
    });
}

#[test]
fn hold_yields_only_to_a_later_writer_and_warnings_locate() {
    let source = "@project\n  tempo: 120\n@bus hall\n  effects:\n    - gain: factor=1\n  automation: bus(hall).fx1.factor hold [1:1 - 3:1] {1:1=1}\n  automation: bus(hall).fx1.factor [3:1 - 5:1] {3:1=0.5}\n";
    let document = source_document(source);
    let project = document.project();
    let report = document.validation_report();
    only_typed_automation_gaps(&report);
    assert!(project.buses[0].automation[0].hold);
    let warnings = document.validation_warnings();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(matches!(
        warnings[0].warning,
        ValidationWarningKind::HoldSuperseded { .. }
    ));
    assert_eq!(
        warnings[0].locate(&document),
        Some(marker_position(source, "bus(hall).fx1.factor")),
        "{:?}",
        warnings[0]
    );
    let errors = validate_with_warnings(project).unwrap_err();
    assert_eq!(errors.len(), report.errors.len());
    let clean = parse("@project\n").unwrap();
    assert!(validate_with_warnings(&clean).unwrap().is_empty());

    // A hold that starts later than the other writer does not warn.
    let later = "@project\n  tempo: 120\n@bus hall\n  effects:\n    - gain: factor=1\n  automation: bus(hall).fx1.factor [1:1 - 3:1] {1:1=1}\n  automation: bus(hall).fx1.factor hold [3:1 - 5:1] {3:1=0.5}\n";
    let later_project = parse(later).unwrap();
    assert!(
        !validate_report(&later_project)
            .warnings
            .iter()
            .any(|warning| matches!(
                warning.warning,
                ValidationWarningKind::HoldSuperseded { .. }
            ))
    );
}

#[test]
fn preset_target_warnings_and_ownership_changes_use_resolved_domains() {
    let unused_source = "@project\n@preset pad\n  source: builtin\n  plugin: \"builtin.open_synth\"\n@bus hall\n  automation: preset(pad).filter.cutoff {1:1=0.5}\n";
    let unused_doc = source_document(unused_source);
    let report = unused_doc.validation_report();
    only_typed_automation_gaps(&report);
    let warning = report
        .warnings
        .iter()
        .find(|warning| {
            matches!(
                &warning.warning,
                ValidationWarningKind::PresetTargetWithoutInstrument { preset, target }
                    if preset == "pad" && target == "preset(pad).filter.cutoff"
            )
        })
        .unwrap_or_else(|| panic!("{:?}", report.warnings));
    let warnings = unused_doc.validation_warnings();
    assert_eq!(
        warnings[0].locate(&unused_doc),
        Some(marker_position(unused_source, "preset(pad).filter.cutoff")),
        "{warning:?}"
    );

    let owned_source = "@project\n@preset pad\n  source: builtin\n  plugin: \"builtin.open_synth\"\n@audio_clip use [1:1 - 2:1] | track: t, file: \"a.wav\"\n@track use | preset: pad, instrument: synth/lead\n  automation: preset(pad).filter.cutoff [1:1 - 5:1] {1:1=0.5}\n  automation: preset(pad).filter.resonance [1:1 - 5:1] {1:1=0.5}\n  automation: clip(use).lead.filter.cutoff [1:1 - 5:1] {1:1=0.5}\n@track t | instrument: audio/clip\n";
    let owned = parse(owned_source).unwrap();
    let report = validate_report(&owned);
    only_typed_automation_gaps(&report);
    assert!(report.warnings.iter().any(|warning| matches!(
        &warning.warning,
        ValidationWarningKind::EffectiveOwnershipChanged { preset, owner, local_target, excluded_targets }
            if preset == "pad"
                && owner.contains("use")
                && local_target == "clip(use).lead.filter.cutoff"
                && excluded_targets.len() == 2
    )), "{:?}", report.warnings);

    // Output mix controls are a distinct domain and do not switch ownership.
    let mix_only = parse(
        "@project\n@preset pad\n  source: builtin\n  plugin: \"builtin.open_synth\"\n@audio_clip use [1:1 - 2:1] | track: t, file: \"a.wav\"\n@track use | preset: pad, instrument: synth/lead\n  automation: preset(pad).filter.cutoff [1:1 - 5:1] {1:1=0.5}\n  automation: clip(use).lead.mix.vol [1:1 - 5:1] {1:1=0.5}\n@track t | instrument: audio/clip\n",
    )
    .unwrap();
    let report = validate_report(&mix_only);
    only_typed_automation_gaps(&report);
    assert!(
        !report.warnings.iter().any(|warning| matches!(
            warning.warning,
            ValidationWarningKind::EffectiveOwnershipChanged { .. }
        )),
        "{:?}",
        report.warnings
    );

    // Legacy mixer lanes belong to the output mix domain too, while legacy
    // sound lanes still switch preset ownership.
    let legacy_mix = parse(
        "@project\n@preset pad\n  source: builtin\n  plugin: \"builtin.open_synth\"\n@bus hall\n  automation: preset(pad).filter.cutoff [1:1 - 5:1] {1:1=0.5}\n@track use | preset: pad, instrument: synth/lead\n  automation: volume [1:1 - 5:1] {1:1=0.5}\n  automation: pan [1:1 - 5:1] {1:1=0}\n",
    )
    .unwrap();
    let report = validate_report(&legacy_mix);
    assert!(
        !report.warnings.iter().any(|warning| matches!(
            warning.warning,
            ValidationWarningKind::EffectiveOwnershipChanged { .. }
        )),
        "{:?}",
        report.warnings
    );
    let legacy_sound = parse(
        "@project\n@preset pad\n  source: builtin\n  plugin: \"builtin.open_synth\"\n@bus hall\n  automation: preset(pad).filter.cutoff [1:1 - 5:1] {1:1=0.5}\n@track use | preset: pad, instrument: synth/lead\n  automation: brightness [1:1 - 5:1] {1:1=0.5}\n",
    )
    .unwrap();
    let report = validate_report(&legacy_sound);
    assert!(report.warnings.iter().any(|warning| matches!(
        warning.warning,
        ValidationWarningKind::EffectiveOwnershipChanged { .. }
    )));
}

#[test]
fn effect_reordering_keeps_labelled_identity_and_remaps_positions() {
    let source = "@project\n  tempo: 120\n@bus hall\n  effects:\n    - duck | gain: factor=1\n    - limiter: ceiling=-1dB\n  automation: bus(hall).fx(duck).factor {1:1=0.5}\n";
    let (mut project, _) = semantic_round_trip(source);
    project.buses[0].effects.swap(0, 1);
    let address = project.buses[0].automation[0].address.clone().unwrap();
    let selector = address.effect_selector().unwrap();
    assert_eq!(selector, &EffectSelector::Label("duck".into()));
    let effects = &project.buses[0].effects;
    let index = oc_dsl::automation::resolve_effect_selector(effects, selector).unwrap();
    assert!(matches!(effects[index].effect_type, EffectType::Gain));
    let report = validate_report(&project);
    only_typed_automation_gaps(&report);
    assert!(
        !report
            .errors
            .iter()
            .any(|error| matches!(error, ValidationError::InvalidAddress { .. }))
    );
    let serialized = serialize(&project);
    assert!(
        serialized.contains("bus(hall).fx(duck).factor"),
        "{serialized}"
    );

    let mut positional = parse_address("bus(hall).fx1.factor").unwrap();
    positional.remap_effect_after_move(0, 1);
    assert_eq!(
        positional.effect_selector(),
        Some(&EffectSelector::Position(2))
    );
    let mut labelled = parse_address("bus(hall).fx(duck).factor").unwrap();
    labelled.remap_effect_after_move(0, 1);
    assert_eq!(
        labelled.effect_selector(),
        Some(&EffectSelector::Label("duck".into()))
    );
    positional.remap_effect_after_move(1, 0);
    assert_eq!(
        positional.effect_selector(),
        Some(&EffectSelector::Position(1))
    );
}

#[test]
fn malformed_inputs_report_typed_locations_and_unicode_never_panics() {
    let source = "@project\n@bus b\n  automation: bus(b).mix.vol {1:1=1}\n";
    let (line, col, message) = syntax_error(source);
    assert_eq!((line, col), (3, 22), "{message}");
    assert!(
        message.contains("vol") && message.contains("pan"),
        "{message}"
    );

    let duplicate_prop =
        "@project\n@bus hall\n@bus b\n  routes: [hall: {level: 0dB, level: -6dB}]\n";
    let (line, col, message) = syntax_error(duplicate_prop);
    assert_eq!((line, col), (4, 31), "{message}");
    assert!(message.contains("duplicate property `level`"), "{message}");
    let bad_tap = "@project\n@bus hall\n@bus b\n  routes: [hall: {tap: upside}]\n";
    let (line, col, message) = syntax_error(bad_tap);
    assert_eq!((line, col), (4, 19), "{message}");
    assert!(
        message.contains("post") && message.contains("pre_fx"),
        "{message}"
    );
    let bad_scope = "@project\n@bus hall\n@bus b\n  routes: [hall: {scope: everywhere}]\n";
    let (line, col, message) = syntax_error(bad_scope);
    assert_eq!((line, col), (4, 26), "{message}");
    assert!(message.contains("placement"), "{message}");

    let unknown_source = "@project\n@bus b\n  automation: bus(missing).vol {1:1=1}\n";
    let unknown_doc = source_document(unknown_source);
    let diagnostics = unknown_doc.validation_diagnostics();
    let report = unknown_doc.validation_report();
    assert_eq!(report.errors.len(), diagnostics.len());
    let invalid = diagnostics
        .iter()
        .find(|diagnostic| {
            matches!(
                diagnostic.error,
                ValidationError::InvalidAddress {
                    kind: AddressErrorKind::UnknownBus,
                    ..
                }
            )
        })
        .unwrap();
    assert_eq!(invalid.locate(&unknown_doc), Some((3, 15)));

    let route_source = "@project\n@bus hall\n@bus b\n  routes: [hall: {pan: 2.0}]\n";
    let route_doc = source_document(route_source);
    let route_diag = route_doc
        .validation_diagnostics()
        .into_iter()
        .find(|diagnostic| {
            matches!(
                diagnostic.error,
                ValidationError::InvalidRouteMap {
                    kind: RouteMapErrorKind::PanOutOfRange,
                    ..
                }
            )
        })
        .unwrap();
    assert_eq!(
        route_diag.locate(&route_doc),
        Some(marker_position(route_source, "pan: 2.0"))
    );

    let link_source = "@project\n@bus b\n@control_link l | from: cc(1)\n  -> target: bus(missing).vol, formula: linear\n";
    let link_doc = source_document(link_source);
    let link_diag = link_doc
        .validation_diagnostics()
        .into_iter()
        .find(|diagnostic| {
            matches!(
                diagnostic.error,
                ValidationError::InvalidAddress {
                    kind: AddressErrorKind::UnknownBus,
                    ..
                }
            )
        })
        .unwrap();
    assert_eq!(
        link_diag.locate(&link_doc),
        Some(marker_position(link_source, "bus(missing).vol"))
    );

    for (source, expected_line, expected_col) in [
        (
            "@project\n@bus b\n  automation: clip(\"😀\").lead.mix.wobble {1:1=1}\n",
            3,
            34,
        ),
        (
            "@project\n@bus hall\n@bus b\n  routes: [\"😀 Bus\".fx(😀).sidechain1]\n",
            4,
            23,
        ),
        (
            "@project\n@control_source s | from: clip(😀).kit.out(kick), attack: 1ms, release: 2ms\n",
            2,
            32,
        ),
        ("@project\n@bus b\n  routes: [hall: {tap: upside}]\n", 3, 19),
    ] {
        let (line, col, message) = syntax_error(source);
        assert_eq!(
            (line, col),
            (expected_line, expected_col),
            "{source}: {message}"
        );
    }
    assert!(parse_address("clip(\"😀\").lead.filter.cutoff").is_ok());
    for (input, kind, offset) in [
        ("clip(😀", AddressParseErrorKind::ExpectedName, 5),
        (
            "clip(c).\u{1f3b9}.mix.vol",
            AddressParseErrorKind::ExpectedSegment,
            8,
        ),
        (
            "preset(\"unterminated)",
            AddressParseErrorKind::UnterminatedQuote,
            7,
        ),
        ("bus(b).\"Label\"#", AddressParseErrorKind::ExpectedName, 15),
        ("master.", AddressParseErrorKind::ExpectedSegment, 7),
        (
            "clip(c).lead.out(😀).mix.vol",
            AddressParseErrorKind::InvalidOutputSelector,
            17,
        ),
    ] {
        let error = parse_address(input).unwrap_err();
        assert_eq!(error.kind, kind, "{input}: {error:?}");
        assert_eq!(error.byte_offset, offset, "{input}: {error:?}");
    }
}

#[test]
fn route_level_targets_resolve_one_edge_or_refuse_ambiguity() {
    let source = "@project\n  tempo: 120\n@bus hall\n@bus glue\n  routes: [hall: {name: one}, hall: {name: two}]\n  automation: bus(glue).to(hall) {1:1=0.5}\n";
    let project = parse(source).unwrap();
    let report = validate_report(&project);
    assert!(
        report.errors.iter().any(|error| matches!(
            error,
            ValidationError::InvalidAddress {
                kind: AddressErrorKind::RouteTargetAmbiguous,
                reason,
                ..
            } if reason.contains("name the route")
        )),
        "{:?}",
        report.errors
    );
    assert_located_error(source, "bus(glue).to(hall)", |error| {
        matches!(
            error,
            ValidationError::InvalidAddress {
                kind: AddressErrorKind::RouteTargetAmbiguous,
                ..
            }
        )
    });
    let missing_source = "@project\n@bus hall\n@bus glue\n  routes: [master]\n  automation: bus(glue).to(hall) {1:1=0.5}\n";
    let missing = parse(missing_source).unwrap();
    assert!(
        validate_report(&missing)
            .errors
            .iter()
            .any(|error| matches!(
                error,
                ValidationError::InvalidAddress {
                    kind: AddressErrorKind::RouteTargetUnknown,
                    ..
                }
            ))
    );
    assert_located_error(missing_source, "bus(glue).to(hall)", |error| {
        matches!(
            error,
            ValidationError::InvalidAddress {
                kind: AddressErrorKind::RouteTargetUnknown,
                ..
            }
        )
    });
    let error = parse_address("bus(glue).to(hall#one)").unwrap_err();
    assert_eq!(error.kind, AddressParseErrorKind::NamedRouteNotDefined);
    assert_eq!(error.byte_offset, "bus(glue).to(hall".len());
}

#[test]
fn typed_alias_identities_resolve_before_comparison() {
    let ports = vec![
        OutputPortDeclaration {
            number: 1,
            name: None,
        },
        OutputPortDeclaration {
            number: 2,
            name: Some("kick".into()),
        },
    ];
    let plain = parse_address("clip(c).kit.mix.vol").unwrap();
    let main = parse_address("clip(c).kit.out(main).mix.vol").unwrap();
    let out1 = parse_address("clip(c).kit.out(out1).mix.vol").unwrap();
    assert_eq!(plain.canonical_target(), main.canonical_target());
    assert_eq!(plain.canonical_target(), out1.canonical_target());
    let named = parse_address("clip(c).kit.out(kick).mix.vol").unwrap();
    let numeric = parse_address("clip(c).kit.out(out2).mix.vol").unwrap();
    assert_eq!(
        named.canonical_target_with_ports(Some(&ports)).unwrap(),
        numeric.canonical_target_with_ports(Some(&ports)).unwrap()
    );
    assert!(named.selects_non_main_output());
    assert!(numeric.selects_non_main_output());

    // Without a port catalog, named and numbered non-main selectors are refused
    // before identity comparison rather than becoming separate targets.
    let source = "@project\n@preset p | source: builtin, plugin: \"builtin.open_synth\"\n  effects:\n    - gain: factor=1\n@bus b\n  automation: preset(p).out(kick).fx1.factor {1:1=0.5}\n  automation: preset(p).out(out2).fx1.factor {1:1=0.5}\n";
    let document = source_document(source);
    let diagnostics = document.validation_diagnostics();
    let gaps: Vec<_> = diagnostics
        .iter()
        .filter(|diagnostic| {
            matches!(
                diagnostic.error,
                ValidationError::NotYetPlayable {
                    form: PlaybackGap::OutputSelector,
                    ..
                }
            )
        })
        .collect();
    assert_eq!(gaps.len(), 2, "{diagnostics:?}");
    assert_eq!(
        gaps[0].locate(&document),
        Some(marker_position(source, "preset(p).out(kick).fx1.factor"))
    );
    assert_eq!(
        gaps[1].locate(&document),
        Some(marker_position(source, "preset(p).out(out2).fx1.factor"))
    );
    assert!(
        !diagnostics.iter().any(|diagnostic| matches!(
            diagnostic.error,
            ValidationError::AutomationOverlap { .. }
        )),
        "{diagnostics:?}"
    );

    // A sample clip's output has no instrument selector; an instrument main mix
    // names one specific instrument and is a different receiver.
    let sample = parse_address("clip(c).mix.vol").unwrap();
    let instrument = parse_address("clip(c).lead.mix.vol").unwrap();
    assert_ne!(
        sample.canonical_target(),
        instrument.canonical_target(),
        "sample clip output and one instrument's main mix are distinct receivers"
    );
}

#[test]
fn non_main_outputs_still_run_effect_and_route_checks_before_the_gap() {
    let fx_source = "@project\n@preset p | source: builtin, plugin: \"builtin.open_synth\"\n  effects:\n    - gain: factor=1\n@bus b\n  automation: preset(p).out(kick).fx9.factor {1:1=0.5}\n";
    let document = source_document(fx_source);
    let diagnostics = document.validation_diagnostics();
    assert!(
        diagnostics.iter().any(|diagnostic| matches!(
            diagnostic.error,
            ValidationError::InvalidAddress {
                kind: AddressErrorKind::EffectPositionOutOfRange,
                ..
            }
        )),
        "{diagnostics:?}"
    );
    assert!(
        diagnostics.iter().any(|diagnostic| matches!(
            diagnostic.error,
            ValidationError::NotYetPlayable {
                form: PlaybackGap::OutputSelector,
                ..
            }
        )),
        "{diagnostics:?}"
    );
    assert_located_error(fx_source, "preset(p).out(kick).fx9.factor", |error| {
        matches!(
            error,
            ValidationError::InvalidAddress {
                kind: AddressErrorKind::EffectPositionOutOfRange,
                ..
            }
        )
    });

    let route_source = "@project\n@audio_clip c [1:1 - 2:1] | track: t, file: \"a.wav\"\n@track t | instrument: audio/clip\n@bus b\n  automation: clip(c).lead.out(kick).mix.to(missing) {1:1=0.5}\n";
    let document = source_document(route_source);
    let diagnostics = document.validation_diagnostics();
    assert!(
        diagnostics.iter().any(|diagnostic| matches!(
            diagnostic.error,
            ValidationError::InvalidAddress {
                kind: AddressErrorKind::UnknownBus,
                ..
            }
        )),
        "{diagnostics:?}"
    );
    assert_located_error(
        route_source,
        "clip(c).lead.out(kick).mix.to(missing)",
        |error| {
            matches!(
                error,
                ValidationError::InvalidAddress {
                    kind: AddressErrorKind::UnknownBus,
                    ..
                }
            )
        },
    );
}

#[test]
fn main_output_clip_effect_runs_effect_and_parameter_checks() {
    let bad_index = "@project\n@audio_clip c [1:1 - 2:1] | track: t, file: \"a.wav\"\n@track t | instrument: audio/clip\n  effects:\n    - gain: factor=1\n@bus b\n  automation: clip(c).lead.out(main).fx9.factor {1:1=0.5}\n";
    assert_located_error(bad_index, "clip(c).lead.out(main).fx9.factor", |error| {
        matches!(
            error,
            ValidationError::InvalidAddress {
                kind: AddressErrorKind::EffectPositionOutOfRange,
                ..
            }
        )
    });
    let bad_param = "@project\n@audio_clip c [1:1 - 2:1] | track: t, file: \"a.wav\"\n@track t | instrument: audio/clip\n  effects:\n    - gain: factor=1\n@bus b\n  automation: clip(c).lead.out(main).fx1.unknown {1:1=0.5}\n";
    assert_located_error(bad_param, "clip(c).lead.out(main).fx1.unknown", |error| {
        matches!(
            error,
            ValidationError::InvalidAddress {
                kind: AddressErrorKind::ParameterInvalid,
                ..
            }
        )
    });
}

#[test]
fn legacy_mixer_volume_and_vol_lanes_share_one_identity() {
    let source = "@project\n@track t | instrument: synth/lead\n  automation: volume [1:1 - 3:1] {1:1=0.5}\n  automation: vol [2:1 - 4:1] {2:1=0.5}\n";
    let document = source_document(source);
    let overlap = document
        .validation_diagnostics()
        .into_iter()
        .find(|diagnostic| matches!(diagnostic.error, ValidationError::AutomationOverlap { .. }))
        .unwrap_or_else(|| panic!("missing overlap: {:?}", document.validation_report()));
    assert_eq!(
        overlap.locate(&document),
        Some(marker_position(source, "volume"))
    );
}

#[test]
fn legacy_effect_lane_and_typed_address_resolve_to_one_identity() {
    let source = "@project\n  tempo: 120\n@bus glue\n  routes: [master]\n  effects:\n    - duck | compression: ratio=2:1\n  automation: fx1.ratio [1:1 - 3:1] {1:1=2}\n  automation: bus(glue).fx1.ratio [2:1 - 4:1] {3:1=3}\n";
    let document = source_document(source);
    let diagnostics = document.validation_diagnostics();
    let overlap = diagnostics
        .iter()
        .find(|diagnostic| matches!(diagnostic.error, ValidationError::AutomationOverlap { .. }))
        .unwrap_or_else(|| panic!("missing overlap: {:?}", diagnostics));
    assert_eq!(
        overlap.locate(&document),
        Some(marker_position(source, "fx1.ratio"))
    );
}

#[test]
fn dotted_effect_label_is_refused_before_the_engine_projection() {
    let source = "@project\n@bus r\n  routes: [master]\n  effects:\n    - \"a.b\" | gain: factor=1\n@control_link l | from: cc(1)\n  -> target: bus(r).fx(\"a.b\").factor, formula: linear\n";
    let (_, text) = semantic_round_trip(source);
    assert!(text.contains("fx(\"a.b\")"), "{text}");
    let document = source_document(source);
    let diagnostic = document
        .validation_diagnostics()
        .into_iter()
        .find(|diagnostic| {
            matches!(
                diagnostic.error,
                ValidationError::NotYetPlayable {
                    form: PlaybackGap::EffectLabelProjection,
                    ..
                }
            )
        })
        .unwrap_or_else(|| panic!("missing label gap: {:?}", document.validation_report()));
    assert_eq!(
        diagnostic.locate(&document),
        Some(marker_position(source, "bus(r).fx(\"a.b\").factor"))
    );
}

#[test]
fn source_map_registers_route_control_and_send_spans() {
    let source = "@project\n@bus b\n  routes: [bus(c).fx(duck).sidechain1]\n@control_source env | from: clip(d).kit.out(kick), attack: 5ms, release: 10ms\n@track t | instrument: synth/lead_square\n  mix: | send(hall: {tap: pre_fx})\n@bus hall\n";
    let document = source_document(source);
    let route = document
        .span(SourceSubject {
            owner: SourceOwner::Bus(0),
            part: SourcePart::Reference {
                kind: ReferenceKind::BusRoute,
                occurrence: 0,
            },
        })
        .unwrap();
    assert_eq!(route.text(source), Some("bus(c).fx(duck).sidechain1"));
    let tap = document
        .span(SourceSubject {
            owner: SourceOwner::ControlSource(0),
            part: SourcePart::Reference {
                kind: ReferenceKind::ControlTap,
                occurrence: 0,
            },
        })
        .unwrap();
    assert_eq!(tap.text(source), Some("clip(d).kit.out(kick)"));
    let send_tap = document
        .span(SourceSubject {
            owner: SourceOwner::Track(0),
            part: SourcePart::Reference {
                kind: ReferenceKind::SendTap,
                occurrence: 0,
            },
        })
        .unwrap();
    assert_eq!(send_tap.text(source), Some("tap: pre_fx"));
}

#[test]
fn automation_comma_before_flags_parses_to_canonical_form() {
    let source = "@project\n@bus hall\n  automation: bus(hall).vol, hold [1:1 - 3:1] {1:1=0dB}\n";
    let (project, text) = semantic_round_trip(source);
    assert!(project.buses[0].automation[0].hold);
    assert!(
        text.contains("automation: bus(hall).vol [1:1 - 3:1] hold"),
        "{text}"
    );
    let (line, col, _) =
        syntax_error("@project\n@bus hall\n  automation: bus(hall).vol, , hold {1:1=0}\n");
    assert_eq!((line, col), (3, 30));
}

#[test]
fn bus_routes_have_one_stored_form_and_json_derives_routes() {
    let project =
        parse("@project\n@bus hall\n@bus b\n  routes: [master, hall: {level: 25%, name: send}]\n")
            .unwrap();
    let bus = &project.buses[1];
    assert_eq!(bus.route_entries.len(), 2);
    assert_eq!(bus.routes(), vec!["master", "hall"]);
    assert_eq!(bus.route_target_count(), 2);
    assert_eq!(
        bus.route_target_names().collect::<Vec<_>>(),
        vec!["master", "hall"]
    );
    let json = serde_json::to_value(&project).unwrap();
    assert_eq!(
        json["buses"][1]["routes"],
        serde_json::json!(["master", "hall"])
    );
    assert!(json["buses"][1].get("route_entries").is_some());
    let restored: Project = serde_json::from_value(json).unwrap();
    assert_eq!(restored, project);

    let mut mismatched = serde_json::to_value(&project).unwrap();
    mismatched["buses"][1]["routes"] = serde_json::json!(["hall"]);
    assert!(
        serde_json::from_value::<Project>(mismatched).is_err(),
        "conflicting routes and route_entries must be refused"
    );

    // Replacements keep the map settings and names of retained destinations.
    let mut named_bus = parse(
        "@project\n@bus hall\n@bus b\n  routes: [hall: {level: -6dB, name: one}, hall: {level: -3dB, name: two}]\n",
    )
    .unwrap();
    named_bus.buses[1].set_routes(vec!["hall".into(), "hall".into(), "master".into()]);
    let entries = &named_bus.buses[1].route_entries;
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0].name.as_deref(), Some("one"));
    assert_eq!(entries[1].name.as_deref(), Some("two"));
    assert_ne!(entries[0].level, entries[1].level);
    assert_eq!(entries[2].destination, RouteDestination::Master);

    // Ordinary route replacement keeps sidechain receiver entries.
    let mut with_sidechain = parse(
        "@project\n@bus hall\n  effects:\n    - duck | compression: ratio=2:1\n@bus glue\n  routes: [master, bus(hall).fx(duck).sidechain1]\n",
    )
    .unwrap();
    with_sidechain.buses[1].set_routes(vec!["master".into()]);
    let entries = &with_sidechain.buses[1].route_entries;
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].destination, RouteDestination::Master);
    assert!(matches!(
        entries[1].destination,
        RouteDestination::Sidechain { .. }
    ));

    let mut sidechain_between = parse(
        "@project\n@bus hall\n  effects:\n    - duck | compression: ratio=2:1\n@bus glue\n  routes: [master, bus(hall).fx(duck).sidechain1, hall]\n",
    )
    .unwrap();
    sidechain_between.buses[1].set_routes(vec!["master".into(), "hall".into()]);
    let destinations: Vec<_> = sidechain_between.buses[1]
        .route_entries
        .iter()
        .map(|entry| entry.destination.clone())
        .collect();
    assert!(matches!(destinations[0], RouteDestination::Master));
    assert!(matches!(
        destinations[1],
        RouteDestination::Sidechain { .. }
    ));
    assert_eq!(destinations[2], RouteDestination::Bus("hall".to_string()));

    // Legacy JSON with only `routes` loads into the stored route entries.
    let legacy_json = serde_json::json!({
        "routes_explicit": true,
        "name": "legacy",
        "routes": ["master", "hall"],
        "gain_automation": [],
        "automation": [],
        "effects": [],
        "volume_db": 0.0,
        "mute": false,
        "solo": false,
        "input_routes": []
    });
    let bus: oc_dsl::ast::Bus = serde_json::from_value(legacy_json).unwrap();
    assert_eq!(bus.routes(), vec!["master", "hall"]);
    assert_eq!(bus.route_entries.len(), 2);

    let mut bus = bus;
    bus.set_routes(vec!["master".into()]);
    assert_eq!(bus.routes(), vec!["master"]);
    assert_eq!(bus.route_entries.len(), 1);
    assert_eq!(bus.route_entries[0].destination, RouteDestination::Master);

    // A sidechain-only route cannot be derived from ordinary route names, so
    // the JSON keeps its stored entries while routes stays the ordinary view.
    let sidechain = parse(
        "@project\n@bus glue\n  routes: [master]\n  effects:\n    - duck | compression: ratio=2:1\n@bus key\n  routes: [bus(glue).fx(duck).sidechain1]\n",
    )
    .unwrap();
    let json = serde_json::to_value(&sidechain).unwrap();
    assert_eq!(json["buses"][1]["routes"], serde_json::json!([]));
    assert_eq!(
        json["buses"][1]["route_entries"].as_array().unwrap().len(),
        1
    );
    let restored: Project = serde_json::from_value(json).unwrap();
    assert_eq!(restored, sidechain);
    assert_eq!(
        restored.buses[1].route_entries[0].destination,
        sidechain.buses[1].route_entries[0].destination
    );
}

#[test]
fn new_address_fields_survive_json_round_trip() {
    let source = r#"@project "Json"
  tempo: 120
@preset pad
  source: builtin
  plugin: "builtin.open_synth"
@audio_clip use [1:1 - 2:1] | track: t, file: "a.wav"
@track t | preset: pad, instrument: audio/clip
  mix: | send(hall: {level: 25%, tap: pre_fx, layout: "Mono to Stereo", name: lead_send})
  automation: clip(use).lead.filter.cutoff hold [1:1 - 3:1] {1:1=0.5}
@bus hall
  routes: [master, hall2: {level: -6dB, tap: pre_fx, pan: 0.2}]
@bus hall2
@control_source env | from: clip(use).lead.out(kick), attack: 5ms, release: 10ms
@control_link l | from: env
  -> target: bus(hall).vol, formula: linear, amount: 60%, smoothing: 20ms
"#;
    let project = parse(source).unwrap();
    let json = serde_json::to_string(&project).unwrap();
    let restored: Project = serde_json::from_str(&json).unwrap();
    assert_eq!(restored, project);
    let restored_json = serde_json::to_value(&restored).unwrap();
    assert_eq!(
        restored_json["tracks"][0]["mix"]["sends"][0]["amount"],
        0.25
    );
    assert!(
        restored_json["tracks"][0]["automation"][0]["address"]
            .get("ClipParameter")
            .is_some()
    );
    let lane = restored.tracks[0].automation().next().unwrap();
    assert_eq!(
        lane.address.as_ref().unwrap().canonical_text(),
        "clip(use).lead.filter.cutoff"
    );
    assert_eq!(
        restored.tracks[0].mix.sends[0].effective_tap(),
        RouteTap::PreFx
    );
    assert_eq!(
        restored.properties.control_links[0].targets[0].formula,
        LinkFormula::Linear
    );
    assert_eq!(parse(&serialize(&restored)).unwrap(), project);
}

#[test]
fn typed_slot_lane_validation_runs_through_the_address_resolver() {
    let source = "@project\n@bus hall\n  effects:\n    - gain: factor=1\n  automation: bus(hall).fx1.slot/wet {1:1=1.5}\n";
    let project = parse(source).unwrap();
    let report = validate_report(&project);
    assert!(
        report.errors.iter().any(|error| matches!(
            error,
            ValidationError::InvalidSlotAutomationLane {
                kind: SlotLaneError::WetRequiresFraction,
                ..
            }
        )),
        "{:?}",
        report.errors
    );
    assert_located_error(source, "bus(hall).fx1.slot/wet", |error| {
        matches!(
            error,
            ValidationError::InvalidSlotAutomationLane {
                kind: SlotLaneError::WetRequiresFraction,
                ..
            }
        )
    });
    assert_eq!(
        not_yet_playable(&report, PlaybackGap::TypedAutomationLane),
        1
    );
}
