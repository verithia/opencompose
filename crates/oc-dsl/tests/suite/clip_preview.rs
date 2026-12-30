use oc_dsl::authored::{
    ClipContent, PlacementId, TrackId, parse,
    preview::{Detector, MAX_PREVIEW_ITEMS, Node, Plan, PreviewError, Role, resolve},
    serialize,
};

const MAIN: Role = Role {
    main: true,
    key: false,
};
const KEY: Role = Role {
    main: false,
    key: true,
};
const BOTH: Role = Role {
    main: true,
    key: true,
};

fn role(plan: &Plan, node: Node) -> Role {
    plan.nodes.iter().find(|n| n.node == node).unwrap().role
}

#[test]
fn replacement_preserves_independent_owners_and_never_edits_the_project() {
    let doc = parse(
        r#"@preset p | source: builtin, plugin: "builtin.open_synth"
@clip phrase
  - x | preset: p
    @0 C4 q
  - y | preset: p
    @0 E4 q
@track a
  clip: phrase [0 - 1]
  clip: phrase [1 - 2]
@track b
  clip: phrase [2 - 3]"#,
    )
    .unwrap();
    let before = (serialize(&doc), serde_json::to_string(&doc).unwrap());
    let row = &doc.tracks[0];
    let a = row.placements[0].id;
    let b = row.placements[1].id;
    let c = doc.tracks[1].placements[0].id;
    let selected = resolve(&doc, &[row.id], &[a, c, a]).unwrap().unwrap();
    assert_eq!(selected.tracks.len(), 1);
    assert_eq!(selected.placements.len(), 2);
    assert_eq!(selected.roots.len(), 3);
    let remaining = resolve(&doc, &[], &[a, c]).unwrap().unwrap();
    assert_eq!(role(&remaining, Node::Placement(a)), MAIN);
    assert_eq!(role(&remaining, Node::Placement(b)), Role::default());
    assert_eq!(role(&remaining, Node::Placement(c)), MAIN);
    assert_eq!(
        remaining.edges.iter().filter(|edge| edge.role.main).count(),
        4
    );
    assert!(
        remaining
            .edges
            .iter()
            .all(|e| e.route.index.is_none() && e.route.to == Node::Master)
    );
    assert!(resolve(&doc, &[], &[]).unwrap().is_none());
    assert_eq!(
        (serialize(&doc), serde_json::to_string(&doc).unwrap()),
        before
    );
    assert_eq!(
        doc.schedule()
            .unwrap()
            .instances
            .values()
            .map(|instance| instance.events.len())
            .sum::<usize>(),
        6
    );
}

#[test]
fn muted_empty_and_disconnected_selections_request_silence() {
    let doc = parse(
        r#"@clip a | sample: "a.wav"

@clip b | sample: "b.wav"

@clip c | sample: "c.wav", routes: []

@clip d | sample: "d.wav"

@track muted | mute
  clip: a [0 - 1]
@track other
  clip: b [0 - 1], mute
  clip: c [1 - 2]
  clip: d [2 - 3]
@track empty"#,
    )
    .unwrap();
    let a = doc.tracks[0].placements[0].id;
    let b = doc.tracks[1].placements[0].id;
    let c = doc.tracks[1].placements[1].id;
    let muted = resolve(&doc, &[doc.tracks[0].id], &[b]).unwrap().unwrap();
    assert!(muted.roots.is_empty());
    for id in [a, b] {
        assert!(
            muted
                .nodes
                .iter()
                .any(|n| n.node == Node::Placement(id) && n.muted)
        );
    }
    let disconnected = resolve(&doc, &[], &[c]).unwrap().unwrap();
    assert!(disconnected.roots.contains(&c));
    let empty = resolve(&doc, &[doc.tracks[2].id], &[]).unwrap().unwrap();
    for plan in [muted, disconnected, empty] {
        assert!(plan.nodes.iter().all(|n| n.role == Role::default()));
    }
}

