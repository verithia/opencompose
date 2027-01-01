use super::*;
use oc_dsl::authored::{parse_document, validation::Capabilities};
use std::fmt::Write;

pub(super) const HEADER: &str = r#"@project
  tempo: 120
@preset bank | source: builtin, plugin: "builtin.sampler"
  params: {sampler.sfz_file: "bank.sfz"}
"#;

pub(super) fn bank(sfz: &str) -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("bank.sfz"), sfz).unwrap();
    // The eligibility query must work even when the asset cannot decode.
    std::fs::write(root.path().join("tone.wav"), b"not PCM").unwrap();
    root
}

fn preflight(
    root: &Path,
    source: &str,
    page: Option<SamplerCoveragePageRequest>,
) -> SamplerPreflight {
    let document = parse_document(source).unwrap();
    let project = &document.project;
    let playback = project
        .lower_playback_with_contributions(&Capabilities::default())
        .unwrap();
    assert_eq!(playback.score, project.lower().unwrap());
    sampler_preflight(
        project,
        &playback.score,
        &playback.contributions,
        SamplerPreflightOptions {
            root: Some(root),
            source_span: Some(&|id| document.lines.get(id as usize - 1).copied()),
            page,
            ..SamplerPreflightOptions::default()
        },
    )
    .unwrap()
}

#[test]
fn sampler_coverage_attributes_effective_chord_notes_in_trimmed_partial_and_muted_passes() {
    let root = bank("<region> key=77 lovel=111 sample=tone.wav\n");
    let source = format!(
        r#"{HEADER}@clip voices
  - texture | preset: bank, transpose: 12st
    @0 F4 q
    @2 [F4 G4] w v=96 articulation=accent
    @8 F3 h
@track row
  clip: voices [2 - 6], name: looped, offset: 4q, loop: 9q
  clip: voices [20 - 30], mute
"#
    );
    let report = preflight(
        root.path(),
        &source,
        Some(SamplerCoveragePageRequest {
            offset: 0,
            limit: 8,
        }),
    );
    assert!(report.missing_sfz_samples.is_empty());
    let coverage = report.coverage;
    assert_eq!(coverage.unmapped_notes, 3);
    let [finding] = coverage.diagnostics.as_slice() else {
        panic!("{coverage:?}")
    };
    assert_eq!(finding.instrument, "voices.texture");
    assert_eq!(finding.placement_name.as_deref(), Some("looped"));
    assert_eq!(
        (finding.note, finding.velocity, finding.count),
        (79, 111, 3)
    );
    assert_eq!(finding.reason, SamplerCoverageReason::MissingKey);
    assert_eq!(
        finding.available_ranges,
        [SamplerCoverageRange { min: 77, max: 77 }]
    );
    assert!(!finding.entirely_unmapped);
    assert_eq!(
        finding.span.unwrap().text(&source),
        Some("@2 [F4 G4] w v=96 articulation=accent")
    );
    let page = coverage.page.unwrap();
    assert_eq!(page.total, 3);
    assert_eq!(
        page.occurrences
            .iter()
            .map(|item| (item.first.pass, item.first.time_samples))
            .collect::<Vec<_>>(),
        [(0, 48_000), (1, 144_000), (2, 240_000)]
    );
    assert!(page.occurrences.iter().all(|item| item.count == 1
        && item.first.event == finding.first.event
        && item.first.member == 1));
}

#[test]
fn sampler_coverage_distinguishes_velocity_and_key_gaps_for_shared_banks() {
    let root = bank(
        "<region> key=65 lovel=97 sample=tone.wav\n<region> key=65 lovel=100 hivel=110 sample=tone.wav\n",
    );
    let source = format!(
        r#"{HEADER}@clip chord
  - texture | preset: bank
    @0 F4 q v=97
    @2 F4 q v=96
@clip high
  - texture | preset: bank
    @0 F5 q v=96
@track row
  clip: chord [0 - 4]
  clip: high [0 - 4]
"#
    );
    let report = preflight(root.path(), &source, None).coverage;
    assert_eq!(report.unmapped_notes, 2);
    let [key, velocity] = report.diagnostics.as_slice() else {
        panic!("{report:?}")
    };
    assert_eq!(key.reason, SamplerCoverageReason::MissingKey);
    assert_eq!(key.instrument, "high.texture");
    assert!(key.entirely_unmapped);
    assert_eq!(velocity.reason, SamplerCoverageReason::MissingVelocity);
    assert_eq!(
        velocity.available_ranges,
        [SamplerCoverageRange { min: 97, max: 127 }]
    );
    assert!(!velocity.entirely_unmapped);

    std::fs::write(
        root.path().join("bank.sfz"),
        "<region> lokey=65 hikey=77 sample=tone.wav\n",
    )
    .unwrap();
    assert!(preflight(root.path(), &source, None).coverage.is_empty());
}

