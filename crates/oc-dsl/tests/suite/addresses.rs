//! Typed addresses, route maps, selectors and one-writer validation.

use oc_dsl::address::{
    Address, EffectSelector, MixControl, OutputPortDeclaration, OutputSelector,
    OutputSelectorError, ParameterIdentity, RouteDestination, RouteScope, RouteTap, SidechainOwner,
    resolve_output_selector,
};
use oc_dsl::ast::*;
use oc_dsl::diagnostics::ValidationWarningKind;
use oc_dsl::error::ParseError;
use oc_dsl::validator::{validate_report, validate_with_warnings};
use oc_dsl::{parse, serialize};

fn semantic_round_trip(source: &str) -> (Project, String) {
    let project = parse(source).expect("fixture parses");
    let first = serialize(&project);
    let reopened = parse(&first)
        .unwrap_or_else(|error| panic!("serialized fixture re-parses: {error}\n{first}"));
    assert_eq!(
        reopened, project,
        "semantic AST differs after round trip:\n{first}"
    );
    let second = serialize(&reopened);
    assert_eq!(second, first, "formatting is byte-stable");
    (project, first)
}

fn syntax_error(source: &str) -> (usize, usize, String) {
    match parse(source).expect_err("source must be refused") {
        ParseError::Syntax { line, col, message } => (line, col, message),
        other => panic!("expected a located syntax error, got {other}"),
    }
}

#[test]
fn every_address_row_parses_to_one_typed_identity_and_round_trips() {
    type AddressMatch = fn(&Address) -> bool;
    let cases: &[(&str, AddressMatch)] = &[
        ("preset(pad).filter.cutoff", |a| {
            matches!(a, Address::PresetParameter { .. })
        }),
        ("preset(pad).\"Cutoff\"#41", |a| {
            matches!(
                a,
                Address::PresetParameter {
                    parameter: ParameterIdentity::Hosted { id: 41, .. },
                    ..
                }
            )
        }),
        ("preset(pad).out(main).fx(duck).ratio", |a| {
            matches!(a, Address::PresetOutputEffect { .. })
        }),
        ("clip(c).lead.filter.cutoff", |a| {
            matches!(a, Address::ClipParameter { .. })
        }),
        ("clip(c).lead.\"Cutoff\"#41", |a| {
            matches!(
                a,
                Address::ClipParameter {
                    parameter: ParameterIdentity::Hosted { id: 41, .. },
                    ..
                }
            )
        }),
        ("clip(c).lead.mix.vol", |a| {
            matches!(
                a,
                Address::ClipMix {
                    control: MixControl::Vol,
                    output: None,
                    ..
                }
            )
        }),
        ("clip(c).lead.mix.pan", |a| {
            matches!(
                a,
                Address::ClipMix {
                    control: MixControl::Pan,
                    ..
                }
            )
        }),
        (
            "clip(c).lead.mix.to(hall)",
            |a| matches!(a, Address::ClipMix { control: MixControl::To { destination, .. }, .. } if destination == "hall"),
        ),
        ("clip(c).kit.out(kick).mix.vol", |a| {
            matches!(
                a,
                Address::ClipMix {
                    instrument: Some(_),
                    output: Some(OutputSelector::Port(_)),
                    control: MixControl::Vol,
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
                    output: None,
                    control: MixControl::Vol,
                    ..
                }
            )
        }),
        ("bus(hall).vol", |a| {
            matches!(
                a,
                Address::BusMix {
                    control: MixControl::Vol,
                    ..
                }
            )
        }),
        ("bus(hall).pan", |a| {
            matches!(
                a,
                Address::BusMix {
                    control: MixControl::Pan,
                    ..
                }
            )
        }),
        ("bus(hall).to(master)", |a| {
            matches!(
                a,
                Address::BusMix {
                    control: MixControl::To { .. },
                    ..
                }
            )
        }),
        ("bus(hall).fx(duck).ratio", |a| {
            matches!(
                a,
                Address::BusEffect {
                    effect: EffectSelector::Label(_),
                    ..
                }
            )
        }),
        ("bus(hall).fx1.ratio", |a| {
            matches!(
                a,
                Address::BusEffect {
                    effect: EffectSelector::Position(1),
                    ..
                }
            )
        }),
        ("master.vol", |a| matches!(a, Address::MasterMix { .. })),
        ("master.fx1.mix", |a| {
            matches!(
                a,
                Address::MasterEffect {
                    effect: EffectSelector::Position(1),
                    ..
                }
            )
        }),
    ];
    for (text, matches_expected) in cases {
        let source = format!(
            "@project\n@bus hall\n  effects:\n    - duck | compression: ratio=2:1\n  automation: {text} {{1:1=0.5}}\n@master\n  effects:\n    - limiter: ceiling=-1dB\n@preset pad\n  source: builtin\n  plugin: \"builtin.open_synth\"\n  effects:\n    - duck | compression: ratio=2:1\n"
        );
        let project = parse(&source).unwrap_or_else(|error| panic!("{text}: {error}"));
        let address = project.buses[0]
            .automation
            .iter()
            .chain(project.master.as_ref().unwrap().automation.iter())
            .find_map(|lane| lane.address.clone())
            .unwrap_or_else(|| panic!("{text}: no typed address"));
        assert!(matches_expected(&address), "{text}: {address:?}");
        assert_eq!(address.canonical_text(), *text, "{text}");
        let serialized = serialize(&project);
        let reopened =
            parse(&serialized).unwrap_or_else(|error| panic!("{text}: {error}\n{serialized}"));
        assert_eq!(reopened, project, "{text}: round trip");
        assert_eq!(serialize(&reopened), serialized, "{text}: byte stable");
    }
}

