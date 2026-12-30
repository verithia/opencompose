//! Admit synchronized render artifacts and keep their frame identity in the report.

use std::path::Path;
use std::sync::atomic::AtomicBool;

use oc_engine::analysis::{
    ComparisonCancellation, ProjectClockWav, check_project_clock_comparison_budget,
    compare_project_clock_buffers_cancellable, read_project_clock_pair_cancellable,
};
use oc_engine::render_cache::{MediaDependency, TapDependencies};
use serde::Serialize;
use serde_json::Value;

use crate::agent_tools::audio_analysis::CompareArgs;
use crate::render_clock::{
    self, ArtifactClock, DependencyScope, FrameSpan, RenderClock, RenderSource, RenderValidity,
};

use super::{ToolError, to_value};

mod musical;

#[derive(Serialize)]
struct ClockEvidence<'a> {
    schema: &'static str,
    same_capture: bool,
    across_edits: bool,
    overlap: FrameSpan,
    overlap_frames: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    dependency_changes: Option<DependencyChanges<'a>>,
    reference: SourceEvidence<'a>,
    candidate: SourceEvidence<'a>,
}

#[derive(Serialize)]
pub(crate) struct DependencyChanges<'a> {
    added_media: Vec<&'a MediaDependency>,
    removed_media: Vec<&'a MediaDependency>,
}

#[derive(Serialize)]
struct SourceEvidence<'a> {
    context: RenderClock,
    source: &'a RenderSource,
    file_span: FrameSpan,
    output_sha256: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    dependencies: Option<&'a TapDependencies>,
}

impl<'a> SourceEvidence<'a> {
    fn new(clock: &'a ArtifactClock, frames: usize) -> Self {
        Self {
            context: clock.context.receipt(),
            source: &clock.source,
            file_span: FrameSpan {
                start_frame: clock.context.file_start_frame,
                end_frame_exclusive: clock.context.file_start_frame + frames as u64,
            },
            output_sha256: &clock.output_sha256,
            dependencies: clock.dependencies.as_ref(),
        }
    }
}

/// A revision pair admits only the declared change of document state.
/// Sample support, clock, latency, dependencies and source still have to match.
fn check_context<'a>(
    before: &'a ArtifactClock,
    after: &'a ArtifactClock,
    pair: Option<&[String; 2]>,
) -> Result<Option<DependencyChanges<'a>>, ToolError> {
    let reference = &before.context;
    let candidate = &after.context;
    if reference.project_id != candidate.project_id {
        return Err(ToolError::new(
            "project_clock_project_mismatch",
            "Project-clock inputs must belong to the same project",
        ));
    }
    let mut expected_context = reference.clone();
    if let Some(pair) = pair {
        check_revision_pair(before, after, pair)?;
        if reference.musical_clock_sha256.is_none()
            || reference.musical_clock_sha256 != candidate.musical_clock_sha256
        {
            return Err(ToolError::new(
                "project_clock_grid_mismatch",
                "The tempo or meter map changed or is unavailable. Supply musical_range to resolve the passage at each revision.",
            ));
        }
        expected_context.revision = candidate.revision;
        expected_context.content_epoch = candidate.content_epoch;
        expected_context.dsl_sha.clone_from(&candidate.dsl_sha);
    } else if reference.revision != candidate.revision
        || reference.content_epoch != candidate.content_epoch
        || reference.dsl_sha != candidate.dsl_sha
        || reference.provisional != candidate.provisional
    {
        return Err(ToolError::new(
            "project_clock_revision_mismatch",
            "Project-clock inputs must share a document revision and content epoch",
        ));
    }
    if reference.requested != candidate.requested
        || reference.realized != candidate.realized
        || reference.project_origin_frame != candidate.project_origin_frame
        || reference.file_start_frame != candidate.file_start_frame
        || reference.sample_rate != candidate.sample_rate
        || reference.channels != candidate.channels
    {
        return Err(ToolError::new(
            "project_clock_span_mismatch",
            "Project-clock inputs must share the same native rate, layout, origin and frame span",
        ));
    }
    let dependency_changes = if reference.capture_id == candidate.capture_id {
        None
    } else if pair.is_some() {
        let changes = revision_dependencies(before, after)?;
        expected_context.dependency_scope = candidate.dependency_scope;
        Some(changes)
    } else {
        let document_only = |clock: &ArtifactClock| {
            clock.context.dependency_scope == DependencyScope::Document
                && clock
                    .dependencies
                    .as_ref()
                    .is_none_or(|proof| proof.deterministic && proof.media.is_empty())
        };
        if !document_only(before) || !document_only(after) {
            return Err(ToolError::new(
                "project_clock_capture_mismatch",
                "Use one render capture or supply two committed revisions with verified tap dependencies.",
            ));
        }
        None
    };
    expected_context
        .capture_id
        .clone_from(&candidate.capture_id);
    if pair.is_some()
        && before
            .source
            .stage
            .as_ref()
            .map(|stage| stage.tap_trim_frames)
            != after
                .source
                .stage
                .as_ref()
                .map(|stage| stage.tap_trim_frames)
    {
        return Err(ToolError::new(
            "project_clock_context_mismatch",
            "The selected stage compensation changed. Supply musical_range to resolve the passage independently.",
        ));
    }
    expected_context
        .musical_grid
        .clone_from(&candidate.musical_grid);
    if expected_context != *candidate {
        return Err(ToolError::new(
            "project_clock_context_mismatch",
            "Project-clock inputs must share render timing and settings",
        ));
    }
    Ok(dependency_changes)
}

