//! Every shipped sample project must parse and pass semantic validation.
use oc_dsl::authored::{self, validation::Severity};
use std::path::{Path, PathBuf};

// External score fixtures exercise the score validator.
fn validate_file(path: &Path) {
    let source =
        std::fs::read_to_string(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    let project =
        oc_dsl::parse(&source).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    if let Err(errors) = oc_dsl::validator::validate(&project) {
        let messages = errors
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        panic!("{}:\n{messages}", path.display());
    }
    assert!(project.master.is_some(), "{} has no master", path.display());
}

#[test]
fn every_example_is_semantically_valid() {
    for path in super::parse_examples::projects() {
        let source = std::fs::read_to_string(&path).unwrap();
        let document = authored::parse_document(&source)
            .unwrap_or_else(|e| panic!("{}: {e:?}", path.display()));
        assert!(
            document.warnings.is_empty(),
            "{}: {:?}",
            path.display(),
            document.warnings
        );
        let errors: Vec<_> = authored::validate(&document)
            .into_iter()
            .filter(|issue| issue.severity() == Severity::Error)
            .collect();
        assert!(errors.is_empty(), "{}: {errors:#?}", path.display());
        let project = document.project;
        assert!(project.master.is_some(), "{} has no master", path.display());
        let score = project
            .lower()
            .unwrap_or_else(|e| panic!("{}: {e:?}", path.display()));
        oc_dsl::validate(&score).unwrap();
        if path.ends_with(super::parse_examples::BENCHMARK) {
            assert_eq!(project.tracks.len(), 20);
            // Each instrument placement in the benchmark owns one score track.
            assert_eq!(score.tracks.len(), 96);
        }
    }
}

#[test]
fn demo_song_projects_are_semantically_valid() {
    let Some(dir) = std::env::var_os("OCP_DEMO_SONG_DIR").map(PathBuf::from) else {
        eprintln!("skipping demo song projects: set OCP_DEMO_SONG_DIR");
        return;
    };
    if !dir.is_dir() {
        panic!("OCP_DEMO_SONG_DIR is not a directory: {}", dir.display());
    }
    for name in ["compare.ocp", "opensynth.ocp", "opensynth_hot.ocp"] {
        validate_file(&dir.join(name));
    }
}
