//! Offline comparison owns fresh mixer state and private copies of linked audio.

use std::{collections::BTreeSet, path::Path, sync::Arc};

use oc_dsl::{
    ast::Project as Score,
    authored::{DeviceKind, PresetSource},
};
use oc_engine::{
    analysis::{AudioBuffer, ComparisonCancellation, compare_project_clock_buffers_cancellable},
    render_cache::{RangeClockTiming, RangeRenderRequest, RenderCache, TapDependencies},
    render_cancel::CancelToken,
};
use serde_json::{Value, json};

use super::{
    AuditionChannel, RangeRequest, RangeRows, RangeSource, listening_pair_cancellable, range_sample,
};
use crate::{
    agent_api::project_clock_comparison::compare_dependencies,
    commands::shared::ProjectMedia,
    render_clock::{FrameSpan, musical_clock_id},
    state::clip_document::{
        ClipDocument, Issue,
        selector::{ResolvedRoot, Selector},
    },
};

mod media;
pub(crate) use media::Media;

const MAX_RENDER_TRACKS: usize = 32;
const MAX_PREFIX_SECONDS: f64 = 120.0;

pub(crate) struct Passage<'a> {
    pub start: f64,
    pub end: f64,
    pub tap: Option<&'a str>,
    pub sample_rate: u32,
    pub listen_channel: AuditionChannel,
    pub listen_rate: u32,
}

impl Passage<'_> {
    fn span(&self) -> Result<FrameSpan, Issue> {
        if !self.start.is_finite()
            || !self.end.is_finite()
            || self.start < 0.0
            || self.end > MAX_PREFIX_SECONDS
            || self.end - self.start > super::PAIR_MAX_SECONDS
            || self.end <= self.start
        {
            return Err(Issue::refusal(
                "trial.window",
                "Choose a positive window of at most eight seconds within the first 120 seconds.",
            ));
        }
        let span = FrameSpan {
            start_frame: range_sample(self.start, self.sample_rate),
            end_frame_exclusive: range_sample(self.end, self.sample_rate),
        };
        if span.start_frame == span.end_frame_exclusive {
            return Err(Issue::refusal(
                "trial.window",
                "The window must contain at least one native frame.",
            ));
        }
        Ok(span)
    }
}

fn unverifiable(message: impl Into<String>) -> Issue {
    Issue::refusal("trial.unverifiable", message)
}

pub(crate) fn check_cancel(cancel: &CancelToken) -> Result<(), Issue> {
    if cancel.is_cancelled() {
        return Err(Issue::refusal(
            "trial.cancelled",
            "The trial operation was cancelled.",
        ));
    }
    Ok(())
}

pub(crate) fn check_rate(rate: u32) -> Result<(), Issue> {
    if rate > 48_000 || oc_engine::encode::validate_sample_rate(rate).is_err() {
        return Err(unverifiable(
            "Trials require a supported native rate of at most 48 kHz.",
        ));
    }
    Ok(())
}

fn lower(
    document: &ClipDocument,
    request: &RangeRequest,
    sample_rate: u32,
) -> Result<(Score, RangeRows), Issue> {
    let project = &document.project;
    if document.playback_gap.is_some()
        || project.presets.iter().any(|p| {
            p.state.is_some() || p.create_from.is_some() || !matches!(&p.source,
                PresetSource::Device { kind: DeviceKind::Builtin, plugin: Some(id), file: None, .. }
                    if matches!(id.as_str(), "builtin.test_tone" | oc_device_schema::synth::SYNTH_PLUGIN_ID))
        })
    {
        return Err(unverifiable("Trials require playable, self-contained built-in instrument state."));
    }
    let (score, rows, _) = RangeRows::lower(
        RangeSource {
            project,
            session: document.session.as_ref(),
            stage_document: None,
            sampler_coverage: false,
        },
        request,
        None,
        sample_rate,
        None,
        true,
        || Ok(Arc::default()),
    )
    .map_err(unverifiable)?;
    if score.tracks.len() > MAX_RENDER_TRACKS || project.tracks.len() > MAX_RENDER_TRACKS {
        return Err(unverifiable(
            "Trials support up to 32 authored rows and physical render tracks.",
        ));
    }
    if oc_dsl::media::inserts(&score).any(|effect| effect.effect_type.device_id().is_none()) {
        return Err(unverifiable("Trials cannot verify hosted insert state."));
    }
    Ok((score, rows))
}

pub(crate) fn paths(document: &ClipDocument, sample_rate: u32) -> Result<BTreeSet<String>, Issue> {
    let (score, _) = lower(document, &RangeRequest::default(), sample_rate)?;
    media::paths(&score)
}

#[derive(PartialEq, Eq)]
enum Tap {
    Master,
    Track { row: usize, id: u64 },
    Bus { name: String, id: u64 },
    Detector(String),
}

