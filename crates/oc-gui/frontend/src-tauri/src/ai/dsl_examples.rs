//! Guards the prompt's DSL reference: every example it renders is data, and
//! every fragment here is parsed by the real grammar. A drifted example fails
//! the build instead of a live session.

use serde::Deserialize;

#[derive(Deserialize)]
struct ExampleFile {
    #[allow(dead_code)]
    version: u32,
    examples: Vec<Example>,
}

#[derive(Deserialize)]
struct Example {
    id: String,
    #[serde(default)]
    wrap: String,
    fragment: String,
    #[serde(default)]
    note: String,
}

const EXAMPLES: &str = include_str!("../../../src/ai/dsl-examples.json");

#[test]
fn every_example_the_prompt_shows_parses() {
    let file: ExampleFile =
        serde_json::from_str(EXAMPLES).expect("dsl-examples.json is valid JSON");
    assert!(
        !file.examples.is_empty(),
        "the DSL reference lost every example"
    );
    for example in &file.examples {
        let mut source = String::new();
        if !example.wrap.is_empty() {
            source.push_str(&example.wrap);
            source.push('\n');
        }
        source.push_str(&example.fragment);
        source.push('\n');
        let project = oc_dsl::parse(&source).unwrap_or_else(|error| {
            panic!(
                "example '{}' does not parse: {error}\n---\n{source}",
                example.id
            )
        });
        // A fragment the renderer would refuse is a wrong example, not a style
        // choice: the model copies it and the session fails a render later.
        // References to a preset, bus or pattern another example defines are the
        // exception: the reference is one document split into fragments.
        let errors: Vec<String> = oc_dsl::validator::validate(&project)
            .err()
            .unwrap_or_default()
            .iter()
            .map(ToString::to_string)
            .filter(|error| {
                ![
                    "Unknown preset reference",
                    "Unknown bus reference",
                    "Unknown pattern reference",
                    "Unknown route reference",
                ]
                .iter()
                .any(|prefix| error.starts_with(prefix))
            })
            .collect();
        assert!(
            errors.is_empty(),
            "example '{}' does not validate: {errors:?}\n---\n{source}",
            example.id
        );
    }
}

#[test]
fn clip_prompt_is_a_playable_document() {
    let example = include_str!("../../../src/ai/clip-example.ocp");
    assert!(include_str!("../../../../../../docs/agent-surface.md").contains(example));
    let candidate = crate::state::clip_document::Candidate::parse(example.into()).unwrap();
    assert!(candidate.document.playback_gap.is_none());
    assert!(!candidate.prepared_score().tracks.is_empty());
}

#[test]
fn score_prompt_uses_canonical_builtin_effect_names() {
    let file: ExampleFile = serde_json::from_str(EXAMPLES).unwrap();
    let example = file
        .examples
        .iter()
        .find(|example| example.id == "track-clip")
        .unwrap();
    let listed = example
        .note
        .split_once("Built-in effects: ")
        .unwrap()
        .1
        .split_once('.')
        .unwrap()
        .0;
    for name in listed.split(", ") {
        let effect = oc_dsl::ast::EffectType::builtin_from_name(name).expect(name);
        assert_eq!(effect.lane_name(), name);
    }
}

#[test]
fn score_prompt_drums_match_the_default_kit() {
    let file: ExampleFile = serde_json::from_str(EXAMPLES).unwrap();
    let example = file
        .examples
        .iter()
        .find(|example| example.id == "drum-notation")
        .unwrap();
    let advertised = example
        .note
        .split_once("Drums: ")
        .unwrap()
        .1
        .trim_end_matches('.');
    let pads = oc_dsl::instruments::DEFAULT_DRUM_PADS;
    let advertised = advertised
        .split(", ")
        .collect::<std::collections::BTreeSet<_>>();
    let expected = pads
        .iter()
        .map(|(pad, _, _)| *pad)
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(advertised, expected);
    let mut project = oc_dsl::parse(&format!("{}\n{}", example.wrap, example.fragment)).unwrap();
    oc_dsl::instruments::apply_defaults(&mut project);
    let kit = project
        .presets
        .iter()
        .find(|preset| Some(preset.name.as_str()) == project.tracks[0].preset.as_deref())
        .unwrap();
    let profile =
        oc_engine::render_control::InstrumentProfile::from_preset_params(&kit.params, 44_100);
    for (pad, note, _) in pads {
        assert_eq!(profile.drum_note(pad, None), Some(*note), "{pad}");
    }
}
