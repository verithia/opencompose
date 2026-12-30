//! Compare the clock and marker after every command, including a meter change.
use super::*;
use crate::commands;
use oc_dsl::{ast::BarBeat, authored};

#[test]
fn clock_and_marker_edits_agree_across_surfaces() {
    let header = "@project Dawn\n  tempo: 96\n    @1:1 121\n  time_signature: 4/4";
    let source = format!(
        "@ocp \"0.1.0\"\n{}\n@track Main // keep\n",
        header.replace("121", "115")
    );
    let pos = |bar| BarBeat::new(bar, 1, 0);
    let mut expected = Vec::new();
    for surface in Surface::ALL {
        let dir = tempfile::tempdir().unwrap();
        let (_rig_history, rig) = surface.rig(dir.path(), &source);
        for (step,(action,edit)) in [
            (json!({"kind":"tempo_map","points":[{"position":pos(1),"offset_quarters":0.0,"bpm":121}]}),
             json!({"op":"replace","selector":"header","dsl":header})),
            (json!({"kind":"time_sig_map","points":[{"position":pos(5),"numerator":3,"denominator":4}]}),
             json!({"op":"replace","selector":"header","dsl":format!("{header}\n    @5:1 3/4")})),
            (json!({"kind":"add","name":"Cue","position":pos(5)}),
             json!({"op":"insert","dsl":"@marker Cue @5:1"})),
            (json!({"kind":"move","name":"Cue","position":pos(7)}),
             json!({"op":"replace","selector":"marker(Cue)","dsl":"@marker Cue @7:1"})),
            (json!({"kind":"rename","name":"Cue","new_name":"Exit"}),
             json!({"op":"replace","selector":"marker(Cue)","dsl":"@marker Exit @7:1"})),
            (json!({"kind":"remove","name":"Exit"}),
             json!({"op":"remove","selector":"marker(Exit)"})),
        ].into_iter().enumerate() {
            let revision=rig.revision();
            if matches!(surface,Surface::Desktop) {
                let base=commands::DocumentBase::capture(&rig.state().lock_inner());
                let state=rig.app.state::<AppState>();
                if step<2 {
                    let req=serde_json::from_value(json!({"base":base,"change":action})).unwrap();
                    tauri::async_runtime::block_on(commands::clip_set_clock_map(req,state)).unwrap();
                } else {
                    let req=serde_json::from_value(json!({"base":base,"action":action})).unwrap();
                    tauri::async_runtime::block_on(commands::clip_edit_markers(req,state)).unwrap();
                }
            } else {
                surface.edit(&rig,&format!("clock-{step}"),json!({"op":"batch","selector":"project","changes":[edit]}));
            }
            assert_eq!(rig.revision(),revision+1);
            let text=rig.source();
            assert!(text.contains("@track Main // keep"));
            let project=authored::parse(&text).unwrap();
            assert_eq!(project.markers.len(),usize::from((2..5).contains(&step)));
            let canonical=authored::serialize(&project);
            if expected.len()==step {expected.push(canonical)} else {assert_eq!(canonical,expected[step],"{surface:?} {step}")}
        }
    }
    assert_eq!(expected[1], expected[5]);
}