fn check_revision_pair(
    before: &ArtifactClock,
    after: &ArtifactClock,
    [left, right]: &[String; 2],
) -> Result<(), ToolError> {
    let reference = &before.context;
    let candidate = &after.context;
    if reference.project_id != candidate.project_id {
        return Err(ToolError::new(
            "project_clock_project_mismatch",
            "Project-clock inputs must belong to the same project",
        ));
    }
    if left.is_empty()
        || right.is_empty()
        || left == right
        || left != &reference.capture_id
        || right != &candidate.capture_id
        || reference.provisional
        || candidate.provisional
        || reference.revision == candidate.revision
    {
        return Err(ToolError::new(
            "project_clock_pair_mismatch",
            "Supply the ordered capture IDs of two distinct committed revisions.",
        ));
    }
    if !before.source.same_tap(&after.source) {
        return Err(ToolError::new(
            "project_clock_signal_mismatch",
            "Choose the same authored tap and output ports on both revisions.",
        ));
    }
    Ok(())
}

fn revision_dependencies<'a>(
    before: &'a ArtifactClock,
    after: &'a ArtifactClock,
) -> Result<DependencyChanges<'a>, ToolError> {
    let (Some(left), Some(right)) = (&before.dependencies, &after.dependencies) else {
        return Err(ToolError::new(
            "project_clock_capture_mismatch",
            "Render both committed revisions with per-tap dependency evidence.",
        ));
    };
    compare_dependencies(left, right)
}

pub(crate) fn compare_dependencies<'a>(
    before: &'a TapDependencies,
    after: &'a TapDependencies,
) -> Result<DependencyChanges<'a>, ToolError> {
    if before.engine_build != after.engine_build {
        return Err(ToolError::new(
            "project_clock_renderer_mismatch",
            "Capture both revisions with the same renderer build.",
        ));
    }
    if !before.deterministic || !after.deterministic {
        let reasons =
            |proof: &TapDependencies| serde_json::to_string(&proof.issues).unwrap_or_default();
        return Err(ToolError::new(
            "project_clock_dependencies_unverified",
            format!(
                "The selected tap has unverified dependencies. Reference issues {}. Candidate issues {}.",
                reasons(before),
                reasons(after),
            ),
        ));
    }
    for left in &before.media {
        if let Some(right) = after.media.iter().find(|right| {
            (left.location_id == right.location_id || left.reference_id == right.reference_id)
                && (left.sha256 != right.sha256 || left.encoded_bytes != right.encoded_bytes)
        }) {
            return Err(ToolError::new(
                "project_clock_media_changed",
                format!(
                    "An existing tap dependency changed content. Reference SHA-256 {}. Candidate SHA-256 {}.",
                    left.sha256, right.sha256,
                ),
            ));
        }
    }
    Ok(DependencyChanges {
        added_media: after.media.difference(&before.media).collect(),
        removed_media: before.media.difference(&after.media).collect(),
    })
}

