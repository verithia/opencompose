//! Checked built-in graph coverage for the shipped demos.

use std::path::{Path, PathBuf};

use oc_dsl::ast::{EffectType, Project};

fn examples_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("examples")
}

fn builtin_project(source: &str) -> Project {
    let project = oc_dsl::authored::parse(source)
        .expect("example should parse")
        .lower()
        .expect("example should lower");
    oc_dsl::validate(&project).expect("example should validate");
    let mut project = oc_dsl::preset::resolve(&project).expect("presets should resolve");
    fn keep_builtin(effects: &mut Vec<oc_dsl::ast::Effect>) {
        effects.retain(|effect| !matches!(effect.effect_type, EffectType::Plugin(_)));
    }
    for track in &mut project.tracks {
        keep_builtin(&mut track.effects);
    }
    for preset in &mut project.presets {
        keep_builtin(&mut preset.effects);
    }
    for bus in &mut project.buses {
        keep_builtin(&mut bus.effects);
    }
    if let Some(master) = &mut project.master {
        keep_builtin(&mut master.effects);
    }
    project
}

const DEMOS: [&str; 5] = [
    "demo_ballad.ocp",
    "demo_orchestral.ocp",
    "demo_presets.ocp",
    "demo_electronic.ocp",
    "demo_full_featured.ocp",
];

#[test]
fn every_shipped_demo_passes_the_builtin_graph_preflight() {
    for demo in DEMOS {
        let path = examples_dir().join(demo);
        let source = std::fs::read_to_string(&path).expect("example should be readable");
        let project = builtin_project(&source);
        oc_engine::graph::AudioGraph::try_from_project_with_source_latencies(&project, 48_000, &[])
            .unwrap_or_else(|error| panic!("{demo} failed the built-in preflight: {error}"));
    }
}

#[test]
#[cfg(feature = "plugin-host")]
fn every_shipped_demo_renders_through_the_builtin_graph() {
    let soundfont = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/minimal-test.sf2");
    for demo in DEMOS {
        let path = examples_dir().join(demo);
        let source = std::fs::read_to_string(&path).expect("example should be readable");
        let project = builtin_project(&source);
        let audio = oc_engine::render::render_to_buffer(&project, &soundfont, 22_050)
            .unwrap_or_else(|error| panic!("{demo} failed to render: {error}"));
        assert!(!audio.is_empty(), "{demo} rendered no samples");
        assert!(
            audio.iter().all(|sample| sample.is_finite()),
            "{demo} rendered non-finite samples"
        );
        assert!(
            audio.iter().any(|sample| sample.abs() > 1e-6),
            "{demo} rendered silence"
        );
    }
}
