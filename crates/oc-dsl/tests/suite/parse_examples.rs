//! Integration tests: parse the example .ocp files from the repo

use oc_dsl::ast::{KeyMode, NoteName};
use oc_dsl::authored::{self, ClipContent, DeviceKind, PlacedContent, PresetSource, Project};

/// Examples address definitions by the old rendered key. Each placement now
/// has its own performance; tests that cover the whole definition aggregate
/// its performances in musical order.
fn events_by_key<'p, 'a>(
    plan: &'p authored::lowering::Schedule<'a>,
    key: &str,
) -> Vec<&'p authored::lowering::ScheduledEvent<'a>> {
    let mut events: Vec<_> = plan
        .instances
        .values()
        .filter(|instance| {
            authored::lowering::instance_key(&instance.clip.name, &instance.instrument.name) == key
        })
        .flat_map(|instance| instance.events.iter())
        .collect();
    events.sort_by_key(|event| event.start);
    events
}

fn first_instrument(project: &Project, row: usize) -> &authored::InstrumentDefinition {
    let PlacedContent::Shared(reference) = &project.tracks[row].placements[0].content else {
        panic!("expected a clip reference")
    };
    let c = project
        .clips
        .iter()
        .find(|clip| Some(clip.id) == reference.id)
        .unwrap();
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

fn scheduled_onsets(file: &str, key: &str, start_quarters: i128, eighths: &[i128]) {
    use oc_dsl::units::Rational;
    let source = std::fs::read_to_string(examples_dir().join(file)).unwrap();
    let project = authored::parse(&source).unwrap();
    let plan = project.schedule().unwrap();
    let onsets: Vec<_> = events_by_key(&plan, key)
        .into_iter()
        .map(|event| event.start)
        .collect();
    let expected: Vec<_> = eighths
        .iter()
        .map(|&n| {
            Rational::from_i128(2 * start_quarters + n)
                .checked_div(Rational::from_i128(2))
                .unwrap()
        })
        .collect();
    assert_eq!(onsets, expected, "{file}: {key}");
}

#[test]
fn successive_bars_use_clip_relative_onsets() {
    // Explicit positions are clip-relative even in later bars. Count in
    // eighths to pin offbeats, three-note chords and the final pickup.
    let clap = "free_clap_plugins.ocp";
    scheduled_onsets(
        clap,
        "clip.bassline.bass",
        0,
        &[
            0, 2, 3, 4, 6, 8, 10, 12, 14, 16, 18, 19, 20, 22, 24, 28, 29, 30,
        ],
    );
    scheduled_onsets(
        clap,
        "clip.hook.lead",
        0,
        &[
            0, 1, 2, 4, 5, 6, 8, 9, 10, 12, 13, 14, 16, 18, 20, 21, 22, 24, 25, 26,
        ],
    );
    scheduled_onsets(
        clap,
        "clip.pad.modular_pad",
        0,
        &[0, 0, 8, 8, 16, 16, 24, 24],
    );
    let warnings = "free_plugin_warning_cases.ocp";
    scheduled_onsets(
        warnings,
        "clip.riff.clean_reference",
        0,
        &[
            0, 1, 2, 4, 5, 6, 8, 9, 10, 12, 13, 14, 16, 17, 18, 20, 21, 22, 24, 26, 28, 30,
        ],
    );
    scheduled_onsets(
        warnings,
        "clip.chords.dexed_keys",
        0,
        &[0, 0, 0, 4, 4, 4, 8, 8, 8, 16, 16, 16, 24, 24, 24],
    );
    scheduled_onsets(
        warnings,
        "clip.lead.surge_vst3_lead",
        0,
        &[0, 2, 3, 4, 6, 8, 10, 12, 13, 14, 16, 18, 20, 24, 25, 26],
    );
    scheduled_onsets(
        warnings,
        "clip.pluck.vital_vst3_pluck",
        0,
        &[
            0, 1, 2, 3, 4, 6, 8, 9, 10, 11, 12, 14, 16, 17, 18, 19, 20, 22, 24, 26, 28,
        ],
    );
    scheduled_onsets(
        "demo_full_featured.ocp",
        "clip.chord_pad.pad",
        64,
        &[
            0, 0, 0, 4, 4, 4, 8, 8, 8, 12, 12, 12, 16, 16, 16, 20, 20, 20, 24, 24, 24,
        ],
    );
}

#[test]
fn muted_passing_note_and_exclusive_brass_end_are_independent() {
    use oc_dsl::authored::EventKind;
    use oc_dsl::units::Rational;
    let source = std::fs::read_to_string(examples_dir().join("demo_full_featured.ocp")).unwrap();
    let q = Rational::from_i128;
    let bass = "clip.passing.bass";
    let brass = "clip.brass_chorus_hits.brass";
    let pitches = |event: &authored::lowering::ScheduledEvent<'_>| {
        let EventKind::Notes { pitches, .. } = &event.event.kind else {
            panic!("expected pitched notes");
        };
        pitches
            .iter()
            .map(|p| p.checked_to_midi().unwrap())
            .collect::<Vec<_>>()
    };
    let project = authored::parse(&source).unwrap();
    let plan = project.schedule().unwrap();
    assert!(events_by_key(&plan, bass).is_empty());
    let hits = events_by_key(&plan, brass);
    assert_eq!(hits.len(), 7);
    assert!(
        hits.iter()
            .all(|e| e.start < q(96) && e.window_end == q(96))
    );

    // Unmuting the one-beat placement restores Eb2 at 23:3.
    let unmuted = source.replace(
        "clip: passing [23:3 - 23:4], mute",
        "clip: passing [23:3 - 23:4]",
    );
    let project = authored::parse(&unmuted).unwrap();
    let plan = project.schedule().unwrap();
    let passing = events_by_key(&plan, bass);
    assert_eq!(passing.len(), 1);
    assert_eq!(pitches(passing[0]), [39]);
    assert_eq!((passing[0].start, passing[0].end), (q(90), Some(q(91))));
    assert_eq!(events_by_key(&plan, brass).len(), hits.len());

    // Extending only the brass through 25:3 includes the entire final Eb5.
    let extended = source.replace(
        "clip: brass_chorus_hits [17:1 - 25:1]",
        "clip: brass_chorus_hits [17:1 - 25:3]",
    );
    let project = authored::parse(&extended).unwrap();
    let plan = project.schedule().unwrap();
    assert!(events_by_key(&plan, bass).is_empty());
    let longer = events_by_key(&plan, brass);
    assert_eq!(longer.len(), hits.len() + 1);
    let last = longer.last().unwrap();
    assert_eq!(pitches(last), [75]);
    assert_eq!((last.start, last.end), (q(96), Some(q(98))));
}

