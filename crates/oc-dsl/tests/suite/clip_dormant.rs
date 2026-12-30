use oc_dsl::authored::{
    Project,
    lowering::{LowerError, performance_key},
    parse,
    validation::Severity,
};

fn checked(source: &str) -> Project {
    let doc = parse(source).unwrap();
    for finding in doc.validate() {
        assert_ne!(finding.severity(), Severity::Error, "{finding:?}");
    }
    doc
}

#[test]
fn muting_the_last_use_releases_only_its_automation_and_unmute_restores_it() {
    let source = r#"@preset keys | source: builtin, plugin: "builtin.open_synth"
@clip a
  - lead | preset: keys
    @0 C4 q
@clip b
  - lead | preset: keys
    @0 E4 q
@clip fade | automation: clip(a).lead.mix.vol
  @0 50%
  @1 25%
@track top
  clip: a [0 - 1], mute
  clip: a [2 - 3], mute
@track rest
  clip: b [0 - 1]
  clip: fade [0 - 1]"#;
    let mut doc = checked(source);
    let muted = doc.lower().unwrap();
    assert_eq!(muted.tracks.len(), 1);
    assert_eq!(
        muted.tracks[0].name,
        performance_key("b", "lead", doc.tracks[1].placements[0].id)
    );
    assert_eq!(muted.tracks[0].phrases[0].events.len(), 1);
    assert!(muted.tracks[0].gain_automation.is_empty());

    doc.tracks[0].make_mut().placements[0].muted = false;
    let live = doc.lower().unwrap();
    assert_eq!(live.tracks.len(), 2);
    let gain = &live.tracks[0].gain_automation;
    assert_eq!(gain.len(), 1);
    assert_eq!(gain[0].points[0].value.as_f64(), Some(0.5));
    assert!(live.tracks[1].gain_automation.is_empty());

    doc.tracks[0].make_mut().muted = true;
    assert_eq!(doc.lower().unwrap(), muted);
    doc.tracks[0].make_mut().muted = false;
    assert_eq!(doc.lower().unwrap(), live);
}

#[test]
fn instrument_and_insert_lanes_do_not_fall_back_to_a_same_named_bus() {
    let source = r#"@preset keys | source: builtin, plugin: "builtin.open_synth"
  effects:
    - amp | gain: factor=1
@clip a
  - x | preset: keys
    @0 C4 q
@bus "clip.a.x" | mute, routes: []
@clip sound | automation: clip(a).x.filter.cutoff
  @0 200Hz
  @1 300Hz
@clip insert | automation: clip(a).x.out(main).fx(amp).factor
  @0 0.75
  @1 1
@clip level | automation: bus("clip.a.x").vol
  @0 80%
  @1 10%
@track music | mute
  clip: a [0 - 1]
@track controls
  clip: sound [0 - 1]
  clip: insert [0 - 1]
  clip: level [0 - 1]"#;
    let mut doc = checked(source);
    let muted = doc.lower().unwrap();
    assert!(muted.tracks.is_empty());
    let bus = muted.buses.iter().find(|b| b.name == "clip.a.x").unwrap();
    assert!(bus.mute);
    assert!(bus.automation.is_empty());
    assert_eq!(bus.gain_automation.len(), 1);
    assert_eq!(bus.gain_automation[0].points[0].value.as_f64(), Some(0.8));

    doc.tracks[0].make_mut().muted = false;
    let live = doc.lower().unwrap();
    assert_eq!(live.tracks[0].automation_count(), 1);
    let insert = live
        .buses
        .iter()
        .find(|b| Some(&b.name) == live.tracks[0].mix.output.as_ref())
        .unwrap();
    assert_eq!(insert.automation.len(), 1);
    assert_eq!(insert.automation[0].points[0].value.as_f64(), Some(0.75));
}

#[test]
fn preset_lanes_follow_the_set_of_active_inheritors() {
    let source = r#"@preset keys | source: builtin, plugin: "builtin.open_synth"
  effects:
    - amp | gain: factor=1
@clip a
  - x | preset: keys
    @0 C4 q
@clip b
  - x | preset: keys
    @0 G4 q
@clip sound | automation: preset(keys).filter.cutoff
  @0 200Hz
  @1 300Hz
@clip insert | automation: preset(keys).out(main).fx(amp).factor
  @0 0.75
  @1 1
@track music
  clip: a [0 - 1], mute
  clip: b [0 - 1], mute
@track controls
  clip: sound [0 - 1]
  clip: insert [0 - 1]"#;
    let mut doc = checked(source);
    let muted = doc.lower().unwrap();
    assert!(muted.tracks.is_empty());
    assert!(muted.buses.is_empty());
    for n in 1..=2 {
        doc.tracks[0].make_mut().placements[n - 1].muted = false;
        let live = doc.lower().unwrap();
        assert_eq!(live.tracks.len(), n);
        assert!(live.tracks.iter().all(|t| t.automation_count() == 1));
        assert_eq!(
            live.buses
                .iter()
                .filter(|b| b.automation.len() == 1)
                .count(),
            n
        );
    }
}

