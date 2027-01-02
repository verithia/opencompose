//! Display the same authored rules for a freshly parsed document and for
//! edits or typed JSON that have no original source ranges.
use super::{authored, bytes};
use anyhow::{Result, bail};
use authored::validation::{Finding, Severity};
use oc_dsl::source_map::ByteSpan;
use oc_engine::authored_routes::{
    SamplerCoveragePageRequest, SamplerCoverageReport, SamplerPreflightOptions, sampler_preflight,
};
use serde_json::{Value, json};
use std::path::Path;

pub(super) fn require_valid(findings: &[Finding]) -> Result<()> {
    if let Some(error) = findings.iter().find(|f| f.severity() == Severity::Error) {
        bail!("{}: {error}. {}", error.code(), error.hint());
    }
    Ok(())
}

fn category(value: oc_dsl::authored::validation::Category) -> &'static str {
    use oc_dsl::authored::validation::Category::*;
    match value {
        Syntax => "syntax",
        Timing => "timing",
        Reference => "reference",
        Performance => "performance",
        Output => "output",
        Automation => "automation",
        Routing => "routing",
        Capacity => "capacity",
    }
}

fn severity(value: Severity) -> &'static str {
    match value {
        Severity::Error => "error",
        Severity::Warning => "warning",
    }
}

fn range(span: ByteSpan) -> Value {
    json!({"start":span.start(),"end":span.end()})
}

fn finding(f: &Finding) -> Value {
    let mut result = json!({
        "code":f.code(),"message":f.to_string(),"hint":f.hint(),
        "category":category(f.category()),
        "severity":severity(f.severity()),
        "owner":f.owner,"entry":f.entry,"kind":f.kind,
        "related":f.related.iter().copied().map(range).collect::<Vec<_>>()
    });
    if let Some(span) = f.span {
        result["start"] = span.start().into();
        result["end"] = span.end().into();
    }
    result
}

#[derive(Default)]
struct PlaybackCheck {
    page: Option<SamplerCoveragePageRequest>,
    coverage: SamplerCoverageReport,
}