fn setting(preset: &oc_dsl::ast::PresetDef, key: &str) -> f64 {
    preset
        .params
        .iter()
        .find(|(k, _)| k == key)
        .and_then(|(_, v)| v.as_f64())
        .unwrap_or_else(|| panic!("missing {key} in {}", preset.name))
}

#[test]
fn indexed_sound_settings_reach_the_score() {
    for (file, amount) in [("opensynth_showcase.ocp", 0.2), (BENCHMARK, 0.12)] {
        let path = projects()
            .into_iter()
            .find(|path| path.ends_with(file))
            .unwrap();
        let source = std::fs::read_to_string(path).unwrap();
        let project = authored::parse(&source).unwrap();
        let score = project.lower().unwrap();
        let patch = score
            .presets
            .iter()
            .find(|p| p.params.iter().any(|(k, _)| k == "mod.1.amount"))
            .unwrap();
        assert_eq!(setting(patch, "mod.1.source"), 0.0);
        assert_eq!(setting(patch, "mod.1.destination"), 4.0);
        assert_eq!(setting(patch, "mod.1.amount"), amount);
        if file == BENCHMARK {
            let plan = project.schedule().unwrap();
            for (name, pads) in [
                (
                    "kit_house",
                    [
                        ("kick", -24.0),
                        ("snare", -5.0),
                        ("hat_closed", 24.0),
                        ("hat_open", 19.0),
                        ("clap", 12.0),
                        ("crash", 24.0),
                    ],
                ),
                (
                    "kit_break",
                    [
                        ("kick", -22.0),
                        ("snare", -3.0),
                        ("hat_closed", 22.0),
                        ("tom_low", -14.0),
                        ("tom_high", -7.0),
                        ("crash", 21.0),
                    ],
                ),
                (
                    "kit_hats",
                    [
                        ("hat_closed", 24.0),
                        ("hat_open", 17.0),
                        ("shaker", 26.0),
                        ("rim", 19.0),
                        ("clap", 14.0),
                        ("crash", 24.0),
                    ],
                ),
                (
                    "kit_perc",
                    [
                        ("kick", -25.0),
                        ("snare", -2.0),
                        ("tom_low", -16.0),
                        ("tom_high", -8.0),
                        ("crash", 23.0),
                        ("rim", 20.0),
                    ],
                ),
            ] {
                let instances: Vec<_> = plan
                    .instances
                    .values()
                    .filter(|instance| instance.preset.name == name)
                    .collect();
                assert_eq!(instances.len(), 8, "{name}");
                for instance in instances {
                    let track = score
                        .tracks
                        .iter()
                        .find(|track| track.name == instance.name)
                        .unwrap();
                    let kit = score
                        .presets
                        .iter()
                        .find(|preset| Some(preset.name.as_str()) == track.preset.as_deref())
                        .unwrap();
                    for (pad, semitones) in pads {
                        assert_eq!(
                            setting(kit, &format!("pad.{pad}.tune")),
                            semitones,
                            "{} {pad}",
                            instance.name
                        );
                    }
                }
            }
            let kit = score
                .presets
                .iter()
                .find(|p| p.params.iter().any(|(k, _)| k == "pad.shaker.gain"))
                .unwrap();
            assert_eq!(setting(kit, "pad.shaker.tune"), 26.0);
            assert_eq!(setting(kit, "pad.shaker.gain"), -3.0);
        }
    }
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
    ("au_dls_piano.ocp", 349, 0xbdeec5160f322222),
    ("demo_ballad.ocp", 2393, 0x890eaa2db16a3111),
    ("demo_electronic.ocp", 3012, 0x748c6ae232b7a827),
    ("demo_full_featured.ocp", 14084, 0x1354606f591d2d59),
    ("demo_orchestral.ocp", 4618, 0x12eceb57f442bb36),
    ("demo_presets.ocp", 2179, 0xa3c22f3fb888171f),
    ("dynamic_eq.ocp", 1231, 0xe8fff5bac55157f7),
    ("free_clap_plugins.ocp", 2101, 0xaa56d4a4210917c3),
    ("free_plugin_warning_cases.ocp", 2492, 0x978adbb10d3e9bb6),
    ("opensynth.ocp", 3553, 0xa32d_ed2d_090e_a8a6),
    ("opensynth_hot.ocp", 3582, 0x5886_9f9b_555f_c2fd),
    ("opensynth_showcase.ocp", 2825, 0x1cdec3576aea27f5),
    ("session-20tracks.ocp", 38576, 0x7d1f4675ef01494c),
    ("tests/reused_clap_preset.ocp", 430, 0x28f6bc43a10f3b15),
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

#[test]
fn each_shipped_project_recovers_from_an_unresolved_instrument_edit() {
    use crate::authored_edits::same_as_reopen;
    use oc_dsl::authored::{EditSession, validation::Severity};
    use oc_dsl::source_map::ByteSpan;

    for path in projects() {
        let source = std::fs::read_to_string(&path).unwrap();
        let session = EditSession::open(&source, Default::default()).unwrap();
        // Insert a prefix at a real instrument reference. The longer name
        // moves all subsequent source ranges and creates a semantic error.
        let at = source.find(" | preset: ").unwrap() + " | preset: ".len();
        let prefix = "missing_";
        let mut edited = source.clone();
        edited.insert_str(at, prefix);
        let insertion = session
            .document()
            .source
            .utf16_range(ByteSpan::checked(&source, at, at).unwrap())
            .unwrap();
        let broken = session.reparse(&edited, insertion).unwrap();
        assert!(broken.reparsed_block().is_some(), "{}", path.display());
        same_as_reopen(broken.document(), &edited);
        assert!(
            authored::validate(broken.document())
                .iter()
                .any(|f| f.severity() == Severity::Error),
            "{}",
            path.display()
        );

        let deletion = broken
            .document()
            .source
            .utf16_range(ByteSpan::checked(&edited, at, at + prefix.len()).unwrap())
            .unwrap();
        let restored = broken.reparse(&source, deletion).unwrap();
        assert!(restored.reparsed_block().is_some(), "{}", path.display());
        same_as_reopen(restored.document(), &source);
        assert_eq!(restored.document().project, session.document().project);
    }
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
// Editable project JSON and the internal score have independent contracts.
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

/// The internal score has three clip stores: project-level `@audio_clip`
/// blocks, a track's pattern clips and its automation.
const THREE_STORES: &str = r#"@ocp "0.1.0"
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

#[test]
fn standalone_track_serialization_matches_the_project_track_wire() {
    use oc_dsl::ast::TrackWire;

    let project = oc_dsl::parse(THREE_STORES).unwrap();
    let wire = serde_json::to_value(&project).unwrap();
    assert_eq!(project.tracks[0].audio_clips().count(), 2);
    assert_eq!(project.tracks[1].automation().count(), 1);
    assert_eq!(project.tracks[1].phrases[0].events.len(), 3);
    for (index, track) in project.tracks.iter().enumerate() {
        let bytes = serde_json::to_vec(track).unwrap();
        assert_eq!(
            bytes,
            serde_json::to_vec(&TrackWire::from(track.clone())).unwrap()
        );
        assert_eq!(serde_json::to_value(track).unwrap(), wire["tracks"][index]);
    }
}

#[cfg(feature = "json-schema")]
#[test]
fn standalone_track_schema_matches_the_track_wire_schema() {
    use oc_dsl::ast::{Track, TrackWire};

    let track = serde_json::to_value(schemars::schema_for!(Track)).unwrap();
    let wire = serde_json::to_value(schemars::schema_for!(TrackWire)).unwrap();
    assert_eq!(track, wire);
}

#[test]
fn internal_score_json_and_text_preserve_all_three_clip_stores() {
    fn stores(project: &oc_dsl::ast::Project) -> (serde_json::Value, Vec<serde_json::Value>) {
        let value = serde_json::to_value(project).unwrap();
        let tracks = value["tracks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|track| serde_json::json!([track["clips"], track["automation"]]))
            .collect();
        (value["properties"]["audio_clips"].clone(), tracks)
    }
    let score = oc_dsl::parse(THREE_STORES).unwrap();
    let json = serde_json::to_string(&score).unwrap();
    let loaded: oc_dsl::ast::Project = serde_json::from_str(&json).unwrap();
    assert_eq!(loaded, score);
    let reopened = oc_dsl::parse(&oc_dsl::serialize(&loaded)).unwrap();
    assert_eq!(stores(&reopened), stores(&score));
}
