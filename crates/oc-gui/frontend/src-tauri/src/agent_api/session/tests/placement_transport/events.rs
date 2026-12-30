//! Typed edits use the public transform when it exposes the operation.
//! Other gestures compare the desktop command to a scoped DSL replacement.
use super::*;
use crate::{
    commands::{self, DocumentBase},
    state::clip_document::{Candidate, Issue},
};
use oc_dsl::authored::{self, ClipContent, Project};

const NOTES: &str = r#"@ocp "0.1.0"
// Phrase
@preset p | source: builtin, plugin: "builtin.open_synth"
@clip line | length: 4q
  - voice | preset: p
    @0q [C4 E4 G4] q v=80 ch=7
    @1q cc1 32 // controller
    @2q D4 q
@track Keys
  clip: line [0q - 4q], name: a // first use
  clip: line [4q - 8q], name: b
"#;

const POINTS: &str = r#"@ocp "0.1.0"
// Envelope
@master | vol: -1dB
@clip sweep | automation: master.vol, length: 4q
  @0q -12dB bezier=bezier(0.25, 0.1, 0.75, 0.9) // opening
  @2q -6dB curve=smooth tension=0.5 // middle
  @3q -4dB
@track Controls
  clip: sweep [0q - 4q], name: a // first use
  clip: sweep [4q - 8q], name: b
"#;

fn project(rig: &Rig) -> Project {
    rig.state()
        .lock_inner()
        .authored
        .as_ref()
        .unwrap()
        .project
        .clone()
}

fn note_command(rig: &Rig, base: DocumentBase, change: Value) -> std::result::Result<Value, Issue> {
    let project = project(rig);
    let clip = &project.clips[0];
    let ClipContent::Instrument(body) = &clip.content else {
        panic!("expected instrument clip");
    };
    let request = serde_json::from_value(json!({
        "clip_id":clip.id, "instrument_id":body.instruments[0].id,
        "scope":"definition", "change":change
    }))
    .unwrap();
    tauri::async_runtime::block_on(commands::clip_notes(
        rig.app.state::<AppState>(),
        base,
        request,
    ))
    .map(|reply| json!(reply))
}

fn point_command(
    rig: &Rig,
    base: DocumentBase,
    change: Value,
) -> std::result::Result<Value, Issue> {
    let request = serde_json::from_value(json!({
        "base":base, "clip_id":project(rig).clips[0].id, "scope":"definition", "change":change
    }))
    .unwrap();
    tauri::async_runtime::block_on(commands::clip_automation_points(
        request,
        rig.app.state::<AppState>(),
    ))
    .map(|reply| json!(reply))
}

fn replace_clip(surface: Surface, rig: &Rig, id: &str, selector: &str, source: &str) {
    let clip = source
        .split_once("@clip")
        .unwrap()
        .1
        .split_once("@track")
        .unwrap()
        .0;
    let reply = surface.edit(
        rig,
        id,
        json!({
            "op":"batch", "selector":"project", "changes":[{
                "op":"replace", "selector":selector, "dsl":format!("@clip{clip}")
            }]
        }),
    );
    assert_eq!(reply["declaration_count"], 1, "{surface:?} {id} {reply}");
}

fn transform(surface: Surface, rig: &Rig, id: &str, op: &str, selector: &str, change: Value) {
    let reply = surface.edit(
        rig,
        id,
        json!({"op":op, "selector":selector, "changes":[change]}),
    );
    let count = match op {
        "transform_notes" => "changed_events",
        "transform_points" => "changed_points",
        _ => unreachable!(),
    };
    assert_eq!(reply["transform"][count], 1, "{surface:?} {id} {reply}");
}

fn stamps(rig: &Rig) -> (u64, u64, u64) {
    let inner = rig.state().lock_inner();
    (inner.document_start, inner.revision, inner.content_epoch)
}

fn assert_refused(surface: Surface, rig: &Rig, id: &str, mut args: Value, code: &str) {
    let before = rig.source();
    let (start, revision, epoch) = stamps(rig);
    args["document_start"] = json!(start);
    args["expected_revision"] = json!(revision);
    if args.get("expected_content_epoch").is_none() {
        args["expected_content_epoch"] = json!(epoch);
    }
    match surface {
        Surface::Standalone | Surface::Attached => {
            let reply = rig.call(id, "edit", args);
            assert_eq!(reply["ok"], false, "{surface:?} {reply}");
            assert_eq!(reply["tool_code"], code, "{surface:?} {reply}");
        }
        Surface::Panel => {
            let reply =
                crate::agent_tools::clips::dispatch(rig.state(), ToolId::ClipEdit, &args, "agent")
                    .unwrap();
            assert_eq!(reply["ok"], false, "{surface:?} {reply}");
            assert_eq!(reply["code"], code, "{surface:?} {reply}");
        }
        Surface::Desktop => unreachable!(),
    }
    assert_eq!(rig.source(), before);
    assert_eq!(stamps(rig), (start, revision, epoch));
}