#[test]
fn split_bus_contexts_keep_nested_keys_without_leaking_dry_branches() {
    let mut doc = parse(
        r#"@bus glue
  effects:
    - duck | compression: ratio=4:1
@bus keys | routes: [master, glue.fx(duck).sidechain1]
  effects:
    - compression: ratio=4:1
@clip lead | sample: "a.wav", routes: [glue]
@clip selected | sample: "b.wav", routes: [keys, master]
@clip extra | sample: "c.wav", routes: [keys, master]
@clip nested | sample: "d.wav", routes: [keys.fx1.sidechain1, master]
@track row
  clip: lead [0 - 1]
  clip: selected [0 - 1]
  clip: extra [0 - 1]
  clip: nested [0 - 1]"#,
    )
    .unwrap();
    let uses = &doc.tracks[0].placements;
    let requested = [uses[0].id, uses[1].id];
    let extra = Node::Placement(uses[2].id);
    let nested = Node::Placement(uses[3].id);
    let keys = Node::Bus(doc.buses[1].id);
    let plan = resolve(&doc, &[], &requested).unwrap().unwrap();
    assert_eq!(role(&plan, keys), BOTH);
    assert_eq!(role(&plan, extra), KEY);
    assert_eq!(role(&plan, nested), KEY);
    let edge = |source, index| {
        plan.edges
            .iter()
            .find(|edge| edge.from == source && edge.route.index == Some(index))
            .unwrap()
    };
    assert_eq!(edge(Node::Placement(requested[1]), 0).role, BOTH);
    assert_eq!(edge(extra, 0).role, KEY);
    assert_eq!(edge(extra, 0).route.detector, None);
    assert_eq!(edge(extra, 1).role, Role::default());
    assert_eq!(edge(nested, 1).role, Role::default());
    assert_eq!(edge(keys, 0).role, MAIN);
    assert_eq!(edge(keys, 1).role, KEY);
    assert_eq!(
        edge(keys, 1).route.detector,
        Some(Detector {
            effect: doc.buses[0].effects[0].id,
            input: 1
        })
    );
    assert_eq!(
        edge(nested, 0).route.detector,
        Some(Detector {
            effect: doc.buses[1].effects[0].id,
            input: 1
        })
    );
    doc.buses[1].make_mut().muted = true;
    let masked = resolve(&doc, &[], &requested).unwrap().unwrap();
    assert_eq!(role(&masked, Node::Master), MAIN);
    assert!(masked.edges.iter().all(|e| !e.role.key));
    assert_eq!(role(&masked, keys), Role::default());
}

#[test]
fn numbered_outputs_have_no_implicit_main_and_keep_parallel_sends() {
    let doc = parse(
        r#"@preset p | source: clap, plugin: "instrument"
@bus room
@clip x
  - lead | preset: p
    @0 C4 q
  - lead.out2 | routes: [room: {name: one}, room: {name: two}]
  - lead.out3 | routes: []
@track row
  clip: x [0 - 1]"#,
    )
    .unwrap();
    let ClipContent::Instrument(score) = &doc.clips[0].content else {
        panic!()
    };
    let plan = resolve(&doc, &[doc.tracks[0].id], &[]).unwrap().unwrap();
    let sends: Vec<_> = plan
        .edges
        .iter()
        .filter(|e| matches!(e.from, Node::Placement(_)))
        .collect();
    assert_eq!(sends.len(), 2);
    for (index, edge) in sends.iter().enumerate() {
        assert_eq!(edge.route.output, Some(score.outputs[0].id));
        assert_eq!(edge.route.instrument, Some(score.instruments[0].id));
        assert_eq!(edge.route.index, Some(index));
        assert_eq!(edge.role, MAIN);
    }
}

#[test]
fn stale_roots_cycles_and_over_budget_requests_do_not_fall_back_to_a_mix() {
    let doc = parse("@clip x | sample: \"x.wav\"\n\n@track row\n  clip: x [0 - 1]").unwrap();
    let track = doc.tracks[0].id;
    let stale = PlacementId(u64::MAX);
    assert_eq!(
        resolve(&doc, &[track], &[stale]).unwrap_err(),
        PreviewError::Placement(stale)
    );
    let other = TrackId(u64::MAX);
    assert_eq!(
        resolve(&doc, &[other], &[]).unwrap_err(),
        PreviewError::Track(other)
    );
    assert_eq!(
        resolve(&doc, &vec![track; MAX_PREVIEW_ITEMS + 1], &[]).unwrap_err(),
        PreviewError::Limit
    );
    let cycle = parse("@bus a | routes: [b]\n@bus b | routes: [a]\n@track empty").unwrap();
    assert_eq!(
        resolve(&cycle, &[cycle.tracks[0].id], &[]).unwrap_err(),
        PreviewError::Invalid
    );
}

