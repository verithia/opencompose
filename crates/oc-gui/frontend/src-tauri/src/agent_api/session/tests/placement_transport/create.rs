//! Compare definition creation and placement as a single authored edit.
use super::*;
use oc_dsl::{
    address::{Address, MasterControl},
    authored::{ClipContent, DeviceKind, Level, PlacedContent, PresetSource, Project},
    position::Position,
    timing::ProjectClock,
    units::Rational,
};

const SOURCE: &str = r#"@ocp "0.1.0"
@project "Create"
  tempo: 120
    @2:1 60
  time_signature: 4/4
    @2:1 7/8
@preset Voice | source: builtin, plugin: "builtin.open_synth"
@clip melody | length: 2q
  - voice | preset: Voice
    @0 C4 q // Melody note
@track Lead
  clip: melody [0 - 2]
"#;

const LEAD_WITH_BLANK: &str = r#"@track Lead
  clip: melody [0 - 2]
  clip: "MIDI Clip" [4.5 - 8]"#;

fn canonical(project: &Project) -> String {
    let properties = project.properties();
    let mut normalized = project.clone();
    for track in &mut normalized.tracks {
        for placement in &mut track.make_mut().placements {
            let normalize = |point: &Position| {
                Position::from_quarters(point.resolve_musical_exact(Some(&properties)).unwrap())
            };
            placement.pass.start = normalize(&placement.pass.start);
            placement.pass.end = normalize(&placement.pass.end);
        }
    }
    oc_dsl::authored::serialize(&normalized)
}

