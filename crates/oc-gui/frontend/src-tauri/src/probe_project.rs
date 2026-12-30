//! Authored files supplied to latency tests. The caller sets the resource
//! root and decides whether file I/O belongs inside its timed interval.
use oc_dsl::ast::Project;
use std::path::Path;

pub(crate) fn parse(source: &str) -> Result<Project, Box<dyn std::error::Error>> {
    Ok(oc_dsl::authored::parse(source)?.lower()?)
}

pub(crate) fn read(path: &Path) -> Result<Project, Box<dyn std::error::Error>> {
    parse(&std::fs::read_to_string(path)?)
}

/// Keep the editable document through the save check. A playback score
/// cannot reproduce clip definitions shared across placements.
pub(crate) fn reopen(source: &str) -> (String, Project) {
    use oc_dsl::authored::{self, validation::Severity};
    let document = authored::parse_document(source).unwrap();
    for finding in authored::validate(&document) {
        assert_ne!(finding.severity(), Severity::Error, "{finding}");
    }
    let serialized = authored::serialize(&document.project);
    let reopened = authored::parse(&serialized).unwrap();
    assert_eq!(
        serde_json::to_value(&document.project).unwrap(),
        serde_json::to_value(&reopened).unwrap()
    );
    assert_eq!(authored::serialize(&reopened), serialized);
    let score = reopened.lower().unwrap();
    oc_dsl::validate(&score).unwrap();
    (serialized, score)
}

#[test]
fn external_probes_load_the_showcase_as_playback_instances() {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../../examples/opensynth_showcase.ocp");
    let project = read(&path).unwrap();
    let mut names: Vec<_> = project
        .tracks
        .iter()
        .map(|track| track.name.as_str())
        .collect();
    names.sort_unstable();
    assert_eq!(names.len(), 3);
    let prefixes = [
        "clip.bassline.bass@",
        "clip.harmony.pad@",
        "clip.motif.pluck@",
    ];
    for name in names {
        assert!(
            prefixes.iter().any(|prefix| name.starts_with(*prefix)),
            "unexpected performance name {name}"
        );
    }
}

#[test]
fn external_probes_never_retry_score_syntax() {
    let score = "@project\n@track lead | instrument: synth/lead_saw\n  @phrase line [1:1 - 2:1]\n    C4 q mf\n";
    oc_dsl::parse(score).expect("internal score fixture");
    assert!(parse(score).is_err());
}

#[test]
fn offline_smoke_reopens_shared_definitions_before_playback() {
    let source = "@project\n@preset piano | source: soundfont, program: 0\n@clip part\n  - keys | preset: piano\n    @0 C4 q mf\n@track Lead\n  clip: part [0 - 4]\n  clip: part [4 - 8]";
    let (text, score) = reopen(source);
    let saved = oc_dsl::authored::parse(&text).unwrap();
    assert_eq!(saved.clips.len(), 1);
    assert_eq!(saved.tracks[0].placements.len(), 2);
    assert_eq!(score.tracks.len(), 2);
}
