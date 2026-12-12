//! Integration tests: parse the example .ocp files from the repo

use oc_dsl::ast::{KeyMode, NoteName};
use oc_dsl::authored::{self, ClipContent, DeviceKind, PlacedContent, PresetSource, Project};

fn first_instrument(project: &Project, row: usize) -> &authored::InstrumentDefinition {
    let PlacedContent::Inline(c) = &project.tracks[row].placements[0].content else {
        panic!("expected inline clip")
    };
    let ClipContent::Instrument(content) = &c.content else {
        panic!("expected instrument")
    };
    &content.instruments[0]
}

fn soundfont(project: &Project, row: usize) -> u8 {
    let entry = first_instrument(project, row);
    let preset = project
        .presets
        .iter()
        .find(|p| p.name == entry.preset)
        .unwrap();
    let PresetSource::Device {
        kind: DeviceKind::Soundfont,
        program: Some(program),
        ..
    } = preset.source
    else {
        panic!("expected SoundFont")
    };
    program
}

fn examples_dir() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("examples")
}

#[test]
fn parse_demo_ballad() {
    let path = examples_dir().join("demo_ballad.ocp");
    let source = std::fs::read_to_string(&path).expect("Failed to read demo_ballad.ocp");
    let project = authored::parse(&source).expect("Failed to parse demo_ballad.ocp");

    assert_eq!(project.name, Some("Autumn Leaves".to_string()));
    assert_eq!(project.clock.tempo.unwrap(), 72.0);
    assert_eq!(project.clock.time_signature.as_ref().unwrap().numerator, 4);

    let key = project.clock.key.as_ref().unwrap();
    assert_eq!(key.root, NoteName::A);
    assert_eq!(key.mode, KeyMode::Minor);

    // 3 tracks: piano, cello, strings_pad
    assert_eq!(project.tracks.len(), 3);
    assert_eq!(project.tracks[0].name, "piano");
    assert_eq!(soundfont(&project, 0), 0);
    assert_eq!(project.tracks[1].name, "cello");
    assert_eq!(soundfont(&project, 1), 42);
    assert_eq!(project.tracks[2].name, "strings_pad");
    assert_eq!(soundfont(&project, 2), 48);

    // 1 bus
    assert_eq!(project.buses.len(), 1);
    assert_eq!(project.buses[0].name, "hall_reverb");

    // Master exists
    assert!(project.master.is_some());
}

#[test]
fn parse_demo_electronic() {
    let path = examples_dir().join("demo_electronic.ocp");
    let source = std::fs::read_to_string(&path).expect("Failed to read demo_electronic.ocp");
    let project = authored::parse(&source).expect("Failed to parse demo_electronic.ocp");

    assert_eq!(project.name, Some("Neon Drive".to_string()));
    assert_eq!(project.clock.tempo.unwrap(), 128.0);

    let key = project.clock.key.as_ref().unwrap();
    assert_eq!(key.root, NoteName::F);
    assert_eq!(key.mode, KeyMode::Minor);

    // 4 tracks: lead, bass, pad, drums
    assert_eq!(project.tracks.len(), 4);
    assert_eq!(project.tracks[0].name, "lead");
    let lead = first_instrument(&project, 0);
    let patch = project
        .presets
        .iter()
        .find(|p| p.name == lead.preset)
        .unwrap();
    assert!(
        matches!(&patch.source,PresetSource::Device{kind:DeviceKind::Builtin,plugin:Some(id),..} if id=="builtin.open_synth")
    );
    assert!(patch.params.iter().any(
        |(id, v)| id.canonical_text() == "osc.a.waveform" && *v == authored::Value::Number(1.0)
    ));
    assert_eq!(project.tracks[3].name, "drums");
    assert_eq!(
        first_instrument(&project, 3).midi_channel.unwrap().get(),
        oc_dsl::midi::DRUM_CHANNEL
    );

    assert_eq!(project.tracks[3].placements.len(), 2);
    assert!(!first_instrument(&project, 3).events.is_empty());

    // 2 buses
    assert_eq!(project.buses.len(), 2);
}

#[test]
fn parse_demo_orchestral() {
    let path = examples_dir().join("demo_orchestral.ocp");
    let source = std::fs::read_to_string(&path).expect("Failed to read demo_orchestral.ocp");
    let project = authored::parse(&source).expect("Failed to parse demo_orchestral.ocp");

    assert_eq!(project.name, Some("Dawn".to_string()));
    assert_eq!(project.clock.tempo.unwrap(), 88.0);
    assert_eq!(project.clock.time_signature.as_ref().unwrap().numerator, 3);
    assert_eq!(
        project.clock.time_signature.as_ref().unwrap().denominator,
        4
    );

    let key = project.clock.key.as_ref().unwrap();
    assert_eq!(key.root, NoteName::D);
    assert_eq!(key.mode, KeyMode::Major);

    // Should have sections
    assert!(!project.sections.is_empty());

    // Multiple tracks (strings, woodwinds, brass, percussion)
    assert!(project.tracks.len() >= 6);

    // Master and bus exist
    assert!(project.master.is_some());
    assert!(!project.buses.is_empty());
}

