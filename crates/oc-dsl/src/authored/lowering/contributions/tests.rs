use super::*;

fn export(doc: &Project) -> ContributionMap {
    let ExportScore {
        score,
        contributions: map,
    } = doc.lower_with_contributions().unwrap();
    assert_eq!(score, doc.lower_for(ScorePurpose::FullPerformance).unwrap());
    assert_eq!(score.tracks.len(), map.sources().len());
    assert_eq!(score.buses.len(), map.stages().len());
    let mut edges = BTreeMap::new();
    for edge in map.edges() {
        let target = match edge.target {
            Target::Master => "master",
            Target::Bus(i) => &score.buses[i].name,
        };
        assert!(edges.insert(edge.id, target).is_none());
    }
    for (source, t) in score.tracks.iter().enumerate() {
        assert_eq!(
            edges.remove(&EdgeId::Output { source }),
            Some(t.mix.output.as_deref().unwrap_or("master"))
        );
        for (send, s) in t.mix.sends.iter().enumerate() {
            assert_eq!(
                edges.remove(&EdgeId::Send { source, send }),
                Some(s.target.as_str())
            );
        }
    }
    for (bus, b) in score.buses.iter().enumerate() {
        for (route, r) in b.route_entries.iter().enumerate() {
            let target = edges.remove(&EdgeId::Route { bus, route }).unwrap();
            assert_eq!(r, &crate::address::RouteEntry::plain_name(target));
        }
        for (slot, fx) in b.effects.iter().enumerate() {
            if let Some(key) = &fx.sidechain_source {
                let detector = map
                    .stages()
                    .iter()
                    .position(|stage| {
                        *stage
                            == Stage::Detector {
                                receiver: Receiver::Inserts(bus),
                                slot,
                                input: 1,
                            }
                    })
                    .unwrap();
                assert_eq!(key, &score.buses[detector].name);
                assert_eq!(
                    edges.remove(&EdgeId::Sidechain { detector }),
                    Some(b.name.as_str())
                );
            }
        }
    }
    assert!(edges.is_empty());
    map
}

#[test]
fn contributions_separate_instrument_placements_and_keep_each_pass() {
    let mut doc = parse(
        r#"@preset p | source: builtin, plugin: "builtin.open_synth"
@clip motif
  - x | preset: p
    @0 [C4 E4] q ch=3
  - y | preset: p
    @0 D4 q
@clip s | sample: "hit.wav"
@track first
  clip: motif [2 - 4], loop: 3q
  clip: s [5 - 7], x2, offset: q
@track second
  clip: motif [0 - 1]
@track off | mute
  clip: motif [0 - 2]
@track empty"#,
    )
    .unwrap();
    let map = export(&doc);
    let first = &doc.tracks[0];
    let second = &doc.tracks[1];
    let clip = &doc.clips[0];
    let ClipContent::Instrument(parts) = &clip.content else {
        panic!()
    };
    assert_eq!(
        map.owners(clip.id),
        Some(&BTreeSet::from([first.id, second.id]))
    );
    assert!(map.rows()[&doc.tracks[2].id].muted);
    assert!(map.rows()[&doc.tracks[3].id].placements.is_empty());
    assert!(
        map.placements()[&doc.tracks[2].placements[0].id]
            .passes
            .is_empty()
    );
    let p = first.placements[0].id;
    let q = Rational::from_i128;
    assert_eq!(
        map.placements()[&p].passes[1],
        Pass {
            start: q(4),
            end: q(5),
            origin: q(4)
        }
    );
    assert_eq!(map.sources().len(), 5);
    for (placement, passes) in [(p, 2), (second.placements[0].id, 1)] {
        for (part, channel, chord_size) in
            [(&parts.instruments[0], 3, 2), (&parts.instruments[1], 1, 1)]
        {
            let notes = (0..passes)
                .flat_map(|pass| {
                    (0..chord_size).map(move |member| NoteOrigin {
                        member,
                        occurrence: PassId { placement, pass },
                        event: part.events[0].id,
                        channel,
                    })
                })
                .collect();
            assert!(map.sources().contains(&Source {
                detector_only: false,
                row: map.placements()[&placement].row,
                clip: clip.id,
                performance: Performance::Instrument {
                    placement,
                    id: part.id,
                    preset: doc.presets[0].id,
                    notes,
                },
                main: Some(Routing::ImplicitMaster),
            }));
        }
    }
    let sample = first.placements[1].id;
    assert_eq!(map.placements()[&sample].passes[1].origin, q(6));
    assert!(map.sources().contains(&Source {
        detector_only: false,
        row: first.id,
        clip: doc.clips[1].id,
        performance: Performance::Sample {
            clips: vec![
                PassId {
                    placement: sample,
                    pass: 0,
                },
                PassId {
                    placement: sample,
                    pass: 1,
                },
            ],
        },
        main: Some(Routing::ImplicitMaster),
    }));
    doc.tracks[0].make_mut().name = "renamed".into();
    doc.tracks.swap(0, 1);
    assert_eq!(map, export(&doc));
}