fn collect(
    input: &Path,
    playback: Option<&mut PlaybackCheck>,
    diagnostics: &mut Vec<Value>,
) -> Result<()> {
    let data = bytes(input).inspect_err(|e| {
        diagnostics.push(json!({
            "code":"project.read", "category":"io", "severity":"error",
            "message":e.to_string()
        }));
    })?;
    let doc = authored::parse_bytes(&data, Default::default()).inspect_err(|error| {
        diagnostics.push(json!({
            "code":error.code(), "category":category(error.category()), "severity":severity(error.severity()),
            "message":error.kind.to_string(), "hint":error.hint(),
            "kind":error.kind, "subject":error.subject,
            "start":error.span.start(), "end":error.span.end()
        }));
    })?;
    let report = authored::validation::diagnostics(&doc);
    for warning in report.hints.iter() {
        diagnostics.push(json!({
            "code":warning.kind.authored_code(), "category":"timing", "severity":"warning",
            "message":warning.hint, "hint":warning.hint,
            "start":warning.span.start(), "end":warning.span.end()
        }));
    }
    diagnostics.extend(report.findings.iter().map(finding));
    require_valid(&report.findings)?;
    super::report_version(doc.project.version.as_deref())?;
    if let Some(playback) = playback {
        let mut preflight_error = |error: &anyhow::Error| {
            use authored::lowering::LowerError;
            if let Some(LowerError::PlacementProcessing(gaps)) = error.downcast_ref::<LowerError>()
            {
                for gap in &gaps.placements {
                    for &field in &gap.fields {
                        let mut item = json!({
                            "code": "project.placement_processing",
                            "category": "playback",
                            "severity": "error",
                            "owner": gap.row,
                            "placement": gap,
                            "field": field,
                            "hint": gap.hint(field),
                            "message": gap.to_string(),
                        });
                        if let Some(span) = source_line(&doc, gap.placement_id.0)
                            .and_then(|line| field.span(doc.source.text, line))
                        {
                            item["start"] = json!(span.start());
                            item["end"] = json!(span.end());
                        }
                        diagnostics.push(item);
                    }
                }
                if gaps.omitted > 0 {
                    diagnostics.push(json!({
                        "code": "project.placement_processing_omitted",
                        "category": "playback",
                        "severity": "error",
                        "omitted": gaps.omitted,
                        "message": format!("{} additional placements have unsupported processing.", gaps.omitted),
                    }));
                }
                return;
            }
            diagnostics.push(json!({
                "code":"project.preflight", "category":"playback", "severity":"error",
                "message":error.to_string()
            }));
        };
        let project = &doc.project;
        let root = Some(super::root(input));
        let sample_rate = 48_000;
        if !oc_engine::authored_routes::has_sfz_samplers(project) {
            return super::validate_playback(project, input).inspect_err(preflight_error);
        }
        let caps =
            super::playback_capabilities(project, input).inspect_err(&mut preflight_error)?;
        let export = project
            .lower_playback_with_contributions(&caps)
            .map_err(anyhow::Error::from)
            .inspect_err(&mut preflight_error)?;
        let report = sampler_preflight(
            project,
            &export.score,
            &export.contributions,
            SamplerPreflightOptions {
                cache: None,
                root,
                sample_rate,
                source_span: Some(&|id| source_line(&doc, id)),
                page: playback.page,
            },
        )
        .map_err(anyhow::Error::msg)
        .inspect_err(preflight_error)?;
        if !report.missing_sfz_samples.is_empty() {
            for item in &report.missing_sfz_samples {
                diagnostics.push(json!({
                    "code": "sampler.missing_sample",
                    "category": "playback",
                    "severity": "error",
                    "preset": item.preset,
                    "sfz_path": item.sfz_path,
                    "line": item.line,
                    "sample": item.sample,
                    "partial_render": item.partial_render,
                    "message": item.to_string(),
                }));
            }
            bail!(
                "{}",
                report
                    .missing_sfz_samples
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join("\n")
            );
        }
        for item in &report.coverage.diagnostics {
            let mut diagnostic = serde_json::to_value(item)?;
            diagnostic["category"] = json!("playback");
            diagnostic["message"] = json!(item.to_string());
            if let Some(span) = item.span {
                diagnostic["start"] = json!(span.start());
                diagnostic["end"] = json!(span.end());
            }
            diagnostics.push(diagnostic);
        }
        playback.coverage = report.coverage;
        super::preflight(project, &export.score, input).inspect_err(|error| {
            diagnostics.push(json!({
                "code":"project.preflight", "category":"playback", "severity":"error",
                "message":error.to_string()
            }));
        })?;
    }
    Ok(())
}

pub(super) fn source_line(doc: &authored::Document<'_>, id: u64) -> Option<ByteSpan> {
    doc.lines
        .get(usize::try_from(id.checked_sub(1)?).ok()?)
        .copied()
        .filter(|span| span.start() < span.end())
}

pub fn check(input: &Path, json: bool) -> Result<()> {
    print_check(input, json, None)
}

pub fn validate(input: &Path, json: bool, sampler_offset: Option<usize>) -> Result<()> {
    let page = sampler_offset.map(|offset| SamplerCoveragePageRequest { offset, limit: 32 });
    print_check(
        input,
        json,
        Some(PlaybackCheck {
            page,
            ..Default::default()
        }),
    )
}

