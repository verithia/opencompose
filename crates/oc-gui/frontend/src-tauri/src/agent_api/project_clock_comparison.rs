//! Admit synchronized render artifacts and keep their frame identity in the report.

use std::path::Path;
use std::sync::atomic::AtomicBool;

use oc_engine::analysis::{
    ComparisonCancellation, ProjectClockWav, check_project_clock_comparison_budget,
    compare_project_clock_buffers_cancellable, read_project_clock_pair_cancellable,
};
use serde::Serialize;
use serde_json::Value;

use crate::agent_tools::audio_analysis::CompareArgs;
use crate::render_clock::{
    self, ArtifactClock, DependencyScope, FrameSpan, RenderClock, RenderSource, RenderValidity,
};

use super::{ToolError, to_value};

#[derive(Serialize)]
struct ClockEvidence<'a> {
    schema: &'static str,
    same_capture: bool,
    overlap: FrameSpan,
    overlap_frames: usize,
    reference: SourceEvidence<'a>,
    candidate: SourceEvidence<'a>,
}

#[derive(Serialize)]
struct SourceEvidence<'a> {
    context: &'a RenderClock,
    source: &'a RenderSource,
    file_span: FrameSpan,
    output_sha256: &'a str,
}

impl<'a> SourceEvidence<'a> {
    fn new(clock: &'a ArtifactClock, frames: usize) -> Self {
        Self {
            context: &clock.context,
            source: &clock.source,
            file_span: FrameSpan {
                start_frame: clock.context.file_start_frame,
                end_frame_exclusive: clock.context.file_start_frame + frames as u64,
            },
            output_sha256: &clock.output_sha256,
        }
    }
}

fn check_context(reference: &RenderClock, candidate: &RenderClock) -> Result<(), ToolError> {
    if reference.project_id != candidate.project_id {
        return Err(ToolError::new(
            "project_clock_project_mismatch",
            "Project-clock inputs must belong to the same project",
        ));
    }
    if reference.revision != candidate.revision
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
    if reference.capture_id != candidate.capture_id
        && (reference.dependency_scope != DependencyScope::Document
            || candidate.dependency_scope != DependencyScope::Document)
    {
        return Err(ToolError::new(
            "project_clock_capture_mismatch",
            "Project-clock inputs with capture-scoped dependencies must come from one render",
        ));
    }
    // Capture IDs may differ when the document alone defines every dependency.
    let mut expected_context = reference.clone();
    expected_context
        .capture_id
        .clone_from(&candidate.capture_id);
    if expected_context != *candidate {
        return Err(ToolError::new(
            "project_clock_context_mismatch",
            "Project-clock inputs must share render timing and settings",
        ));
    }
    Ok(())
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

pub(super) fn compare(
    args: CompareArgs,
    flag: Option<&AtomicBool>,
    cancel: ComparisonCancellation<'_>,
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
        render_clock::read(path).map_err(|error| {
            ToolError::new(
                "project_clock_metadata",
                format!("The {side} input: {error}"),
            )
        })
    };
    let reference = read("reference", reference_path)?;
    let candidate = read("candidate", candidate_path)?;
    check_context(&reference.context, &candidate.context)?;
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

    let open = |side: &str, path: &Path, clock: &ArtifactClock| {
        cancel.check()?;
        let opened = render_clock::open_verified(path, clock, flag);
        cancel.check()?;
        opened.map_err(|error| {
            ToolError::new(
                "project_clock_artifact_changed",
                format!("The {side} input: {error}"),
            )
        })
    };
    let reference_file = open("reference", reference_path, &reference)?;
    let candidate_file = open("candidate", candidate_path, &candidate)?;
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
        overlap: span,
        overlap_frames: report.measurement_validity.aligned_pcm_frames,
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
        let delay = 480;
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
                    owner_id: Some(owner_id),
                    outputs: Vec::new(),
                    attribution_limits: Vec::new(),
                    mix_sum_member: false,
                },
                output_sha256,
                encoded_bytes,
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
            (&reference, &candidate, 11, 480),
            (&candidate, &reference, 96, -480),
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