#[test]
fn fader_and_same_named_parameter_are_distinct_identities() {
    let fader = oc_dsl::address::parse_address("clip(c).lead.mix.vol").unwrap();
    let parameter = oc_dsl::address::parse_address("clip(c).lead.vol").unwrap();
    let hosted = oc_dsl::address::parse_address("clip(c).lead.\"mix.vol\"#41").unwrap();
    assert!(matches!(
        fader,
        Address::ClipMix {
            control: MixControl::Vol,
            ..
        }
    ));
    assert!(
        matches!(parameter, Address::ClipParameter { parameter: ParameterIdentity::SchemaPath(ref path), .. } if path == &["vol"])
    );
    assert!(matches!(
        hosted,
        Address::ClipParameter {
            parameter: ParameterIdentity::Hosted { id: 41, .. },
            ..
        }
    ));
    assert_ne!(fader.canonical_identity(), parameter.canonical_identity());
    assert_ne!(fader.canonical_identity(), hosted.canonical_identity());
    assert_ne!(parameter.canonical_identity(), hosted.canonical_identity());
    // A mixed-up parser that dropped the reserved segment would make these equal.
    assert_eq!(fader.canonical_text(), "clip(c).lead.mix.vol");
    assert_eq!(parameter.canonical_text(), "clip(c).lead.vol");
    let err = oc_dsl::address::parse_address("clip(c).lead.mix.wobble").unwrap_err();
    assert!(err.message.contains("reserved segment"), "{}", err.message);
}