#[test]
fn shared_master_helper_keeps_parallel_send_origins_and_selected_port() {
    let doc = parse(r#"@preset p | source: clap, plugin: "instrument"
@clip a
  - x | preset: p, routes: [master: {level: -3dB, name: dry}, master: {tap: pre, pan: 0.25, name: split}]
    @0 A4 q
  - x.out2 | vol: -1dB
@clip hit | sample: "sample.wav", routes: [master]

@track row
  clip: a [0 - 1]
  clip: hit [1 - 2]"#).unwrap();
    let map = export(&doc);
    let ClipContent::Instrument(c) = &doc.clips[0].content else {
        panic!()
    };
    let port = MixOwner::Additional {
        source: 0,
        output: c.outputs[0].id,
        port: 2,
    };
    let sum = map
        .stages()
        .iter()
        .position(|s| *s == Stage::MasterSum)
        .unwrap();
    let inputs = map
        .edges()
        .iter()
        .filter(|e| e.target == Target::Bus(sum))
        .collect::<Vec<_>>();
    assert_eq!(inputs.len(), 3);
    assert_eq!(inputs[0].id, EdgeId::Send { source: 0, send: 1 });
    assert_eq!(
        inputs[0].link,
        Link::Route {
            ordinal: 0,
            tap: RouteTap::Post,
            level: Some(Level::Db(-3.0)),
            pan: None
        }
    );
    assert_eq!(
        inputs[1].link,
        Link::Route {
            ordinal: 1,
            tap: RouteTap::Pre,
            level: None,
            pan: Some(0.25)
        }
    );
    assert_eq!(map.owner(inputs[1]), Some(MixOwner::Main(0)));
    assert_eq!(map.owner(inputs[2]), Some(MixOwner::Main(1)));
    let terminal = map
        .edges()
        .iter()
        .filter(|e| e.target == Target::Master)
        .collect::<Vec<_>>();
    assert_eq!(
        terminal
            .iter()
            .filter(|edge| map.owner(edge).is_some())
            .count(),
        1
    );
    assert!(
        terminal
            .iter()
            .any(|edge| map.owner(edge) == Some(port) && edge.link == Link::ImplicitMaster)
    );
}

#[test]
fn split_bus_taps_keep_their_owner_and_detector_is_not_a_return() {
    let doc = parse(r#"@bus "clip.a.x" | routes: [next: {tap: pre_fx, level: 50%, pan: -0.5}, master: {tap: pre, name: clean}, master: {level: -3dB, name: wet}]
  effects:
    - gain: factor=0.5
@bus next
  effects:
    - compression: ratio=4:1
@preset p | source: builtin, plugin: "builtin.open_synth"
@clip a
  - x | preset: p, routes: ["clip.a.x", next.fx1.sidechain1]
    @0 A4 q
@track t
  clip: a [0 - 1]"#).unwrap();
    let map = export(&doc);
    let owner = MixOwner::Bus(doc.buses[0].id);
    let output = map.bus_output(doc.buses[0].id).unwrap();
    assert!(matches!(map.stages()[output], Stage::Fader { .. }));
    let direct = map.bus_output(doc.buses[1].id).unwrap();
    assert!(matches!(map.stages()[direct], Stage::Input { .. }));
    let routes = map
        .edges()
        .iter()
        .filter(|e| map.owner(e) == Some(owner) && matches!(e.link, Link::Route { .. }))
        .collect::<Vec<_>>();
    assert_eq!(routes.len(), 3);
    assert_eq!(
        routes[0].link,
        Link::Route {
            ordinal: 0,
            tap: RouteTap::PreFx,
            level: Some(Level::Percent(50.0)),
            pan: Some(-0.5)
        }
    );
    let Target::Bus(i) = routes[0].target else {
        panic!()
    };
    assert_eq!(
        map.stages()[i],
        Stage::Input {
            owner: MixOwner::Bus(doc.buses[1].id),
            routing: Routing::ImplicitMaster
        }
    );
    assert!(matches!(
        routes[1].link,
        Link::Route {
            ordinal: 1,
            tap: RouteTap::Pre,
            ..
        }
    ));
    assert_eq!(routes[1].target, Target::Master);
    assert_eq!(routes[2].target, Target::Master);
    assert!(
        map.edges()
            .iter()
            .any(|e| matches!(e.id, EdgeId::Sidechain { .. }) && e.target == Target::Bus(i))
    );
    assert!(
        !map.edges()
            .iter()
            .any(|e| e.target == Target::Master && matches!(map.owner(e), Some(MixOwner::Main(_))))
    );
}

#[test]
fn disconnected_muted_and_automation_are_distinct_from_a_zero_send() {
    let doc = parse(
        r#"@bus room
@preset p | source: builtin, plugin: "builtin.open_synth"
@clip c
  - x | preset: p, routes: []
    @0 D4 q
@clip env | automation: bus(room).vol
  @0 -12dB
  @1 0dB
@clip s | sample: "sample.wav", routes: [master: 0%]

@track silent
  clip: c [0 - 1]
  clip: c [1 - 2], mute
@track control
  clip: env [0 - 1]
@track zero
  clip: s [0 - 1]"#,
    )
    .unwrap();
    let map = export(&doc);
    assert_eq!(map.sources()[0].main, Some(Routing::Disconnected));
    assert!(
        matches!(&map.sources()[0].performance, Performance::Instrument { notes, .. } if notes.len() == 1)
    );
    assert!(doc.lower().unwrap().tracks[0].phrases[0].events.is_empty());
    let muted = &map.placements()[&doc.tracks[0].placements[1].id];
    assert!(muted.muted && muted.passes.is_empty());
    let envelope = &map.placements()[&doc.tracks[1].placements[0].id];
    assert_eq!(envelope.kind, PlacementKind::Automation);
    assert_eq!(envelope.passes.len(), 1);
    assert_eq!(map.sources()[1].main, Some(Routing::Sends));
    assert!(
        map.edges()
            .iter()
            .any(|e| map.owner(e) == Some(MixOwner::Main(1))
                && matches!(
                    e.link,
                    Link::Route {
                        level: Some(Level::Percent(0.0)),
                        ..
                    }
                ))
    );
}

#[test]
fn dormant_detector_has_identity_without_a_live_receiver() {
    let doc = parse(
        r#"@preset p | source: builtin, plugin: "builtin.open_synth"
  effects:
    - compression: ratio=4:1
@clip a
  - x | preset: p
    @0 C4 q
@bus key | routes: [clip(a).x.out(main).fx1.sidechain1]
@track row
  clip: a [0 - 1], mute"#,
    )
    .unwrap();
    let map = export(&doc);
    let ClipContent::Instrument(c) = &doc.clips[0].content else {
        panic!()
    };
    assert!(map.sources().is_empty());
    assert!(map.stages().contains(&Stage::Detector {
        receiver: Receiver::Dormant {
            use_id: routing::UseId::Definition {
                clip: doc.clips[0].id,
                instrument: c.instruments[0].id,
            },
            port: 1,
        },
        slot: 0,
        input: 1,
    }));
    assert!(
        !map.edges()
            .iter()
            .any(|e| matches!(e.id, EdgeId::Sidechain { .. }))
    );
}

#[test]
fn failed_full_performance_cannot_publish_a_partial_map() {
    let doc = parse(
        r#"@preset p | source: clap, plugin: "instrument"
@clip a
  - x | preset: p, routes: []
    @0 A4 h
    @1 A4 h
@track t
  clip: a [0 - 3]"#,
    )
    .unwrap();
    assert!(doc.lower().is_ok());
    assert!(matches!(
        doc.lower_with_contributions(),
        Err(LowerError::NotYetPlayable {
            form: PlaybackGap::OverlappingKey,
            ..
        })
    ));
}

#[test]
fn detector_tap_resolves_the_shared_key_of_split_bus_and_master_inserts() {
    let doc = parse(
        r#"@bus mix | routes: [master: {tap: pre_fx, name: dry}, master: {tap: pre, name: pre}, master: {name: wet}]
  effects:
    - duck | compression: ratio=4:1
@bus key_a | routes: [mix.fx(duck).sidechain1]
@bus key_b | routes: [mix.fx1.sidechain1, master.fx(master_duck).sidechain1]
@master
  effects:
    - master_duck | compression: ratio=4:1
@preset p | source: builtin, plugin: "builtin.open_synth"
@clip notes
  - lead | preset: p, routes: [mix, key_a, key_b]
    @0 A4 q
@track row
  clip: notes [0 - 1]"#,
    )
    .unwrap();
    let ExportScore {
        score,
        contributions: map,
    } = doc.lower_with_contributions().unwrap();
    let tap =
        |address| map.detector_input(&crate::address::parse_route_destination(address).unwrap());
    let (detector, effect) = tap("bus(mix).fx1.sidechain1").unwrap();
    assert_eq!(effect, doc.buses[0].effects[0].id);
    assert_eq!(tap("mix.fx(duck).sidechain1"), Some((detector, effect)));
    let Stage::Detector {
        receiver: Receiver::Inserts(inserts),
        slot: 0,
        input: 1,
    } = map.stages()[detector]
    else {
        panic!("expected the detector for the bus's first insert");
    };
    assert!(matches!(map.stages()[inserts], Stage::Inserts { .. }));
    assert_ne!(map.bus_output(doc.buses[0].id), Some(inserts));
    assert_eq!(
        score.buses[inserts].effects[0].sidechain_source.as_deref(),
        Some(score.buses[detector].name.as_str())
    );
    assert_eq!(
        map.edges()
            .iter()
            .filter(|edge| edge.target == Target::Bus(detector))
            .count(),
        2,
    );
    let (master, effect) = tap("master.fx1.sidechain1").unwrap();
    assert_eq!(effect, doc.master.as_ref().unwrap().effects[0].id);
    assert_ne!(master, detector);
    assert_eq!(
        map.stages()[master],
        Stage::Detector {
            receiver: Receiver::Master,
            slot: 0,
            input: 1
        }
    );
    for address in [
        "mix",
        "master",
        "mix.fx(duck).sidechain2",
        "mix.fx2.sidechain1",
        "key_a.fx1.sidechain1",
    ] {
        assert_eq!(tap(address), None, "{address}");
    }
}

#[test]
fn row_print_keeps_upstream_placement_dependencies_and_refuses_the_detector() {
    let doc = parse(
        r#"@preset p | source: builtin, plugin: "builtin.open_synth"
  effects:
    - duck | compression: ratio=4:1
@preset q | source: builtin, plugin: "builtin.open_synth"
@clip notes
  - lead | preset: p
    @0 A4 q
@clip signal
  - key | preset: q, routes: [key]
    @0 A4 q
@bus key | routes: [clip(notes).lead.out(main).fx(duck).sidechain1: {scope: placement(first)}]
@track selected
  clip: notes [0 - 1], name: first
@track detector
  clip: signal [0 - 1]
@track unrelated
  clip: notes [16 - 17], name: second, fade_out: 0.1s"#,
    )
    .unwrap();
    let row = doc.tracks[0].id;
    let caps = validation::Capabilities::default();
    let scope = doc.row_print_scope(row, &caps).unwrap();
    assert!(!scope.tracks[1].placements[0].muted);
    assert!(scope.tracks[2].placements[0].muted);
    assert!(matches!(
        scope
            .lower_with_contributions_and_capabilities(&caps)
            .unwrap()
            .into_row_print(row),
        Err(PrintError::Detector)
    ));
}

#[test]
fn detector_tap_requires_one_live_clip_performance() {
    let source = r#"@preset p | source: builtin, plugin: "builtin.open_synth"
  effects:
    - duck | compression: ratio=4:1
@clip notes
  - lead | preset: p
    @0 A4 q
@bus key | routes: [clip(notes).lead.out(main).fx(duck).sidechain1: {scope: placement(first)}]
@track on
  clip: notes [0 - 1], name: first
@track other
  clip: notes [1 - 2], name: second, mute"#;
    let doc = parse(source).unwrap();
    let map = export(&doc);
    let target =
        crate::address::parse_route_destination("clip(notes).lead.out(out1).fx1.sidechain1")
            .unwrap();
    let (detector, effect) = map.detector_input(&target).unwrap();
    assert_eq!(effect, doc.presets[0].effects[0].chain[0].id);
    assert!(matches!(
        map.stages()[detector],
        Stage::Detector {
            receiver: Receiver::Inserts(_),
            slot: 0,
            input: 1
        }
    ));

    assert!(matches!(
        doc.lower_with_contributions()
            .unwrap()
            .into_row_print(doc.tracks[0].id),
        Err(PrintError::Detector)
    ));

    let ambiguous = parse(&source.replace("name: second, mute", "name: second")).unwrap();
    let map = export(&ambiguous);
    assert!(map.stages().iter().any(|stage| matches!(
        stage,
        Stage::Detector {
            receiver: Receiver::Inserts(_),
            ..
        }
    )));
    assert_eq!(map.detector_input(&target), None);

    let dormant = parse(&source.replace("name: first", "name: first, mute")).unwrap();
    let map = export(&dormant);
    assert!(map.stages().iter().any(|stage| matches!(
        stage,
        Stage::Detector {
            receiver: Receiver::Dormant { .. },
            ..
        }
    )));
    assert_eq!(map.detector_input(&target), None);
}

#[test]
fn detector_tap_accepts_a_proven_native_output_alias() {
    let doc = parse(
        r#"@preset p | source: vst3, plugin: "instrument"
  effects:
    out(2):
      - duck | compression: ratio=2:1
@clip c
  - lead | preset: p
    @0 C4 q
  - lead.Snare
@bus key | routes: [clip(c).lead.out(out2).fx1.sidechain1]
@track row
  clip: c [0 - 1]"#,
    )
    .unwrap();
    let mut caps = validation::Capabilities::default();
    caps.native_outputs.insert(
        doc.presets[0].id,
        vec![
            routing::NativeOutputPort::declared(1, None),
            routing::NativeOutputPort::declared(2, Some("Snare".into())),
        ],
    );
    let map = doc
        .lower_with_contributions_and_capabilities(&caps)
        .unwrap()
        .contributions;
    let tap =
        |address| map.detector_input(&crate::address::parse_route_destination(address).unwrap());
    let (index, effect) = tap("clip(c).lead.out(out2).fx1.sidechain1").unwrap();
    assert_eq!(effect, doc.presets[0].effects[0].chain[0].id);
    assert_eq!(
        tap("clip(c).lead.out(Snare).fx(duck).sidechain1"),
        Some((index, effect))
    );
    assert_eq!(tap("clip(c).lead.out(main).fx(duck).sidechain1"), None);
    let mut score = doc
        .lower_with_contributions_and_capabilities(&caps)
        .unwrap();
    let mut point = OutputTap {
        port: Some(OutputSelector::Output(3)),
        point: TapPoint::PostFx,
    };
    assert!(matches!(
        score.row_tap(doc.tracks[0].id, &point),
        Err(PrintError::Port)
    ));
    point.port = Some(OutputSelector::Port("Snare".into()));
    let TapNode::Bus(named) = score.row_tap(doc.tracks[0].id, &point).unwrap() else {
        panic!("named output must select its own insert bus");
    };
    point.port = Some(OutputSelector::Output(2));
    let TapNode::Bus(stage) = score.row_tap(doc.tracks[0].id, &point).unwrap() else {
        panic!("additional port must resolve to its own bus");
    };
    assert_eq!(named, stage);
    assert_eq!(score.score.buses[stage].effects.len(), 1);
    assert!(
        score.score.buses[stage].effects[0]
            .sidechain_source
            .is_some()
    );
}

#[test]
fn named_tap_checks_unrouted_aliases_and_only_probes_the_requested_owner() {
    let doc = parse(
        r#"@preset p | source: vst3, plugin: "instrument"
@preset q | source: clap, plugin: "sibling"
@clip beat
  - drums | preset: p
    @0 C4 q
  - drums.out2
  - pad | preset: q
    @0 C4 q
@track row
  clip: beat [0 - 1]"#,
    )
    .unwrap();
    let ClipContent::Instrument(body) = &doc.clips[0].content else {
        unreachable!()
    };
    let part = body.instruments[0].id;
    let placement = doc.tracks[0].placements[0].id;
    let preview = |caps: &validation::Capabilities| {
        ResolvedPreview::resolve_targets_with(
            &doc,
            &[],
            &[placement],
            preview::RootTarget {
                instrument: Some(part),
                output: None,
            },
            caps,
        )
        .unwrap()
        .unwrap()
    };
    let mut caps = validation::Capabilities::default();
    let numeric = preview(&caps);
    assert!(numeric.native_output_probes(None).unwrap().is_empty());
    let probes = numeric.native_output_probes(Some(part)).unwrap();
    assert_eq!(probes.len(), 1);
    assert_eq!(probes[0].0, doc.presets[0].id);
    for (other, accepted) in [("Other", true), ("Snare", false)] {
        caps.native_outputs.insert(
            doc.presets[0].id,
            vec![
                routing::NativeOutputPort::declared(1, Some(other.into())),
                routing::NativeOutputPort::declared(2, Some("Snare".into())),
            ],
        );
        let mut score = preview(&caps)
            .lower_with_contributions()
            .unwrap()
            .1
            .unwrap();
        let tap = OutputTap {
            port: Some(OutputSelector::Port("Snare".into())),
            point: TapPoint::PostFx,
        };
        let result = score.row_tap(doc.tracks[0].id, &tap);
        if accepted {
            assert!(matches!(result, Ok(TapNode::Bus(_))));
        } else {
            assert!(matches!(result, Err(PrintError::Selector(
                crate::address::OutputSelectorError::DuplicateName { ports, .. }
            )) if ports == [1, 2]));
        }
    }
}

#[test]
fn overlapping_sample_uses_share_only_their_own_row_tap() {
    let doc = parse(
        r#"@clip hit | sample: "take.wav"
@track first
  clip: hit [0 - 1], x2
  clip: hit [0 - 1]
@track second
  clip: hit [0 - 1]"#,
    )
    .unwrap();
    let map = export(&doc);
    assert_eq!(map.sources().len(), 2);
    for (i, row) in doc.tracks.iter().enumerate() {
        let source = &map.sources()[i];
        assert_eq!(source.row, row.id);
        let Performance::Sample { clips } = &source.performance else {
            panic!("missing sample")
        };
        assert_eq!(clips.len(), [3, 1][i]);
        assert!(
            clips
                .iter()
                .all(|pass| map.placements()[&pass.placement].row == row.id)
        );
        let (score, taps) = doc
            .lower_with_contributions()
            .unwrap()
            .into_row_taps(row.id)
            .unwrap();
        assert_eq!(taps, [i]);
        assert_eq!(score.audio_clips().len(), 4);
    }
}

#[test]
fn same_row_detector_pass_stays_live_but_is_not_a_stem() {
    let doc = parse(
        r#"@bus glue
  effects:
    - compression: ratio=4:1
@clip hit | sample: "take.wav", routes: [master, glue.fx1.sidechain1]
@clip lead | sample: "take.wav", routes: [glue]
@track row
  clip: lead [0 - 1], x2
  clip: hit [0 - 1]
  clip: hit [1 - 2]"#,
    )
    .unwrap();
    let row = &doc.tracks[0];
    let uses = &row.placements;
    let (_, export) = projection::ResolvedPreview::resolve(&doc, &[], &[uses[0].id, uses[1].id])
        .unwrap()
        .unwrap()
        .lower_with_contributions()
        .unwrap();
    let export = export.unwrap();
    let sources = export.contributions.sources();
    assert_eq!(sources.len(), 3);
    let key = sources.iter().position(|s| s.detector_only).unwrap();
    let Performance::Sample { clips } = &sources[key].performance else {
        panic!("missing detector")
    };
    assert_eq!(
        clips.as_slice(),
        [PassId {
            placement: uses[2].id,
            pass: 0
        }]
    );
    let (score, taps) = export.into_row_taps(row.id).unwrap();
    assert_eq!(taps.len(), 2);
    assert!(!taps.contains(&key));
    assert_eq!(score.tracks[key].clips.audio_count(), 1);
}

#[test]
fn detector_part_of_the_selected_instrument_clip_is_not_a_dry_tap() {
    let doc = parse(
        r#"@preset p | source: builtin, plugin: "builtin.open_synth"
@bus glue
  effects:
    - compression: ratio=4:1
@clip duo
  - lead | preset: p, routes: [glue]
    @0 C4 q
  - pulse | preset: p, routes: [glue.fx1.sidechain1]
    @0 C2 q
@track music
  clip: duo [0 - 1]"#,
    )
    .unwrap();
    let row = &doc.tracks[0];
    let (_, export) = ResolvedPreview::resolve(&doc, &[row.id], &[])
        .unwrap()
        .unwrap()
        .lower_with_contributions()
        .unwrap();
    let export = export.unwrap();
    assert_eq!(export.contributions.sources().len(), 2);
    let (score, taps) = export.into_row_taps(row.id).unwrap();
    assert_eq!(taps.len(), 1);
    assert_eq!(
        score.tracks[taps[0]].name,
        performance_key("duo", "lead", row.placements[0].id)
    );
}

#[test]
fn shared_instrument_use_with_incompatible_sends_keeps_the_history_guard() {
    let doc = parse(
        r#"@preset p | source: builtin, plugin: "builtin.open_synth"
@bus glue
  effects:
    - compression: ratio=4:1
@clip hit
  - pulse | preset: p, routes: [master, glue.fx1.sidechain1]
    @0 C2 q
@clip lead | sample: "take.wav", routes: [glue]
@track row
  clip: lead [0 - 2]
  clip: hit [0 - 1]
  clip: hit [1 - 2]"#,
    )
    .unwrap();
    let uses = &doc.tracks[0].placements;
    let preview = ResolvedPreview::resolve(&doc, &[], &[uses[0].id, uses[1].id])
        .unwrap()
        .unwrap();
    assert!(
        matches!(preview.lower(), Err(PreviewLowerError::SplitUses(id)) if id==doc.clips[0].id)
    );
}

#[test]
fn print_cuts_the_port_after_inserts_and_before_pan_without_changing_ordinary_taps() {
    let source = r#"@preset p | source: builtin, plugin: "builtin.open_synth"
  effects:
    - gain: factor=0.4
@bus room
  effects:
    - gain: factor=0.3
@master
  effects:
    - gain: factor=0.2
@clip duo
  - a | preset: p, pan: 0.25, vol: -4dB, routes: [room]
    @0 C4 q
@track row
  clip: duo [0 - 1]"#;
    let print = |text: &str| {
        let doc = parse(text).unwrap();
        doc.lower_with_contributions()
            .unwrap()
            .into_row_print(doc.tracks[0].id)
    };
    let RowPrint {
        score,
        taps: RowTaps::Processed(inserts),
    } = print(source).unwrap()
    else {
        panic!()
    };
    assert_eq!(inserts, [Some(0)]);
    assert_eq!(score.buses.len(), 1);
    let bus = &score.buses[0];
    assert_eq!(score.tracks[0].mix.output.as_ref(), Some(&bus.name));
    assert_eq!(bus.effects.len(), 1);
    assert_eq!(bus.effects[0].params[0].1, score::ParamValue::Number(0.4));
    assert_eq!(bus.volume_db, 0.);
    assert!(bus.route_entries.is_empty() && !bus.routes_explicit && score.master.is_none());
    assert!(matches!(
        print(&source.replace("[room]", "[room: {tap: pre_fx}]")),
        Err(PrintError::DryRoute)
    ));
    let mixed = source.replace(
        "@clip duo",
        "@preset dry | source: builtin, plugin: \"builtin.open_synth\"\n@clip duo\n  - b | preset: dry, pan: 0.25\n    @0 G4 q",
    );
    assert!(matches!(print(&mixed), Err(PrintError::MixedLaw)));
}

#[test]
fn balanced_sample_round_trips_and_selects_existing_stereo_pan_law() {
    let text =
        "@clip pair | sample: \"pair.wav\"\n  pan_law: balance\n@track row\n  clip: pair [0 - 1]";
    let doc = parse(text).unwrap();
    let restored = parse(&serialize(&doc)).unwrap();
    assert!(restored.lower().unwrap().tracks[0].mix.stereo_balance);
    let auto = parse(&text.replace("balance", "auto")).unwrap();
    assert!(!auto.lower().unwrap().tracks[0].mix.stereo_balance);
    assert!(parse(&text.replace("balance", "bogus")).is_err());
}
