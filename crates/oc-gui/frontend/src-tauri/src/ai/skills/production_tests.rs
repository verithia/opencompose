//! Production examples stay executable at the typed tool boundary.

use super::{curriculum, read};
use crate::agent_tools::audio_analysis::CompareArgs;
use crate::tool_registry::arguments::ToolArguments;

fn example(id: &str) -> serde_json::Value {
    let skill = read(id).unwrap();
    let body = skill.body.split("```json\n").nth(1).unwrap();
    serde_json::from_str(body.split("```").next().unwrap()).unwrap()
}

#[test]
fn the_loop_fit_example_uses_a_duration_ratio_without_changing_the_trim() {
    let exercise =
        super::tests::authored_example(&read("fit-loops-with-pitch-and-time").unwrap().body);
    let oc_dsl::authored::ClipContent::Sample(update) = &exercise.document.project.clips[0].content
    else {
        panic!("not a sample")
    };
    assert!(update.source_range.is_none());
    // Four source beats must occupy four destination beats, not the inverse.
    let source_seconds = 4.0 * 60.0 / 100.0;
    let target_seconds = 4.0 * 60.0 / 128.0;
    assert!((source_seconds * update.stretch.unwrap() - target_seconds).abs() < 1e-9);
    assert!(update.warp.is_empty());
    assert!(update.pitch.is_none());
}

#[test]
fn the_drum_warp_example_lowers_source_anchors_to_processed_times() {
    let skill = read("warp-drum-loops-without-flattening-groove").unwrap();
    let exercise = super::tests::authored_example(&skill.body);
    assert!(exercise.document.playback_gap.is_none());
    let markers = &exercise
        .prepared_score()
        .audio_clip(0)
        .unwrap()
        .warp_markers;
    let [bar, end] = markers.as_slice() else {
        panic!("expected two warp markers")
    };
    assert_eq!((bar.source_seconds, bar.target_seconds), (2.08, 2.0));
    assert_eq!((end.source_seconds, end.target_seconds), (4.16, 4.0));
}

#[test]
fn the_diagnosis_example_requests_full_rate_stereo_listening_without_alignment() {
    let args = CompareArgs::decode(&example("diagnose-a-sound"))
        .expect("the taught request matches the production argument schema");
    assert_eq!(args.duration, Some(4.0));
    assert_eq!(args.listen, Some(true));
    assert_eq!(args.listening_only, Some(true));
    assert_eq!(args.channel.as_deref(), Some("stereo"));
    assert_eq!(args.clip_sample_rate, Some(48_000));
    assert_ne!(args.reference, args.candidate);
}

#[test]
fn production_tasks_resolve_to_their_specific_workflows() {
    for (topic, workflow) in [
        ("Sample selection by role", "select-samples-by-role"),
        ("Loop pitch and time", "fit-loops-with-pitch-and-time"),
        ("Sampled drum-kit mapping", "assemble-a-sampled-drum-kit"),
        ("Vocal chop phrasing", "make-vocal-chop-phrases"),
        ("Playable resampling", "resample-a-playable-instrument"),
        (
            "Sample transition arrivals",
            "build-sample-based-transitions",
        ),
        (
            "Printed and live layer mixing",
            "mix-printed-and-live-layers",
        ),
        (
            "Compression recovery listening",
            "hear-compression-and-recovery",
        ),
        (
            "Production control translation",
            "translate-a-production-technique",
        ),
        ("Techno kick rumble", "build-a-techno-rumble"),
        ("Audible sound diagnosis", "diagnose-a-sound"),
        (
            "Complete arrangement review",
            "review-a-complete-arrangement",
        ),
        (
            "Pad-map intersection before drum processing",
            "verify-sample-trigger-and-source-state",
        ),
        ("Silent parent path diagnosis", "route-groups-and-returns"),
        (
            "Accumulated repeat drift and recovery",
            "fit-loops-with-pitch-and-time",
        ),
    ] {
        let exercise = curriculum::read_topic(topic).unwrap();
        assert_eq!(exercise.title, topic);
        assert!(exercise.body.contains(&format!("id `{workflow}`")));
        let skill = read(workflow).expect("the recommended workflow is bundled");
        assert_eq!(skill.id, workflow);
    }
}