fn print_check(input: &Path, json: bool, mut playback: Option<PlaybackCheck>) -> Result<()> {
    let mut diagnostics = vec![];
    let result = collect(input, playback.as_mut(), &mut diagnostics);
    let coverage = playback.map_or_else(SamplerCoverageReport::default, |check| check.coverage);
    if json {
        let mut answer = json!({"valid":result.is_ok(),"diagnostics":diagnostics});
        if !coverage.is_empty() || coverage.page.is_some() {
            let mut sampler = serde_json::to_value(coverage)?;
            sampler
                .as_object_mut()
                .expect("sampler report object")
                .remove("diagnostics");
            answer["sampler_coverage"] = sampler;
        }
        println!("{}", serde_json::to_string_pretty(&answer)?);
    } else {
        let mut messages = vec![];
        for diagnostic in &diagnostics {
            let code = diagnostic["code"].as_str().unwrap_or_default();
            let message = diagnostic["message"].as_str().unwrap_or_default();
            messages.push(format!("{code}: {message}"));
            if let Some(hint) = diagnostic["hint"].as_str()
                && hint != message
            {
                messages.push(hint.to_owned());
            }
        }
        if result.is_err() {
            bail!("{}", messages.join("\n"));
        }
        for message in messages {
            eprintln!("{message}");
        }
        print_omitted_sampler_occurrences(&coverage);
        println!("Valid: {}", input.display());
    }
    result
}

pub fn print_sampler_coverage(coverage: &SamplerCoverageReport) {
    for diagnostic in &coverage.diagnostics {
        eprintln!("{diagnostic}");
    }
    print_omitted_sampler_occurrences(coverage);
}

