//! The single-validation edit path against the complete reference path:
//! the same candidate for accepted edits, and the same refusal, in the same
//! precedence, for rejected ones.

use super::edit_cost::{self, Kind};
use crate::commands::clip_operation::ClipOperation;
use crate::state::clip_document::{Candidate, Issue, PlaybackGap, placement::Reference};
use oc_dsl::{
    ast,
    authored::{self, LengthSpellings},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

#[derive(Debug, PartialEq)]
enum Outcome {
    Accepted(Box<Accepted>),
    Refused(Value),
}

#[derive(Debug, PartialEq)]
struct Accepted {
    source: String,
    warnings: Value,
    project: authored::Project,
    identity_high_water: u64,
    spellings: LengthSpellings,
    gap: Option<PlaybackGap>,
    dormant: Vec<authored::ClipId>,
    digest: Option<[u8; 32]>,
    score: ast::Project,
}

fn outcome(result: Result<Candidate, Issue>) -> Outcome {
    match result {
        Ok(c) => {
            let warnings = serde_json::to_value(&c.warnings).unwrap();
            let c = c.into_prepared().unwrap();
            Outcome::Accepted(Box::new(Accepted {
                warnings,
                identity_high_water: c.document.project.identity_high_water,
                spellings: c.document.project.length_spellings.clone(),
                // Only complete writes cache a whole-text digest. Compute the
                // reference stamp here for owner-only edits as well.
                digest: Some(c.document.canonical_digest.unwrap_or_else(|| {
                    Sha256::digest(authored::serialize(&c.document.project)).into()
                })),
                project: c.document.project,
                gap: c.document.playback_gap,
                dormant: c.document.dormant_hosted_automation,
                source: c.source.into_inner(),
                score: c.score,
            }))
        }
        Err(issue) => Outcome::Refused(serde_json::to_value(issue).unwrap()),
    }
}

// Comments and spacing keep the splice distinct from the canonical text.
// The clip shorter than its content adds a warning with a span.
const SONG: &str = r#"@preset keys | source: builtin, plugin: "builtin.open_synth" // keys
@preset spare | source: builtin
@clip line
  - voice | preset: keys
    @1 C4 h
@clip blip | length: 1/64q
  - voice | preset: keys
    @0 C5 q
@clip fade | automation: clip(line).voice.mix.vol
  @0 50%
  @2 25%
@clip take | sample: "take.wav"

@track row // first row
  clip: line [0 - 4], name: first
  clip: line [4 - 8], name: second
@clip pad
  - voice | preset: keys
    @0 G3 w
@track pads
  clip: pad [0 - 4], name: pad_a
  clip: pad [4 - 8], name: pad_b
@track other
  clip: blip [0 - 1/64q], name: tiny
@track lanes
  clip: fade [0 - 4], name: lane
@track more_lanes
  clip: fade [8 - 12], name: late_lane
@track audio
  clip: take [0 - 8], offset: 1s, name: audio
"#;

fn placement(project: &authored::Project, name: &str) -> (u64, u64) {
    let (track, placement, _) = edit_cost::named(project, name);
    (track, placement)
}

fn operations(project: &authored::Project, revision: u64) -> Vec<Value> {
    let track = |name: &str| {
        project
            .tracks
            .iter()
            .find(|row| row.name == name)
            .unwrap()
            .id
            .0
    };
    let (row, first) = placement(project, "first");
    let (_, second) = placement(project, "second");
    let (_, lane) = placement(project, "lane");
    let (_, late_lane) = placement(project, "late_lane");
    let (_, audio) = placement(project, "audio");
    let (_, pad) = placement(project, "pad_b");
    let op = |mut args: Value| {
        args["expected_revision"] = json!(revision);
        args
    };
    vec![
        // Accepted.
        op(json!({"action":"move","placement_id":first,"track_id":track("other"),"start":"5:1"})),
        op(json!({"action":"move","placement_id":second,"track_id":row,"start":"3:1"})),
        op(json!({"action":"move","placement_id":lane,"track_id":track("lanes"),"start":"2:1"})),
        op(json!({"action":"trim","placement_id":first,"edge":"end","position":"1:3"})),
        op(json!({"action":"trim","placement_id":second,"edge":"start","position":"2:2"})),
        op(json!({"action":"trim","placement_id":audio,"edge":"start","position":"1:2"})),
        op(json!({"action":"make_unique","placement_id":pad,"name":"pad_copy"})),
        op(json!({"action":"mute","placement_id":first})),
        op(json!({"action":"duplicate","placement_id":first})),
        op(json!({"action":"duplicate","placement_id":placement(project,"tiny").1})),
        op(json!({"action":"split","placement_id":first,"position":"2q","name":"right"})),
        op(json!({"action":"split","placement_id":audio,"position":"3q"})),
        // Refused by the editor before validation.
        op(json!({"action":"split","placement_id":first,"position":"2q","name":"pad_b"})),
        op(json!({"action":"split","placement_id":first,"position":"0q"})),
        op(json!({"action":"move","placement_id":999_999,"track_id":row,"start":"3:1"})),
        op(json!({"action":"move","placement_id":first,"track_id":999_999,"start":"3:1"})),
        op(json!({"action":"move","placement_id":first,"track_id":row,"start":"nowhere"})),
        op(json!({"action":"trim","placement_id":first,"edge":"end","position":"0q"})),
        op(json!({"action":"trim","placement_id":first,"edge":"start","position":"9:1"})),
        op(json!({"action":"make_unique","placement_id":pad,"name":"fade"})),
        op(json!({"action":"make_unique","placement_id":second,"name":"line_copy"})),
        op(json!({"action":"move","placement_id":first,"name":"x"})),
        // Refused by semantic validation of the completed gesture.
        op(
            json!({"action":"move","placement_id":late_lane,"track_id":track("more_lanes"),"start":"1:2"}),
        ),
        op(
            json!({"action":"move","placement_id":late_lane,"track_id":track("lanes"),"start":"1:3"}),
        ),
    ]
}

fn compare(source: &str) -> Vec<String> {
    let document = Candidate::parse(source.into()).unwrap().document;
    let session = document.session.as_ref();
    assert!(session.is_some());
    let project = document.project.clone();
    let mut codes = vec![];
    for args in operations(&project, project.revision) {
        let request: ClipOperation = serde_json::from_value(args.clone()).unwrap();
        let actual = outcome(
            request
                .stage_in_session(project.clone(), session, source)
                .map(|edit| edit.into_candidate()),
        );
        let unproven = outcome(
            request
                .stage_in_session(project.clone(), None, source)
                .map(|edit| edit.into_candidate()),
        );
        let reference = outcome(
            request
                .placement_operation(&project, None)
                .and_then(|operation| {
                    operation.stage_with::<Reference>(project.clone(), None, source)
                })
                .map(|edit| edit.into_candidate()),
        );
        assert_eq!(actual, reference, "{args}");
        assert_eq!(unproven, reference, "{args}");
        codes.push(match actual {
            Outcome::Accepted(accepted) => {
                let warnings = &accepted.warnings;
                // Warnings carry spans in the published text.
                let codes: Vec<_> = warnings
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|w| w["span"].is_object())
                    .map(|w| w["code"].as_str().unwrap())
                    .collect();
                assert!(
                    codes.contains(&"authored.short_length"),
                    "{args} {warnings}"
                );
                "accepted".into()
            }
            Outcome::Refused(issue) => issue["code"].as_str().unwrap().to_owned(),
        });
    }
    codes
}