fn assert_edit(rig: &Rig, expected: &str, initial: (u64, u64, u64), steps: u64) {
    let current = stamps(rig);
    assert_eq!(current.0, initial.0);
    assert_eq!(current.1, initial.1 + steps);
    assert!(current.2 > initial.2);
    let source = rig.source();
    assert_eq!(
        source.split_once("@clip").unwrap().0,
        expected.split_once("@clip").unwrap().0
    );
    assert_eq!(
        source.split_once("@track").unwrap().1,
        expected.split_once("@track").unwrap().1
    );
    let comments = |text: &str| {
        text.lines()
            .filter_map(|line| line.split_once("//").map(|(_, tail)| tail.to_owned()))
            .collect::<Vec<_>>()
    };
    assert_eq!(comments(&source), comments(expected), "{source}");
    if expected.contains("automation:") {
        let candidate = Candidate::parse(expected.to_owned()).unwrap();
        let inner = rig.state().lock_inner();
        assert!(inner.authored.as_ref().unwrap().playback_gap.is_none());
        assert_eq!(
            inner.project.master.as_ref().unwrap().gain_automation,
            candidate
                .prepared_score()
                .master
                .as_ref()
                .unwrap()
                .gain_automation
        );
    }
    let expected = authored::serialize(&authored::parse(expected).unwrap());
    assert_eq!(authored::serialize(&project(rig)), expected);
    assert_eq!(
        authored::serialize(&authored::parse(&source).unwrap()),
        expected
    );
}

#[test]
fn note_channel_reset_and_whole_event_insert_update_delete_agree_across_surfaces() {
    for surface in Surface::ALL {
        let dir = tempfile::tempdir().unwrap();
        let (_rig_history, rig) = surface.rig(dir.path(), NOTES);
        let original = stamps(&rig);
        let original_base = DocumentBase::capture(&rig.state().lock_inner());
        let mut expected = NOTES.to_owned();
        let id = |slot: usize| {
            let project = project(&rig);
            let ClipContent::Instrument(body) = &project.clips[0].content else {
                panic!("expected instrument clip");
            };
            body.instruments[0].events[slot].id
        };
        let chord = id(0);
        let steps = [
            (
                json!({"action":"channel","channel":16}),
                "preset: p\n",
                "preset: p, ch: 16\n",
            ),
            (
                json!({"action":"channel","channel":null}),
                "preset: p, ch: 16\n",
                "preset: p\n",
            ),
            (
                json!({"action":"insert","pitch":71,"start":"3q","duration":"1/2q","velocity":127}),
                "    @2q D4 q\n",
                "    @2q D4 q\n    @3q B4 1/2q v=127\n",
            ),
            (
                json!({"action":"update","event_id":chord,"member":1,"pitch":65}),
                "C4 E4 G4",
                "C4 F4 G4",
            ),
            (
                json!({"action":"delete","event_id":chord}),
                "    @0q [C4 F4 G4] q v=80 ch=7\n",
                "",
            ),
        ];
        for (index, (mut change, from, to)) in steps.into_iter().enumerate() {
            let request = format!("note-{index}");
            expected = expected.replace(from, to);
            if index >= 3 {
                change["event_id"] = json!(id(0));
            }
            if matches!(surface, Surface::Desktop) {
                let base = DocumentBase::capture(&rig.state().lock_inner());
                let reply = note_command(&rig, base, change).unwrap();
                if index == 4 {
                    assert_eq!(reply["retired_event_slots"], json!([0]));
                }
            } else if index == 3 {
                transform(
                    surface,
                    &rig,
                    &request,
                    "transform_notes",
                    "clip(line).instrument(voice)",
                    json!({"op":"set_pitch","event_id":id(0),"member":1,"pitch":65}),
                );
            } else {
                replace_clip(surface, &rig, &request, "clip(line)", &expected);
            }
            assert_edit(&rig, &expected, original, index as u64 + 1);
        }
        if matches!(surface, Surface::Desktop) {
            let change = json!({"action":"channel","channel":7});
            let error = note_command(&rig, original_base, change).unwrap_err();
            assert_eq!(error.code, "clip.stale");
            assert_edit(&rig, &expected, original, 5);
        } else {
            assert_refused(
                surface,
                &rig,
                "stale-notes",
                json!({
                    "op":"transform_notes", "selector":"clip(line).instrument(voice)",
                    "expected_content_epoch":original.2,
                    "changes":[{"op":"set_pitch","event_id":id(1),"member":0,"pitch":62}]
                }),
                "clip.stale",
            );
        }
    }
}