fn creation_trace(surface: Surface) -> Vec<String> {
    let dir = tempfile::tempdir().unwrap();
    let (_rig_history, rig) = surface.rig(dir.path(), SOURCE);
    let original = rig
        .state()
        .lock_inner()
        .authored
        .as_ref()
        .unwrap()
        .project
        .clone();
    let lead = original.tracks[0].id;
    let melody = original.clips[0].id;
    let target = Address::MasterMix {
        control: MasterControl::Vol,
    };
    let start = ["2:2", "9q", "1/3q", "2:3"];
    let expected_windows = [
        ((9, 2), (8, 1)),
        ((9, 1), (11, 1)),
        ((1, 3), (13, 3)),
        ((5, 1), (13, 2)),
    ];
    let expected_seconds = [(2.5, 6.0), (7.0, 9.0), (1.0 / 6.0, 7.0 / 3.0), (3.0, 4.5)];
    let edits = [
        (
            "blank",
            json!({"kind":"blank"}),
            json!([
                {"op":"replace","selector":"track(Lead)","dsl":LEAD_WITH_BLANK},
                {"op":"insert","dsl":"@clip \"MIDI Clip\" | length: 3.5q"}
            ]),
            (0, 1, 1),
            (1, 2, 1),
        ),
        (
            "reuse",
            json!({"kind":"reuse","clip_id":melody}),
            json!([{"op":"replace","selector":"track(Lead)","dsl":format!("{LEAD_WITH_BLANK}\n  clip: melody [9 - 11]")}]),
            (0, 2, 0),
            (1, 2, 1),
        ),
        (
            "instrument",
            json!({"kind":"instrument","source":{"kind":"synth"}}),
            json!([{"op":"insert","dsl":r#"@preset OpenSynth | source: builtin, plugin: "builtin.open_synth"
@clip "MIDI Clip 2" | length: 4q
  - OpenSynth | preset: OpenSynth
@track Track
  clip: "MIDI Clip 2" [1/3q - 13/3q]"#}]),
            (1, 0, 2),
            (2, 3, 2),
        ),
        (
            "automation",
            json!({"kind":"automation","target":target,"value":{"Level":{"Db":-6.0}}}),
            json!([{"op":"insert","dsl":r#"@master
@clip Automation | automation: master.vol, hold, length: 1.5q
  @0 -6dB
@track "Track 2"
  clip: Automation [5 - 6.5]"#}]),
            (2, 0, 3),
            (3, 4, 2),
        ),
    ];
    let mut trace = Vec::new();
    let mut previous_ids = vec![original.tracks[0].placements[0].id];
    for (index, (name, source, changes, (row, slot, clip), counts)) in edits.into_iter().enumerate()
    {
        let revision = rig.revision();
        let undo = rig.state().lock_inner().undo.applied_level();
        let reply = if matches!(surface, Surface::Desktop) {
            let base = crate::commands::DocumentBase::capture(&rig.state().lock_inner());
            let request = serde_json::from_value(json!({
                "base":base,"track_id":(row == 0).then_some(lead),"start":start[index],
                "duration":(name == "automation").then_some("3/2q"),"source":source
            }))
            .unwrap();
            let reply = tauri::async_runtime::block_on(crate::commands::clip_create(
                request,
                rig.app.state::<AppState>(),
            ))
            .unwrap();
            Some(json!(reply))
        } else {
            surface.edit(
                &rig,
                name,
                json!({"op":"batch","selector":"project","changes":changes}),
            );
            None
        };
        assert_eq!(rig.revision(), revision + 1, "{surface:?} {name}");
        assert!(
            rig.source()
                .starts_with(SOURCE.split_once("@track").unwrap().0)
        );
        let inner = rig.state().lock_inner();
        assert_eq!(inner.undo.applied_level(), undo + 1, "{surface:?} {name}");
        let document = inner.authored.as_ref().unwrap();
        assert!(document.playback_gap.is_none(), "{surface:?} {name}");
        let project = &document.project;
        assert_eq!(project.clock, original.clock);
        assert_eq!(
            (
                project.tracks.len(),
                project.clips.len(),
                project.presets.len()
            ),
            counts
        );
        assert_eq!(project.tracks[0].id, lead);
        assert_eq!(project.clips[0], original.clips[0]);
        assert_eq!(project.presets[0], original.presets[0]);
        let track = &project.tracks[row];
        let placement = &track.placements[slot];
        let definition = &project.clips[clip];
        let PlacedContent::Shared(reference) = &placement.content else {
            panic!("expected a reusable clip definition");
        };
        assert_eq!(reference.name, definition.name);
        assert_eq!(reference.id, Some(definition.id));
        let mut current_ids = project
            .tracks
            .iter()
            .flat_map(|row| &row.placements)
            .map(|entry| entry.id);
        assert!(
            current_ids
                .by_ref()
                .take(previous_ids.len())
                .eq(previous_ids.iter().copied())
        );
        assert_eq!(current_ids.next(), Some(placement.id));
        assert_eq!(current_ids.next(), None);
        previous_ids.push(placement.id);
        if let Some(reply) = reply {
            assert_eq!(reply["track_id"], json!(track.id));
            assert_eq!(reply["placement_id"], json!(placement.id));
        }
        let (begin, end) = project.placement_window(placement).unwrap();
        let ((begin_num, begin_den), (end_num, end_den)) = expected_windows[index];
        assert_eq!(begin, Rational::new(begin_num, begin_den).unwrap());
        assert_eq!(end, Rational::new(end_num, end_den).unwrap());
        let clock = ProjectClock::new(&project.properties()).unwrap();
        let (start_seconds, end_seconds) = expected_seconds[index];
        assert!((clock.seconds_at_quarter(begin.to_f64()).unwrap() - start_seconds).abs() < 1e-9);
        assert!((clock.seconds_at_quarter(end.to_f64()).unwrap() - end_seconds).abs() < 1e-9);
        assert_eq!(
            definition.authored_length,
            Some(end.checked_sub(begin).unwrap())
        );
        match name {
            "blank" => {
                let ClipContent::Instrument(score) = &definition.content else {
                    panic!("expected empty MIDI content");
                };
                assert!(score.instruments.is_empty() && score.outputs.is_empty());
            }
            "reuse" => assert_eq!(definition.id, melody),
            "instrument" => {
                let ClipContent::Instrument(score) = &definition.content else {
                    panic!("expected instrument content");
                };
                let [part] = score.instruments.as_slice() else {
                    panic!("expected one instrument");
                };
                let preset = &project.presets[1];
                assert_eq!(part.preset, preset.name);
                assert!(part.events.is_empty());
                assert!(matches!(&preset.source, PresetSource::Device {
                    kind: DeviceKind::Builtin, plugin: Some(id), ..
                } if id == oc_synth::synth::PLUGIN_ID));
            }
            "automation" => {
                assert!(project.master.is_some());
                let ClipContent::Automation(lane) = &definition.content else {
                    panic!("expected automation content");
                };
                assert_eq!(lane.target, target);
                assert!(lane.hold);
                let [point] = lane.points.as_slice() else {
                    panic!("expected an initial point");
                };
                assert_eq!(
                    point.position,
                    Some(Position::from_quarters(Rational::zero()))
                );
                assert_eq!(point.value, oc_dsl::authored::Value::Level(Level::Db(-6.0)));
            }
            _ => unreachable!(),
        }
        trace.push(canonical(project));
    }
    trace
}

#[test]
fn blank_reused_instrument_and_automation_clips_create_matching_definitions_and_placements() {
    let expected = creation_trace(Surface::Standalone);
    for surface in [Surface::Attached, Surface::Panel, Surface::Desktop] {
        assert_eq!(creation_trace(surface), expected, "{surface:?}");
    }
}
