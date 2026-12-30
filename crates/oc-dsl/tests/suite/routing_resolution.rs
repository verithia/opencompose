use oc_dsl::{
    address::{Address, EffectSelector, OutputPortDeclaration, RouteScope, SidechainOwner},
    authored::{
        ClipContent, OutputSelector, parse,
        routing::{
            AutomationReceiver, DetectorReceiver, DetectorRequest, NativeOutputPort, OutputLookup,
            OutputSelectionError, PortCatalog, PortId, PortSupport, ReceiverExpansion, RouteIssue,
            UseId,
        },
        validation::Capabilities,
    },
};

fn two_ports(ports: Vec<(u32, Option<&str>)>) -> Vec<NativeOutputPort> {
    ports
        .into_iter()
        .map(|(number, name)| NativeOutputPort::declared(number, name.map(str::to_owned)))
        .collect()
}

#[test]
fn numeric_and_named_selectors_share_endpoint_and_chain() {
    let doc = parse(
        r#"@preset p | source: vst3
  effects:
    out(2):
      - duck | compression: ratio=2:1
@clip c
  - i | preset: p
    @0 C4 q
  - i.out2
@track t
  clip: c [0 - 1]"#,
    )
    .unwrap();
    let preset = doc.presets[0].id;
    let mut caps = Capabilities::default();
    caps.outputs.insert(
        preset,
        vec![
            OutputPortDeclaration {
                number: 1,
                name: None,
            },
            OutputPortDeclaration {
                number: 2,
                name: Some("Snare".into()),
            },
        ],
    );
    let catalog = PortCatalog::new(&doc, &caps);
    let numeric = catalog.resolve(preset, &OutputSelector::Output(2)).unwrap();
    let named = catalog
        .resolve(preset, &OutputSelector::Port("Snare".into()))
        .unwrap();
    assert_eq!(numeric.id, PortId::Number(2));
    assert_eq!(named.id, numeric.id);
    assert_eq!(named.number, Some(2));
    assert_eq!(named.support, PortSupport::Ready);
    let chain = catalog.chain(&doc.presets[0], &named).unwrap();
    assert_eq!(chain.len(), 1);
    assert_eq!(chain[0].label.as_deref(), Some("duck"));
}

#[test]
fn a_missing_inventory_keeps_the_name_symbolic_and_explicit_empty_is_authoritative() {
    let doc = parse(
        r#"@preset p | source: vst3
  effects:
    out("Snare"):
      - duck | compression: ratio=2:1
@clip c
  - i | preset: p
    @0 C4 q
  - i.Snare
@track t
  clip: c [0 - 1]"#,
    )
    .unwrap();
    let preset = doc.presets[0].id;
    let catalog = PortCatalog::new(&doc, &Capabilities::default());
    let alias = catalog
        .resolve(preset, &OutputSelector::Port("Snare".into()))
        .unwrap();
    assert_eq!(alias.id, PortId::Alias("Snare".into()));
    assert_eq!(alias.number, None);
    assert_eq!(alias.support, PortSupport::NeedsFacts);
    let numeric = catalog.resolve(preset, &OutputSelector::Output(3)).unwrap();
    assert_eq!(numeric.id, PortId::Number(3));
    assert_eq!(numeric.support, PortSupport::Ready);

    let mut caps = Capabilities::default();
    caps.outputs.insert(preset, Vec::new());
    let empty = PortCatalog::new(&doc, &caps);
    assert!(empty.resolve(preset, &OutputSelector::Main).is_err());
    assert!(
        empty
            .resolve(preset, &OutputSelector::Port("Snare".into()))
            .is_err()
    );
}

#[test]
fn alias_and_number_collide_only_when_native_facts_bind_them() {
    let doc = parse(
        r#"@preset p | source: vst3
  effects:
    out(2):
      - duck | compression: ratio=2:1
@clip c
  - i | preset: p
    @0 C4 q
  - i.out2
  - i.Snare
@track t
  clip: c [0 - 1]"#,
    )
    .unwrap();
    let preset = doc.presets[0].id;
    let ClipContent::Instrument(content) = &doc.clips[0].content else {
        panic!()
    };
    let instrument = content.instruments[0].id;

    let symbolic = PortCatalog::new(&doc, &Capabilities::default());
    assert!(
        symbolic
            .selected_outputs(content, instrument, preset)
            .is_ok()
    );

    let mut caps = Capabilities::default();
    caps.outputs.insert(
        preset,
        vec![
            OutputPortDeclaration {
                number: 1,
                name: None,
            },
            OutputPortDeclaration {
                number: 2,
                name: Some("Snare".into()),
            },
        ],
    );
    let bound = PortCatalog::new(&doc, &caps);
    let error = bound
        .selected_outputs(content, instrument, preset)
        .unwrap_err();
    assert!(matches!(
        error,
        OutputSelectionError::Duplicate {
            port: 2,
            first: OutputSelector::Output(2),
            second: OutputSelector::Port(_),
        }
    ));
}