impl Tap {
    fn resolve(document: &ClipDocument, selector: Option<&str>) -> Result<Self, Issue> {
        let Some(selector) = selector.filter(|s| *s != "master") else {
            return Ok(Self::Master);
        };
        if let Some(target) = selector
            .strip_prefix("detector(")
            .and_then(|s| s.strip_suffix(')'))
        {
            return Ok(Self::Detector(target.to_owned()));
        }
        let bad = || {
            Issue::refusal(
                "trial.tap",
                "Choose master, track(name), bus(name), or detector(bus(name).fx1.sidechain1).",
            )
        };
        let selector = Selector::parse(selector).map_err(|_| bad())?;
        let target = selector.resolve(document)?;
        if target.range.is_some() || target.instrument_id().is_some() {
            return Err(bad());
        }
        match target.root {
            ResolvedRoot::Track { row, id } => Ok(Self::Track { row, id: id.0 }),
            ResolvedRoot::Bus(slot) => {
                let bus = &document.project.buses[slot];
                Ok(Self::Bus {
                    name: bus.name.clone(),
                    id: bus.id.0,
                })
            }
            _ => Err(bad()),
        }
    }

    fn request(&self) -> RangeRequest {
        let mut request = RangeRequest::default();
        match self {
            Self::Master => {}
            Self::Track { .. } => request.stems = true,
            Self::Bus { name, .. } => request.capture_buses.push(name.clone()),
            Self::Detector(address) => request.capture_detectors.push(address.clone()),
        }
        request
    }

    fn parent_identity(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Track { id: a, .. }, Self::Track { id: b, .. }) => a == b,
            (Self::Bus { id: a, .. }, Self::Bus { id: b, .. }) => a == b,
            _ => self == other,
        }
    }
}

struct Capture {
    audio: AudioBuffer,
    dependencies: TapDependencies,
    timing: RangeClockTiming,
    owner: Option<u64>,
    name: Option<String>,
}

fn capture(
    mut score: Score,
    rows: RangeRows,
    tap: Tap,
    span: FrameSpan,
    rate: u32,
    media: &media::Copies,
    cancel: &CancelToken,
) -> Result<Capture, Issue> {
    check_cancel(cancel)?;
    media.bind(&mut score)?;
    // Each graph starts at project origin, with a new cache and no live instances.
    let mut cache = RenderCache::new();
    cache.set_cancel_token(cancel.clone());
    let nodes = rows
        .signal_taps
        .iter()
        .map(|tap| tap.node.clone())
        .collect::<Vec<_>>();
    let request = RangeRenderRequest {
        start_sample: span.start_frame,
        end_sample: span.end_frame_exclusive,
        tracks: None,
        stems: matches!(tap, Tap::Track { .. }),
    };
    let ((mut output, timing, tracks, signals), dependencies) = cache
        .render_synchronized_range_with_dependencies(
            &score,
            Path::new(""),
            rate,
            &mut Default::default(),
            request,
            &nodes,
        )
        .map_err(|message| {
            check_cancel(cancel)
                .err()
                .unwrap_or_else(|| unverifiable(message))
        })?;
    let (samples, dependencies, owner, name) = match tap {
        Tap::Master => (output.audio, dependencies.master, None, None),
        Tap::Track { row, id } => {
            // Row provenance assigns audible/silent validity when it writes a
            // WAV. In memory, require an attributed output with native timing.
            let evidence = rows
                .clock_sources(&tracks)
                .and_then(|s| s.into_iter().nth(row))
                .filter(|source| {
                    source.owner_id == Some(id)
                        && source
                            .outputs
                            .iter()
                            .any(|output| output.captured && output.timing.is_some())
                })
                .ok_or_else(|| {
                    unverifiable("The requested row has no attributable track output.")
                })?;
            let proof = rows
                .clock_dependencies(&dependencies.tracks)
                .and_then(|d| d.into_iter().nth(row))
                .ok_or_else(|| unverifiable("The requested row has no dependency proof."))?;
            rows.publish(&mut output).map_err(unverifiable)?;
            let (_, name, samples) = output
                .stems
                .into_iter()
                .find(|(index, _, _)| *index == row)
                .ok_or_else(|| {
                    unverifiable("The requested row produced no synchronized track output.")
                })?;
            (samples, proof, evidence.owner_id, Some(name))
        }
        Tap::Bus { .. } | Tap::Detector(_) => {
            let [signal] = rows.signal_taps.as_slice() else {
                return Err(unverifiable("The requested tap did not resolve uniquely."));
            };
            let [(node, samples)]: [(_, _); 1] = signals
                .try_into()
                .map_err(|_| unverifiable("The requested tap was not captured."))?;
            let [proof]: [_; 1] = dependencies
                .buses
                .try_into()
                .map_err(|_| unverifiable("The tap has no dependency proof."))?;
            if node != signal.node {
                return Err(unverifiable("The renderer returned a different tap."));
            }
            (
                samples,
                proof,
                Some(signal.owner),
                Some(signal.target.clone()),
            )
        }
    };
    if samples.len() as u64 != 2 * (span.end_frame_exclusive - span.start_frame)
        || samples.iter().any(|sample| !sample.is_finite())
    {
        return Err(unverifiable(
            "The tap did not return the requested native frame span.",
        ));
    }
    media.check_observed(&dependencies)?;
    let mut channels = vec![
        Vec::with_capacity(samples.len() / 2),
        Vec::with_capacity(samples.len() / 2),
    ];
    for frame in samples.chunks_exact(2) {
        channels[0].push(f64::from(frame[0]));
        channels[1].push(f64::from(frame[1]));
    }
    Ok(Capture {
        audio: AudioBuffer {
            sample_rate: rate,
            channels,
        },
        dependencies,
        timing,
        owner,
        name,
    })
}