#[test]
fn missing_owners_slots_parameters_and_invalid_units_are_not_dormant() {
    for (target, value) in [
        ("clip(missing).x.mix.vol", "50%"),
        ("clip(a).missing.mix.vol", "50%"),
        ("clip(a).x.mix.vol", "200Hz"),
        ("clip(a).x.unknown", "0.5"),
        ("clip(a).x.out(main).fx2.factor", "1"),
        ("preset(missing).filter.cutoff", "200Hz"),
        ("preset(keys).out(main).fx(amp).unknown", "1"),
        ("bus(missing).vol", "50%"),
    ] {
        let doc = parse(&format!(
            r#"@preset keys | source: builtin, plugin: "builtin.open_synth"
  effects:
    - amp | gain: factor=1
@clip a
  - x | preset: keys
    @0 C4 q
@clip control | automation: {target}
  @1 {value}
@track row
  clip: a [0 - 1], mute
  clip: control [0 - 1]"#
        ))
        .unwrap();
        assert!(
            doc.validate()
                .iter()
                .any(|f| f.severity() == Severity::Error),
            "{target}"
        );
        assert!(doc.lower().is_err(), "{target}");
    }
}

#[test]
fn an_active_unsupported_mixer_control_still_refuses_playback() {
    let doc = checked(
        r#"@preset keys | source: builtin, plugin: "builtin.open_synth"
@clip a
  - x | preset: keys, routes: []
    @0 C4 q
@clip control | automation: clip(a).x.mix.pan
  @1 0.5
@track row
  clip: a [0 - 1]
  clip: control [0 - 1]"#,
    );
    assert!(matches!(
        doc.lower(),
        Err(LowerError::NotYetPlayable { .. })
    ));
}

const DORMANT: &str = r#"@preset keys | source: builtin, plugin: "builtin.open_synth"
@clip a
  - lead | preset: keys
    @0 C4 q
@clip fade | automation: clip(a).lead.mix.vol
  @0 50%
  @1 25%
@track top
  clip: a [0 - 1], mute
@track rest
  clip: fade [0 - 1]"#;

#[test]
fn a_validated_session_proof_lowers_like_a_fresh_walk_without_validating_again() {
    use oc_dsl::{authored::lowering::Checked, probe};
    let mut doc = checked(DORMANT);
    doc.identity_high_water = 900;
    let reference = {
        let mut copy = doc.clone();
        let score = copy.prepare_playback().unwrap();
        (copy, score)
    };
    let scope = probe::scope();
    let (project, score) = Checked::new(doc.clone()).unwrap().prepare_playback();
    let unproven = scope.take();
    let (validated, validated_score) = Checked::new(doc).unwrap().validated().prepare_playback();
    let proven = scope.take();
    for (project, score) in [(project, score), (validated, validated_score)] {
        assert_eq!(score.unwrap(), reference.1);
        assert_eq!(project, reference.0);
        assert_eq!(project.identity_high_water, 900);
    }
    if probe::ENABLED {
        // The muted target makes the lane dormant only after a validation.
        assert_eq!((unproven.identity_walks, unproven.validations), (1, 1));
        assert_eq!((proven.identity_walks, proven.validations), (1, 0));
        // The kept proof is one sharing copy of the declarations.
        assert_eq!((proven.lowerings, proven.project_clones), (1, 1));
        assert_eq!(proven.definition_copies, 0);
    }
}

#[test]
fn an_unvalidated_session_proof_still_refuses_an_invalid_dormant_receiver() {
    use oc_dsl::authored::lowering::Checked;
    let doc = parse(&DORMANT.replace("clip(a).lead.mix.vol", "clip(a).lead.unknown")).unwrap();
    assert!(
        doc.validate()
            .iter()
            .any(|finding| finding.severity() == Severity::Error)
    );
    let (_, score) = Checked::new(doc).unwrap().prepare_playback();
    assert!(matches!(score, Err(LowerError::InvalidProject)));
}