fn print_omitted_sampler_occurrences(coverage: &SamplerCoverageReport) {
    if coverage.omitted_occurrences > 0 {
        eprintln!(
            "{} additional sampler occurrences. Use ocp validate --json --sampler-offset 0 for details.",
            coverage.omitted_occurrences
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collect(input: &Path, playback: bool, diagnostics: &mut Vec<Value>) -> Result<()> {
        super::collect(
            input,
            playback.then(PlaybackCheck::default).as_mut(),
            diagnostics,
        )
    }

    #[test]
    fn placement_playback_diagnostics_locate_the_field_on_the_reused_clip_occurrence() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("placement.ocp");
        let base = r#"@ocp "0.1.0"
@project "Placement"
  tempo: 120
@preset tone | source: builtin, plugin: "builtin.open_synth"
@clip held
  - part | preset: tone, vol: -16dB
    @0 D4 4q v=80
@track "A"
  clip: held [0 - 4], name: first
@track "🌊 B"
  clip: held [4 - 8]"#;
        for (option, field) in [
            ("", None),
            (", trim: -6dB", None),
            (", fade_in: 1s", Some("fade_in")),
            (", fade_out: 1s", Some("fade_out")),
            (", stereo_offset: 0.003s", Some("stereo_offset")),
            (", crossfade: 100ms", Some("crossfade")),
        ] {
            for alias in ["", ", name: \"quoted, fade_in: 1s\""] {
                let text = format!("{base}{alias}{option} // outside the field");
                std::fs::write(&path, &text).unwrap();
                let mut diagnostics = Vec::new();
                assert!(collect(&path, false, &mut diagnostics).is_ok());
                let result = collect(&path, true, &mut diagnostics);
                let Some(field) = field else {
                    assert!(result.is_ok(), "{diagnostics:?}");
                    continue;
                };
                assert!(result.is_err());
                let [item] = diagnostics.as_slice() else {
                    panic!("{diagnostics:?}");
                };
                let parsed = authored::parse(&text).unwrap();
                let row = &parsed.tracks[1];
                assert_eq!(item["code"], "project.placement_processing");
                assert_eq!(item["owner"], row.name);
                assert_eq!(item["placement"]["row_id"], row.id.0);
                assert_eq!(item["placement"]["placement_id"], row.placements[0].id.0);
                assert_eq!(
                    item["placement"]["placement_name"],
                    json!(row.placements[0].name)
                );
                assert_eq!(item["placement"]["clip"], "held");
                assert_eq!(item["placement"]["clip_kind"], "instrument");
                assert_eq!(item["field"], field);
                let start = item["start"].as_u64().unwrap() as usize;
                let end = item["end"].as_u64().unwrap() as usize;
                assert_eq!(&text[start..end], &option[2..]);
                assert_eq!(start, base.len() + alias.len() + 2);

                std::fs::write(&path, format!("{base}{alias}{option}, mute")).unwrap();
                diagnostics.clear();
                assert!(
                    collect(&path, true, &mut diagnostics).is_ok(),
                    "{diagnostics:?}"
                );
            }
        }
    }

    #[test]
    fn check_and_preflight_identify_the_same_invalid_insert_before_loading_audio() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("insert.ocp");
        let text =
            "@preset Tone | source: builtin\n  effects:\n    - texture | exciter: low_freq=6200Hz";
        std::fs::write(&path, text).unwrap();
        for playback in [false, true] {
            let mut diagnostics = Vec::new();
            assert!(collect(&path, playback, &mut diagnostics).is_err());
            let [error] = diagnostics.as_slice() else {
                panic!("expected one insert error, got {diagnostics:?}");
            };
            assert_eq!(error["code"], "authored.invalid_value");
            assert_eq!(error["owner"], "Tone");
            assert_eq!(error["entry"], "texture");
            assert_eq!(error["start"], text.find("6200Hz").unwrap());
            assert_eq!(error["end"], text.len());
        }
    }

    #[test]
    fn check_reports_removed_syntax_with_the_parser_diagnostic() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("old.ocp");
        let directives = [
            "@audio_clip",
            "@vocal_tune",
            "@vocal_harmony",
            "@automation",
            "@gain_automation",
        ];
        let fields = [
            "automation",
            "gain_automation",
            "playlist_rows",
            "playlist_lane",
            "preset",
            "instrument",
            "engine",
            "engine_params",
            "channel",
            "ch",
            "port",
            "pair",
            "output",
            "effects",
            "mix",
            "vol",
            "volume",
            "pan",
            "route",
            "routes",
            "send",
            "performance",
            "events",
            "hits",
            "repeat",
            "id",
            "extends",
            "patch",
            "solo",
            "muted",
            "transpose",
            "offset",
            "loop",
            "trim",
            "fade_in",
            "fade_out",
            "take",
            "take_group",
            "stereo_offset",
            "crossfade",
        ];

        for (spelling, text) in directives
            .into_iter()
            .map(|spelling| (spelling, format!("{spelling} old")))
            .chain(
                fields
                    .into_iter()
                    .map(|spelling| (spelling, format!("@track \"🌊\" | {spelling}: old"))),
            )
        {
            let error = authored::parse(&text).unwrap_err();
            let authored::DiagnosticKind::Removed {
                spelling: rejected,
                replacement,
            } = &error.kind
            else {
                panic!("{text}: {error:?}");
            };
            assert_eq!(rejected, spelling, "{text}");
            assert!(!replacement.is_empty(), "{text}");
            assert_eq!(error.span.text(&text), Some(spelling), "{text}");

            std::fs::write(&path, &text).unwrap();
            let mut diagnostics = Vec::new();
            assert!(collect(&path, false, &mut diagnostics).is_err(), "{text}");
            let [diagnostic] = diagnostics.as_slice() else {
                panic!("{text}: expected one diagnostic, got {diagnostics:?}");
            };
            assert_eq!(diagnostic["severity"], "error", "{text}");
            assert_eq!(diagnostic["code"], error.code(), "{text}");
            assert_eq!(diagnostic["hint"], error.hint(), "{text}");
            assert_eq!(diagnostic["message"], error.kind.to_string(), "{text}");
            assert_eq!(diagnostic["start"], error.span.start(), "{text}");
            assert_eq!(diagnostic["end"], error.span.end(), "{text}");
        }
    }

    #[test]
    fn validate_reports_missing_sfz_sample_while_syntax_check_stays_fast() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.wav"), b"RIFF").unwrap();
        std::fs::write(
            dir.path().join("missing.sfz"),
            "<region> key=60 seq_length=3 seq_position=1 sample=a.wav\n\
             <region> key=60 seq_length=3 seq_position=2 sample=a.wav\n\
             <region> key=60 seq_length=3 seq_position=3 sample=absent.wav\n",
        )
        .unwrap();
        let ocp = dir.path().join("missing.ocp");
        std::fs::write(
            &ocp,
            r#"@project "Probe"
  tempo: 120
@preset Keys | source: builtin, plugin: "builtin.sampler"
  params: {sampler.sfz_file: "missing.sfz"}
@clip tones
  - Tone | preset: Keys
    @0 C4 0.5q v=110

@track "Probe"
  clip: tones [0 - 2]
"#,
        )
        .unwrap();

        let mut syntax_diags = Vec::new();
        assert!(collect(&ocp, false, &mut syntax_diags).is_ok());
        assert!(syntax_diags.is_empty());

        let mut playback_diags = Vec::new();
        assert!(collect(&ocp, true, &mut playback_diags).is_err());
        let item = playback_diags
            .iter()
            .find(|d| d["code"] == "sampler.missing_sample")
            .expect("expected structured sampler.missing_sample diagnostic");
        assert_eq!(item["preset"], "Keys");
        assert_eq!(item["sfz_path"], "missing.sfz");
        assert_eq!(item["line"], 3);
        assert_eq!(item["sample"], "absent.wav");
        assert_eq!(item["partial_render"], true);
    }

    #[test]
    fn validate_preserves_synth_capability_warning_spans_and_remains_valid() {
        let dir = tempfile::tempdir().unwrap();
        let ocp = dir.path().join("synth.ocp");
        let source = "@project \"Probe\"\n@preset p | source: builtin, plugin: \"builtin.open_synth\"\n  params: {osc.a.warp_mode: 39, osc.b.waveform: 5}\n";
        std::fs::write(&ocp, source).unwrap();

        let mut diagnostics = Vec::new();
        assert!(collect(&ocp, false, &mut diagnostics).is_ok());
        assert!(
            !diagnostics
                .iter()
                .any(|d| d["code"] == "authored.synth_no_effect")
        );
        let item = diagnostics
            .iter()
            .find(|d| d["code"] == "authored.synth_missing_source")
            .unwrap();
        assert_eq!(item["severity"], "warning");
        let start = item["start"].as_u64().unwrap() as usize;
        let end = item["end"].as_u64().unwrap() as usize;
        assert_eq!(&source[start..end], "5");
    }

    #[test]
    fn validate_surfaces_unit_preserving_decimal_warnings_with_unicode_spans() {
        let dir = tempfile::tempdir().unwrap();
        let ocp = dir.path().join("timing.ocp");
        let source = r#"@project "测试"
  tempo: 120
@preset p | source: builtin, plugin: "builtin.open_synth"
@clip "乐段"
  - "音色" | preset: p
    @1q+0.014h C4 0.014h.

@track "主唱"
  clip: "乐段" [0.014h - 4q+0.014w]
"#;
        std::fs::write(&ocp, source).unwrap();

        let mut diagnostics = Vec::new();
        assert!(collect(&ocp, false, &mut diagnostics).is_ok());
        assert_eq!(diagnostics.len(), 4, "{diagnostics:?}");

        for (diag, expected_slice, expected_exact) in [
            (&diagnostics[0], "0.014h", "7/250q"),
            (&diagnostics[1], "0.014h.", "21/500q"),
            (&diagnostics[2], "0.014h", "7/250q"),
            (&diagnostics[3], "0.014w", "7/125q"),
        ] {
            assert_eq!(diag["severity"], "warning");
            assert_eq!(diag["code"], "authored.decimal_coefficient");
            let start = diag["start"].as_u64().unwrap() as usize;
            let end = diag["end"].as_u64().unwrap() as usize;
            assert_eq!(&source[start..end], expected_slice);
            assert!(
                diag["hint"].as_str().unwrap().contains(expected_exact),
                "{diag:?}"
            );
        }
        // Reading diagnostics leaves the source file untouched.
        assert_eq!(std::fs::read_to_string(&ocp).unwrap(), source);
    }
}
