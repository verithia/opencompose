//! Measure one declared musical passage at two independent native clocks.

use super::{SourceEvidence, check_revision_pair, check_source, open, revision_dependencies};
use crate::{
    agent_api::{ToolError, to_value},
    agent_tools::audio_analysis::CompareArgs,
    commands::render::range_sample,
    render_clock::{self, ArtifactClock, FrameSpan},
    state::clip_document::selector::Selector,
};
use oc_dsl::{
    position::{Position, PositionContext},
    timing::ProjectClock,
};
use oc_engine::analysis::{ComparisonCancellation, ProjectClockWav, measure_project_clock_window};
use serde::Serialize;
use serde_json::{Value, json};
use std::{path::Path, sync::atomic::AtomicBool};

const MAX_WINDOW_SECONDS: u64 = 30;

#[derive(Serialize)]
struct Window<'a> {
    #[serde(flatten)]
    artifact: SourceEvidence<'a>,
    project_span: FrameSpan,
    file_start_s: f64,
    file_end_s: f64,
    duration_s: f64,
    frames: u64,
    zero_padded_frames: u64,
}

impl<'a> Window<'a> {
    fn resolve(clock: &'a ArtifactClock, start: &str, end: &str) -> Result<Self, ToolError> {
        let context = &clock.context;
        let properties = context
            .musical_grid
            .as_ref()
            .ok_or_else(|| {
                ToolError::new(
                    "project_clock_grid_unavailable",
                    "Render each committed revision with musical grid evidence.",
                )
            })?
            .properties();
        let invalid = |message: String| ToolError::new("project_clock_musical_range", message);
        let grid = ProjectClock::new(&properties).map_err(invalid)?;
        let frame = |position| {
            let pos = Position::parse(position, PositionContext::Project, Some(&properties))
                .map_err(|error| invalid(error.to_string()))?;
            if pos.time_terms().is_some() {
                return Err(invalid("Use musical positions in musical_range.".into()));
            }
            let quarter = grid.quarter_notes_at(&pos).map_err(invalid)?;
            let seconds = grid.seconds_at_quarter(quarter).map_err(invalid)?;
            Ok(range_sample(seconds, context.sample_rate))
        };
        let first = frame(start)?;
        let last = frame(end)?;
        if first >= last || last - first > MAX_WINDOW_SECONDS * u64::from(context.sample_rate) {
            return Err(invalid(
                "Each resolved musical window must be longer than zero and at most 30 seconds."
                    .into(),
            ));
        }
        if first < context.realized.start_frame || last > context.realized.end_frame_exclusive {
            return Err(ToolError::new(
                "project_clock_musical_coverage",
                "Each synchronized render must cover its complete resolved musical interval.",
            ));
        }
        let frames = last - first;
        let file_start = first - context.realized.start_frame + context.file_start_frame;
        let file_end = file_start + frames;
        let pad_start = context
            .realized
            .end_frame_exclusive
            .saturating_sub(context.zero_padded_frames);
        let seconds = |frames| frames as f64 / f64::from(context.sample_rate);
        let mut artifact = SourceEvidence::new(clock, frames as usize);
        artifact.file_span = FrameSpan {
            start_frame: file_start,
            end_frame_exclusive: file_end,
        };
        Ok(Self {
            artifact,
            project_span: FrameSpan {
                start_frame: first,
                end_frame_exclusive: last,
            },
            file_start_s: seconds(file_start),
            file_end_s: seconds(file_end),
            duration_s: seconds(frames),
            frames,
            zero_padded_frames: last.saturating_sub(first.max(pad_start)),
        })
    }

    fn measure(
        &self,
        side: &str,
        path: &Path,
        clock: &'a ArtifactClock,
        flag: Option<&AtomicBool>,
        cancel: ComparisonCancellation<'_>,
    ) -> Result<Value, ToolError> {
        let opened = open(side, path, clock, flag, cancel)?;
        let context = &clock.context;
        let span = self.artifact.file_span;
        let (level, validity) = measure_project_clock_window(
            ProjectClockWav {
                path,
                file: opened
                    .handle()
                    .try_clone()
                    .map_err(|error| error.to_string())?,
                sample_rate: context.sample_rate,
                frames: (context.realized.end_frame_exclusive - context.realized.start_frame)
                    as usize,
                channels: context.channels,
            },
            span.start_frame as usize..span.end_frame_exclusive as usize,
            cancel,
        )
        .map_err(|error| ToolError::new("project_clock_wav", error))?;
        cancel.check()?;
        render_clock::check_unchanged(&opened)
            .map_err(|error| ToolError::new("project_clock_artifact_changed", error))?;
        let mut result = to_value(self)?;
        result["level"] = to_value(level)?;
        result["measurement_validity"] = to_value(validity)?;
        Ok(result)
    }
}

pub(super) fn compare(
    args: &CompareArgs,
    reference: &ArtifactClock,
    candidate: &ArtifactClock,
    flag: Option<&AtomicBool>,
    cancel: ComparisonCancellation<'_>,
) -> Result<Value, ToolError> {
    let (Some(selector), Some(pair)) = (&args.musical_range, &args.revision_pair) else {
        return Err(ToolError::new(
            "project_clock_arguments",
            "musical_range requires the ordered revision_pair.",
        ));
    };
    if args.stems == Some(true) {
        return Err(ToolError::new(
            "project_clock_arguments",
            "Omit the stem alignment option when comparing musical ranges.",
        ));
    }
    check_revision_pair(reference, candidate, pair)?;
    check_source("reference", reference)?;
    check_source("candidate", candidate)?;
    let changes = revision_dependencies(reference, candidate)?;
    let (start, end) = Selector::parse(selector)
        .ok()
        .and_then(Selector::project_range_bounds)
        .ok_or_else(|| {
            ToolError::new(
                "project_clock_musical_range",
                "Choose a musical project.range(start,end) selector.",
            )
        })?;
    let left = Window::resolve(reference, &start, &end)?;
    let right = Window::resolve(candidate, &start, &end)?;
    let reference = left.measure(
        "reference",
        Path::new(&args.reference),
        reference,
        flag,
        cancel,
    )?;
    let candidate = right.measure(
        "candidate",
        Path::new(&args.candidate),
        candidate,
        flag,
        cancel,
    )?;
    Ok(json!({
        "comparison_mode": "musical_range",
        "applied_shift_samples": 0,
        "applied_shift_ms": 0,
        "musical_range": {
            "schema": "oc.musical_range_comparison.v1",
            "selector": selector,
            "reference": reference,
            "candidate": candidate,
            "dependency_changes": changes,
        },
    }))
}
