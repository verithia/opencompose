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
    C4 q
@clip b
  - lead | preset: keys
    E4 q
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

    doc.tracks[0].placements[0].muted = false;
    let live = doc.lower().unwrap();
    assert_eq!(live.tracks.len(), 2);
    let gain = &live.tracks[0].gain_automation;
    assert_eq!(gain.len(), 1);
    assert_eq!(gain[0].points[0].value.as_f64(), Some(0.5));
    assert!(live.tracks[1].gain_automation.is_empty());

    doc.tracks[0].muted = true;
    assert_eq!(doc.lower().unwrap(), muted);
    doc.tracks[0].muted = false;
    assert_eq!(doc.lower().unwrap(), live);
}

#[test]
fn instrument_and_insert_lanes_do_not_fall_back_to_a_same_named_bus() {
    let source = r#"@preset keys | source: builtin, plugin: "builtin.open_synth"
  effects:
    - amp | gain: factor=1
@clip a
  - x | preset: keys
    C4 q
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

    doc.tracks[0].muted = false;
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
    C4 q
@clip b
  - x | preset: keys
    G4 q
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
        doc.tracks[0].placements[n - 1].muted = false;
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
    C4 q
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
    C4 q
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