#[test]
fn output_selectors_resolve_aliases_and_duplicate_display_names_refuse() {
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
    assert!(resolve_output_selector(&OutputSelector::Output(4), &duplicate).is_err());

    // Quoted names preserve spaces and canonicalize stably.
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
    assert!(bus.route_entries[1].level.amount == 0.25);
    assert_eq!(bus.route_entries[1].level.percent, Some(25.0));
    assert!(matches!(
        bus.route_entries[2].destination,
        RouteDestination::Sidechain { owner: SidechainOwner::Bus(ref name), input: 1, .. } if name == "glue"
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
    let report = validate_report(&project);
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let text = serialize(&project);
    assert!(
        text.lines().any(|line| line.contains("routes: [master, hall: 25%, bus(glue).fx(duck).sidechain1: {scope: placement(lead_a)}, verb: {level: -6dB, tap: pre_fx, pan: 0.2, layout: \"Mono to Stereo\", name: tail}]")),
        "{text}"
    );
    let reopened = parse(&text).expect("canonical route map reparses");
    assert_eq!(reopened, project);
    assert_eq!(serialize(&reopened), text);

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
}

#[test]
fn duplicate_destinations_need_names_and_sidechain_capability_is_checked() {
    // Distinct edge identities when every duplicate is named.
    let named =
        parse("@project\n@bus hall\n@bus b\n  routes: [hall: {name: one}, hall: {name: two}]\n")
            .unwrap();
    assert!(validate_report(&named).errors.is_empty());
    assert_eq!(named.buses[1].route_entries.len(), 2);

    // One named, one unnamed duplicate is a diagnostic naming the destination.
    let unnamed =
        parse("@project\n@bus hall\n@bus b\n  routes: [hall: {name: one}, hall]\n").unwrap();
    let errors = validate_report(&unnamed).errors;
    assert!(errors.iter().any(|error| matches!(error, oc_dsl::error::ValidationError::DuplicateRouteDestination { destination, .. } if destination == "hall")), "{errors:?}");

    // Sidechain input capability on a built-in effect.
    let good = parse(
        "@project\n@bus glue\n  routes: [master]\n  effects:\n    - duck | compression: ratio=2:1\n@bus key\n  routes: [glue.fx(duck).sidechain1]\n",
    )
    .unwrap();
    assert!(validate_report(&good).errors.is_empty());
    let bad = parse(
        "@project\n@bus glue\n  routes: [master]\n  effects:\n    - duck | compression: ratio=2:1\n@bus key\n  routes: [bus(glue).fx1.sidechain2]\n",
    )
    .unwrap();
    let errors = validate_report(&bad).errors;
    assert!(errors.iter().any(|e| matches!(e, oc_dsl::error::ValidationError::InvalidRouteTarget { target, .. } if target.contains("sidechain2"))), "{errors:?}");
    let no_aux = parse(
        "@project\n@bus glue\n  routes: [master]\n  effects:\n    - gain: factor=1\n@bus key\n  routes: [glue.fx1.sidechain1]\n",
    )
    .unwrap();
    let errors = validate_report(&no_aux).errors;
    assert!(
        errors
            .iter()
            .any(|e| e.to_string().contains("no auxiliary audio input")),
        "{errors:?}"
    );

    // Invalid map values and placement scope on a main route are diagnostics.
    let invalid = parse(
        "@project\n@bus hall\n@bus b\n  routes: [hall: {level: -6dB, pan: 2.0, scope: placement(x)}]\n",
    )
    .unwrap();
    let errors = validate_report(&invalid).errors;
    assert!(
        errors.iter().any(|e| e.to_string().contains("pan 2")),
        "{errors:?}"
    );
    assert!(
        errors
            .iter()
            .any(|e| e.to_string().contains("placement scope")),
        "{errors:?}"
    );

    // Sidechain alias spellings resolve to one destination identity.
    let alias_duplicate = parse(
        "@project\n@bus glue\n  routes: [master]\n  effects:\n    - duck | compression: ratio=2:1\n@bus key\n  routes: [glue.fx1.sidechain1, bus(glue).fx(duck).sidechain1]\n",
    )
    .unwrap();
    let errors = validate_report(&alias_duplicate).errors;
    assert!(
        errors.iter().any(|e| matches!(
            e,
            oc_dsl::error::ValidationError::DuplicateRouteDestination { .. }
        )),
        "{errors:?}"
    );
}

#[test]
fn control_source_and_link_typed_addresses_round_trip_and_validate() {
    let source = r#"@project "Controls"
  tempo: 120
@bus hall
  routes: [master]
@control_source kick_env | from: clip(drums_main).kit.out(kick), attack: 5ms, release: 120ms
@control_link duck_bass | from: kick_env
  -> target: bus(hall).vol, formula: linear, amount: 60%, smoothing: 20ms
  -> target: clip(bass_and_keys).bass.mix.vol, formula: inverse
"#;
    let (project, text) = semantic_round_trip(source);
    let tap = project.properties.control_sources[0].tap.as_ref().unwrap();
    assert_eq!(tap.canonical_text(), "clip(drums_main).kit.out(kick)");
    let link = &project.properties.control_links[0];
    assert_eq!(
        link.source,
        ControlLinkSource::ControlSource {
            name: "kick_env".into()
        }
    );
    let target = &link.targets[0];
    assert_eq!(
        target.address.as_ref().unwrap().canonical_text(),
        "bus(hall).vol"
    );
    assert!((target.amount.unwrap() - 0.6).abs() < 1e-12);
    assert_eq!(link.targets[1].formula, LinkFormula::Inverted);
    assert!(
        text.contains("-> target: bus(hall).vol, formula: linear, amount: 60%, smoothing: 20ms"),
        "{text}"
    );
    assert!(
        text.contains("-> target: clip(bass_and_keys).bass.mix.vol, formula: inverted"),
        "{text}"
    );
    let report = validate_report(&project);
    assert!(report.errors.is_empty(), "{:?}", report.errors);

    // Unknown declared control source is refused.
    let unknown = parse(
        "@project\n@control_link l | from: missing\n  -> target: bus(hall).vol, formula: linear\n@bus hall\n",
    )
    .unwrap();
    let report = validate_report(&unknown);
    assert!(
        report
            .errors
            .iter()
            .any(|e| e.to_string().contains("unknown control source 'missing'")),
        "{:?}",
        report.errors
    );

    // Missing formula and mixing target with track/param are located errors.
    let (line, col, message) =
        syntax_error("@project\n@control_link l | from: cc(1)\n  -> target: bus(hall).vol\n");
    assert_eq!(line, 3);
    assert!(
        message.contains("target") && message.contains("formula"),
        "{col}: {message}"
    );
    let (_, _, message) = syntax_error(
        "@project\n@control_link l | from: cc(1)\n  -> target: bus(hall).vol, formula: linear, track: Lead\n",
    );
    assert!(message.contains("either `target:`"), "{message}");
}

#[test]
fn canonical_overlap_refusal_names_both_and_leaves_document_unchanged() {
    let source = r#"@project "Overlap"
  tempo: 120
@bus hall
  routes: [master]
  effects:
    - duck | gain: factor=1
  automation: bus(hall).fx(duck).factor [1:1 - 3:1] {1:1=1}
  automation: bus(hall).fx1.factor [2:1 - 4:1] {2:1=0.5}
"#;
    let project = parse(source).unwrap();
    let before = project.clone();
    let before_text = serialize(&project);
    let report = validate_report(&project);
    assert_eq!(project, before, "validation must not mutate the document");
    assert_eq!(serialize(&project), before_text);
    let overlap = report
        .errors
        .iter()
        .find(|error| {
            matches!(
                error,
                oc_dsl::error::ValidationError::AutomationOverlap { .. }
            )
        })
        .unwrap_or_else(|| panic!("missing overlap error: {:?}", report.errors));
    let text = overlap.to_string();
    assert!(
        text.contains("lanes [1:1 - 3:1] and [2:1 - 4:1] overlap"),
        "{text}"
    );
    assert!(text.contains("fx(duck)") && text.contains("fx1"), "{text}");

    // Adjacent half-open occurrences meet at an edge.
    let adjacent = parse(
        "@project\n  tempo: 120\n@bus hall\n  effects:\n    - duck | gain: factor=1\n  automation: bus(hall).fx(duck).factor [1:1 - 3:1] {1:1=1}\n  automation: bus(hall).fx1.factor [3:1 - 5:1] {3:1=0.5}\n",
    )
    .unwrap();
    assert!(validate_report(&adjacent).errors.is_empty());

    // Legacy aliases inside one owner scope resolve to the same parameter.
    let legacy_alias = parse(
        "@project\n  tempo: 120\n@bus hall\n  effects:\n    - gain: factor=1\n  automation: gain.factor [1:1 - 3:1] {1:1=1}\n  automation: fx1.factor [2:1 - 4:1] {2:1=0.5}\n",
    )
    .unwrap();
    assert!(
        validate_report(&legacy_alias)
            .errors
            .iter()
            .any(|e| matches!(e, oc_dsl::error::ValidationError::AutomationOverlap { .. }))
    );
}

#[test]
fn hold_yields_to_a_later_writer_with_a_warning() {
    let source = "@project\n  tempo: 120\n@bus hall\n  effects:\n    - gain: factor=1\n  automation: bus(hall).fx1.factor hold [1:1 - 3:1] {1:1=1}\n  automation: bus(hall).fx1.factor [3:1 - 5:1] {3:1=0.5}\n";
    let project = parse(source).unwrap();
    let report = validate_report(&project);
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert!(project.buses[0].automation[0].hold);
    assert!(
        report.warnings.iter().any(|warning| matches!(
            warning.warning,
            ValidationWarningKind::HoldSuperseded { .. }
        )),
        "{:?}",
        report.warnings
    );
    let warnings = validate_with_warnings(&project).unwrap();
    assert_eq!(warnings.len(), report.warnings.len());
}

#[test]
fn preset_target_warnings_and_ownership_changes_are_reported() {
    let unused = parse(
        "@project\n@preset pad\n  source: builtin\n  plugin: \"builtin.open_synth\"\n@bus hall\n  automation: preset(pad).filter.cutoff {1:1=0.5}\n",
    )
    .unwrap();
    let report = validate_report(&unused);
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert!(
        report.warnings.iter().any(|warning| matches!(
            &warning.warning,
            ValidationWarningKind::PresetTargetWithoutInstrument { preset, target }
                if preset == "pad" && target == "preset(pad).filter.cutoff"
        )),
        "{:?}",
        report.warnings
    );

    let owned = parse(
        "@project\n@preset pad\n  source: builtin\n  plugin: \"builtin.open_synth\"\n@track use | preset: pad, instrument: synth/lead\n  automation: preset(pad).filter.cutoff [1:1 - 5:1] {1:1=0.5}\n  automation: preset(pad).filter.resonance [1:1 - 5:1] {1:1=0.5}\n  automation: clip(use).lead.filter.cutoff [1:1 - 5:1] {1:1=0.5}\n",
    )
    .unwrap();
    let report = validate_report(&owned);
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert!(
        report.warnings.iter().any(|warning| matches!(
            &warning.warning,
            ValidationWarningKind::EffectiveOwnershipChanged { preset, owner, local_target, excluded_targets }
                if preset == "pad"
                    && owner.contains("use")
                    && local_target == "clip(use).lead.filter.cutoff"
                    && excluded_targets.len() == 2
        )),
        "{:?}",
        report.warnings
    );

    // Output mix controls are a distinct domain and do not switch ownership.
    let mix_only = parse(
        "@project\n@preset pad\n  source: builtin\n  plugin: \"builtin.open_synth\"\n@track use | preset: pad, instrument: synth/lead\n  automation: preset(pad).filter.cutoff [1:1 - 5:1] {1:1=0.5}\n  automation: clip(use).lead.mix.vol [1:1 - 5:1] {1:1=0.5}\n",
    )
    .unwrap();
    let report = validate_report(&mix_only);
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert!(
        !report.warnings.iter().any(|warning| matches!(
            warning.warning,
            ValidationWarningKind::EffectiveOwnershipChanged { .. }
        )),
        "{:?}",
        report.warnings
    );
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
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let serialized = serialize(&project);
    assert!(
        serialized.contains("bus(hall).fx(duck).factor"),
        "{serialized}"
    );

    let mut positional = oc_dsl::address::parse_address("bus(hall).fx1.factor").unwrap();
    positional.remap_effect_after_move(0, 1);
    assert_eq!(
        positional.effect_selector(),
        Some(&EffectSelector::Position(2))
    );
    let mut labelled = oc_dsl::address::parse_address("bus(hall).fx(duck).factor").unwrap();
    labelled.remap_effect_after_move(0, 1);
    assert_eq!(
        labelled.effect_selector(),
        Some(&EffectSelector::Label("duck".into()))
    );
    // fx2 moves back to fx1 when the effect moves up again.
    positional.remap_effect_after_move(1, 0);
    assert_eq!(
        positional.effect_selector(),
        Some(&EffectSelector::Position(1))
    );
}

#[test]
fn malformed_addresses_are_located_errors_and_unicode_never_panics() {
    let (line, col, message) =
        syntax_error("@project\n@bus b\n  automation: bus(b).mix.vol {1:1=1}\n");
    assert_eq!((line, col), (3, 21), "{message}");
    assert!(message.contains("vol"), "{message}");

    let (line, col, message) =
        syntax_error("@project\n@bus hall\n@bus b\n  routes: [hall: {level: 0dB, level: -6dB}]\n");
    assert_eq!((line, col), (4, 31), "{message}");
    assert!(message.contains("duplicate property `level`"), "{message}");

    let (_, _, message) =
        syntax_error("@project\n@bus hall\n@bus b\n  routes: [hall: {tap: upside}]\n");
    assert!(
        message.contains("post") && message.contains("pre_fx"),
        "{message}"
    );
    let (_, _, message) =
        syntax_error("@project\n@bus hall\n@bus b\n  routes: [hall: {scope: everywhere}]\n");
    assert!(message.contains("placement"), "{message}");

    // Unknown route target still resolves with exact line/column diagnostics.
    let unknown_source = "@project\n@bus b\n  automation: bus(missing).vol {1:1=1}\n";
    let unknown = parse(unknown_source).unwrap();
    let document =
        oc_dsl::parse_document(unknown_source, oc_dsl::source_map::SourceLimits::default())
            .unwrap();
    let diagnostics = document.validation_diagnostics();
    let report = validate_report(&unknown);
    assert_eq!(report.errors.len(), diagnostics.len());
    assert!(
        report
            .errors
            .iter()
            .any(|e| e.to_string().contains("unknown bus 'missing'")),
        "{:?}",
        report.errors
    );
    let invalid = diagnostics
        .iter()
        .find(|d| {
            matches!(
                d.error,
                oc_dsl::error::ValidationError::InvalidAddress { .. }
            )
        })
        .unwrap();
    assert_eq!(invalid.locate(&document), Some((3, 15)), "{invalid:?}");

    // Route map validation locates the exact route destination token.
    let route_source = "@project\n@bus hall\n@bus b\n  routes: [hall: {pan: 2.0}]\n";
    let route_document =
        oc_dsl::parse_document(route_source, oc_dsl::source_map::SourceLimits::default()).unwrap();
    let route_diagnostics = route_document.validation_diagnostics();
    let route_diag = route_diagnostics
        .iter()
        .find(|d| {
            matches!(
                d.error,
                oc_dsl::error::ValidationError::InvalidRouteMap { .. }
            )
        })
        .unwrap();
    assert_eq!(
        route_diag.locate(&route_document),
        Some((4, 12)),
        "{route_diag:?}"
    );

    // Control-link target validation locates the address token.
    let link_source = "@project\n@bus b\n@control_link l | from: cc(1)\n  -> target: bus(missing).vol, formula: linear\n";
    let link_document =
        oc_dsl::parse_document(link_source, oc_dsl::source_map::SourceLimits::default()).unwrap();
    let link_diag = link_document
        .validation_diagnostics()
        .into_iter()
        .find(|d| {
            matches!(
                d.error,
                oc_dsl::error::ValidationError::InvalidAddress { .. }
            )
        })
        .unwrap();
    assert_eq!(
        link_diag.locate(&link_document),
        Some((4, 14)),
        "{link_diag:?}"
    );

    for source in [
        "@project\n@bus b\n  automation: clip(\"😀\").lead.mix.wobble {1:1=1}\n",
        "@project\n@bus hall\n@bus b\n  routes: [\"😀 Bus\".fx(😀).sidechain1]\n",
        "@project\n@control_source s | from: clip(😀).kit.out(kick), attack: 1ms, release: 2ms\n",
        "@project\n@bus b\n  routes: [hall: {tap: upside}]\n",
    ] {
        assert!(parse(source).is_err(), "should refuse: {source}");
    }
    assert!(oc_dsl::address::parse_address("clip(\"😀\").lead.filter.cutoff").is_ok());
}

#[test]
fn duplicate_kit_port_names_require_a_numeric_selector() {
    let source = r#"@project
@preset kitx | source: builtin, plugin: "builtin.drumkit"
  params: {pad.kick.note: 36}
  effects:
    - gain: factor=1
@bus hall
  automation: preset(kitx).out(kick).fx1.factor {1:1=0.5}
"#;
    let mut project = parse(source).unwrap();
    project.presets[0]
        .params
        .push(("pad.kick.note".into(), ParamValue::Number(37.0)));
    let errors = validate_report(&project).errors;
    assert!(
        errors.iter().any(|error| {
            matches!(error, oc_dsl::error::ValidationError::InvalidAddress { reason, .. } if reason.contains("duplicate display names require the numeric outN selector"))
        }),
        "{errors:?}"
    );

    let numeric = source.replace("out(kick)", "out(out2)");
    let project = parse(&numeric).unwrap();
    let address = project.buses[0].automation[0].address.as_ref().unwrap();
    assert!(matches!(
        address,
        Address::PresetOutputEffect {
            output: OutputSelector::Output(2),
            ..
        }
    ));
    let errors = validate_report(&project).errors;
    assert!(
        !errors
            .iter()
            .any(|error| matches!(error, oc_dsl::error::ValidationError::InvalidAddress { .. })),
        "{errors:?}"
    );
}

#[test]
fn route_level_targets_resolve_one_named_edge_or_refuse() {
    let project = parse(
        "@project\n  tempo: 120\n@bus hall\n@bus glue\n  routes: [hall: {name: one}, hall: {name: two}]\n  automation: bus(glue).to(hall) {1:1=0.5}\n",
    )
    .unwrap();
    let errors = validate_report(&project).errors;
    assert!(
        errors.iter().any(|error| matches!(error, oc_dsl::error::ValidationError::InvalidAddress { reason, .. } if reason.contains("ambiguous") && reason.contains("name the route"))),
        "{errors:?}"
    );

    let named = parse(
        "@project\n  tempo: 120\n@bus hall\n@bus glue\n  routes: [hall: {name: one}, hall: {name: two}]\n  automation: bus(glue).to(hall#one) {1:1=0.5}\n",
    )
    .unwrap();
    let report = validate_report(&named);
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(
        named.buses[1].automation[0]
            .address
            .as_ref()
            .unwrap()
            .canonical_text(),
        "bus(glue).to(hall#one)"
    );

    let missing = parse(
        "@project\n@bus hall\n@bus glue\n  routes: [master]\n  automation: bus(glue).to(hall) {1:1=0.5}\n",
    )
    .unwrap();
    let errors = validate_report(&missing).errors;
    assert!(
        errors
            .iter()
            .any(|error| error.to_string().contains("no route to 'hall'")),
        "{errors:?}"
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
  mix: | send(space: 25%, tap: pre_fx, pan: -0.35, layout: "Mono to Stereo", name: send_a), send(bus(hall).fx(duck).sidechain1: 50%, scope: placement(lead))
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
        text.contains("send(space: 25%, tap: pre_fx, pan: -0.35"),
        "{text}"
    );
    assert!(text.contains("name: send_a"), "{text}");
    let report = validate_report(&project);
    assert!(report.errors.is_empty(), "{:?}", report.errors);

    // Defaults are dropped: a plain send stays short.
    let plain = parse(
        "@project\n@track keys | instrument: synth/lead_square\n  mix: | send(space: {level: 50%, tap: post, pan: 0, scope: all})\n@bus space\n",
    )
    .unwrap();
    let plain_text = serialize(&plain);
    assert!(plain_text.contains("send(space: 50%)"), "{plain_text}");
    assert_eq!(parse(&plain_text).unwrap(), plain);
}

#[test]
fn source_map_registers_new_address_spans() {
    let source = "@project\n@bus b\n  routes: [bus(c).fx(duck).sidechain1]\n@control_source env | from: clip(d).kit.out(kick), attack: 5ms, release: 10ms\n";
    let document =
        oc_dsl::parse_document(source, oc_dsl::source_map::SourceLimits::default()).unwrap();
    let route = document
        .span(oc_dsl::source_map::SourceSubject {
            owner: oc_dsl::source_map::SourceOwner::Bus(0),
            part: oc_dsl::source_map::SourcePart::Reference {
                kind: oc_dsl::source_map::ReferenceKind::BusRoute,
                occurrence: 0,
            },
        })
        .unwrap();
    assert_eq!(route.text(source), Some("bus(c).fx(duck).sidechain1"));
    let tap = document
        .span(oc_dsl::source_map::SourceSubject {
            owner: oc_dsl::source_map::SourceOwner::ControlSource(0),
            part: oc_dsl::source_map::SourcePart::Reference {
                kind: oc_dsl::source_map::ReferenceKind::ControlTap,
                occurrence: 0,
            },
        })
        .unwrap();
    assert_eq!(tap.text(source), Some("clip(d).kit.out(kick)"));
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
}

#[test]
fn duplicate_destination_route_identities_stay_distinct_and_clip_sidechain_round_trips() {
    let project =
        parse("@project\n@bus hall\n@bus b\n  routes: [hall: {name: one}, hall: {name: two}]\n")
            .unwrap();
    let entries = &project.buses[1].route_entries;
    assert_ne!(entries[0].identity(), entries[1].identity());
    let clip = parse(
        "@project\n@bus key\n  routes: [clip(c).kit.out(kick).fx(duck).sidechain1: {level: -6dB, scope: placement(main)}]\n",
    )
    .unwrap();
    let destination = &clip.buses[0].route_entries[0].destination;
    assert!(matches!(
        destination,
        RouteDestination::Sidechain {
            owner: SidechainOwner::Clip { instrument, output: OutputSelector::Port(_), .. },
            input: 1,
            ..
        } if instrument == "kit"
    ));
    assert_eq!(
        destination.canonical_text(),
        "clip(c).kit.out(kick).fx(duck).sidechain1"
    );
    assert!(validate_report(&clip).errors.is_empty());
    let text = serialize(&clip);
    assert_eq!(parse(&text).unwrap(), clip);
    assert_eq!(serialize(&parse(&text).unwrap()), text);
}

#[test]
fn new_address_fields_survive_json_round_trip() {
    let source = r#"@project "Json"
  tempo: 120
@preset pad
  source: builtin
  plugin: "builtin.open_synth"
@track use | preset: pad, instrument: synth/lead
  mix: | send(hall: 25%, tap: pre_fx, layout: "Mono to Stereo", name: lead_send)
  automation: clip(use).lead.filter.cutoff hold [1:1 - 3:1] {1:1=0.5}
@bus hall
  routes: [master, hall2: {level: -6dB, tap: pre_fx, pan: 0.2}]
@bus hall2
@control_source env | from: clip(use).lead.out(kick), attack: 5ms, release: 10ms
@control_link l | from: env
  -> target: bus(hall).vol, formula: linear, amount: 60%, smoothing: 20ms
"#;
    let project = parse(source).unwrap();
    assert!(validate_report(&project).errors.is_empty());
    let json = serde_json::to_string(&project).unwrap();
    let restored: Project = serde_json::from_str(&json).unwrap();
    assert_eq!(restored, project);
    assert_eq!(parse(&serialize(&restored)).unwrap(), project);
}