fn check_source(side: &str, clock: &ArtifactClock) -> Result<(), ToolError> {
    if clock.context.partial_render || clock.source.validity == RenderValidity::Partial {
        return Err(ToolError::new(
            "project_clock_partial_source",
            format!("The {side} project-clock source is a partial render"),
        ));
    }
    if clock.source.validity == RenderValidity::Absent {
        return Err(ToolError::new(
            "project_clock_absent_source",
            format!("The {side} source is absent from the project-clock capture"),
        ));
    }
    Ok(())
}

fn open(
    side: &str,
    path: &Path,
    clock: &ArtifactClock,
    flag: Option<&AtomicBool>,
    cancel: ComparisonCancellation<'_>,
) -> Result<oc_audio::bounded_file::BoundedRegularFile, ToolError> {
    cancel.check()?;
    let opened = render_clock::open_verified(path, clock, flag);
    cancel.check()?;
    opened.map_err(|error| {
        ToolError::new(
            "project_clock_artifact_changed",
            format!("The {side} input: {error}"),
        )
    })
}

pub(super) fn compare(
    args: CompareArgs,
    flag: Option<&AtomicBool>,
    cancel: ComparisonCancellation<'_>,
    retained: bool,
) -> Result<Value, ToolError> {
    if args.reference_start.is_some()
        || args.candidate_start.is_some()
        || args.duration.is_some()
        || args.allow_mismatch == Some(true)
        || args.listen == Some(true)
        || args.listening_only == Some(true)
        || args.channel.is_some()
        || args.clip_sample_rate.is_some()
    {
        return Err(ToolError::new(
            "project_clock_arguments",
            "Project-clock comparison uses complete synchronized WAVs. Choose the passage with render_range and omit comparison offsets, conversion and listening options.",
        ));
    }
    let reference_path = Path::new(&args.reference);
    let candidate_path = Path::new(&args.candidate);
    let stems = args.stems.unwrap_or(false);
    let read = |side: &str, path: &Path| {
        cancel.check()?;
        let metadata = if retained {
            render_clock::read_retained(path)
        } else {
            render_clock::read(path)
        };
        metadata.map_err(|error| {
            ToolError::new(
                "project_clock_metadata",
                format!("The {side} input: {error}"),
            )
        })
    };
    let reference = read("reference", reference_path)?;
    let candidate = read("candidate", candidate_path)?;
    if args.musical_range.is_some() {
        return musical::compare(&args, &reference, &candidate, flag, cancel);
    }
    let dependency_changes = check_context(&reference, &candidate, args.revision_pair.as_ref())?;
    let context = &reference.context;
    let span = context.realized;
    let frames = usize::try_from(span.end_frame_exclusive - span.start_frame).map_err(|_| {
        ToolError::new(
            "project_clock_span_mismatch",
            "Project span is out of range",
        )
    })?;
    check_source("reference", &reference)?;
    check_source("candidate", &candidate)?;
    check_project_clock_comparison_budget(context.sample_rate, frames, context.channels, stems)
        .map_err(|error| ToolError::new("project_clock_budget", error))?;

    let reference_file = open("reference", reference_path, &reference, flag, cancel)?;
    let candidate_file = open("candidate", candidate_path, &candidate, flag, cancel)?;
    let input = |path, file| ProjectClockWav {
        path,
        file,
        frames,
        sample_rate: context.sample_rate,
        channels: context.channels,
    };
    let pair = read_project_clock_pair_cancellable(
        input(
            reference_path,
            reference_file
                .handle()
                .try_clone()
                .map_err(|error| error.to_string())?,
        ),
        input(
            candidate_path,
            candidate_file
                .handle()
                .try_clone()
                .map_err(|error| error.to_string())?,
        ),
        stems,
        cancel,
    );
    cancel.check()?;
    for file in [&reference_file, &candidate_file] {
        render_clock::check_unchanged(file)
            .map_err(|error| ToolError::new("project_clock_artifact_changed", error))?;
    }
    let pair = pair.map_err(|error| ToolError::new("project_clock_wav", error))?;
    let report = compare_project_clock_buffers_cancellable(
        &args.reference,
        &pair.reference.buffer,
        &args.candidate,
        &pair.candidate.buffer,
        stems,
        cancel,
    )?;
    let evidence = ClockEvidence {
        schema: "oc.project_clock_comparison.v1",
        same_capture: context.capture_id == candidate.context.capture_id,
        across_edits: args.revision_pair.is_some(),
        overlap: span,
        overlap_frames: report.measurement_validity.aligned_pcm_frames,
        dependency_changes,
        reference: SourceEvidence::new(&reference, frames),
        candidate: SourceEvidence::new(&candidate, frames),
    };
    let mut result = to_value(report)?;
    result["project_clock"] = to_value(evidence)?;
    cancel.check()?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_tools::audio_analysis::dispatch_cancellable;
    use crate::render_clock::{ARTIFACT_SCHEMA, RenderTap};
    use crate::tool_registry::ToolId;
    use serde_json::json;

    #[test]
    fn synchronized_wav_pair_preserves_clock_and_source_identity() {
        let temp = tempfile::tempdir().unwrap();
        let reference = temp.path().join("reference.wav");
        let candidate = temp.path().join("candidate.wav");
        let rate = 48_000;
        let frames = 24_000;
        let delay = 240;
        let mut random = 123_u32;
        let samples: Vec<_> = (0..frames)
            .flat_map(|_| {
                random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let sample = (random as f32 / u32::MAX as f32 - 0.5) * 0.2;
                [sample, sample]
            })
            .collect();
        let mut delayed = samples.clone();
        delayed.rotate_right(2 * delay);
        delayed[..2 * delay].fill(0.0);
        let write_wav = |path: &Path, samples: &[f32]| {
            oc_engine::wav::write_stereo_f32_wav(path, samples, rate).unwrap();
        };
        write_wav(&reference, &samples);
        write_wav(&candidate, &delayed);
        let span = FrameSpan {
            start_frame: 96_000,
            end_frame_exclusive: 96_000 + frames as u64,
        };
        let context = RenderClock {
            capture_id: "fixture-capture".into(),
            project_id: "fixture-project".into(),
            revision: 3,
            content_epoch: 12,
            dsl_sha: "ab".repeat(32),
            musical_clock_sha256: Some("cd".repeat(32)),
            musical_grid: None,
            provisional: false,
            dependency_scope: DependencyScope::Document,
            sample_rate: rate,
            channels: 2,
            requested: span,
            realized: span,
            project_origin_frame: 0,
            file_start_frame: 0,
            timing: oc_engine::render_cache::RangeClockTiming {
                pre_master_alignment_frames: 256,
                tail_frames: 9_600,
                ..Default::default()
            },
            warmup_frames: 96_000,
            zero_padded_frames: 0,
            plugin_pre_roll_seconds: 0.0,
            partial_render: false,
        };
        let artifact = |path: &Path, track_index, owner_id| {
            let (output_sha256, encoded_bytes) = render_clock::fingerprint(path, None).unwrap();
            ArtifactClock {
                schema: ARTIFACT_SCHEMA.into(),
                context: context.clone(),
                source: RenderSource {
                    tap: RenderTap::VisibleRowTrackOutputs,
                    validity: RenderValidity::Present,
                    track_index: Some(track_index),
                    bus: None,
                    detector: None,
                    stage: None,
                    owner_id: Some(owner_id),
                    outputs: Vec::new(),
                    attribution_limits: Vec::new(),
                    mix_sum_member: false,
                },
                output_sha256,
                encoded_bytes,
                dependencies: Some(TapDependencies::new()),
            }
        };
        let write_sidecar = |path: &Path, clock: &ArtifactClock| {
            render_clock::write(&render_clock::sidecar_path(path), clock).unwrap();
        };
        let reference_clock = artifact(&reference, 0, 11);
        let mut candidate_clock = artifact(&candidate, 1, 96);
        write_sidecar(&reference, &reference_clock);
        write_sidecar(&candidate, &candidate_clock);
        let call = |reference: &Path, candidate: &Path| {
            dispatch_cancellable(
                ToolId::AudioCompare,
                &json!({"reference": reference, "candidate": candidate, "alignment": "project_clock"}),
                None,
            )
        };
        let unsupported = dispatch_cancellable(
            ToolId::AudioCompare,
            &json!({"reference": reference, "candidate": candidate, "alignment": "project_clock", "duration": 0.5}),
            None,
        )
        .unwrap_err();
        assert_eq!(unsupported.kind(), Some("project_clock_arguments"));
        for (left, right, owner, lag) in [
            (&reference, &candidate, 11, 240),
            (&candidate, &reference, 96, -240),
        ] {
            let report = call(left, right).unwrap();
            assert_eq!(report["alignment"]["measured_lag_samples"], lag);
            assert_eq!(report["alignment"]["applied_shift_samples"], 0);
            let clock = &report["project_clock"];
            assert_eq!(clock["reference"]["source"]["owner_id"], owner);
            assert_eq!(
                clock["reference"]["context"]["timing"]["pre_master_alignment_frames"],
                256
            );
            assert_eq!(clock["reference"]["file_span"]["start_frame"], 0);
            assert_eq!(
                clock["reference"]["file_span"]["end_frame_exclusive"],
                frames
            );
            assert_eq!(clock["overlap"], json!(span));
        }

        candidate_clock.context.revision += 1;
        write_sidecar(&candidate, &candidate_clock);
        assert_eq!(
            call(&reference, &candidate).unwrap_err().kind(),
            Some("project_clock_revision_mismatch"),
        );
        // Real WAVs, same native support. No correction is applied even
        // when the measured lag is nonzero.
        let compare_versions = |left: &str, right: &str| {
            dispatch_cancellable(
                ToolId::AudioCompare,
                &json!({"reference":reference, "candidate":candidate,"alignment":"project_clock",
                "revision_pair":[left,right]}),
                None,
            )
        };
        let version_pair = || compare_versions("fixture-capture", "candidate-capture");
        let mut version = candidate_clock.clone();
        version.context.capture_id = "candidate-capture".into();
        version.context.content_epoch += 1;
        version.context.dsl_sha = "de".repeat(32);
        write_sidecar(&candidate, &version);
        assert_eq!(
            version_pair().unwrap_err().kind(),
            Some("project_clock_signal_mismatch")
        );
        version.source = reference_clock.source.clone();
        write_sidecar(&candidate, &version);
        let pair = version_pair().unwrap();
        assert_eq!(pair["project_clock"]["across_edits"], true);
        assert_eq!(pair["alignment"]["applied_shift_samples"], 0);
        assert_eq!(pair["alignment"]["measured_lag_samples"], 240);
        let (text, paged) = crate::ai::agent_loop::wire::bounded(&pair, false, "clock-proof");
        assert!(paged);
        let summary: Value = serde_json::from_str(&text).unwrap();
        let summary = &summary["measurement_validity_preview"];
        assert_eq!(summary["alignment"]["measured_lag_samples"], 240);
        assert!(summary["sample"]["max_abs_difference"].as_f64().unwrap() > 0.0);
        assert_eq!(summary["sample"], pair["sample"]);
        assert_eq!(summary["alignment"]["applied_shift_samples"], 0);
        assert_eq!(
            summary["project_clock"]["candidate"]["capture_id"],
            "candidate-capture"
        );
        assert_eq!(
            compare_versions("candidate-capture", "fixture-capture")
                .unwrap_err()
                .kind(),
            Some("project_clock_pair_mismatch")
        );
        version.source.outputs.push(render_clock::RenderOutput {
            clip_id: 2,
            placement_ids: vec![3],
            instrument_id: Some(7),
            preset_id: Some(11),
            output_id: Some(13),
            port: Some(2),
            captured: true,
            timing: None,
        });
        write_sidecar(&candidate, &version);
        assert_eq!(
            version_pair().unwrap_err().kind(),
            Some("project_clock_signal_mismatch")
        );
        let bus = RenderSource {
            tap: RenderTap::BusOutput,
            track_index: None,
            bus: Some("room".into()),
            owner_id: Some(29),
            ..reference_clock.source.clone()
        };
        let mut bus_reference = reference_clock.clone();
        bus_reference.source = bus.clone();
        write_sidecar(&reference, &bus_reference);
        version.source = bus.clone();
        write_sidecar(&candidate, &version);
        let bus_pair = version_pair().unwrap();
        assert_eq!(
            bus_pair["project_clock"]["candidate"]["source"]["tap"],
            "bus_output"
        );
        assert_eq!(
            bus_pair["project_clock"]["candidate"]["source"]["bus"],
            "room"
        );
        assert_eq!(
            bus_pair["project_clock"]["candidate"]["source"]["owner_id"],
            29
        );
        for changed in [
            RenderSource {
                bus: Some("other room".into()),
                ..bus.clone()
            },
            RenderSource {
                owner_id: Some(30),
                ..bus.clone()
            },
        ] {
            version.source = changed;
            write_sidecar(&candidate, &version);
            assert_eq!(
                version_pair().unwrap_err().kind(),
                Some("project_clock_signal_mismatch")
            );
        }
        version.source = RenderSource {
            owner_id: None,
            ..bus
        };
        write_sidecar(&candidate, &version);
        assert_eq!(
            version_pair().unwrap_err().kind(),
            Some("project_clock_metadata")
        );
        let detector = RenderSource {
            tap: RenderTap::DetectorInput,
            track_index: None,
            bus: None,
            detector: Some("master.fx1.sidechain1".into()),
            stage: None,
            owner_id: Some(29),
            ..reference_clock.source.clone()
        };
        let mut detector_reference = reference_clock.clone();
        detector_reference.source = detector.clone();
        write_sidecar(&reference, &detector_reference);
        version.source = detector.clone();
        write_sidecar(&candidate, &version);
        let detector_pair = version_pair().unwrap();
        assert_eq!(
            detector_pair["project_clock"]["candidate"]["source"]["tap"],
            "detector_input"
        );
        assert_eq!(
            detector_pair["project_clock"]["candidate"]["source"]["detector"],
            "master.fx1.sidechain1"
        );
        for changed in [
            RenderSource {
                detector: Some("master.fx1.sidechain2".into()),
                stage: None,
                ..detector.clone()
            },
            RenderSource {
                owner_id: Some(30),
                ..detector.clone()
            },
        ] {
            version.source = changed;
            write_sidecar(&candidate, &version);
            assert_eq!(
                version_pair().unwrap_err().kind(),
                Some("project_clock_signal_mismatch")
            );
        }
        write_sidecar(&reference, &reference_clock);
        version.source = reference_clock.source.clone();
        version.context.musical_clock_sha256 = Some("ee".repeat(32));
        write_sidecar(&candidate, &version);
        assert_eq!(
            version_pair().unwrap_err().kind(),
            Some("project_clock_grid_mismatch")
        );
        version.context.musical_clock_sha256 = context.musical_clock_sha256.clone();
        version.context.dependency_scope = DependencyScope::Capture;
        version.dependencies = None;
        write_sidecar(&candidate, &version);
        assert_eq!(
            version_pair().unwrap_err().kind(),
            Some("project_clock_capture_mismatch")
        );
        candidate_clock.context = context.clone();
        candidate_clock.context.requested.start_frame += 1;
        candidate_clock.context.requested.end_frame_exclusive += 1;
        candidate_clock.context.realized = candidate_clock.context.requested;
        write_sidecar(&candidate, &candidate_clock);
        assert_eq!(
            call(&reference, &candidate).unwrap_err().kind(),
            Some("project_clock_span_mismatch"),
        );
        candidate_clock.context = context.clone();
        candidate_clock.context.capture_id = "fixture-second-capture".into();
        candidate_clock.context.dependency_scope = DependencyScope::Capture;
        write_sidecar(&candidate, &candidate_clock);
        assert_eq!(
            call(&reference, &candidate).unwrap_err().kind(),
            Some("project_clock_capture_mismatch"),
        );
        candidate_clock.context = context;
        candidate_clock.source.validity = RenderValidity::Absent;
        write_sidecar(&candidate, &candidate_clock);
        assert_eq!(
            call(&reference, &candidate).unwrap_err().kind(),
            Some("project_clock_absent_source"),
        );
        candidate_clock.source.validity = RenderValidity::Present;
        write_sidecar(&candidate, &candidate_clock);
        write_wav(&candidate, &samples);
        assert_eq!(
            call(&reference, &candidate).unwrap_err().kind(),
            Some("project_clock_artifact_changed"),
        );
        std::fs::remove_file(render_clock::sidecar_path(&candidate)).unwrap();
        assert_eq!(
            call(&reference, &candidate).unwrap_err().kind(),
            Some("project_clock_metadata"),
        );
    }
}