#[test]
fn typed_edits_match_the_reference_path_for_accepted_and_refused_gestures() {
    let codes = compare(SONG);
    let crlf = compare(&SONG.replace('\n', "\r\n"));
    assert_eq!(codes, crlf);
    let expected = [
        "accepted",
        "accepted",
        "accepted",
        "accepted",
        "accepted",
        "accepted",
        "accepted",
        "accepted",
        "accepted",
        "accepted",
        "accepted",
        "accepted",
        "clip.operation",
        "clip.operation",
        "clip.operation",
        "clip.operation",
        "clip.position",
        "clip.operation",
        "clip.operation",
        "clip.operation",
        "clip.operation",
        "clip.arguments",
    ];
    assert_eq!(codes[..expected.len()], expected, "{codes:?}");
    // The editor's own semantic validation refuses these, without the
    // source location that a refusal of the reopened copy would carry.
    assert_eq!(
        codes[expected.len()..],
        ["authored.automation_overlap", "authored.automation_overlap"]
    );
}

#[test]
fn ordinary_edits_on_the_large_project_lower_like_the_reference_path() {
    for kind in [
        Kind::Move,
        Kind::SameTrack,
        Kind::Trim,
        Kind::Mute,
        Kind::LinkedNote,
        Kind::InsertNote,
        Kind::DeleteNote,
        Kind::SampleSettings,
        Kind::RouteLevel,
    ] {
        let (_dir, state) = edit_cost::open();
        edit_cost::run(&state, kind);
        let inner = state.lock_inner();
        let document = inner.authored.as_ref().unwrap();
        let reference = Candidate::prepare_reference(
            document.project.clone(),
            inner.dsl_source.to_string(),
            vec![],
        );
        assert_eq!(reference.prepared_score(), &inner.project, "{kind:?}");
        assert_eq!(
            reference.document.playback_gap, document.playback_gap,
            "{kind:?}"
        );
        assert_eq!(reference.document.project, document.project, "{kind:?}");
        assert_eq!(
            reference.document.project.identity_high_water, document.project.identity_high_water,
            "{kind:?}"
        );
    }
}