#[test]
fn parse_free_clap_plugins() {
    let path = examples_dir().join("free_clap_plugins.ocp");
    let source = std::fs::read_to_string(&path).expect("Failed to read free_clap_plugins.ocp");
    let project = authored::parse(&source).expect("Failed to parse free_clap_plugins.ocp");

    assert_eq!(
        project.name,
        Some("Free CLAP Plugin Render Test".to_string())
    );
    assert_eq!(project.presets.len(), 3);
    assert_eq!(project.tracks.len(), 3);
    assert!(project.presets.iter().all(|preset| matches!(
        preset.source,
        PresetSource::Device {
            kind: DeviceKind::Clap,
            ..
        }
    )));
}

#[test]
fn parse_free_plugin_warning_cases() {
    let path = examples_dir().join("free_plugin_warning_cases.ocp");
    let source =
        std::fs::read_to_string(&path).expect("Failed to read free_plugin_warning_cases.ocp");
    let project = authored::parse(&source).expect("Failed to parse free_plugin_warning_cases.ocp");

    assert_eq!(project.name, Some("Free Plugin Warning Cases".to_string()));
    assert_eq!(project.presets.len(), 4);
    assert_eq!(project.tracks.len(), 4);
    assert!(
        project
            .presets
            .iter()
            .any(|preset| !preset.effects.is_empty())
    );
}
// ---------------------------------------------------------------------------
// Canonical text: formatting a shipped project must not move a single byte.
//
// The example files carry comments, which the AST does not keep, so the
// invariant is the canonical text (`serialize(parse(file))`), pinned by length
// and a 64-bit FNV-1a fingerprint. `OCP_PRINT_CANONICAL=1` prints the table.
// ---------------------------------------------------------------------------

fn fingerprint(text: &str) -> (usize, u64) {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in text.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    (text.len(), hash)
}

fn check_gate_score(name: &str, source: &str) {
    let project =
        oc_dsl::parse(source).unwrap_or_else(|error| panic!("{name}: parse failed: {error}"));
    let canonical = oc_dsl::serialize(&project);
    let again = oc_dsl::serialize(&oc_dsl::parse(&canonical).expect("the canonical text parses"));
    assert_eq!(again, canonical, "{name}: formatting is not idempotent");
    check_fingerprint(name, &canonical);
}

fn check_fingerprint(name: &str, canonical: &str) {
    let (length, hash) = fingerprint(canonical);
    if std::env::var_os("OCP_PRINT_CANONICAL").is_some() {
        println!("    (\"{name}\", {length}, 0x{hash:016x}),");
        return;
    }
    let pinned = CANONICAL
        .iter()
        .find(|(pinned, _, _)| *pinned == name)
        .unwrap_or_else(|| panic!("{name}: no pinned canonical fingerprint"));
    assert_eq!(
        (length, hash),
        (pinned.1, pinned.2),
        "{name}: canonical text changed (length, hash)"
    );
}

/// Length and FNV-1a fingerprint of the canonical text of every shipped project.
const CANONICAL: &[(&str, usize, u64)] = &[
    ("au_dls_piano.ocp", 334, 0x8c883c105fcc0e97),
    ("demo_ballad.ocp", 2051, 0xff6165268766421b),
    ("demo_electronic.ocp", 3085, 0x3970ed950e251ece),
    ("demo_full_featured.ocp", 12028, 0x7a20903e9db85e14),
    ("demo_orchestral.ocp", 4104, 0x540636c814755821),
    ("demo_presets.ocp", 1923, 0x81db2085e0ec70b5),
    ("dynamic_eq.ocp", 1211, 0x716e7805781753b9),
    ("free_clap_plugins.ocp", 2081, 0x03b0e18afeb49bfc),
    ("free_plugin_warning_cases.ocp", 2524, 0x2fff37241f487f70),
    ("opensynth.ocp", 3553, 0xa32d_ed2d_090e_a8a6),
    ("opensynth_hot.ocp", 3582, 0x5886_9f9b_555f_c2fd),
    ("opensynth_showcase.ocp", 2900, 0xf414933348be6b53),
    ("session-20tracks.ocp", 37668, 0x855c2c7082fccdaa),
    ("tests/reused_clap_preset.ocp", 399, 0xdd02de946794941c),
];

pub(super) const BENCHMARK: &str = "session-20tracks.ocp";

pub(super) fn projects() -> Vec<std::path::PathBuf> {
    let root = examples_dir();
    let mut paths = Vec::new();
    ocp_files_under(&root, &mut paths);
    paths.sort();
    let found: Vec<_> = paths
        .iter()
        .map(|p| p.strip_prefix(&root).unwrap())
        .collect();
    let expected: Vec<_> = CANONICAL
        .iter()
        .map(|(name, _, _)| *name)
        .filter(|n| !GATE_FIXTURES.contains(n) && *n != BENCHMARK)
        .map(std::path::Path::new)
        .collect();
    assert_eq!(
        found, expected,
        "every example needs a canonical fingerprint"
    );
    paths.push(root.with_file_name("benchmarks").join(BENCHMARK));
    paths
}

