//! The same local editing task for the loop and standalone host.
use serde_json::{Value, json};

pub(crate) const WINDOW: &str = "placement(a).pass(2).instrument(voice).range(5:1,7:1)";

pub(crate) fn passage() -> String {
    let mut source = String::from(
        "@ocp \"0.1.0\"\n@project \"Local edits\"\n  tempo: 120\n@preset keys | source: builtin, plugin: \"builtin.open_synth\"\n@clip line | length: 16q\n  - voice | preset: keys\n    @0q [C4 E4] q v=80 // first chord\n",
    );
    for i in 1..128 {
        source.push_str(&format!("    @{i}/16q D4 1/16q v=80\n"));
    }
    source.push_str("    @8q G4 q v=80 // outside\n@track Keys\n  clip: line [1:1 - 5:1], name: a, x2 // repeated\n@track Return\n  clip: line [9:1 - 13:1], name: b // unchanged\n");
    source
}

pub(crate) fn transform(page: &Value) -> Value {
    json!({"op":"transform_notes","selector":WINDOW,"document_start":page["document_start"],
    "expected_revision":page["revision"],"expected_content_epoch":page["content_epoch"],
    "changes":[{"op":"set_pitch","event_id":page["items"][0]["event_id"],"member":1,"pitch":67},
               {"op":"scale_velocity","factor":0.85}]})
}
