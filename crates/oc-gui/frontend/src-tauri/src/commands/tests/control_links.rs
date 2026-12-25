//! Control-link command: learn one row per target, edit, remove, undo.

use oc_dsl::ast::{AutomationValueMapping, ControlLinkSource, ControlLinkTarget, LinkFormula};

use super::support::{make_track, test_state};
use crate::commands::control_links::{
    add_control_link_target_inner, remove_control_link_target_inner,
    update_control_link_target_inner,
};

fn cc(controller: u8) -> ControlLinkSource {
    ControlLinkSource::MidiCc {
        channel: 1,
        controller,
    }
}

fn target(track: &str, param: &str) -> ControlLinkTarget {
    ControlLinkTarget {
        track: track.into(),
        param: param.into(),
        address: None,
        formula: LinkFormula::Linear,
        amount: None,
        value_mapping: None,
        smoothing_ms: 0,
    }
}

fn state_with_track() -> crate::state::AppStateInner {
    let mut inner = test_state();
    inner.project.tracks.push(make_track("Lead"));
    inner
}

#[test]
fn lane_link_to_bus_preserves_the_value_mapping_when_retuned() {
    let mut inner = test_state();
    inner.project = oc_dsl::parse(
        "@project\n@track Source | instrument: audio/clip\n  effects:\n    - gain: factor=1\n  automation: fx1.factor {1:1=0.4}\n@bus Return\n  routes: [master]\n  effects:\n    - gain: factor=1\n",
    ).unwrap();
    let lane = ControlLinkSource::Lane {
        track: "Source".into(),
        param: "fx1.factor".into(),
    };
    let mut row = target("Return", "fx1.factor");
    row.address = Some(oc_dsl::address::parse_address("bus(Return).fx1.factor").unwrap());
    row.value_mapping = Some(AutomationValueMapping {
        scale: 2.0,
        ..Default::default()
    });
    add_control_link_target_inner(&mut inner, lane.clone(), row.clone()).unwrap();
    update_control_link_target_inner(
        &mut inner,
        lane,
        "Return",
        "fx1.factor",
        LinkFormula::Inverted,
        10,
    )
    .unwrap();
    let parsed = oc_dsl::parse(&inner.dsl_source).unwrap();
    let edited = &parsed.properties.control_links[0].targets[0];
    assert_eq!(edited.value_mapping, row.value_mapping);
    assert_eq!(edited.formula, LinkFormula::Inverted);
    assert_eq!(edited.smoothing_ms, 10);
    assert!(
        add_control_link_target_inner(&mut inner, ControlLinkSource::Macro { index: 1 }, row)
            .is_err()
    );
}

#[test]
fn midi_cc_link_to_bus_round_trips_through_learn_and_remove() {
    let mut inner = test_state();
    inner.project = oc_dsl::parse(
        "@project\n@bus Return\n  routes: [master]\n  effects:\n    - gain: factor=1\n",
    )
    .unwrap();
    let midi = cc(74);
    let mut row = target("Return", "fx1.factor");
    row.address = Some(oc_dsl::address::parse_address("bus(Return).fx1.factor").unwrap());
    row.value_mapping = Some(AutomationValueMapping {
        scale: 2.0,
        ..Default::default()
    });
    add_control_link_target_inner(&mut inner, midi.clone(), row.clone()).unwrap();
    let parsed = oc_dsl::parse(&inner.dsl_source).unwrap();
    oc_dsl::validate(&parsed).unwrap();
    assert_eq!(
        parsed.properties.control_links[0].target("Return", "fx1.factor"),
        Some(&row)
    );
    remove_control_link_target_inner(&mut inner, &midi, "Return", "fx1.factor").unwrap();
    assert!(inner.project.properties.control_links.is_empty());
}

#[test]
fn control_link_creation_refuses_static_effect_settings_before_editing() {
    let mut inner = test_state();
    inner.project = oc_dsl::parse(
        "@project\n@track Lead | instrument: piano/acoustic_grand\n  effects:\n    - limiter\n@bus Return\n  routes: [master]\n  effects:\n    - multiband\n",
    )
    .unwrap();
    let before = inner.project.clone();
    let mut bus = target("Return", "fx1.phase_mode");
    bus.address = Some(oc_dsl::address::parse_address("bus(Return).fx1.phase_mode").unwrap());
    for row in [target("Lead", "fx1.true_peak"), bus] {
        let error = add_control_link_target_inner(&mut inner, cc(74), row).unwrap_err();
        assert!(error.contains("can change latency"), "{error}");
        assert_eq!(inner.project, before);
    }
    add_control_link_target_inner(&mut inner, cc(74), target("Lead", "fx1.lookahead")).unwrap();
    assert_eq!(inner.project.properties.control_links.len(), 1);
}

#[test]
fn named_preset_macro_tracks_the_source_through_preset_rename_and_undo() {
    let mut inner = test_state();
    inner.project = oc_dsl::parse(
        r#"@project
@preset controls
  source: builtin
  plugin: "builtin.open_synth"
  params: {macro.8: 0.6}
@bus Return
  routes: [master]
  effects:
    - gain: factor=1
"#,
    )
    .unwrap();
    let source = ControlLinkSource::PresetMacro {
        preset: "controls".into(),
        index: 8,
    };
    add_control_link_target_inner(&mut inner, source.clone(), target("Return", "fx1.factor"))
        .unwrap();
    crate::commands::rename_preset_inner(&mut inner, "controls", "Rack controls").unwrap();
    let renamed = oc_dsl::parse(&inner.dsl_source).unwrap();
    oc_dsl::validate(&renamed).unwrap();
    assert_eq!(
        renamed.properties.control_links[0].source,
        ControlLinkSource::PresetMacro {
            preset: "Rack controls".into(),
            index: 8
        },
    );
    inner.undo.undo(&mut inner.project).unwrap();
    assert_eq!(inner.project.properties.control_links[0].source, source);
}