#[test]
fn shared_send_expansion_charges_each_occurrence() {
    let names: Vec<_> = (0..256).map(|n| format!("b{n}")).collect();
    let mut source = String::new();
    for name in &names {
        source.push_str(&format!("@bus {name}\n"));
    }
    source.push_str(&format!(
        "@clip c | sample: \"one.wav\", routes: [{}]\n@track row\n",
        names.join(", ")
    ));
    for i in 0..256 {
        source.push_str(&format!("  clip: c [{i} - {}]\n", i + 1));
    }
    let doc = parse(&source).unwrap();
    assert_eq!(
        resolve(&doc, &[doc.tracks[0].id], &[]).unwrap_err(),
        PreviewError::Limit
    );
}

#[test]
fn preview_keeps_automation_independent_and_identifies_clip_detectors() {
    let control = parse(
        "@clip ride | automation: master.vol, hold\n  @1 40%\n@track t\n  clip: ride [0 - 1]",
    )
    .unwrap();
    let plan = resolve(&control, &[control.tracks[0].id], &[])
        .unwrap()
        .unwrap();
    assert!(plan.roots.is_empty());
    assert!(plan.edges.is_empty());
    let receiver = parse(
        r#"@preset p | source: builtin, plugin: "builtin.open_synth"
  effects:
    - duck | compression: ratio=4:1
@bus key | routes: [clip(a).x.out(main).fx(duck).sidechain1]
@clip a
  - x | preset: p
    @0 C4 q
@track t
  clip: a [0 - 1]"#,
    )
    .unwrap();
    let plan = resolve(&receiver, &[receiver.tracks[0].id], &[])
        .unwrap()
        .unwrap();
    let key = plan.edges.iter().find(|edge| edge.role.key).unwrap();
    let performance = key.route.receiver.unwrap();
    assert_eq!(performance.placement, receiver.tracks[0].placements[0].id);
    assert_eq!(key.route.to, Node::Placement(performance.placement));
}

#[test]
fn preview_lowering_preserves_native_output_facts_and_selected_provenance() {
    use oc_dsl::{
        address::OutputPortDeclaration,
        authored::{
            lowering::{ResolvedPreview, contributions::Performance},
            validation::Capabilities,
        },
    };

    let project = parse(
        r#"@preset hosted | source: clap, plugin: "example.instrument"
@clip phrase
  - voice | preset: hosted
    @0 C4 q
  - voice.room | routes: [master]
@clip hit | sample: "hit.wav"

@clip other | sample: "other.wav"

@track selected
  clip: phrase [0 - 1]
  clip: hit [0 - 1]
@track omitted
  clip: phrase [0 - 1]
  clip: other [0 - 1]"#,
    )
    .unwrap();
    let selected = &project.tracks[0];
    let omitted = &project.tracks[1];
    let mut caps = Capabilities::default();
    caps.outputs.insert(
        project.presets[0].id,
        vec![
            OutputPortDeclaration {
                number: 1,
                name: None,
            },
            OutputPortDeclaration {
                number: 2,
                name: Some("room".into()),
            },
        ],
    );
    let resolve = || {
        ResolvedPreview::resolve_with(&project, &[selected.id], &[], &caps)
            .unwrap()
            .unwrap()
    };
    let plain = resolve().lower().unwrap().1.unwrap();
    let (plan, projected) = resolve().lower_with_contributions().unwrap();
    let projected = projected.unwrap();
    assert_eq!(plain, projected.score);
    assert_eq!(
        plan.roots,
        selected.placements.iter().map(|p| p.id).collect()
    );

    let mut retained = Vec::new();
    assert_eq!(
        projected.score.tracks.len(),
        projected.contributions.sources().len()
    );
    for source in projected.contributions.sources() {
        match &source.performance {
            Performance::Instrument { placement, .. } => retained.push(*placement),
            Performance::Sample { clips } => {
                retained.extend(clips.iter().map(|pass| pass.placement));
            }
        }
    }
    retained.sort_unstable();
    let mut expected = selected.placements.iter().map(|p| p.id).collect::<Vec<_>>();
    expected.sort_unstable();
    assert_eq!(retained, expected);
    assert_eq!(projected.score.audio_clips()[0].file, "hit.wav");
    assert!(
        projected.contributions.rows()[&omitted.id]
            .placements
            .iter()
            .all(|id| {
                let origin = &projected.contributions.placements()[id];
                origin.muted && origin.passes.is_empty()
            })
    );
    assert!(
        ResolvedPreview::resolve(&project, &[selected.id], &[])
            .map(|selection| selection.is_some_and(|selection| selection.lower().is_err()))
            .unwrap_or(true),
        "the named output cannot be lowered without native facts"
    );
}