const GATE_FIXTURES: [&str; 2] = ["opensynth.ocp", "opensynth_hot.ocp"];

#[test]
fn every_example_formats_to_its_pinned_text() {
    let root = examples_dir();
    let paths = projects();
    for path in &paths {
        let source = std::fs::read_to_string(path).expect("the example reads");
        let name = path
            .strip_prefix(&root)
            .unwrap_or_else(|_| std::path::Path::new(BENCHMARK))
            .components()
            .map(|component| component.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/");
        let project = authored::parse(&source).unwrap_or_else(|e| panic!("{name}: {e:?}"));
        let canonical = authored::serialize(&project);
        let reopened = authored::parse(&canonical).unwrap_or_else(|e| panic!("{name}: {e:?}"));
        assert_eq!(reopened, project, "{name}: semantic round trip");
        assert_eq!(
            authored::serialize(&reopened),
            canonical,
            "{name}: canonical round trip"
        );
        check_fingerprint(&name, &canonical);
    }
}

#[test]
fn the_gate_fixtures_format_to_their_pinned_text() {
    let Some(dir) = std::env::var_os("OCP_DEMO_SONG_DIR").map(std::path::PathBuf::from) else {
        eprintln!("skipping gate fixtures: set OCP_DEMO_SONG_DIR");
        return;
    };
    if !dir.is_dir() {
        eprintln!("skipping gate fixtures: {} not found", dir.display());
        return;
    }
    for name in GATE_FIXTURES {
        let source = std::fs::read_to_string(dir.join(name)).expect("the gate fixture reads");
        check_gate_score(name, &source);
    }
}

fn ocp_files_under(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
    let entries = std::fs::read_dir(dir).expect("the examples directory reads");
    for entry in entries {
        let path = entry.expect("the directory entry reads").path();
        if path.is_dir() {
            ocp_files_under(&path, out);
        } else if path.extension().and_then(|ext| ext.to_str()) == Some("ocp") {
            out.push(path);
        }
    }
}

// ---------------------------------------------------------------------------
// JSON document shape: `.ocpc` files and the agent API read this.
// ---------------------------------------------------------------------------

#[test]
fn every_example_json_round_trips_through_the_dsl() {
    for path in projects() {
        let source = std::fs::read_to_string(&path).unwrap();
        let project = authored::parse(&source).unwrap();
        let json = serde_json::to_string(&project).unwrap();
        let loaded: Project = serde_json::from_str(&json).unwrap();
        assert_eq!(loaded, project, "{}", path.display());
        let reopened = authored::parse(&authored::serialize(&loaded)).unwrap();
        assert_eq!(reopened, project, "{}", path.display());
    }
}

/// A project that uses all three clip stores: project-level `@audio_clip`
/// blocks, a track's pattern clips and its automation.
const THREE_STORES: &str = r#"@ocp "0.2.0"
@project "Three stores"
  tempo: 120

@audio_clip swell [1:1 - 3:1] | track: tape
  file: "media/swell.wav"

@audio_clip tail [5:1 - 6:1] | track: tape
  file: "media/tail.wav"

@track tape | instrument: audio/clip
  mix: | vol: -6dB

@track lead | instrument: synth/virtual_analog
  automation: delay.mix {1:1=18%, 3:1=32%}
  @phrase line [1:1 - 2:1]
    C4 q mf
    E4 q mf
    G4 h mf
"#;

#[test]
fn the_json_shape_keeps_the_three_stores_where_they_were() {
    let source = THREE_STORES;
    let project = oc_dsl::parse(source).expect("the three-store project parses");
    let value = serde_json::to_value(&project).expect("the project serialises");

    // `@audio_clip` blocks stay project-level, in their written order.
    let written: Vec<&str> = source
        .lines()
        .filter_map(|line| line.strip_prefix("@audio_clip "))
        .map(|rest| rest.split(' ').next().unwrap_or(rest))
        .collect();
    let stored: Vec<&str> = value["properties"]["audio_clips"]
        .as_array()
        .expect("audio clips are a JSON array")
        .iter()
        .map(|clip| clip["name"].as_str().expect("a clip has a name"))
        .collect();
    assert_eq!(stored, written, "audio clip order changed in JSON");

    // A track still writes pattern clips and automation, and no audio clips.
    for track in value["tracks"].as_array().expect("tracks are a JSON array") {
        assert!(track["clips"].is_array(), "a track keeps its clips array");
        assert!(
            track["automation"].is_array(),
            "a track keeps its automation array"
        );
        assert!(
            track.get("audio_clips").is_none(),
            "a track must not grow an audio_clips key"
        );
    }
}