#[test]
fn note_member_batch_uses_original_member_slots_and_keeps_the_other_members() {
    for surface in Surface::ALL {
        let dir = tempfile::tempdir().unwrap();
        let (_rig_history, rig) = surface.rig(dir.path(), NOTES);
        let original = stamps(&rig);
        let project = project(&rig);
        let ClipContent::Instrument(body) = &project.clips[0].content else {
            panic!("expected instrument clip");
        };
        let chord = body.instruments[0].events[0].id;
        let before = "    @0q [C4 E4 G4] q v=80 ch=7\n";
        let after = "    @0q E4 q v=80 ch=7\n    @1/2q A4 1/2q v=81 ch=7\n";
        let expected = NOTES
            .replace(before, after)
            .replace("    @2q D4 q\n", "    @2q D4 q\n    @3q B4 q v=1\n");
        if matches!(surface, Surface::Desktop) {
            let base = DocumentBase::capture(&rig.state().lock_inner());
            let insert =
                json!({"action":"insert","pitch":71,"start":"3q","duration":"1q","velocity":1});
            for (bad, code) in [
                (
                    json!({"action":"insert","pitch":60,"pad":"tap","start":"3q","duration":"1q","velocity":1}),
                    "clip.target",
                ),
                (
                    json!({"action":"insert","pitch":60,"start":"3q","duration":"0q","velocity":1}),
                    "clip.duration",
                ),
                (
                    json!({"action":"insert","pitch":60,"start":"3q","duration":"1q","velocity":0}),
                    "clip.velocity",
                ),
                (
                    json!({"action":"insert","pitch":60,"start":"3q","duration":"1q","velocity":128}),
                    "clip.velocity",
                ),
                (
                    json!({"action":"update","event_id":chord,"member":0,"pad":"tap"}),
                    "clip.target",
                ),
                (
                    json!({"action":"delete","event_id":chord,"member":3}),
                    "clip.target",
                ),
            ] {
                let error = note_command(
                    &rig,
                    base,
                    json!({"action":"batch","changes":[insert.clone(),bad]}),
                )
                .unwrap_err();
                assert_eq!(error.code, code, "{error:?}");
                assert_eq!(stamps(&rig), original);
                assert_eq!(rig.source(), NOTES);
            }
            let reply = note_command(&rig, base, json!({"action":"batch","changes":[
                {"action":"delete","event_id":chord,"member":0},
                {"action":"update","event_id":chord,"member":2,"pitch":69,"start":"1/2q","duration":"1/2q","velocity":81},
                insert
            ]})).unwrap();
            assert!(reply.get("retired_event_slots").is_none(), "{reply}");
        } else {
            assert_refused(
                surface,
                &rig,
                "bad-member",
                json!({
                    "op":"transform_notes","selector":"clip(line).instrument(voice)",
                    "changes":[{"op":"set_pitch","event_id":chord,"member":3,"pitch":69}]
                }),
                "clip.target",
            );
            replace_clip(surface, &rig, "member-batch", "clip(line)", &expected);
        }
        assert_edit(&rig, &expected, original, 1);
        let mut inner = rig.state().lock_inner();
        assert_eq!(inner.undo.applied_level(), 1);
        let edited = inner.dsl_source.clone();
        inner.undo_step().unwrap();
        assert_eq!(inner.dsl_source, NOTES);
        inner.redo_step().unwrap();
        assert_eq!(inner.dsl_source, edited);
    }
}