pub(crate) fn compare(
    parent: &ClipDocument,
    siblings: [&ClipDocument; 2],
    passage: Passage<'_>,
    proof: &Media,
    project_media: &ProjectMedia,
    cancel: &CancelToken,
) -> Result<Value, Issue> {
    let span = passage.span()?;
    let rate = passage.sample_rate;
    let parent_tap = Tap::resolve(parent, passage.tap)?;
    let parent_clock = musical_clock_id(&parent.project.properties()).map_err(unverifiable)?;
    let parent_settings = parent.project.properties().export;
    let copies = proof.copy(project_media, cancel)?;
    let render = |document: &ClipDocument| {
        let props = document.project.properties();
        if musical_clock_id(&props).map_err(unverifiable)? != parent_clock
            || props.export.and_then(|e| e.sample_rate)
                != parent_settings.and_then(|e| e.sample_rate)
            || props.export.and_then(|e| e.resample) != parent_settings.and_then(|e| e.resample)
        {
            return Err(Issue::refusal(
                "trial.clock",
                "Both candidates must use the parent's musical clock and render settings.",
            ));
        }
        let tap = Tap::resolve(document, passage.tap)?;
        if !parent_tap.parent_identity(&tap) {
            return Err(Issue::refusal(
                "trial.tap",
                "Choose the same surviving tap on both candidates and their parent.",
            ));
        }
        let (score, rows) = lower(document, &tap.request(), rate)?;
        capture(score, rows, tap, span, rate, &copies, cancel)
    };
    // The detector must resolve against the parent graph too. Its owner can
    // change even when the text names the same chain position on each sibling.
    let detector_owner = if matches!(parent_tap, Tap::Detector(_)) {
        let (_, rows) = lower(parent, &parent_tap.request(), rate)?;
        rows.signal_taps.first().map(|tap| tap.owner)
    } else {
        None
    };
    let a = render(siblings[0])?;
    let b = render(siblings[1])?;
    if a.owner != b.owner || (matches!(parent_tap, Tap::Detector(_)) && a.owner != detector_owner) {
        return Err(Issue::refusal(
            "trial.tap",
            "The requested tap has different owners in the trial.",
        ));
    }
    if (
        a.timing.graph_start_frame,
        a.timing.pre_master_alignment_frames,
        a.timing.master_insert_latency_frames,
    ) != (
        b.timing.graph_start_frame,
        b.timing.pre_master_alignment_frames,
        b.timing.master_insert_latency_frames,
    ) {
        return Err(Issue::refusal(
            "trial.clock",
            "The candidates have different render origins or latency settings.",
        ));
    }
    let dependencies = compare_dependencies(&a.dependencies, &b.dependencies)
        .map_err(|e| unverifiable(e.to_string()))?;
    let stopped = || cancel.is_cancelled();
    let comparison_cancel = ComparisonCancellation::new(&stopped);
    let report = compare_project_clock_buffers_cancellable(
        "a",
        &a.audio,
        "b",
        &b.audio,
        !matches!(parent_tap, Tap::Master),
        comparison_cancel,
    )
    .map_err(|message| {
        check_cancel(cancel)
            .err()
            .unwrap_or_else(|| unverifiable(message))
    })?;
    let listening = listening_pair_cancellable(
        &a.audio,
        &b.audio,
        passage.listen_channel,
        passage.listen_rate,
        comparison_cancel,
    )
    .map_err(|message| {
        check_cancel(cancel)
            .err()
            .unwrap_or_else(|| unverifiable(message))
    })?;
    proof.verify(project_media, cancel)?;
    Ok(json!({
        "tap": passage.tap.unwrap_or("master"), "tap_owner": a.owner,
        "tap_name": a.name, "musical_clock_sha256": parent_clock,
        "span": span, "sample_rate": rate, "channels": 2,
        "a_timing": a.timing, "b_timing": b.timing,
        "dependency_changes": dependencies, "comparison": report, "listening": listening,
    }))
}