#[test]
fn a_failed_session_walk_returns_the_project_unchanged() {
    use oc_dsl::authored::{TrackId, lowering::Checked};
    let mut doc = checked(DORMANT);
    doc.tracks[1].make_mut().id = TrackId(doc.tracks[0].id.0);
    let Err(project) = Checked::new(doc.clone()) else {
        panic!("duplicate identities pass the session walk")
    };
    assert_eq!(*project, doc);
    assert!(matches!(doc.lower(), Err(LowerError::InvalidProject)));
}

const PINNED_AUX: &str = r##"@preset keys | source: clap, plugin: "org.opencompose.instrument"
  effects:
    out(main):
      - filter | plugin("clap:org.opencompose.cutoff"):
    out(2):
      - filter | plugin("clap:org.opencompose.cutoff"):
@clip melody
  - keys | preset: keys, routes: [master]
    @0 C4 q
  - keys.out2 | routes: [master]
@clip sweep | automation: clip(melody).keys.out(out2).fx(filter)."Cutoff"#51, receiver: "clap:org.opencompose.cutoff", hold, length: 4q
  @0 25%
@track music
  clip: melody [0 - 4]
@track controls
  clip: sweep [0 - 4]
"##;

#[test]
fn a_pinned_secondary_insert_survives_session_restore_and_cannot_fall_back_to_main() {
    use oc_dsl::ast::EffectType;
    use oc_dsl::authored::serialize;

    let authored = checked(PINNED_AUX);
    let restored: Project =
        serde_json::from_str(&serde_json::to_string(&authored).unwrap()).unwrap();
    assert_eq!(
        restored.checked_last_id().unwrap(),
        authored.checked_last_id().unwrap()
    );
    let score = restored.lower().unwrap();
    assert_eq!(score, authored.lower().unwrap());
    assert_eq!(score, checked(&serialize(&restored)).lower().unwrap());

    let instrument = &score.tracks[0];
    let main = instrument.mix.output.as_deref().unwrap();
    let aux = instrument
        .mix
        .sends
        .iter()
        .find(|send| {
            send.source
                .as_ref()
                .is_some_and(|source| source.output == 2)
        })
        .unwrap();
    assert!(score.buses.iter().any(|bus| bus.name == aux.target
        && bus.automation.len() == 1
        && bus.automation[0].param.starts_with("fx1.native_clap_")));
    assert!(
        score
            .buses
            .iter()
            .any(|bus| bus.name == main && bus.automation.is_empty())
    );

    let mut replaced = restored;
    replaced.presets[0].make_mut().effects[1].chain[0].device =
        EffectType::Plugin("clap:org.opencompose.replacement".into());
    assert!(replaced.validate().iter().any(|finding| {
        finding.code() == "authored.hosted_receiver_changed"
            && finding.severity() == Severity::Warning
    }));
    assert!(
        replaced
            .lower()
            .unwrap()
            .buses
            .iter()
            .all(|bus| bus.automation.is_empty())
    );
    assert!(serialize(&replaced).contains("receiver: \"clap:org.opencompose.cutoff\""));

    assert!(parse(&PINNED_AUX.replace("fx(filter)", "fx1")).is_err());
}

#[test]
fn a_pinned_named_output_waits_for_native_facts_before_comparing_the_receiver() {
    use oc_dsl::address::OutputPortDeclaration;
    use oc_dsl::authored::{
        lowering::ScorePurpose,
        validation::{Capabilities, FindingKind},
    };
    use oc_dsl::error::PlaybackGap;

    let named = parse(&PINNED_AUX.replace(".out(out2).", ".out(room).")).unwrap();
    let unresolved = named.validate();
    assert!(
        unresolved
            .iter()
            .any(|f| matches!(f.kind, FindingKind::OutputFacts { .. }))
    );
    assert!(
        !unresolved
            .iter()
            .any(|f| f.code() == "authored.hosted_receiver_changed")
    );
    assert!(matches!(
        named.lower(),
        Err(LowerError::NotYetPlayable {
            form: PlaybackGap::OutputSelector,
            ..
        })
    ));

    let mut caps = Capabilities::default();
    caps.outputs.insert(
        named.presets[0].id,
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
    assert!(named.validate_with(&caps).is_empty());
    let resolved = named
        .lower_with_capabilities(ScorePurpose::Playback, &caps)
        .unwrap();
    let reference = checked(PINNED_AUX).lower().unwrap();
    assert_eq!(resolved, reference);
}
