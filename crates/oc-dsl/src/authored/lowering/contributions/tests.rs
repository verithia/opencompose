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
    [C4 E4] q ch=3
  - y | preset: p
    D4 q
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
                    (0..chord_size).map(move |_| NoteOrigin {
                        occurrence: PassId { placement, pass },
                        event: part.events[0].id,
                        channel,
                    })
                })
                .collect();
            assert!(map.sources().contains(&Source {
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
    A4 q
  - x.out2 | vol: -1dB
@track row
  clip: a [0 - 1]
  @clip hit [1 - 2] | sample: "sample.wav", routes: [master]"#).unwrap();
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
    A4 q
@track t
  clip: a [0 - 1]"#).unwrap();
    let map = export(&doc);
    let owner = MixOwner::Bus(doc.buses[0].id);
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
    D4 q
@clip env | automation: bus(room).vol
  @0 -12dB
  @1 0dB
@track silent
  clip: c [0 - 1]
  clip: c [1 - 2], mute
@track control
  clip: env [0 - 1]
@track zero
  @clip s [0 - 1] | sample: "sample.wav", routes: [master: 0%]"#,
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
    C4 q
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
        r#"@preset p | source: builtin, plugin: "builtin.open_synth"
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