#[test]
fn automation_point_insert_typed_update_and_delete_preserve_neighboring_curves() {
    for surface in Surface::ALL {
        let dir = tempfile::tempdir().unwrap();
        let (_rig_history, rig) = surface.rig(dir.path(), POINTS);
        let original = stamps(&rig);
        let point = || {
            let project = project(&rig);
            let ClipContent::Automation(lane) = &project.clips[0].content else {
                panic!("expected automation clip");
            };
            lane.points[1].id
        };
        let bad_id = u64::MAX;
        if matches!(surface, Surface::Desktop) {
            let base = DocumentBase::capture(&rig.state().lock_inner());
            for (change, code) in [
                (json!({"action":"delete","point_id":bad_id}), "clip.target"),
                (
                    json!({"action":"update","point_id":point(),"value":authored::parse_automation_value("1Hz").unwrap()}),
                    "authored.invalid_value",
                ),
            ] {
                assert_eq!(point_command(&rig, base, change).unwrap_err().code, code);
            }
            assert_eq!(rig.source(), POINTS);
            assert_eq!(stamps(&rig), original);
        } else {
            for (id, change, code) in [
                (
                    "missing-point",
                    json!({"op":"delete","point_id":bad_id}),
                    "clip.target",
                ),
                (
                    "wrong-unit",
                    json!({"op":"set_value","point_id":point(),"value":"1Hz"}),
                    "authored.invalid_value",
                ),
            ] {
                assert_refused(
                    surface,
                    &rig,
                    id,
                    json!({
                        "op":"transform_points","selector":"clip(sweep)","changes":[change]
                    }),
                    code,
                );
            }
        }
        let mut expected = POINTS.to_owned();
        for (index, (desktop, agent, from, to)) in [
            (
                json!({"action":"insert","position":"1q","value":{"Level":{"Db":-9}}}),
                json!({"op":"insert","position":"1q","value":"-9dB"}),
                "  @2q",
                "  @1q -9dB\n  @2q",
            ),
            (
                json!({"action":"update","value":{"Level":{"Db":-10}}}),
                json!({"op":"set_value","value":"-10dB"}),
                "@1q -9dB",
                "@1q -10dB",
            ),
            (
                json!({"action":"delete"}),
                json!({"op":"delete"}),
                "  @1q -10dB\n",
                "",
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let (mut desktop, mut agent) = (desktop, agent);
            if index > 0 {
                desktop["point_id"] = json!(point());
                agent["point_id"] = json!(point());
            }
            if matches!(surface, Surface::Desktop) {
                let base = DocumentBase::capture(&rig.state().lock_inner());
                point_command(&rig, base, desktop).unwrap();
            } else {
                transform(
                    surface,
                    &rig,
                    &format!("point-{index}"),
                    "transform_points",
                    "clip(sweep)",
                    agent,
                );
            }
            expected = expected.replace(from, to);
            assert_edit(&rig, &expected, original, index as u64 + 1);
        }
        assert_eq!(rig.source(), POINTS, "{surface:?}");
    }
}

#[test]
fn automation_moved_point_and_explicit_shapes_match_scoped_source_edits() {
    for surface in Surface::ALL {
        let dir = tempfile::tempdir().unwrap();
        let (_rig_history, rig) = surface.rig(dir.path(), POINTS);
        let original = stamps(&rig);
        let mut expected = POINTS.to_owned();
        let position = "@2q";
        let moved = "@3/2q";
        let middle = "curve=smooth tension=0.5";
        let steps = [
            (json!({"position":"3/2q"}), position, moved),
            (json!({"shape":{"curve":"stairs"}}), middle, "curve=stairs"),
            (
                json!({"shape":{"curve":"exponential","curvature":2}}),
                "curve=stairs",
                "curve=exponential curvature=2",
            ),
            (
                json!({"shape":{"curve":"smooth","tension":0.75}}),
                "curve=exponential curvature=2",
                "curve=smooth tension=0.75",
            ),
            (
                json!({"shape":{"curve":null,"bezier":[0.2,0.15,0.8,0.85]}}),
                "curve=smooth tension=0.75",
                "bezier=bezier(0.2, 0.15, 0.8, 0.85)",
            ),
            (
                json!({"shape":{"curve":null}}),
                " bezier=bezier(0.2, 0.15, 0.8, 0.85)",
                "",
            ),
        ];
        for (index, (mut change, from, to)) in steps.into_iter().enumerate() {
            expected = expected.replace(from, to);
            if matches!(surface, Surface::Desktop) {
                let project = project(&rig);
                let ClipContent::Automation(lane) = &project.clips[0].content else {
                    panic!("expected automation clip");
                };
                change["action"] = json!("update");
                change["point_id"] = json!(lane.points[1].id);
                let base = DocumentBase::capture(&rig.state().lock_inner());
                point_command(&rig, base, change).unwrap();
            } else {
                replace_clip(
                    surface,
                    &rig,
                    &format!("shape-{index}"),
                    "clip(sweep)",
                    &expected,
                );
            }
            assert_edit(&rig, &expected, original, index as u64 + 1);
            assert!(
                rig.source()
                    .contains("bezier=bezier(0.25, 0.1, 0.75, 0.9) // opening")
            );
        }
    }
}