#[test]
fn learn_writes_exactly_one_record_per_target() {
    let mut inner = state_with_track();
    add_control_link_target_inner(&mut inner, cc(74), target("Lead", "filter.cutoff")).unwrap();
    // The same target learned again keeps one row and its tuning.
    let mut again = target("Lead", "filter.cutoff");
    again.formula = LinkFormula::Exponential;
    again.smoothing_ms = 8;
    add_control_link_target_inner(&mut inner, cc(74), again).unwrap();
    let links = &inner.project.properties.control_links;
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].name, "cc74");
    assert_eq!(links[0].targets.len(), 1);
    assert_eq!(links[0].targets[0].formula, LinkFormula::Linear);
    assert_eq!(links[0].targets[0].smoothing_ms, 0);
    assert_eq!(
        inner.undo.undo_entries().len(),
        1,
        "re-learning a bound target is a no-op"
    );

    // A second target under the same control is one more row.
    add_control_link_target_inner(&mut inner, cc(74), target("Lead", "output.gain")).unwrap();
    assert_eq!(inner.project.properties.control_links[0].targets.len(), 2);
    // A different control is a different record.
    add_control_link_target_inner(&mut inner, cc(1), target("Lead", "output.gain")).unwrap();
    assert_eq!(inner.project.properties.control_links.len(), 2);
}

#[test]
fn learned_links_serialize_and_undo_as_one_entry() {
    let mut inner = state_with_track();
    add_control_link_target_inner(&mut inner, cc(74), target("Lead", "filter.cutoff")).unwrap();
    assert_eq!(inner.undo.undo_entries().len(), 1);
    assert!(inner.dsl_source.contains("@control_link cc74"));
    assert!(
        inner
            .dsl_source
            .contains("-> track: Lead, param: filter.cutoff, formula: linear")
    );
    // Undo removes the learned link and the DSL with it.
    inner.undo.undo(&mut inner.project).unwrap();
    assert!(inner.project.properties.control_links.is_empty());
}

#[test]
fn update_retunes_one_row_and_rejects_an_unknown_pair() {
    let mut inner = state_with_track();
    add_control_link_target_inner(&mut inner, cc(74), target("Lead", "filter.cutoff")).unwrap();
    update_control_link_target_inner(
        &mut inner,
        cc(74),
        "Lead",
        "filter.cutoff",
        LinkFormula::Logarithmic,
        25,
    )
    .unwrap();
    let row = &inner.project.properties.control_links[0].targets[0];
    assert_eq!(row.formula, LinkFormula::Logarithmic);
    assert_eq!(row.smoothing_ms, 25);

    let error = update_control_link_target_inner(
        &mut inner,
        cc(74),
        "Lead",
        "output.gain",
        LinkFormula::Linear,
        0,
    )
    .expect_err("unknown row");
    assert!(error.contains("output.gain"));

    // A macro source cannot take a raw-MIDI curve, on add or on update.
    add_control_link_target_inner(
        &mut inner,
        ControlLinkSource::Macro { index: 1 },
        target("Lead", "filter.cutoff"),
    )
    .unwrap();
    let error = update_control_link_target_inner(
        &mut inner,
        ControlLinkSource::Macro { index: 1 },
        "Lead",
        "filter.cutoff",
        LinkFormula::MidiUnit,
        0,
    )
    .expect_err("raw MIDI curve on a macro");
    assert!(error.contains("raw MIDI"));
}

#[test]
fn removing_the_last_row_removes_the_link() {
    let mut inner = state_with_track();
    add_control_link_target_inner(&mut inner, cc(74), target("Lead", "filter.cutoff")).unwrap();
    add_control_link_target_inner(&mut inner, cc(74), target("Lead", "output.gain")).unwrap();
    remove_control_link_target_inner(&mut inner, &cc(74), "Lead", "output.gain").unwrap();
    assert_eq!(inner.project.properties.control_links[0].targets.len(), 1);
    remove_control_link_target_inner(&mut inner, &cc(74), "Lead", "filter.cutoff").unwrap();
    assert!(inner.project.properties.control_links.is_empty());
    assert!(inner.dsl_source.find("@control_link").is_none());
}

#[test]
fn rejects_unknown_tracks_and_midi_formulas_on_a_macro() {
    let mut inner = state_with_track();
    let error =
        add_control_link_target_inner(&mut inner, cc(74), target("Nope", "cutoff")).unwrap_err();
    assert!(error.contains("Unknown track"));

    let mut raw_midi = target("Lead", "cutoff");
    raw_midi.formula = LinkFormula::MidiCentered;
    let error =
        add_control_link_target_inner(&mut inner, ControlLinkSource::Macro { index: 1 }, raw_midi)
            .unwrap_err();
    assert!(error.contains("raw MIDI"));
    assert!(inner.project.properties.control_links.is_empty());
}