#[test]
fn sampler_coverage_keeps_partial_cycles_conditional_and_unconditional_layers_clean() {
    let root = bank("<region> key=60 seq_position=1 seq_length=2 sample=tone.wav\n");
    let source = format!(
        r#"{HEADER}@clip notes
  - piano | preset: bank
    @0 C4 q
    @2 C4 q
@track row
  clip: notes [0 - 4], x2
"#
    );
    let report = preflight(root.path(), &source, None).coverage;
    assert_eq!(report.unmapped_notes, 0);
    assert_eq!(report.partial_sequence_notes, 4);
    let [finding] = report.diagnostics.as_slice() else {
        panic!("{report:?}")
    };
    assert_eq!(finding.count, 4);
    assert_eq!(finding.severity, SamplerCoverageSeverity::Info);
    assert_eq!(
        finding.reason,
        SamplerCoverageReason::PartialSequence {
            covered_positions: 1,
            cycle_length: 2
        }
    );
    assert!(!finding.entirely_unmapped);

    for fallback in [" seq_position=2", ""] {
        std::fs::write(root.path().join("bank.sfz"), format!(
            "<region> key=60 seq_position=1 seq_length=2 sample=tone.wav\n<region> key=60{fallback} sample=tone.wav\n"
        )).unwrap();
        assert!(preflight(root.path(), &source, None).coverage.is_empty());
    }
}

#[test]
fn sampler_coverage_uses_selected_detector_routes_and_reports_missing_file_separately() {
    let root = bank("<region> key=60 sample=tone.wav\n");
    let source = format!(
        r#"{HEADER}@preset p | source: builtin, plugin: "builtin.open_synth"
@preset unused_bank | source: builtin, plugin: "builtin.sampler"
  params: {{sampler.sfz_file: "not-installed.sfz"}}
@bus sum
  effects:
    - duck | compression: threshold=-40dB, ratio=10:1, attack=0.1ms, release=100ms, knee=0dB, makeup=0dB, mix=100%
@clip lead
  - x | preset: p, routes: [sum]
    @0 A4 w
@clip key
  - kick | preset: bank, routes: [bus(sum).fx(duck).sidechain1: 100%]
    @0 F4 q
@clip elsewhere
  - y | preset: unused_bank
    @0 C4 q
@track selected
  clip: lead [0 - 4]
@track control
  clip: key [0 - 4]
@track unrelated
  clip: elsewhere [0 - 4]
"#
    );
    let project = oc_dsl::authored::parse(&source).unwrap();
    let run = |row: usize| {
        let (_, export) = super::super::row_preview(
            &project,
            &[project.tracks[row].id],
            48_000,
            Some(root.path()),
        )
        .unwrap()
        .lower_with_contributions()
        .unwrap();
        let export = export.unwrap();
        sampler_preflight(
            &project,
            &export.score,
            &export.contributions,
            SamplerPreflightOptions {
                root: Some(root.path()),
                ..SamplerPreflightOptions::default()
            },
        )
    };
    let found = run(0).unwrap();
    assert!(found.missing_sfz_samples.is_empty());
    assert_eq!(found.coverage.unmapped_notes, 1);
    assert_eq!(found.coverage.diagnostics[0].instrument, "key.kick");
    assert!(run(2).is_err());

    std::fs::write(
        root.path().join("bank.sfz"),
        "<region> key=65 sample=absent.wav\n",
    )
    .unwrap();
    let missing = run(0).unwrap();
    assert!(missing.coverage.is_empty());
    let [missing] = missing.missing_sfz_samples.as_slice() else {
        panic!("{missing:?}")
    };
    assert_eq!(
        (
            &*missing.preset,
            &*missing.sfz_path,
            missing.line,
            &*missing.sample
        ),
        ("bank", "bank.sfz", 1, "absent.wav")
    );
}

#[test]
fn sampler_coverage_bounds_groups_and_pages_omitted_individual_occurrences() {
    let root = bank("<region> key=60 sample=tone.wav\n");
    let total = MAX_SUMMARIES + 5;
    let mut source = format!("{HEADER}@clip notes\n  - piano | preset: bank\n");
    for at in 0..total {
        writeln!(source, "    @{at}q D4 q v={}", at + 1).unwrap();
    }
    writeln!(source, "@track row\n  clip: notes [0q - {total}q]").unwrap();
    let report = preflight(
        root.path(),
        &source,
        Some(SamplerCoveragePageRequest {
            offset: MAX_SUMMARIES + 2,
            limit: 2,
        }),
    )
    .coverage;
    assert_eq!(report.unmapped_notes, total);
    assert_eq!(report.diagnostics.len(), MAX_SUMMARIES);
    assert_eq!(report.omitted_occurrences, 5);
    let page = report.page.unwrap();
    assert_eq!(page.total, total);
    assert_eq!(page.occurrences.len(), 2);
    assert_eq!(usize::from(page.occurrences[0].velocity), MAX_SUMMARIES + 3);
    assert_eq!(usize::from(page.occurrences[1].velocity), MAX_SUMMARIES + 4);
}