#[test]
fn every_skill_a_body_tells_the_model_to_read_is_bundled() {
    let ids: Vec<&str> = super::BUNDLED.iter().map(|(id, _)| *id).collect();
    let mut checked = 0;
    for (owner, _) in super::BUNDLED {
        let body = read(owner).unwrap().body;
        let words: Vec<&str> = body
            .split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '-'))
            .filter(|word| !word.is_empty())
            .collect();
        for pair in words.windows(2) {
            let [verb, target] = pair else { continue };
            // A hyphenated word after "read" is a skill id; plain words are prose.
            if verb.eq_ignore_ascii_case("read") && super::valid_id(target) && target.contains('-')
            {
                assert!(
                    ids.contains(target),
                    "{owner} refers to unknown skill {target}"
                );
                checked += 1;
            }
        }
    }
    assert!(checked > 40, "only {checked} references were found");
}

#[test]
fn detector_routes_target_a_real_device_input() {
    let skill = read("route-groups-and-returns").unwrap();
    let exercise = super::tests::authored_example(&skill.body);
    assert!(
        exercise.document.playback_gap.is_none(),
        "{:?}",
        exercise.document.playback_gap
    );
    let unsupported = exercise.source.replace("bass.fx(duck)", "bass.fx(absent)");
    assert!(crate::state::clip_document::Candidate::parse(unsupported).is_err());
}

#[test]
fn every_bundled_clip_exercise_is_a_complete_document() {
    let mut count = 0;
    for entry in super::list() {
        let body = read(&entry.id).unwrap().body;
        for (_, rest) in body.match_indices("```ocp\n").map(|(i, _)| (i, &body[i..])) {
            super::tests::authored_example(rest);
            count += 1;
        }
    }
    assert!(count >= 8);
}

#[test]
fn kit_pad_hits_and_named_outputs_are_different_operations() {
    let kit = read("assemble-a-sampled-drum-kit").unwrap();
    let main = super::tests::authored_example(&kit.body);
    assert!(main.document.playback_gap.is_none());
    let split = main
        .source
        .replace("@track", "  - drums.kick | routes: [master]\n@track");
    let exercise = crate::state::clip_document::Candidate::parse(split).unwrap();
    assert_eq!(
        exercise.document.playback_gap.unwrap().code,
        "not_yet_playable"
    );
}

#[test]
fn a_missing_send_destination_reports_the_original_location() {
    let skill = read("write-mix-automation").unwrap();
    let source = super::tests::authored_example(&skill.body).source;
    let invalid = source.replace("routes: [room]", "routes: [unknown]");
    let refusal = crate::state::clip_document::Candidate::parse(invalid.clone()).unwrap_err();
    let span = refusal.span.unwrap();
    assert!(invalid[span.start()..span.end()].contains("unknown"));
}

#[test]
fn the_routing_example_keeps_the_kick_out_of_the_bass_sum() {
    use crate::state::clip_document::Candidate;
    use oc_device_schema::{PortKind, find_device};
    use oc_dsl::{address::RouteEntry, authored::lowering::instance_key};

    let exercise = super::tests::authored_example(&read("route-groups-and-returns").unwrap().body);
    let score = exercise.prepared_score();
    let bus = |name: &str| score.buses.iter().find(|b| b.name == name).unwrap();
    let mix = |name: &str| {
        let prefix = format!("{}@", instance_key("groove", name));
        &score
            .tracks
            .iter()
            .find(|t| t.name.starts_with(&prefix))
            .unwrap()
            .mix
    };
    let duck = &bus("bass").effects[0];
    assert_eq!(duck.label.as_deref(), Some("duck"));
    let device = find_device(duck.effect_type.device_id().unwrap()).unwrap();
    for kind in [PortKind::Audio, PortKind::Control] {
        assert!(
            device
                .ports
                .iter()
                .any(|port| port.kind == kind && !port.sums)
        );
    }

    let kick = mix("kick");
    let [direct, key] = kick.sends.as_slice() else {
        panic!("expected only a master feed and a detector send")
    };
    assert_eq!(
        bus(&direct.target).route_entries,
        [RouteEntry::plain_name("master")]
    );
    assert_eq!(duck.sidechain_source.as_ref(), Some(&key.target));
    let sink = kick.output.as_deref().unwrap();
    assert!(bus(sink).mute);
    assert_eq!(
        bus(&key.target).route_entries,
        [RouteEntry::plain_name(sink)]
    );
    assert_eq!(mix("bass").sends.len(), 1);
    assert_eq!(mix("bass").sends[0].target, "bass");

    let invalid = exercise.source.replace("sidechain1", "sidechain2");
    assert_eq!(
        Candidate::parse(invalid).unwrap_err().code,
        "authored.sidechain_input"
    );
    let control = format!(
        "{}\n@control_source env | from: clip(groove).kick.out(main)\n",
        exercise.source
    );
    let document = Candidate::parse(control).unwrap().document;
    let gap = document.playback_gap.unwrap();
    assert_eq!(gap.form.as_deref(), Some("ClipControlTap"));
}