#[test]
fn scoped_detector_targets_one_placement_and_its_resolved_port() {
    let doc = parse(
        r#"@preset p | source: vst3
  effects:
    out("Snare"):
      - duck | compression: ratio=2:1
@clip c
  - i | preset: p
    @0 C4 q
  - i.Snare
@track t
  clip: c [0 - 1], name: left
  clip: c [1 - 2], name: right"#,
    )
    .unwrap();
    let preset = doc.presets[0].id;
    let mut caps = Capabilities::default();
    caps.native_outputs
        .insert(preset, two_ports(vec![(1, None), (2, Some("Snare"))]));
    let catalog = PortCatalog::new(&doc, &caps);
    let lookup = OutputLookup::new(&doc, &catalog, &caps);
    let ClipContent::Instrument(content) = &doc.clips[0].content else {
        panic!()
    };
    let instrument = content.instruments[0].id;
    let left = doc.tracks[0]
        .placements
        .iter()
        .find(|placement| placement.name.as_deref() == Some("left"))
        .unwrap()
        .id;
    let right = doc.tracks[0]
        .placements
        .iter()
        .find(|placement| placement.name.as_deref() == Some("right"))
        .unwrap()
        .id;
    let expected_effect = doc.presets[0].effects[0].chain[0].id;
    let owner = SidechainOwner::Clip {
        clip: "c".into(),
        instrument: "i".into(),
        output: OutputSelector::Port("Snare".into()),
    };
    let effect_selector = EffectSelector::Label("duck".into());
    let scope = RouteScope::Placement("left".into());
    let request = DetectorRequest {
        owner: &owner,
        effect: &effect_selector,
        input: 1,
        scope: Some(&scope),
        layout: None,
        expansion: ReceiverExpansion::Structural,
    };
    let receivers = lookup.detectors(request).unwrap();
    assert_eq!(receivers.len(), 1);
    let DetectorReceiver::Clip {
        use_id,
        port,
        effect,
        support,
        active,
        ..
    } = &receivers[0]
    else {
        panic!("expected a clip detector");
    };
    assert_eq!(
        *use_id,
        UseId::Placement {
            placement: left,
            instrument,
        }
    );
    assert_eq!(port.id, PortId::Number(2));
    assert_eq!(port.support, PortSupport::Ready);
    assert_eq!(*effect, expected_effect);
    assert_eq!(*support, PortSupport::Ready);
    assert!(*active);

    let request = DetectorRequest {
        owner: &owner,
        effect: &effect_selector,
        input: 1,
        scope: None,
        layout: None,
        expansion: ReceiverExpansion::Uses,
    };
    let receivers = lookup.detectors(request).unwrap();
    assert_eq!(receivers.len(), 2);
    let placements = receivers
        .iter()
        .filter_map(|receiver| match receiver {
            DetectorReceiver::Clip {
                use_id: UseId::Placement { placement, .. },
                ..
            } => Some(*placement),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert!(placements.contains(&left));
    assert!(placements.contains(&right));

    let missing = RouteScope::Placement("missing".into());
    let request = DetectorRequest {
        owner: &owner,
        effect: &effect_selector,
        input: 1,
        scope: Some(&missing),
        layout: None,
        expansion: ReceiverExpansion::Structural,
    };
    assert_eq!(
        lookup.detectors(request).unwrap_err(),
        RouteIssue::UnknownPlacement("missing".into())
    );
}

#[test]
fn automation_on_a_named_auxiliary_output_binds_to_that_ports_chain() {
    let doc = parse(
        r#"@preset p | source: vst3
  effects:
    out("Snare"):
      - duck | compression: ratio=2:1
@clip c
  - i | preset: p
    @0 C4 q
  - i.Snare
@clip lane | automation: clip(c).i.out("Snare").fx(duck).threshold
  @0 -20dB
  @1 -10dB
@track t
  clip: c [0 - 1]"#,
    )
    .unwrap();
    let preset = doc.presets[0].id;
    let mut caps = Capabilities::default();
    caps.native_outputs
        .insert(preset, two_ports(vec![(1, None), (2, Some("Snare"))]));
    let catalog = PortCatalog::new(&doc, &caps);
    let lookup = OutputLookup::new(&doc, &catalog, &caps);
    let ClipContent::Instrument(content) = &doc.clips[0].content else {
        panic!()
    };
    let instrument = content.instruments[0].id;
    let clip = doc.clips[0].id;
    let expected_effect = doc.presets[0].effects[0].chain[0].id;
    let target = doc
        .definitions()
        .find_map(|clip| match &clip.content {
            ClipContent::Automation(automation) => Some(&automation.target),
            _ => None,
        })
        .unwrap();
    let receivers = lookup
        .clip_output_effect_receivers(target, ReceiverExpansion::Structural)
        .unwrap();
    assert_eq!(receivers.len(), 1);
    let AutomationReceiver {
        use_id,
        port: named_port,
        effect: named_effect,
        ..
    } = &receivers[0];
    assert_eq!(*use_id, UseId::Definition { clip, instrument });
    assert_eq!(named_port.id, PortId::Number(2));
    assert_eq!(*named_effect, expected_effect);

    let mut numeric_target = target.clone();
    if let Address::ClipOutputEffect { output, .. } = &mut numeric_target {
        *output = OutputSelector::Output(2);
    }
    let numeric = lookup
        .clip_output_effect_receivers(&numeric_target, ReceiverExpansion::Structural)
        .unwrap();
    assert_eq!(numeric.len(), 1);
    let AutomationReceiver {
        port: numeric_port,
        effect: numeric_effect,
        ..
    } = &numeric[0];
    // Both spellings select port 2 and the same insert effect.
    assert_eq!(numeric_port.id, named_port.id);
    assert_eq!(*numeric_effect, *named_effect);
}

#[test]
fn playback_projects_a_scoped_key_and_automation_to_independent_auxiliary_inserts() {
    use oc_dsl::authored::{
        lowering::ScorePurpose,
        validation::{FindingKind, Severity},
    };
    let doc = parse(
        r#"@preset p | source: vst3, plugin: "instrument"
  effects:
    out(2):
      - duck | compression: ratio=2:1
@clip c
  - i | preset: p
    @0 C4 q
  - i.Snare
@clip lane | automation: clip(c).i.out("Snare").fx(duck).threshold, hold
  @0 -20dB
  @1 -10dB
@bus key | routes: [clip(c).i.out(out2).fx1.sidechain1: {scope: placement(right)}]
@track t
  clip: c [0 - 1], name: left
  clip: c [1 - 2], name: right
  clip: lane [0 - 2]"#,
    )
    .unwrap();
    assert!(doc.lower().is_err());
    let deferred = doc.validate();
    assert_eq!(deferred.len(), 2, "{deferred:?}");
    assert!(deferred.iter().all(|finding| {
        finding.severity() == Severity::Warning
            && matches!(finding.kind, FindingKind::OutputFacts { .. })
    }));
    let mut caps = Capabilities::default();
    caps.native_outputs.insert(
        doc.presets[0].id,
        two_ports(vec![(1, None), (2, Some("Snare"))]),
    );
    assert!(doc.validate_with(&caps).is_empty());
    let score = doc
        .lower_with_capabilities(ScorePurpose::Playback, &caps)
        .unwrap();
    let inserts: Vec<_> = score
        .tracks
        .iter()
        .map(|track| {
            let send = track
                .mix
                .sends
                .iter()
                .find(|send| send.source.is_some())
                .unwrap();
            assert_eq!(send.source.as_ref().unwrap().output, 2);
            assert_eq!(send.source.as_ref().unwrap().owner, track.name);
            let stage = score
                .buses
                .iter()
                .find(|bus| bus.name == send.target)
                .unwrap();
            assert_eq!(stage.automation.len(), 1);
            assert_eq!(stage.automation[0].param, "fx1.threshold");
            stage
        })
        .collect();
    assert_ne!(inserts[0].name, inserts[1].name);
    assert!(inserts[0].effects[0].sidechain_source.is_none());
    assert!(inserts[1].effects[0].sidechain_source.is_some());

    caps.native_outputs.insert(
        doc.presets[0].id,
        two_ports(vec![(1, None), (2, None), (3, Some("Snare"))]),
    );
    let rejected = doc.validate_with(&caps);
    assert!(
        rejected
            .iter()
            .any(|finding| matches!(finding.kind, FindingKind::UnknownRoute { .. }))
    );
    assert!(
        rejected
            .iter()
            .any(|finding| matches!(finding.kind, FindingKind::UnknownTarget { .. }))
    );
    assert!(
        doc.lower_with_capabilities(ScorePurpose::Playback, &caps)
            .is_err()
    );
}

#[test]
fn native_output_preparation_includes_dormant_detector_receivers() {
    use oc_dsl::authored::{lowering::ScorePurpose, validation::Severity};

    for (chain, selected, destination) in [
        ("2", "out2", "\"Snare\""),
        ("2", "Snare", "out2"),
        ("\"Snare\"", "out2", "out2"),
    ] {
        for placement in ["", "\n@track row\n  clip: c [0 - 1], mute"] {
            let doc = parse(&format!(
                r#"@preset p | source: vst3, plugin: "instrument"
  effects:
    out({chain}):
      - duck | compression: ratio=2:1
@clip c
  - i | preset: p
    @0 C4 q
  - i.{selected}
@bus key | routes: [clip(c).i.out({destination}).fx1.sidechain1]{placement}"#,
            ))
            .unwrap();
            assert!(doc.lower().is_err());
            let probes = doc.native_output_probes().unwrap();
            assert_eq!(probes.len(), 1);
            assert_eq!(probes[0].0, doc.presets[0].id);

            let mut caps = Capabilities::default();
            for (id, _) in probes {
                caps.native_outputs
                    .insert(id, two_ports(vec![(1, None), (2, Some("Snare"))]));
            }
            assert!(
                doc.validate_with(&caps)
                    .iter()
                    .all(|finding| { finding.severity() != Severity::Error })
            );
            let score = doc
                .lower_with_capabilities(ScorePurpose::Playback, &caps)
                .unwrap();
            assert!(score.tracks.is_empty());
            assert_eq!(score.buses[0].route_target_count(), 1);
        }
    }
}
