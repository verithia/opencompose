//! Record Project Playthrough — deterministic timeline preview video + audio
//! exported as MP4 from project start to end.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tauri::State;

use oc_dsl::ast::{self, Project};
use oc_dsl::authored::{ClipContent, PlacedContent, Project as AuthoredProject};
use oc_dsl::timing::ProjectClock;
use oc_engine::render_cancel::CancelToken;

use crate::state::{AppState, AppStateInner};

use super::playthrough_text::TextRenderer;
use super::render::{
    ExportError, ExportOverrides, ExportPhase, ExportScope, PendingOutput, cancel_checkpoint,
    capture_export_snapshot, check_export_cancel, check_publish_guard, engine_progress,
    export_admission_error, progress_reporter, render_offline_snapshot,
};

const DEFAULT_WIDTH: u32 = 1280;
const DEFAULT_HEIGHT: u32 = 720;
const DEFAULT_FPS: u32 = 30;
const MIN_WIDTH: u32 = 640;
const MAX_WIDTH: u32 = 1920;
const MIN_HEIGHT: u32 = 360;
const MAX_HEIGHT: u32 = 1080;
const MIN_FPS: u32 = 15;
const MAX_FPS: u32 = 60;
const MAX_PLAYTHROUGH_SECONDS: f64 = 3600.0;
const SCROLL_THRESHOLD_SECONDS: f64 = 60.0;
const SCROLL_WINDOW_SECONDS: f64 = 30.0;
const MAX_FFMPEG_STDERR_BYTES: usize = 8 * 1024;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case")]
pub struct PlaythroughCapabilities {
    pub available: bool,
    pub encoder: Option<String>,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct PlaythroughRequest {
    pub output_path: String,
    #[serde(default)]
    pub export_id: Option<String>,
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
    #[serde(default)]
    pub fps: Option<u32>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case")]
pub struct PlaythroughResult {
    pub path: String,
    pub bytes: u64,
    pub duration_seconds: f64,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub frames: u64,
    pub sample_rate: u32,
    pub track_count: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct VideoSpec {
    width: u32,
    height: u32,
    fps: u32,
}

impl VideoSpec {
    fn from_request(request: &PlaythroughRequest) -> Result<Self, String> {
        let width = request.width.unwrap_or(DEFAULT_WIDTH);
        let height = request.height.unwrap_or(DEFAULT_HEIGHT);
        let fps = request.fps.unwrap_or(DEFAULT_FPS);
        if !(MIN_WIDTH..=MAX_WIDTH).contains(&width) || !width.is_multiple_of(2) {
            return Err(format!(
                "video width {width} must be an even integer in {MIN_WIDTH}..={MAX_WIDTH}"
            ));
        }
        if !(MIN_HEIGHT..=MAX_HEIGHT).contains(&height) || !height.is_multiple_of(2) {
            return Err(format!(
                "video height {height} must be an even integer in {MIN_HEIGHT}..={MAX_HEIGHT}"
            ));
        }
        if !(MIN_FPS..=MAX_FPS).contains(&fps) {
            return Err(format!(
                "video frame rate {fps} must be in {MIN_FPS}..={MAX_FPS}"
            ));
        }
        Ok(Self { width, height, fps })
    }
}

fn ensure_mp4_extension(path: &Path) -> Result<(), String> {
    match path.extension().and_then(|value| value.to_str()) {
        Some(ext) if ext.eq_ignore_ascii_case("mp4") => Ok(()),
        Some(ext) => Err(format!(
            "output '{}' has the .{ext} extension; project playthrough saves as .mp4",
            path.display()
        )),
        None => Err(format!(
            "output '{}' has no extension; project playthrough saves as .mp4",
            path.display()
        )),
    }
}

#[derive(Debug, Clone)]
struct FfmpegBinary {
    path: PathBuf,
    video_encoder: &'static str,
}

fn candidate_ffmpeg_paths() -> &'static [&'static str] {
    #[cfg(target_os = "macos")]
    {
        &[
            "ffmpeg",
            "/opt/homebrew/bin/ffmpeg",
            "/usr/local/bin/ffmpeg",
        ]
    }
    #[cfg(target_os = "linux")]
    {
        &["ffmpeg", "/usr/bin/ffmpeg", "/usr/local/bin/ffmpeg"]
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        &["ffmpeg"]
    }
}

fn probe_ffmpeg() -> Result<FfmpegBinary, String> {
    for &candidate in candidate_ffmpeg_paths() {
        let Ok(output) = Command::new(candidate)
            .args(["-hide_banner", "-encoders"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
        else {
            continue;
        };
        if !output.status.success() {
            continue;
        }
        let listing = String::from_utf8_lossy(&output.stdout);
        let video_encoder = if listing.contains("libx264") {
            "libx264"
        } else if listing.contains("h264_videotoolbox") {
            "h264_videotoolbox"
        } else if listing.contains("mpeg4") {
            "mpeg4"
        } else {
            continue;
        };
        return Ok(FfmpegBinary {
            path: PathBuf::from(candidate),
            video_encoder,
        });
    }
    Err(
        "FFmpeg with an MP4 video encoder (such as libx264) was not found on PATH. Install FFmpeg to record a project playthrough MP4."
            .to_string(),
    )
}

/// Report whether this system can encode MP4 playthrough videos.
#[tauri::command]
pub fn playthrough_capabilities() -> PlaythroughCapabilities {
    match probe_ffmpeg() {
        Ok(bin) => PlaythroughCapabilities {
            available: true,
            encoder: Some(bin.video_encoder.to_string()),
            reason: None,
        },
        Err(reason) => PlaythroughCapabilities {
            available: false,
            encoder: None,
            reason: Some(reason),
        },
    }
}

/// Record a project playthrough preview video (playhead sweeping from start to
/// end over the timeline alongside the rendered stereo mix) and save as MP4.
#[tauri::command]
pub async fn export_playthrough(
    app: tauri::AppHandle,
    request: PlaythroughRequest,
    state: State<'_, AppState>,
) -> Result<PlaythroughResult, ExportError> {
    export_playthrough_off_thread(state.inner(), request, Some(app)).await
}

pub(crate) async fn export_playthrough_off_thread(
    state: &AppState,
    request: PlaythroughRequest,
    app: Option<tauri::AppHandle>,
) -> Result<PlaythroughResult, ExportError> {
    let ffmpeg = probe_ffmpeg()?;
    export_playthrough_with_ffmpeg(state, request, app, ffmpeg).await
}

async fn export_playthrough_with_ffmpeg(
    state: &AppState,
    request: PlaythroughRequest,
    app: Option<tauri::AppHandle>,
    ffmpeg: FfmpegBinary,
) -> Result<PlaythroughResult, ExportError> {
    let spec = VideoSpec::from_request(&request)?;
    let output_path = PathBuf::from(request.output_path.trim());
    if output_path.as_os_str().is_empty() {
        return Err("choose an output .mp4 file path".to_string().into());
    }
    ensure_mp4_extension(&output_path)?;

    let export = state.claim_audio_export(request.export_id.as_deref())?;
    check_export_cancel(Some(&export.token()), "preparation")?;

    let timeline = {
        let inner = state.lock_inner();
        PlaythroughTimeline::capture(&inner)?
    };
    let track_count = timeline.tracks.len();
    let overrides = ExportOverrides::default();
    let mut snapshot =
        capture_export_snapshot(state, Some(0.0), &overrides, ExportScope::Mix, export)?;
    let export_id = snapshot.export.id();
    let generation = snapshot.generation;
    let content_epoch = snapshot.content_epoch;
    let sample_rate = snapshot.sample_rate;
    let cancel = snapshot
        .cancel
        .clone()
        .ok_or_else(|| "the playthrough export did not claim a cancel token".to_string())?;
    let export_handle = Arc::clone(&snapshot.export);
    let native_job = Arc::clone(&snapshot.native_job);

    let staged = {
        let app = app.clone();
        let export_id = export_id.clone();
        let target = output_path.clone();
        let cancel_worker = cancel.clone();
        tauri::async_runtime::spawn_blocking(move || {
            let progress = progress_reporter(app, export_id, generation);
            snapshot.progress = Some(engine_progress(Arc::clone(&progress)));
            let checkpoint = cancel_checkpoint(cancel_worker.clone());
            let result = stage_playthrough(
                snapshot,
                timeline,
                &target,
                spec,
                &ffmpeg,
                &*progress,
                &checkpoint,
                &cancel_worker,
            );
            if matches!(&result, Err(ExportError::Cancelled(_))) {
                progress(ExportPhase::Cancelled, 0.0);
            }
            result
        })
        .await
        .map_err(|error| format!("Playthrough export task failed: {error}"))??
    };

    let progress = progress_reporter(app, export_id, generation);
    progress(ExportPhase::Publishing, 0.0);
    let publish_result = (|| -> Result<u64, ExportError> {
        let inner = state.lock_inner();
        check_export_cancel(Some(&cancel), "publishing")?;
        check_publish_guard(&inner, content_epoch, generation)?;
        export_handle
            .begin_publish()
            .map_err(|error| export_admission_error(error, "publishing"))?;
        let mut pending = staged.pending;
        pending.publish(&output_path)?;
        let bytes = std::fs::metadata(&output_path)
            .map(|meta| meta.len())
            .unwrap_or(0);
        drop(native_job);
        Ok(bytes)
    })();
    if matches!(&publish_result, Err(ExportError::Cancelled(_))) {
        progress(ExportPhase::Cancelled, 0.0);
    }
    let bytes = publish_result?;
    progress(ExportPhase::Done, 1.0);

    Ok(PlaythroughResult {
        path: output_path.to_string_lossy().into_owned(),
        bytes,
        duration_seconds: staged.duration_seconds,
        width: spec.width,
        height: spec.height,
        fps: spec.fps,
        frames: staged.video_frames,
        sample_rate,
        track_count,
    })
}

struct StagedPlaythrough {
    pending: PendingOutput,
    duration_seconds: f64,
    video_frames: u64,
}

#[allow(clippy::too_many_arguments)]
fn stage_playthrough(
    snapshot: super::render::OfflineRenderSnapshot,
    mut timeline: PlaythroughTimeline,
    output: &Path,
    spec: VideoSpec,
    ffmpeg: &FfmpegBinary,
    progress: &dyn Fn(ExportPhase, f32),
    checkpoint: &dyn Fn(&str) -> Result<(), ExportError>,
    cancel: &CancelToken,
) -> Result<StagedPlaythrough, ExportError> {
    let generation = snapshot.generation;
    let sample_rate = snapshot.sample_rate;
    let pending = PendingOutput::stage(output, generation)?;
    checkpoint("start")?;
    progress(ExportPhase::Rendering, 0.0);

    let (audio, _cache) = render_offline_snapshot(snapshot)?;
    let audio_frames = audio.len() / 2;
    if audio_frames == 0 {
        return Err(
            "the project produced no audio frames; add notes or audio clips before recording a playthrough"
                .to_string()
                .into(),
        );
    }
    let duration_seconds = audio_frames as f64 / f64::from(sample_rate);
    if !duration_seconds.is_finite() || duration_seconds > MAX_PLAYTHROUGH_SECONDS {
        return Err(format!(
            "project playthrough duration ({duration_seconds:.1}s) exceeds the {MAX_PLAYTHROUGH_SECONDS:.0}s limit"
        )
        .into());
    }
    timeline.finish_for_duration(duration_seconds);

    checkpoint("encoding")?;
    progress(ExportPhase::Encoding, 0.0);

    let temp_dir = tempfile::tempdir()
        .map_err(|error| format!("failed to create temporary directory: {error}"))?;
    let wav_path = temp_dir.path().join("playthrough-audio.wav");
    write_temp_wav(&wav_path, &audio, sample_rate)?;
    check_export_cancel(Some(cancel), "encoding")?;

    let video_frames = ((duration_seconds * f64::from(spec.fps)).ceil() as u64).max(1);
    encode_playthrough_mp4(
        &timeline,
        &audio,
        sample_rate,
        duration_seconds,
        video_frames,
        spec,
        ffmpeg,
        &wav_path,
        &pending.path,
        progress,
        cancel,
    )?;

    Ok(StagedPlaythrough {
        pending,
        duration_seconds,
        video_frames,
    })
}

fn write_temp_wav(path: &Path, stereo: &[f32], sample_rate: u32) -> Result<(), String> {
    let wav_spec = hound::WavSpec {
        channels: 2,
        sample_rate,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut writer = hound::WavWriter::create(path, wav_spec)
        .map_err(|error| format!("failed to write temporary playthrough audio: {error}"))?;
    for &sample in stereo {
        writer
            .write_sample(if sample.is_finite() {
                sample.clamp(-1.0, 1.0)
            } else {
                0.0
            })
            .map_err(|error| format!("failed to write temporary playthrough audio: {error}"))?;
    }
    writer
        .finalize()
        .map_err(|error| format!("failed to finalize temporary playthrough audio: {error}"))
}

#[allow(clippy::too_many_arguments)]
fn encode_playthrough_mp4(
    timeline: &PlaythroughTimeline,
    audio: &[f32],
    sample_rate: u32,
    duration_seconds: f64,
    video_frames: u64,
    spec: VideoSpec,
    ffmpeg: &FfmpegBinary,
    wav_path: &Path,
    staged_mp4: &Path,
    progress: &dyn Fn(ExportPhase, f32),
    cancel: &CancelToken,
) -> Result<(), ExportError> {
    let mut command = Command::new(&ffmpeg.path);
    command
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "rawvideo",
            "-pixel_format",
            "rgb24",
            "-video_size",
            &format!("{}x{}", spec.width, spec.height),
            "-framerate",
            &spec.fps.to_string(),
            "-i",
            "pipe:0",
            "-i",
        ])
        .arg(wav_path)
        .args(["-c:v", ffmpeg.video_encoder]);
    if ffmpeg.video_encoder == "libx264" {
        command.args(["-preset", "fast", "-crf", "20"]);
    }
    command
        .args([
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-b:a",
            "192k",
            "-movflags",
            "+faststart",
            "-shortest",
            "-f",
            "mp4",
        ])
        .arg(staged_mp4)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

    let mut child = command
        .spawn()
        .map_err(|error| format!("failed to start FFmpeg: {error}"))?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| "FFmpeg stdin pipe unavailable".to_string())?;
    let stderr = child.stderr.take();
    let stderr_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(pipe) = stderr {
            let _ = pipe
                .take(MAX_FFMPEG_STDERR_BYTES as u64)
                .read_to_end(&mut buf);
        }
        String::from_utf8_lossy(&buf).trim().to_string()
    });

    let mut renderer =
        PlaythroughRenderer::new(spec.width, spec.height, timeline, duration_seconds);
    let mut write_error: Option<String> = None;
    let total_audio_frames = audio.len() / 2;

    for frame_index in 0..video_frames {
        if cancel.is_cancelled() {
            drop(stdin);
            let _ = child.kill();
            let _ = child.wait();
            let _ = stderr_handle.join();
            return Err(ExportError::cancelled("encoding"));
        }
        let time_sec = (frame_index as f64 / f64::from(spec.fps)).min(duration_seconds);
        let next_sec = ((frame_index + 1) as f64 / f64::from(spec.fps)).min(duration_seconds);
        let (peak_l, peak_r) =
            audio_slice_peaks(audio, total_audio_frames, sample_rate, time_sec, next_sec);
        // The final encoded frame holds the end position. Keep audio and
        // meter windows on the original half-open sample intervals.
        let cursor = if frame_index + 1 == video_frames && frame_index != 0 {
            duration_seconds
        } else {
            time_sec
        };
        let pixels = renderer.render_frame(cursor, peak_l, peak_r);
        if let Err(error) = stdin.write_all(pixels) {
            write_error = Some(format!("failed streaming video frame to FFmpeg: {error}"));
            break;
        }
        if frame_index % 4 == 0 || frame_index + 1 == video_frames {
            let fraction = (frame_index + 1) as f32 / video_frames as f32;
            progress(ExportPhase::Encoding, fraction.min(0.99));
        }
    }
    drop(stdin);

    let status = child
        .wait()
        .map_err(|error| format!("failed waiting for FFmpeg: {error}"))?;
    let stderr_text = stderr_handle.join().unwrap_or_default();

    if cancel.is_cancelled() {
        return Err(ExportError::cancelled("encoding"));
    }
    if !status.success() {
        let detail = if !stderr_text.is_empty() {
            stderr_text
        } else if let Some(err) = write_error {
            err
        } else {
            format!("FFmpeg exited with status {status}")
        };
        return Err(format!("MP4 encoding failed: {detail}").into());
    }
    if let Some(err) = write_error {
        return Err(err.into());
    }
    let written = std::fs::metadata(staged_mp4)
        .map(|meta| meta.len())
        .unwrap_or(0);
    if written == 0 {
        return Err("MP4 encoding produced an empty file".to_string().into());
    }
    progress(ExportPhase::Encoding, 1.0);
    Ok(())
}

fn audio_slice_peaks(
    audio: &[f32],
    total_frames: usize,
    sample_rate: u32,
    start_sec: f64,
    end_sec: f64,
) -> (f32, f32) {
    if total_frames == 0 {
        return (0.0, 0.0);
    }
    let start = ((start_sec * f64::from(sample_rate)).floor().max(0.0) as usize).min(total_frames);
    let end = ((end_sec * f64::from(sample_rate)).ceil().max(0.0) as usize)
        .clamp(start.saturating_add(1).min(total_frames), total_frames);
    let mut peak_l = 0.0f32;
    let mut peak_r = 0.0f32;
    for frame in start..end {
        let l = audio[frame * 2].abs();
        let r = audio[frame * 2 + 1].abs();
        if l > peak_l {
            peak_l = l;
        }
        if r > peak_r {
            peak_r = r;
        }
    }
    (peak_l.min(1.0), peak_r.min(1.0))
}

// ============================================================================
// Timeline Snapshot
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClipVisualKind {
    Instrument,
    Sample,
    Automation,
}

#[derive(Debug, Clone)]
struct TimelineClip {
    start_sec: f64,
    end_sec: f64,
    kind: ClipVisualKind,
    label: String,
    muted: bool,
}

#[derive(Debug, Clone)]
struct TimelineTrack {
    name: String,
    muted: bool,
    clips: Vec<TimelineClip>,
    max_clip_duration: f64,
}

impl TimelineTrack {
    fn from_clips(name: String, muted: bool, mut clips: Vec<TimelineClip>) -> Self {
        clips.sort_by(|a, b| {
            a.start_sec
                .total_cmp(&b.start_sec)
                .then_with(|| a.end_sec.total_cmp(&b.end_sec))
        });
        let max_clip_duration = clips
            .iter()
            .map(|c| (c.end_sec - c.start_sec).max(0.0))
            .fold(0.0f64, f64::max);
        Self {
            name,
            muted,
            clips,
            max_clip_duration,
        }
    }

    /// Slice of clips that can overlap `[view_start, view_end]` using binary
    /// search on `start_sec` bounded by `max_clip_duration`.
    fn visible_slice(&self, view_start: f64, view_end: f64) -> &[TimelineClip] {
        if self.clips.is_empty() {
            return &[];
        }
        let earliest_start = (view_start - self.max_clip_duration).max(0.0);
        let lo = self
            .clips
            .partition_point(|clip| clip.start_sec < earliest_start);
        let hi = self.clips[lo..].partition_point(|clip| clip.start_sec <= view_end) + lo;
        &self.clips[lo..hi]
    }
}

#[derive(Debug, Clone)]
struct PlaythroughTimeline {
    title: String,
    clock: ProjectClock,
    tracks: Vec<TimelineTrack>,
    bar_markers: Vec<(u32, f64)>,
}

impl PlaythroughTimeline {
    fn capture(inner: &AppStateInner) -> Result<Self, String> {
        if let Some(authored) = inner.authored.as_ref() {
            Self::from_authored(&authored.project)
        } else {
            Self::from_score(&inner.project)
        }
    }

    fn from_authored(project: &AuthoredProject) -> Result<Self, String> {
        let prepared = project
            .prepared_clock()
            .ok_or_else(|| "invalid project clock".to_string())?;
        let clock = prepared.project_clock().clone();
        let title = project
            .name
            .clone()
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| "Untitled".to_string());
        let clip_defs: HashMap<&str, _> = project
            .clips
            .iter()
            .map(|def| (def.name.as_str(), def.as_ref()))
            .collect();
        let mut tracks = Vec::with_capacity(project.tracks.len());
        for track in &project.tracks {
            let mut clips = Vec::new();
            for placement in &track.placements {
                let (clip_def, default_label) = match &placement.content {
                    PlacedContent::Shared(reference) => {
                        let Some(&def) = clip_defs.get(reference.name.as_str()) else {
                            continue;
                        };
                        (def, reference.name.clone())
                    }
                    PlacedContent::Inline(def) => (def.as_ref(), def.name.clone()),
                };
                let kind = match &clip_def.content {
                    ClipContent::Instrument(_) => ClipVisualKind::Instrument,
                    ClipContent::Sample(_) => ClipVisualKind::Sample,
                    ClipContent::Automation(_) => ClipVisualKind::Automation,
                };
                let Some((start_q, end_q)) = prepared.placement_window(placement) else {
                    continue;
                };
                let Some(start_sec) = prepared.seconds_at(start_q) else {
                    continue;
                };
                let Some(end_sec) = prepared.seconds_at(end_q) else {
                    continue;
                };
                if end_sec > start_sec {
                    clips.push(TimelineClip {
                        start_sec,
                        end_sec,
                        kind,
                        label: placement.name.clone().unwrap_or(default_label),
                        muted: placement.muted || track.muted,
                    });
                }
            }
            tracks.push(TimelineTrack::from_clips(
                track.name.clone(),
                track.muted,
                clips,
            ));
        }
        Ok(Self {
            title,
            clock,
            tracks,
            bar_markers: Vec::new(),
        })
    }

    fn from_score(project: &Project) -> Result<Self, String> {
        let clock = ProjectClock::new(&project.properties)?;
        let title = project
            .name
            .clone()
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| "Untitled".to_string());
        let mut tracks = Vec::with_capacity(project.tracks.len());
        for track in &project.tracks {
            let mut clips = Vec::new();
            for phrase in &track.phrases {
                if let Some(range) = &phrase.time_range
                    && let (Ok(sq), Ok(eq)) = (
                        clock.quarter_notes_at(&range.start),
                        clock.quarter_notes_at(&range.end),
                    )
                    && let (Ok(start_sec), Ok(end_sec)) = (
                        clock.seconds_at_quarter(sq.max(0.0)),
                        clock.seconds_at_quarter(eq.max(sq)),
                    )
                    && end_sec > start_sec
                {
                    clips.push(TimelineClip {
                        start_sec,
                        end_sec,
                        kind: ClipVisualKind::Instrument,
                        label: phrase.name.clone(),
                        muted: track.mix.mute,
                    });
                }
            }
            for clip in &track.clips {
                if let Some(audio) = clip.as_audio()
                    && let (Ok(sq), Ok(eq)) = (
                        clock.quarter_notes_at(&audio.time_range.start),
                        clock.quarter_notes_at(&audio.time_range.end),
                    )
                    && let (Ok(start_sec), Ok(end_sec)) = (
                        clock.seconds_at_quarter(sq.max(0.0)),
                        clock.seconds_at_quarter(eq.max(sq)),
                    )
                    && end_sec > start_sec
                {
                    clips.push(TimelineClip {
                        start_sec,
                        end_sec,
                        kind: ClipVisualKind::Sample,
                        label: audio.name.clone(),
                        muted: audio.muted || track.mix.mute,
                    });
                }
            }
            tracks.push(TimelineTrack::from_clips(
                track.name.clone(),
                track.mix.mute,
                clips,
            ));
        }
        Ok(Self {
            title,
            clock,
            tracks,
            bar_markers: Vec::new(),
        })
    }

    fn finish_for_duration(&mut self, duration_seconds: f64) {
        self.bar_markers.clear();
        let mut bar = 1u32;
        loop {
            let pos = ast::BarBeat::new(bar, 1, 0);
            let Ok(q) = self.clock.quarter_notes_at(&pos) else {
                break;
            };
            let Ok(sec) = self.clock.seconds_at_quarter(q) else {
                break;
            };
            if sec > duration_seconds + 1e-6 || bar > 2048 {
                break;
            }
            self.bar_markers.push((bar, sec));
            bar += 1;
        }
        if self.bar_markers.is_empty() {
            self.bar_markers.push((1, 0.0));
        }
    }

    fn clock_labels(&self, sec: f64) -> Option<(String, String)> {
        let q = self.clock.quarter_at_seconds(sec.max(0.0)).ok()?;
        let bb = self.clock.bar_beat_floor_at_quarter(q).ok()?;
        let bpm = self.clock.tempo_at_quarter(q).ok()?;
        let meter = self.clock.meter_at_bar(bb.bar).ok()?;
        Some((
            format!("{}:{:02}", bb.bar, bb.beat),
            format!("{bpm:.0} BPM  {}/{}", meter.numerator, meter.denominator),
        ))
    }
}

// ============================================================================
// Deterministic RGB24 Timeline Canvas Renderer
// ============================================================================

const HEADER_H: usize = 52;
const RULER_H: usize = 28;
const TRACK_COL_W: usize = 188;

const BG_DARK: [u8; 3] = [14, 17, 23];
const HEADER_BG: [u8; 3] = [22, 27, 36];
const RULER_BG: [u8; 3] = [27, 34, 48];
const TRACK_HDR_EVEN: [u8; 3] = [19, 24, 34];
const TRACK_HDR_ODD: [u8; 3] = [23, 29, 41];
const LANE_EVEN: [u8; 3] = [15, 19, 26];
const LANE_ODD: [u8; 3] = [18, 23, 32];
const GRID_LINE: [u8; 3] = [34, 43, 58];
const BORDER_COLOR: [u8; 3] = [44, 54, 72];
const TEXT_PRIMARY: [u8; 3] = [232, 238, 248];
const TEXT_MUTED: [u8; 3] = [138, 152, 174];
const PLAYHEAD_COLOR: [u8; 3] = [56, 189, 248];
const METER_BG: [u8; 3] = [30, 37, 50];
const METER_LOW: [u8; 3] = [34, 197, 94];
const METER_MID: [u8; 3] = [234, 179, 8];
const METER_HOT: [u8; 3] = [239, 68, 68];

fn clip_palette(kind: ClipVisualKind, active: bool, muted: bool) -> ([u8; 3], [u8; 3]) {
    if muted {
        return ([52, 60, 74], [74, 84, 102]);
    }
    match (kind, active) {
        (ClipVisualKind::Instrument, false) => ([37, 99, 200], [96, 165, 250]),
        (ClipVisualKind::Instrument, true) => ([59, 130, 246], [147, 197, 253]),
        (ClipVisualKind::Sample, false) => ([13, 138, 99], [52, 211, 153]),
        (ClipVisualKind::Sample, true) => ([16, 185, 129], [110, 231, 183]),
        (ClipVisualKind::Automation, false) => ([126, 58, 190], [192, 132, 252]),
        (ClipVisualKind::Automation, true) => ([168, 85, 247], [216, 180, 254]),
    }
}

/// Proportional non-overlapping vertical row geometry covering all authored
/// rows inside `[body_top, body_top + body_h)` without silently truncating the
/// tail. Caps row height at 72 px when only a few rows are present.
fn row_bounds(idx: usize, track_count: usize, body_top: usize, body_h: usize) -> (usize, usize) {
    let count = track_count.max(1);
    if body_h >= count.saturating_mul(72) {
        let y0 = body_top + idx * 72;
        return (y0, (y0 + 72).min(body_top + body_h));
    }
    let y0 = body_top + (idx * body_h) / count;
    let y1 = body_top + ((idx + 1) * body_h) / count;
    (y0, y1.max(y0 + 1).min(body_top + body_h))
}

struct PlaythroughRenderer<'a> {
    width: usize,
    height: usize,
    timeline: &'a PlaythroughTimeline,
    duration_seconds: f64,
    scrolling: bool,
    base_frame: Vec<u8>,
    frame: Vec<u8>,
    text: TextRenderer,
    clip_lookups: usize,
}

/// Keep the leading and trailing views stationary. During the pan, the
/// timeline advances at playback speed under the two-thirds mark. Derive
/// the origin from the clock so seeking or skipping a frame cannot drift.
fn playthrough_origin(cursor: f64, length: f64, visible: f64) -> f64 {
    (cursor - visible * (2.0 / 3.0)).clamp(0.0, (length - visible).max(0.0))
}

impl<'a> PlaythroughRenderer<'a> {
    fn new(
        width: u32,
        height: u32,
        timeline: &'a PlaythroughTimeline,
        duration_seconds: f64,
    ) -> Self {
        let w = width as usize;
        let h = height as usize;
        let scrolling = duration_seconds > SCROLL_THRESHOLD_SECONDS;
        let mut text = TextRenderer::new();
        let mut base_frame = vec![0u8; w * h * 3];
        let mut clip_lookups = 0usize;
        if !scrolling {
            draw_timeline_background(
                &mut base_frame,
                w,
                h,
                timeline,
                0.0,
                duration_seconds,
                &mut text,
                &mut clip_lookups,
            );
        }
        let frame = vec![0u8; w * h * 3];
        Self {
            width: w,
            height: h,
            timeline,
            duration_seconds: duration_seconds.max(0.001),
            scrolling,
            base_frame,
            frame,
            text,
            clip_lookups,
        }
    }

    #[cfg(test)]
    fn shape_calls(&self) -> usize {
        self.text.shape_calls()
    }

    #[cfg(test)]
    fn clip_lookups(&self) -> usize {
        self.clip_lookups
    }

    fn render_frame(&mut self, time_sec: f64, peak_l: f32, peak_r: f32) -> &[u8] {
        let (view_start, view_end) = if self.scrolling {
            let start = playthrough_origin(time_sec, self.duration_seconds, SCROLL_WINDOW_SECONDS);
            let end = (start + SCROLL_WINDOW_SECONDS).min(self.duration_seconds);
            draw_timeline_background(
                &mut self.frame,
                self.width,
                self.height,
                self.timeline,
                start,
                end,
                &mut self.text,
                &mut self.clip_lookups,
            );
            (start, end)
        } else {
            self.frame.copy_from_slice(&self.base_frame);
            (0.0, self.duration_seconds)
        };

        let canvas_w = self.width.saturating_sub(TRACK_COL_W);
        let view_span = (view_end - view_start).max(1e-6);

        // Highlight active clips currently crossed by the playhead.
        let track_count = self.timeline.tracks.len().max(1);
        let body_top = HEADER_H + RULER_H;
        let body_h = self.height.saturating_sub(body_top);
        for (idx, track) in self.timeline.tracks.iter().enumerate() {
            let (y0, y1) = row_bounds(idx, track_count, body_top, body_h);
            if y0 >= self.height || y1 <= y0 {
                continue;
            }
            for clip in track.visible_slice(time_sec, time_sec) {
                self.clip_lookups += 1;
                if time_sec >= clip.start_sec && time_sec <= clip.end_sec {
                    draw_clip_block(
                        &mut self.frame,
                        self.width,
                        self.height,
                        clip,
                        view_start,
                        view_span,
                        canvas_w,
                        y0,
                        y1,
                        true,
                        &mut self.text,
                    );
                }
            }
        }

        // Draw dynamic header readouts: timecode, bar:beat, and live stereo meter.
        let mins = (time_sec / 60.0).floor() as u32;
        let secs = time_sec - f64::from(mins) * 60.0;
        let total_mins = (self.duration_seconds / 60.0).floor() as u32;
        let total_secs = self.duration_seconds - f64::from(total_mins) * 60.0;
        let (bar_beat, tempo_meter) = self
            .timeline
            .clock_labels(time_sec)
            .unwrap_or_else(|| ("1:01".into(), String::new()));
        let readout =
            format!("{mins:02}:{secs:04.1} / {total_mins:02}:{total_secs:04.1}   BAR {bar_beat}");
        self.text.draw_dynamic_ascii(
            &mut self.frame,
            self.width,
            self.height,
            16,
            30,
            &tempo_meter,
            11,
            TEXT_MUTED,
        );
        let readout_font = if self.width <= 720 { 12 } else { 15 };
        let readout_w = self.text.measure_dynamic_ascii(&readout, readout_font);
        let meter_w = 136usize;
        let meter_x = self.width.saturating_sub(meter_w + 20);
        let title_right = (self.width / 3).min(300);
        let readout_center_x = (self.width / 2).saturating_sub(readout_w / 2);
        let readout_x = readout_center_x
            .max(title_right)
            .min(meter_x.saturating_sub(readout_w + 12));
        if readout_x + 24 < meter_x {
            self.text.draw_dynamic_ascii(
                &mut self.frame,
                self.width,
                self.height,
                readout_x,
                16,
                &readout,
                readout_font,
                TEXT_PRIMARY,
            );
        }

        let mut canvas = Canvas {
            pixels: &mut self.frame,
            width: self.width,
            height: self.height,
        };
        // Stereo level meters on the right of the header.
        draw_meter_bar(&mut canvas, meter_x, 15, meter_w, 8, peak_l);
        draw_meter_bar(&mut canvas, meter_x, 29, meter_w, 8, peak_r);

        // Sweeping playhead line + top ruler cap.
        let norm = ((time_sec - view_start) / view_span).clamp(0.0, 1.0);
        let playhead_x =
            TRACK_COL_W + ((norm * canvas_w.saturating_sub(1) as f64).round() as usize);
        canvas.fill_rect(
            playhead_x.saturating_sub(5),
            HEADER_H + 2,
            11,
            8,
            PLAYHEAD_COLOR,
        );
        canvas.fill_rect(
            playhead_x.saturating_sub(3),
            HEADER_H + 10,
            7,
            4,
            PLAYHEAD_COLOR,
        );
        canvas.fill_rect(
            playhead_x,
            HEADER_H + 14,
            2,
            self.height.saturating_sub(HEADER_H + 14),
            PLAYHEAD_COLOR,
        );

        &self.frame
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_timeline_background(
    pixels: &mut [u8],
    width: usize,
    height: usize,
    timeline: &PlaythroughTimeline,
    view_start: f64,
    view_end: f64,
    text: &mut TextRenderer,
    clip_lookups: &mut usize,
) {
    {
        let mut canvas = Canvas {
            pixels,
            width,
            height,
        };
        canvas.fill_rect(0, 0, width, height, BG_DARK);

        // Header strip.
        canvas.fill_rect(0, 0, width, HEADER_H, HEADER_BG);
        canvas.fill_rect(0, HEADER_H - 1, width, 1, BORDER_COLOR);

        // Ruler strip.
        canvas.fill_rect(0, HEADER_H, width, RULER_H, RULER_BG);
        canvas.fill_rect(0, HEADER_H + RULER_H - 1, width, 1, BORDER_COLOR);
    }

    let title_max_w = (width / 3).saturating_sub(24).clamp(120, 280);
    text.draw_label(
        pixels,
        width,
        height,
        16,
        8,
        &timeline.title,
        15,
        title_max_w,
        TEXT_PRIMARY,
    );
    let tracks_heading = format!("TRACKS ({})", timeline.tracks.len());
    text.draw_label(
        pixels,
        width,
        height,
        12,
        HEADER_H + 7,
        &tracks_heading,
        11,
        TRACK_COL_W.saturating_sub(20),
        TEXT_MUTED,
    );

    let canvas_w = width.saturating_sub(TRACK_COL_W);
    let view_span = (view_end - view_start).max(1e-6);
    let body_top = HEADER_H + RULER_H;
    let body_h = height.saturating_sub(body_top);

    // Track lane backgrounds, accents, and non-overlapping headers.
    let track_count = timeline.tracks.len().max(1);
    let min_row_h = if timeline.tracks.is_empty() {
        body_h
    } else {
        (body_h / track_count).min(72)
    };
    let label_max_w = TRACK_COL_W.saturating_sub(20);
    let label_font = if min_row_h >= 22 {
        12u16
    } else if min_row_h >= 16 {
        11u16
    } else {
        9u16
    };
    let label_line_h = (f32::from(label_font) * 1.25).ceil() as usize;
    let mut last_label_bottom = body_top;

    for (idx, track) in timeline.tracks.iter().enumerate() {
        let (y0, y1) = row_bounds(idx, track_count, body_top, body_h);
        if y0 >= height || y1 <= y0 {
            continue;
        }
        let h = y1 - y0;
        let hdr_col = if idx % 2 == 0 {
            TRACK_HDR_EVEN
        } else {
            TRACK_HDR_ODD
        };
        let lane_col = if idx % 2 == 0 { LANE_EVEN } else { LANE_ODD };
        let accent = if track.muted {
            [82, 92, 110]
        } else {
            match track.clips.first().map(|c| c.kind) {
                Some(ClipVisualKind::Sample) => [16, 185, 129],
                Some(ClipVisualKind::Automation) => [168, 85, 247],
                _ => [59, 130, 246],
            }
        };
        {
            let mut canvas = Canvas {
                pixels,
                width,
                height,
            };
            canvas.fill_rect(0, y0, TRACK_COL_W, h, hdr_col);
            canvas.fill_rect(TRACK_COL_W, y0, canvas_w, h, lane_col);
            if h >= 4 {
                canvas.fill_rect(0, y1.saturating_sub(1), width, 1, GRID_LINE);
            }
            canvas.fill_rect(0, y0, 4, h, accent);
        }

        // Draw every row's label when row height fits cleanly; in dense
        // overview mode (e.g. 100 rows) place non-overlapping labels spaced so
        // adjacent labels never collide vertically.
        let text_y = if h >= label_line_h {
            y0 + (h - label_line_h) / 2
        } else {
            y0
        };
        let fits_without_overlap = text_y >= last_label_bottom && text_y + label_line_h <= height;
        if min_row_h >= 12 || (fits_without_overlap && (idx == 0 || y0 >= last_label_bottom + 2)) {
            let color = if track.muted {
                TEXT_MUTED
            } else {
                TEXT_PRIMARY
            };
            text.draw_label(
                pixels,
                width,
                height,
                10,
                text_y,
                &track.name,
                label_font,
                label_max_w,
                color,
            );
            last_label_bottom = text_y + label_line_h;
        }
    }

    // Vertical bar lines and bar numbers.
    let mut last_label_x = 0usize;
    for &(bar, sec) in &timeline.bar_markers {
        if sec < view_start - 1e-6 || sec > view_end + 1e-6 {
            continue;
        }
        let norm = ((sec - view_start) / view_span).clamp(0.0, 1.0);
        let x = TRACK_COL_W + ((norm * canvas_w.saturating_sub(1) as f64).round() as usize);
        {
            let mut canvas = Canvas {
                pixels,
                width,
                height,
            };
            canvas.fill_rect(x, HEADER_H + 14, 1, RULER_H - 14, BORDER_COLOR);
            canvas.fill_rect(x, body_top, 1, body_h, GRID_LINE);
        }
        if x >= last_label_x + 36 || bar == 1 {
            let label = bar.to_string();
            text.draw_label(
                pixels,
                width,
                height,
                x + 4,
                HEADER_H + 6,
                &label,
                10,
                32,
                TEXT_MUTED,
            );
            last_label_x = x;
        }
    }

    // Clip blocks (using sorted visible slice so scrolling stays O(log C + visible)).
    for (idx, track) in timeline.tracks.iter().enumerate() {
        let (y0, y1) = row_bounds(idx, track_count, body_top, body_h);
        if y0 >= height || y1 <= y0 {
            continue;
        }
        for clip in track.visible_slice(view_start, view_end) {
            *clip_lookups += 1;
            draw_clip_block(
                pixels, width, height, clip, view_start, view_span, canvas_w, y0, y1, false, text,
            );
        }
    }

    // Track header divider line.
    let mut canvas = Canvas {
        pixels,
        width,
        height,
    };
    canvas.fill_rect(
        TRACK_COL_W.saturating_sub(1),
        HEADER_H,
        1,
        height.saturating_sub(HEADER_H),
        BORDER_COLOR,
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_clip_block(
    pixels: &mut [u8],
    width: usize,
    height: usize,
    clip: &TimelineClip,
    view_start: f64,
    view_span: f64,
    canvas_w: usize,
    y0: usize,
    y1: usize,
    active: bool,
    text: &mut TextRenderer,
) {
    let view_end = view_start + view_span;
    if clip.end_sec <= view_start || clip.start_sec >= view_end {
        return;
    }
    let start_norm = ((clip.start_sec - view_start) / view_span).clamp(0.0, 1.0);
    let end_norm = ((clip.end_sec - view_start) / view_span).clamp(0.0, 1.0);
    let x0 = TRACK_COL_W + ((start_norm * canvas_w as f64).floor() as usize);
    let x1 = TRACK_COL_W + ((end_norm * canvas_w as f64).ceil() as usize);
    let w = x1.saturating_sub(x0).max(2).min(width.saturating_sub(x0));
    let row_h = y1.saturating_sub(y0);
    let pad = if row_h >= 12 {
        3usize.min(row_h / 4)
    } else if row_h >= 6 {
        1
    } else {
        0
    };
    let cy = y0 + pad;
    let ch = row_h.saturating_sub(pad * 2).max(1);
    let (fill, accent) = clip_palette(clip.kind, active, clip.muted);
    {
        let mut canvas = Canvas {
            pixels,
            width,
            height,
        };
        canvas.fill_rect(x0, cy, w, ch, fill);
        if ch >= 3 {
            canvas.fill_rect(x0, cy, w, 3.min(ch), accent);
        }
    }
    if w >= 28 && ch >= 13 {
        let clip_font = if ch >= 20 { 11u16 } else { 9u16 };
        let label_y = cy + 3;
        let full_w = (((clip.end_sec - clip.start_sec) / view_span) * canvas_w as f64)
            .ceil()
            .min(canvas_w as f64) as usize;
        text.draw_label_clipped(
            pixels,
            width,
            height,
            x0 + 4,
            label_y,
            &clip.label,
            clip_font,
            full_w.saturating_sub(8).max(20),
            w.saturating_sub(8),
            TEXT_PRIMARY,
        );
    }
}

fn draw_meter_bar(canvas: &mut Canvas<'_>, x: usize, y: usize, w: usize, h: usize, peak: f32) {
    canvas.fill_rect(x, y, w, h, METER_BG);
    let db = if peak > 1e-5 {
        20.0 * peak.log10()
    } else {
        -60.0
    };
    let norm = ((db + 60.0) / 60.0).clamp(0.0, 1.0);
    let filled = (norm * w as f32).round() as usize;
    let low_end = (w * 70) / 100;
    let mid_end = (w * 90) / 100;
    if filled > 0 {
        canvas.fill_rect(x, y, filled.min(low_end), h, METER_LOW);
    }
    if filled > low_end {
        canvas.fill_rect(x + low_end, y, filled.min(mid_end) - low_end, h, METER_MID);
    }
    if filled > mid_end {
        canvas.fill_rect(x + mid_end, y, filled - mid_end, h, METER_HOT);
    }
}

struct Canvas<'a> {
    pixels: &'a mut [u8],
    width: usize,
    height: usize,
}

impl Canvas<'_> {
    fn fill_rect(&mut self, x: usize, y: usize, w: usize, h: usize, color: [u8; 3]) {
        let x1 = x.saturating_add(w).min(self.width);
        let y1 = y.saturating_add(h).min(self.height);
        for py in y..y1 {
            let row = py * self.width * 3;
            for px in x..x1 {
                let idx = row + px * 3;
                self.pixels[idx] = color[0];
                self.pixels[idx + 1] = color[1];
                self.pixels[idx + 2] = color[2];
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playthrough_validation_rejects_bad_extension_resolution_and_fps() {
        assert!(ensure_mp4_extension(Path::new("/tmp/out.wav")).is_err());
        assert!(ensure_mp4_extension(Path::new("/tmp/out")).is_err());
        assert!(ensure_mp4_extension(Path::new("/tmp/out.mp4")).is_ok());
        assert!(ensure_mp4_extension(Path::new("/tmp/out.MP4")).is_ok());

        let base = PlaythroughRequest {
            output_path: "/tmp/out.mp4".into(),
            export_id: None,
            width: None,
            height: None,
            fps: None,
        };
        assert_eq!(
            VideoSpec::from_request(&base).unwrap(),
            VideoSpec {
                width: 1280,
                height: 720,
                fps: 30
            }
        );
        assert!(
            VideoSpec::from_request(&PlaythroughRequest {
                width: Some(1281),
                ..base.clone()
            })
            .is_err()
        );
        assert!(
            VideoSpec::from_request(&PlaythroughRequest {
                height: Some(200),
                ..base.clone()
            })
            .is_err()
        );
        assert!(
            VideoSpec::from_request(&PlaythroughRequest {
                fps: Some(120),
                ..base
            })
            .is_err()
        );
    }

    #[test]
    fn scrolling_playthrough_enters_holds_and_leaves_the_two_thirds_mark() {
        let length = 120.0;
        for fps in [15, 24, 30, 60] {
            for n in 0..=120 * fps {
                let time = f64::from(n) / f64::from(fps);
                let start = playthrough_origin(time, length, 30.0);
                let x = time - start;
                if time <= 20.0 {
                    assert_eq!(start, 0.0);
                } else if time <= 110.0 {
                    assert!((x - 20.0).abs() < 1e-9);
                } else {
                    assert_eq!(start, 90.0);
                }
            }
        }
        assert_eq!(playthrough_origin(8.0, 8.0, 30.0), 0.0);
    }

    #[test]
    fn playthrough_renderer_sweeps_playhead_from_start_to_end() {
        let authored = oc_dsl::authored::parse(
            r#"@project "Playthrough Test"
  tempo: 120
@preset lead | source: builtin, plugin: "builtin.open_synth"
@track synth
  @clip motif [0 - 4]
    - v | preset: lead
      C4 w
"#,
        )
        .unwrap();
        let mut timeline = PlaythroughTimeline::from_authored(&authored).unwrap();
        timeline.finish_for_duration(2.0);
        let mut renderer = PlaythroughRenderer::new(640, 360, &timeline, 2.0);
        let start_frame = renderer.render_frame(0.0, 0.0, 0.0).to_vec();
        let mid_frame = renderer.render_frame(1.0, 0.5, 0.5).to_vec();
        let end_frame = renderer.render_frame(2.0, 0.1, 0.1).to_vec();
        assert_eq!(start_frame.len(), 640 * 360 * 3);
        assert_ne!(start_frame, mid_frame);
        assert_ne!(mid_frame, end_frame);

        let find_playhead_x = |frame: &[u8]| -> usize {
            let y = HEADER_H + RULER_H + 10;
            (TRACK_COL_W..640)
                .find(|&x| {
                    let i = (y * 640 + x) * 3;
                    frame[i..i + 3] == PLAYHEAD_COLOR
                })
                .expect("playhead pixel present")
        };
        let x0 = find_playhead_x(&start_frame);
        let x1 = find_playhead_x(&mid_frame);
        let x2 = find_playhead_x(&end_frame);
        assert!(
            x0 < x1 && x1 < x2,
            "playhead must sweep left to right: {x0} < {x1} < {x2}"
        );

        // The two-thirds mark belongs to the timeline, excluding track names.
        let mut long = PlaythroughRenderer::new(640, 360, &timeline, 120.0);
        let mut at = |time| find_playhead_x(long.render_frame(time, 0.0, 0.0));
        assert_eq!(at(0.0), TRACK_COL_W);
        assert!(at(10.0) < at(20.0));
        let lock = TRACK_COL_W + ((639 - TRACK_COL_W) * 2 + 1) / 3;
        for t in [20.0, 21.25, 90.0, 110.0] {
            assert_eq!(at(t), lock);
        }
        assert!(at(115.0) > lock);
        assert_eq!(at(120.0), 639);
        assert!(at(5.0) < lock);
    }

    #[tokio::test]
    async fn playthrough_export_writes_mp4_and_cancelled_export_writes_nothing() {
        let state = AppState::new();
        {
            let mut inner = state.lock_inner();
            let authored = oc_dsl::authored::parse(
                r#"@project "Short Preview"
  tempo: 120
@preset tone | source: builtin, plugin: "builtin.test_tone"
  params: {frequency: 220, amplitude: 0.2}
@track lead
  @clip bar1 [0 - 2]
    - v | preset: tone
      C4 h
"#,
            )
            .unwrap();
            let score = authored.lower().unwrap();
            inner.project = score;
            inner.audio.sample_rate = 16_000;
        }

        let dir = tempfile::tempdir().unwrap();

        // Pre-cancelled export must fail with ExportError::Cancelled and leave no file.
        let cancelled_path = dir.path().join("cancelled.mp4");
        let export_id = state.reserve_audio_export().unwrap();
        assert!(state.request_export_cancel(Some(&export_id)));
        let err = export_playthrough_off_thread(
            &state,
            PlaythroughRequest {
                output_path: cancelled_path.to_string_lossy().into_owned(),
                export_id: Some(export_id),
                width: Some(640),
                height: Some(360),
                fps: Some(15),
            },
            None,
        )
        .await
        .unwrap_err();
        if probe_ffmpeg().is_ok() {
            assert!(matches!(err, ExportError::Cancelled(_)), "got: {err}");
        }
        assert!(!cancelled_path.exists());

        // When FFmpeg is installed (macOS/Linux dev & CI), verify real MP4 output.
        if probe_ffmpeg().is_ok() {
            let out_path = dir.path().join("preview.mp4");
            let result = export_playthrough_off_thread(
                &state,
                PlaythroughRequest {
                    output_path: out_path.to_string_lossy().into_owned(),
                    export_id: None,
                    width: Some(640),
                    height: Some(360),
                    fps: Some(15),
                },
                None,
            )
            .await
            .unwrap();
            assert!(out_path.is_file());
            assert!(result.bytes > 512);
            assert!(result.duration_seconds >= 0.9);
            assert_eq!((result.width, result.height, result.fps), (640, 360, 15));
            let header = std::fs::read(&out_path).unwrap();
            assert!(
                header.len() >= 12 && &header[4..8] == b"ftyp",
                "output must be a valid ISO BMFF / MP4 container"
            );
        }
    }

    fn pixel_at(frame: &[u8], width: usize, x: usize, y: usize) -> [u8; 3] {
        let i = (y * width + x) * 3;
        [frame[i], frame[i + 1], frame[i + 2]]
    }

    fn decode_mp4_rgb24_frames(
        ffmpeg_path: &Path,
        mp4: &Path,
        width: usize,
        height: usize,
    ) -> Vec<Vec<u8>> {
        let output = Command::new(ffmpeg_path)
            .args(["-v", "error", "-i"])
            .arg(mp4)
            .args(["-f", "rawvideo", "-pix_fmt", "rgb24", "pipe:1"])
            .output()
            .expect("ffmpeg decode");
        assert!(
            output.status.success(),
            "ffmpeg decode failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let frame_bytes = width * height * 3;
        assert!(
            output.stdout.len() >= frame_bytes && output.stdout.len().is_multiple_of(frame_bytes),
            "unexpected decoded rawvideo size {} for {width}x{height}",
            output.stdout.len()
        );
        output
            .stdout
            .chunks_exact(frame_bytes)
            .map(|c| c.to_vec())
            .collect()
    }

    #[test]
    fn v1_1_placement_window_table_and_constant_tempo() {
        // Variable tempo 120 -> 60 at @2 across every loop mode + omitted loop.
        for (loop_prop, expected_end_q, expected_end_sec) in [
            (", loop: 1q", 1.0, 0.5),
            (", loop: 2s", 3.0, 2.0),
            (", loop: 4q", 4.0, 3.0),
            (", loop: 4.25q", 4.25, 3.25),
            (", loop: 9q", 9.0, 8.0),
            ("", 4.0, 3.0),
        ] {
            let source = format!(
                "@project\n  tempo: 120\n    @2 60\n\
                 @preset p | source: builtin, plugin: \"builtin.open_synth\"\n\
                 @track t\n  @clip a [0 - 4]{loop_prop}\n    - x | preset: p\n      C4 q\n"
            );
            let authored = oc_dsl::authored::parse(&source).unwrap();
            let placement = &authored.tracks[0].placements[0];
            let (win_start, win_end) = authored.placement_window(placement).unwrap();
            assert!((win_start.to_f64() - 0.0).abs() < 1e-9, "{loop_prop}");
            assert!(
                (win_end.to_f64() - expected_end_q).abs() < 1e-6,
                "{loop_prop}: got {} expected {expected_end_q}",
                win_end.to_f64()
            );

            let timeline = PlaythroughTimeline::from_authored(&authored).unwrap();
            assert_eq!(timeline.tracks.len(), 1);
            let clip = &timeline.tracks[0].clips[0];
            assert!((clip.start_sec - 0.0).abs() < 1e-6, "{loop_prop}");
            assert!(
                (clip.end_sec - expected_end_sec).abs() < 1e-6,
                "{loop_prop}: got {} expected {expected_end_sec}",
                clip.end_sec
            );
        }

        // Constant 120 BPM with loop: 9q extends to 4.5s (not 2.0s one-pass).
        let const_src = "@project\n  tempo: 120\n\
             @preset p | source: builtin, plugin: \"builtin.open_synth\"\n\
             @track t\n  @clip a [0 - 4], loop: 9q\n    - x | preset: p\n      C4 q\n";
        let authored = oc_dsl::authored::parse(const_src).unwrap();
        let timeline = PlaythroughTimeline::from_authored(&authored).unwrap();
        let clip = &timeline.tracks[0].clips[0];
        assert!((clip.start_sec - 0.0).abs() < 1e-6);
        assert!((clip.end_sec - 4.5).abs() < 1e-6);
    }

    #[test]
    fn v1_2_placement_identity_labels_offsets_and_mutes() {
        let source = r#"@project "Identity"
  tempo: 120
@preset p | source: builtin, plugin: "builtin.open_synth"
@clip Shared
  - x | preset: p
    C4 q
@track Live
  @clip InlineClip [0 - 2]
    - x | preset: p
      C4 q
  clip: Shared [2 - 6], name: Intro, offset: 1q, loop: 6q
  clip: Shared [8 - 10], name: Outro, mute
@track MutedTrack | mute
  clip: Shared [0 - 4], name: SilentCopy
"#;
        let authored = oc_dsl::authored::parse(source).unwrap();
        let timeline = PlaythroughTimeline::from_authored(&authored).unwrap();
        assert_eq!(timeline.tracks.len(), 2);
        let live = &timeline.tracks[0];
        assert!(!live.muted);
        assert_eq!(live.clips.len(), 3);
        assert_eq!(live.clips[0].label, "InlineClip");
        assert!((live.clips[0].start_sec - 0.0).abs() < 1e-6);
        assert!((live.clips[0].end_sec - 1.0).abs() < 1e-6);
        assert!(!live.clips[0].muted);

        // Nonzero start (2q = 1.0s), nonzero offset, loop: 6q => end 8q = 4.0s.
        assert_eq!(live.clips[1].label, "Intro");
        assert!((live.clips[1].start_sec - 1.0).abs() < 1e-6);
        assert!((live.clips[1].end_sec - 4.0).abs() < 1e-6);
        assert!(!live.clips[1].muted);

        // Muted placement on unmuted track stays muted independently.
        assert_eq!(live.clips[2].label, "Outro");
        assert!((live.clips[2].start_sec - 4.0).abs() < 1e-6);
        assert!((live.clips[2].end_sec - 5.0).abs() < 1e-6);
        assert!(live.clips[2].muted);

        // Muted track mutes its clip even though placement is unmuted.
        let muted_track = &timeline.tracks[1];
        assert!(muted_track.muted);
        assert_eq!(muted_track.clips[0].label, "SilentCopy");
        assert!(muted_track.clips[0].muted);
    }

    #[test]
    fn v1_3_content_kinds_silent_tail_and_sample_coordinates() {
        let source = r#"@project "Kinds"
  tempo: 120
@preset p | source: builtin, plugin: "builtin.open_synth"
@clip DrumLoop | sample: "loop.wav", source_range: [1s - 5s], reverse: true, speed: 2
@track Inst
  @clip SilentTail [0 - 8]
    - x | preset: p
      @0 C4 16th
@track Audio
  clip: DrumLoop [2 - 6], loop: 6q
@track Auto
  @clip Sweep [0 - 6] | automation: clip(SilentTail).x.filter.cutoff
    @0 200Hz
    @6 4000Hz
"#;
        let authored = oc_dsl::authored::parse(source).unwrap();
        let timeline = PlaythroughTimeline::from_authored(&authored).unwrap();
        assert_eq!(timeline.tracks.len(), 3);

        // Short 16th note + long silent tail keeps full 8q = 4.0s placement span.
        let inst = &timeline.tracks[0].clips[0];
        assert_eq!(inst.kind, ClipVisualKind::Instrument);
        assert!((inst.start_sec - 0.0).abs() < 1e-6);
        assert!((inst.end_sec - 4.0).abs() < 1e-6);

        // Sample speed/trim/reverse must not be double-applied to placement coords:
        // [2 - 6] with loop: 6q => 2q..8q = 1.0s..4.0s.
        let samp = &timeline.tracks[1].clips[0];
        assert_eq!(samp.kind, ClipVisualKind::Sample);
        assert!((samp.start_sec - 1.0).abs() < 1e-6);
        assert!((samp.end_sec - 4.0).abs() < 1e-6);

        let auto = &timeline.tracks[2].clips[0];
        assert_eq!(auto.kind, ClipVisualKind::Automation);
        assert!((auto.start_sec - 0.0).abs() < 1e-6);
        assert!((auto.end_sec - 3.0).abs() < 1e-6);
    }

    #[test]
    fn v1_4_time_maps_second_pass_tempo_and_meter_change() {
        // Tempo change in pass 2 (@5 60) + meter change (@2:1 3/4) + time-unit loop.
        let source = r#"@project "TimeMaps"
  tempo: 120
    @5 60
  time_signature: 4/4
    @2:1 3/4
@preset p | source: builtin, plugin: "builtin.open_synth"
@track SecondPassTempo
  @clip A [0 - 4], loop: 9q
    - x | preset: p
      C4 q
@track MeterBarPlacement
  @clip B [2:1 - 3:1], loop: 7q
    - x | preset: p
      E4 q
@track SecondsLoop
  @clip C [4 - 6], loop: 3s
    - x | preset: p
      G4 q
"#;
        let authored = oc_dsl::authored::parse(source).unwrap();
        let timeline = PlaythroughTimeline::from_authored(&authored).unwrap();
        let prepared = authored.prepared_clock().unwrap();

        assert_eq!(timeline.clock_labels(1.99).unwrap().1, "120 BPM  4/4");
        assert_eq!(timeline.clock_labels(2.0).unwrap().1, "120 BPM  3/4");
        assert_eq!(timeline.clock_labels(2.49).unwrap().1, "120 BPM  3/4");
        assert_eq!(timeline.clock_labels(2.5).unwrap().1, "60 BPM  3/4");
        assert_eq!(timeline.clock_labels(7.0).unwrap().1, "60 BPM  3/4");

        // The actual video header changes its pixels across the tempo point.
        let width = 1280;
        let mut renderer = PlaythroughRenderer::new(width, 720, &timeline, 13.0);
        let tempo_pixels = |frame: &[u8]| {
            (30..44)
                .flat_map(|y| &frame[(y * width as usize + 16) * 3..(y * width as usize + 130) * 3])
                .copied()
                .collect::<Vec<_>>()
        };
        let before = tempo_pixels(renderer.render_frame(2.49, 0.0, 0.0));
        let after = tempo_pixels(renderer.render_frame(2.5, 0.0, 0.0));
        assert_ne!(before, after);

        // Track 0: [0, 9q]: 0..5q at 120 BPM = 2.5s; 5..9q at 60 BPM = 4.0s => 6.5s.
        assert!((timeline.tracks[0].clips[0].start_sec - 0.0).abs() < 1e-6);
        assert!((timeline.tracks[0].clips[0].end_sec - 6.5).abs() < 1e-6);

        // Track 1: 2:1 = 4q (2.0s), loop: 7q => end 11q: 0..5q=2.5s, 5..11q=6.0s => 8.5s.
        assert!((timeline.tracks[1].clips[0].start_sec - 2.0).abs() < 1e-6);
        assert!((timeline.tracks[1].clips[0].end_sec - 8.5).abs() < 1e-6);

        // Track 2: starts at 4q (2.0s), loop: 3s => ends at exact 5.0s across @5 tempo change!
        assert!((timeline.tracks[2].clips[0].start_sec - 2.0).abs() < 1e-6);
        assert!((timeline.tracks[2].clips[0].end_sec - 5.0).abs() < 1e-6);

        // Every clip matches Project::placement_window + PreparedClock exactly.
        for (ti, track) in authored.tracks.iter().enumerate() {
            let (sq, eq) = prepared.placement_window(&track.placements[0]).unwrap();
            let s_sec = prepared.seconds_at(sq).unwrap();
            let e_sec = prepared.seconds_at(eq).unwrap();
            assert!((timeline.tracks[ti].clips[0].start_sec - s_sec).abs() < 1e-6);
            assert!((timeline.tracks[ti].clips[0].end_sec - e_sec).abs() < 1e-6);
        }
    }

    #[test]
    fn v1_5_pixel_check_loop_extent_and_scroll_threshold_edges() {
        let source = r#"@project "PixelWindow"
  tempo: 120
    @2 60
@preset p | source: builtin, plugin: "builtin.open_synth"
@track Looped
  @clip a [0 - 4], loop: 9q
    - x | preset: p
      C4 q
@track Short
  @clip s [0 - 4], loop: 1q
    - x | preset: p
      E4 q
@track Reference
  @clip r [0 - 13]
    - x | preset: p
      G4 q
"#;
        let authored = oc_dsl::authored::parse(source).unwrap();
        let mut timeline = PlaythroughTimeline::from_authored(&authored).unwrap();
        let duration = 12.0; // 13q on 120->60 @2 = 1.0 + 11.0 = 12.0s
        timeline.finish_for_duration(duration);

        let w = 640usize;
        let h = 360usize;
        let canvas_w = w - TRACK_COL_W;
        let mut renderer = PlaythroughRenderer::new(w as u32, h as u32, &timeline, duration);
        // Render at t=5.0s: inside Looped (0..8s), past old pass end (3s), past Short (0..0.5s).
        let frame = renderer.render_frame(5.0, 0.2, 0.2);

        let body_top = HEADER_H + RULER_H;
        let body_h = h - body_top;
        let (r0_y0, r0_y1) = row_bounds(0, 3, body_top, body_h);
        let (r1_y0, r1_y1) = row_bounds(1, 3, body_top, body_h);
        // Sample lower interior of row away from clip header text & playhead.
        let r0_mid_y = r0_y0 + (r0_y1 - r0_y0) * 3 / 4;
        let r1_mid_y = r1_y0 + (r1_y1 - r1_y0) * 3 / 4;

        let x_for_sec = |sec: f64| TRACK_COL_W + ((sec / duration) * canvas_w as f64) as usize;
        let (active_fill, _) = clip_palette(ClipVisualKind::Instrument, true, false);
        // At x corresponding to 6.5s (past 3s old end, before 8s true end, away from 5s playhead):
        assert_eq!(
            pixel_at(frame, w, x_for_sec(6.5), r0_mid_y),
            active_fill,
            "looped clip must remain visibly painted past single-pass end"
        );
        // At x corresponding to 9.5s (past 8s true end): lane background!
        assert_eq!(
            pixel_at(frame, w, x_for_sec(9.5), r0_mid_y),
            LANE_EVEN,
            "looped clip must end at 8s"
        );
        // Short 1q (0.5s) placement at x=1.5s must be lane background (never extends to 3s pass end).
        assert_eq!(
            pixel_at(frame, w, x_for_sec(1.5), r1_mid_y),
            LANE_ODD,
            "short 1q clip must stop at 0.5s"
        );

        // Static vs scrolling threshold edges: 59.9s, 60.0s, 60.1s.
        for (dur, expect_scrolling) in [(59.9, false), (60.0, false), (60.1, true)] {
            let mut tl = timeline.clone();
            tl.finish_for_duration(dur);
            let mut r = PlaythroughRenderer::new(640, 360, &tl, dur);
            assert_eq!(r.scrolling, expect_scrolling, "duration={dur}");
            for t in [0.0, dur * 0.5, dur] {
                let f = r.render_frame(t, 0.3, 0.3);
                let ph_x = (TRACK_COL_W..640)
                    .find(|&x| pixel_at(f, 640, x, HEADER_H + RULER_H + 10) == PLAYHEAD_COLOR)
                    .expect("playhead pixel must stay inside canvas");
                assert!((TRACK_COL_W..640).contains(&ph_x));
            }
        }
    }

    #[tokio::test]
    async fn v1_6_ffmpeg_decoded_mp4_frames_verify_loop_end_and_playhead() {
        let Ok(ffmpeg) = probe_ffmpeg() else {
            return;
        };
        let state = AppState::new();
        // Tempo 240 BPM => 4q = 1.0s, loop: 9q = 2.25s, reference 12q = 3.0s.
        let source = r#"@project "FFmpegLoopCheck"
  tempo: 240
@preset tone | source: builtin, plugin: "builtin.test_tone"
  params: {frequency: 220, amplitude: 0.2}
@track Looped
  @clip a [0 - 4], loop: 9q
    - v | preset: tone
      C4 q
@track Reference
  @clip ref_clip [0 - 12]
    - v | preset: tone
      E4 12q
"#;
        {
            let clip = crate::state::clip_document::Candidate::parse(source.to_string())
                .unwrap()
                .into_prepared()
                .unwrap();
            let mut inner = state.lock_inner();
            inner.authored = Some(clip.document);
            inner.project = clip.score;
            inner.dsl_source = clip.source;
            inner.audio.sample_rate = 16_000;
        }
        let dir = tempfile::tempdir().unwrap();
        let out_path = dir.path().join("loop_check.mp4");
        let result = export_playthrough_off_thread(
            &state,
            PlaythroughRequest {
                output_path: out_path.to_string_lossy().into_owned(),
                export_id: None,
                width: Some(640),
                height: Some(360),
                fps: Some(15),
            },
            None,
        )
        .await
        .unwrap();
        assert_eq!(result.track_count, 2);
        assert_eq!(result.sample_rate, 16_000);
        assert!(
            result.duration_seconds >= 2.9,
            "{}",
            result.duration_seconds
        );

        let frames = decode_mp4_rgb24_frames(&ffmpeg.path, &out_path, 640, 360);
        assert!(frames.len() >= 30, "decoded {} frames", frames.len());
        // Inspect frame at ~1.5s (frame 22 at 15fps): past old 1.0s pass end, inside 2.25s loop.
        let frame_idx = (1.5 * 15.0) as usize;
        let frame = &frames[frame_idx.min(frames.len() - 1)];
        let body_top = HEADER_H + RULER_H;
        let body_h = 360 - body_top;
        let (r0_y0, r0_y1) = row_bounds(0, 2, body_top, body_h);
        let y_mid = r0_y0 + (r0_y1 - r0_y0) * 3 / 4;
        let canvas_w = 640 - TRACK_COL_W;
        let x_inside_loop =
            TRACK_COL_W + ((1.85 / result.duration_seconds) * canvas_w as f64) as usize;
        let x_after_loop =
            TRACK_COL_W + ((2.75 / result.duration_seconds) * canvas_w as f64) as usize;

        // Inside the true 2.25s looped window, blue channel dominates red (blue clip block).
        let p_in = pixel_at(frame, 640, x_inside_loop, y_mid);
        assert!(
            p_in[2] > 150 && p_in[2] > p_in[0] + 60,
            "decoded MP4 must show blue looped clip at 1.85s, got {p_in:?}"
        );
        // After 2.25s loop end, pixel is dark lane background.
        let p_out = pixel_at(frame, 640, x_after_loop, y_mid);
        assert!(
            p_out[2] < 60,
            "decoded MP4 must show dark background after 2.25s loop end, got {p_out:?}"
        );
        // Playhead cyan cap at frame_idx must sit near expected X for t = frame_idx/15.
        let expected_ph_x = TRACK_COL_W
            + (((frame_idx as f64 / 15.0) / result.duration_seconds) * (canvas_w - 1) as f64)
                .round() as usize;
        let cap_y = HEADER_H + 5;
        let detected_ph_x = (TRACK_COL_W..640)
            .find(|&x| {
                let p = pixel_at(frame, 640, x, cap_y);
                p[1] > 140 && p[2] > 190
            })
            .expect("playhead cap must be visible in decoded MP4");
        assert!(
            detected_ph_x.abs_diff(expected_ph_x) <= 18,
            "decoded playhead x={detected_ph_x} vs expected {expected_ph_x}"
        );
    }

    #[test]
    fn v2_1_row_boundaries_authored_and_score() {
        for count in [1usize, 23, 24, 25, 36, 100] {
            let mut source = String::from(
                "@project \"Rows\"\n  tempo: 120\n@preset p | source: builtin, plugin: \"builtin.open_synth\"\n",
            );
            for i in 0..count {
                let mute_flag = if i < count - 1 && i % 2 == 0 {
                    " | mute"
                } else {
                    ""
                };
                source.push_str(&format!("@track Row{i}{mute_flag}\n"));
                if i == count - 1 {
                    source.push_str(
                        "  @clip FinalClip [0 - 4]\n    - v | preset: p\n      @0 C4 w\n",
                    );
                }
            }
            let authored = oc_dsl::authored::parse(&source).unwrap();
            let mut authored_tl = PlaythroughTimeline::from_authored(&authored).unwrap();
            assert_eq!(authored_tl.tracks.len(), count, "authored count={count}");
            authored_tl.finish_for_duration(2.0);

            // Also verify score capture preserves all `count` rows without 24-row cap.
            let mut score_src = String::from("@project \"ScoreRows\"\n  tempo: 120\n");
            for i in 0..count {
                score_src.push_str(&format!(
                    "@track \"ScoreRow{i}\" | instrument: piano/acoustic_grand\n"
                ));
                if i == count - 1 {
                    score_src.push_str("  @phrase \"FinalPhrase\" [1:1 - 2:1]\n    C4 w\n");
                }
            }
            let score = oc_dsl::parse(&score_src).unwrap();
            let score_tl = PlaythroughTimeline::from_score(&score).unwrap();
            assert_eq!(score_tl.tracks.len(), count, "score count={count}");

            // Check non-overlapping row bands and visible final row at 360p, 720p, 1080p.
            for (w, h) in [(640u32, 360u32), (1280, 720), (1920, 1080)] {
                let body_top = HEADER_H + RULER_H;
                let body_h = h as usize - body_top;
                let mut prev_y1 = body_top;
                for idx in 0..count {
                    let (y0, y1) = row_bounds(idx, count, body_top, body_h);
                    assert!(
                        y0 >= prev_y1 && y1 > y0 && y1 <= h as usize,
                        "count={count} {w}x{h} idx={idx}: ({y0},{y1}) prev={prev_y1}"
                    );
                    prev_y1 = y1;
                }
                let mut renderer = PlaythroughRenderer::new(w, h, &authored_tl, 2.0);
                let frame = renderer.render_frame(1.0, 0.2, 0.2);
                let (last_y0, last_y1) = row_bounds(count - 1, count, body_top, body_h);
                let sample_x = TRACK_COL_W + (w as usize - TRACK_COL_W) / 4;
                let has_clip_pixel = (last_y0..last_y1).any(|y| {
                    let p = pixel_at(frame, w as usize, sample_x, y);
                    p != LANE_EVEN && p != LANE_ODD && p != BG_DARK
                });
                assert!(
                    has_clip_pixel,
                    "final row {count} must paint its active clip at {w}x{h}"
                );
            }
        }
    }

    #[tokio::test]
    async fn v2_2_authored_row_identity_vs_render_streams_and_mp4_final_row() {
        // Four instruments in one authored row = 1 row; shared clip across two rows = 2 rows.
        let one_row = r#"@project "FourInOne"
  tempo: 120
@preset p | source: builtin, plugin: "builtin.open_synth"
@track Stack
  @clip Four [0 - 4]
    - v1 | preset: p
      C4 q
    - v2 | preset: p
      E4 q
    - v3 | preset: p
      G4 q
    - v4 | preset: p
      B4 q
"#;
        let tl_one =
            PlaythroughTimeline::from_authored(&oc_dsl::authored::parse(one_row).unwrap()).unwrap();
        assert_eq!(tl_one.tracks.len(), 1);

        let two_rows = r#"@project "SharedTwo"
  tempo: 120
@preset p | source: builtin, plugin: "builtin.open_synth"
@clip Shared
  - v | preset: p
    C4 q
@track RowA
  clip: Shared [0 - 4]
@track RowB
  clip: Shared [0 - 4]
"#;
        let tl_two =
            PlaythroughTimeline::from_authored(&oc_dsl::authored::parse(two_rows).unwrap())
                .unwrap();
        assert_eq!(tl_two.tracks.len(), 2);

        // 26-row authored project with active note only on row 26; verify in decoded MP4!
        let Ok(ffmpeg) = probe_ffmpeg() else {
            return;
        };
        let mut src = String::from(
            "@project \"Row26\"\n  tempo: 240\n\
             @preset tone | source: builtin, plugin: \"builtin.test_tone\"\n  \
             params: {frequency: 220, amplitude: 0.2}\n",
        );
        for i in 0..26 {
            src.push_str(&format!("@track \"轨道{}\"\n", i + 1));
            if i == 25 {
                src.push_str("  @clip \"尾段\" [0 - 4]\n    - v | preset: tone\n      C4 w\n");
            }
        }
        let state = AppState::new();
        {
            let clip = crate::state::clip_document::Candidate::parse(src.clone())
                .unwrap()
                .into_prepared()
                .unwrap();
            let mut inner = state.lock_inner();
            inner.authored = Some(clip.document);
            inner.project = clip.score;
            inner.dsl_source = clip.source;
            inner.audio.sample_rate = 16_000;
        }
        let dir = tempfile::tempdir().unwrap();
        let out_path = dir.path().join("row26.mp4");
        let result = export_playthrough_off_thread(
            &state,
            PlaythroughRequest {
                output_path: out_path.to_string_lossy().into_owned(),
                export_id: None,
                width: Some(640),
                height: Some(360),
                fps: Some(15),
            },
            None,
        )
        .await
        .unwrap();
        assert_eq!(result.track_count, 26);
        let frames = decode_mp4_rgb24_frames(&ffmpeg.path, &out_path, 640, 360);
        let mid = &frames[frames.len() / 2];
        let (last_y0, last_y1) = row_bounds(25, 26, HEADER_H + RULER_H, 360 - (HEADER_H + RULER_H));
        let sample_x = TRACK_COL_W + (640 - TRACK_COL_W) / 4;
        let row26_blue = (last_y0..last_y1).any(|y| {
            let p = pixel_at(mid, 640, sample_x, y);
            p[2] > 140 && p[2] > p[0] + 50
        });
        assert!(row26_blue, "row 26 clip must be visibly encoded in MP4");
    }

    #[test]
    fn v2_3_unicode_scripts_combining_marks_and_no_identical_fallbacks() {
        let mut text = TextRenderer::new();
        let long_mixed = "主唱_Lead_ドラム_Café_".repeat(8);
        let labels = [
            "主唱",
            "鼓组",
            "低音",
            "ドラム",
            "Café",
            "Cafe\u{0301}",
            "Bass 02",
            "Mix [L/R] +12dB!",
            "🎹 Synth",
            long_mixed.as_str(),
        ];

        let mut rendered: Vec<(&str, Vec<u8>)> = Vec::new();
        for &label in &labels {
            let mut buf = vec![0u8; 180 * 24 * 3];
            text.draw_label(&mut buf, 180, 24, 2, 2, label, 13, 170, TEXT_PRIMARY);
            let lit_pixels = buf.chunks_exact(3).filter(|p| *p != [0, 0, 0]).count();
            assert!(lit_pixels > 8, "label {label:?} must render visible pixels");
            rendered.push((label, buf));
        }

        // Distinct scripts and words must never collapse to identical bitmaps.
        let distinct_set = [
            "主唱",
            "鼓组",
            "低音",
            "ドラム",
            "Café",
            "Bass 02",
            "🎹 Synth",
        ];
        for i in 0..distinct_set.len() {
            for j in (i + 1)..distinct_set.len() {
                let a = &rendered
                    .iter()
                    .find(|(l, _)| *l == distinct_set[i])
                    .unwrap()
                    .1;
                let b = &rendered
                    .iter()
                    .find(|(l, _)| *l == distinct_set[j])
                    .unwrap()
                    .1;
                assert_ne!(
                    a, b,
                    "labels {:?} and {:?} collapsed to identical glyphs",
                    distinct_set[i], distinct_set[j]
                );
            }
        }

        // Headless zero-font fallback must also produce distinct non-empty glyphs
        // for CJK, Japanese, and emoji (never identical placeholder circles).
        let fallback_labels = ["主唱", "鼓组", "低音", "ドラム", "🎹"];
        let fallback_bitmaps: Vec<Vec<u8>> = fallback_labels
            .iter()
            .map(|label| {
                let raster =
                    crate::commands::playthrough_text::rasterize_fallback_line(label, 12, 160, 20);
                let mut buf = vec![0u8; 160 * 20 * 3];
                raster.blit_onto(&mut buf, 160, 20, 0, 0, 160, TEXT_PRIMARY);
                assert!(buf.iter().any(|&v| v > 0), "fallback {label:?} empty");
                buf
            })
            .collect();
        for i in 0..fallback_bitmaps.len() {
            for j in (i + 1)..fallback_bitmaps.len() {
                assert_ne!(
                    fallback_bitmaps[i], fallback_bitmaps[j],
                    "fallback glyphs {:?} and {:?} must stay distinct",
                    fallback_labels[i], fallback_labels[j]
                );
            }
        }

        // Full rendered timeline frame with CJK title, track names, and clip labels.
        let src = "@project \"夜色走带\"\n  tempo: 120\n\
             @preset p | source: builtin, plugin: \"builtin.open_synth\"\n\
             @track \"主唱\"\n  @clip \"副歌\" [0 - 4]\n    - v | preset: p\n      C4 w\n\
             @track \"鼓组\"\n  @clip \"节奏\" [0 - 4]\n    - v | preset: p\n      E4 w\n\
             @track \"ドラム\"\n  @clip \"Cafe\u{0301}\" [0 - 4]\n    - v | preset: p\n      G4 w\n";
        let authored = oc_dsl::authored::parse(src).unwrap();
        let mut tl = PlaythroughTimeline::from_authored(&authored).unwrap();
        tl.finish_for_duration(2.0);
        let mut renderer = PlaythroughRenderer::new(640, 360, &tl, 2.0);
        let frame = renderer.render_frame(0.5, 0.4, 0.4);
        let body_top = HEADER_H + RULER_H;
        let body_h = 360 - body_top;
        let row_hdr_slice = |idx: usize| -> Vec<u8> {
            let (y0, y1) = row_bounds(idx, 3, body_top, body_h);
            let mut out = Vec::new();
            for y in y0..y1 {
                for x in 8..120 {
                    out.extend_from_slice(&pixel_at(frame, 640, x, y));
                }
            }
            out
        };
        assert_ne!(row_hdr_slice(0), row_hdr_slice(1));
        assert_ne!(row_hdr_slice(1), row_hdr_slice(2));
        assert_ne!(row_hdr_slice(0), row_hdr_slice(2));
    }

    #[test]
    fn v2_4_resolutions_framerates_and_non_overlapping_layout() {
        for (w, h) in [(640u32, 360u32), (1280, 720), (1920, 1080)] {
            for fps in [MIN_FPS, MAX_FPS] {
                let spec = VideoSpec::from_request(&PlaythroughRequest {
                    output_path: "/tmp/out.mp4".into(),
                    export_id: None,
                    width: Some(w),
                    height: Some(h),
                    fps: Some(fps),
                })
                .unwrap();
                assert_eq!((spec.width, spec.height, spec.fps), (w, h, fps));
            }
        }

        // Long labels, tiny clips (0.05s), adjacent starts, playhead, meters.
        let mut source = String::from(
            "@project \"LayoutStress_主唱_ドラム_Café_VeryLongTitleThatMustClipCleanly\"\n  tempo: 120\n\
             @preset p | source: builtin, plugin: \"builtin.open_synth\"\n",
        );
        for i in 0..30 {
            source.push_str(&format!(
                "@track \"Track_{i}_主唱_ドラム_VeryLongTrackNameClippedCleanly\"\n  \
                 @clip \"A_{i}\" [0 - 1/16q]\n    - v | preset: p\n      C4 16th\n  \
                 @clip \"B_{i}\" [1/16q - 4]\n    - v | preset: p\n      E4 q\n"
            ));
        }
        let authored = oc_dsl::authored::parse(&source).unwrap();
        let mut tl = PlaythroughTimeline::from_authored(&authored).unwrap();
        tl.finish_for_duration(2.0);
        for (w, h) in [(640u32, 360u32), (1280, 720), (1920, 1080)] {
            let mut renderer = PlaythroughRenderer::new(w, h, &tl, 2.0);
            let frame = renderer.render_frame(1.0, 0.95, 0.5);
            // Divider line at TRACK_COL_W - 1 must remain intact (no header text bleed).
            let divider_x = TRACK_COL_W - 1;
            let body_top = HEADER_H + RULER_H;
            for y in body_top..(h as usize) {
                assert_eq!(
                    pixel_at(frame, w as usize, divider_x, y),
                    BORDER_COLOR,
                    "header text bled across divider at {w}x{h} y={y}"
                );
            }
            // Stereo meter green/hot pixels present in header.
            let meter_w = 136usize;
            let meter_x = w as usize - (meter_w + 20);
            assert_eq!(pixel_at(frame, w as usize, meter_x + 2, 18), METER_LOW);
            assert_eq!(
                pixel_at(frame, w as usize, meter_x + meter_w - 2, 18),
                METER_HOT
            );
        }
    }

    #[tokio::test]
    async fn v2_5_scrolling_cost_and_export_lifecycle_atomicity() {
        // Cost comparison: 24 vs 100 rows over 30 scrolling frames (120s timeline,
        // 24 clips per track across 120s). Static labels must be shaped once and
        // reused across frames; visible clip lookups stay bounded.
        for rows in [24usize, 100] {
            let mut tracks = Vec::with_capacity(rows);
            for r in 0..rows {
                let mut clips = Vec::new();
                for c in 0..24 {
                    let start = c as f64 * 5.0;
                    clips.push(TimelineClip {
                        start_sec: start,
                        end_sec: start + 4.0,
                        kind: ClipVisualKind::Instrument,
                        label: format!("乐段 {c}"),
                        muted: false,
                    });
                }
                tracks.push(TimelineTrack::from_clips(format!("轨道 {r}"), false, clips));
            }
            let props = ast::ProjectProperties::default();
            let mut tl = PlaythroughTimeline {
                title: "Scrolling Cost".into(),
                clock: ProjectClock::new(&props).unwrap(),
                tracks,
                bar_markers: Vec::new(),
            };
            tl.finish_for_duration(120.0);
            let mut renderer = PlaythroughRenderer::new(1280, 720, &tl, 120.0);
            assert!(renderer.scrolling);
            let _ = renderer.render_frame(30.0, 0.2, 0.2);
            let shapes_after_warm = renderer.shape_calls();
            // Render 29 more scrolling frames: clip labels shaped once at full
            // width must not re-shape as clips slide across viewport edges; at
            // most a handful of newly entering bar/clip labels may shape once.
            for f in 1..30 {
                let _ = renderer.render_frame(30.0 + f as f64 * 0.05, 0.2, 0.2);
            }
            let shapes_after_30 = renderer.shape_calls();
            assert!(
                shapes_after_30 <= shapes_after_warm + 6,
                "rows={rows}: scrolling across 29 frames must reuse cached labels ({shapes_after_warm} -> {shapes_after_30})"
            );
            // Naive scan would inspect 30 * rows * 24 * 2 clips; binary search must
            // inspect far fewer (< half).
            let naive = 30 * rows * 24 * 2;
            assert!(
                renderer.clip_lookups() < naive / 2,
                "rows={rows}: clip_lookups={} vs naive={naive}",
                renderer.clip_lookups()
            );
            // Re-rendering the exact same 30 timestamps performs ZERO new shapes.
            for f in 0..30 {
                let _ = renderer.render_frame(30.0 + f as f64 * 0.05, 0.2, 0.2);
            }
            assert_eq!(renderer.shape_calls(), shapes_after_30);
        }

        // Export lifecycle: pre-existing destination preserved & temp files cleaned
        // on unavailable encoder, failed child process, and edit during export.
        let make_state = || {
            let state = AppState::new();
            {
                let mut inner = state.lock_inner();
                let authored = oc_dsl::authored::parse(
                    r#"@project "Lifecycle"
  tempo: 240
@preset tone | source: builtin, plugin: "builtin.test_tone"
  params: {frequency: 220, amplitude: 0.2}
@track lead
  @clip bar1 [0 - 4]
    - v | preset: tone
      C4 w
"#,
                )
                .unwrap();
                inner.project = authored.lower().unwrap();
                inner.audio.sample_rate = 16_000;
            }
            state
        };

        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("existing.mp4");
        let sentinel = b"PRE_EXISTING_MP4_BYTES_DO_NOT_CLOBBER";
        std::fs::write(&target, sentinel).unwrap();

        // 1. Unavailable encoder binary -> error, sentinel preserved, no leftover temp files.
        let state = make_state();
        let missing = FfmpegBinary {
            path: dir.path().join("definitely_missing_ffmpeg_binary"),
            video_encoder: "libx264",
        };
        let err = export_playthrough_with_ffmpeg(
            &state,
            PlaythroughRequest {
                output_path: target.to_string_lossy().into_owned(),
                export_id: None,
                width: Some(640),
                height: Some(360),
                fps: Some(15),
            },
            None,
            missing,
        )
        .await
        .unwrap_err();
        assert!(
            err.to_string().contains("failed to start FFmpeg"),
            "got: {err}"
        );
        assert_eq!(std::fs::read(&target).unwrap(), sentinel);
        let leftover: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok().map(|d| d.file_name()))
            .collect();
        assert_eq!(leftover.len(), 1, "temp files leaked: {leftover:?}");

        // 2. Failed child process -> error, sentinel preserved, temp files cleaned.
        #[cfg(unix)]
        {
            let failing_bin = if Path::new("/usr/bin/false").exists() {
                PathBuf::from("/usr/bin/false")
            } else {
                PathBuf::from("/bin/false")
            };
            let state = make_state();
            let err = export_playthrough_with_ffmpeg(
                &state,
                PlaythroughRequest {
                    output_path: target.to_string_lossy().into_owned(),
                    export_id: None,
                    width: Some(640),
                    height: Some(360),
                    fps: Some(15),
                },
                None,
                FfmpegBinary {
                    path: failing_bin,
                    video_encoder: "libx264",
                },
            )
            .await
            .unwrap_err();
            assert!(
                err.to_string().contains("MP4 encoding failed")
                    || err.to_string().contains("failed streaming"),
                "got: {err}"
            );
            assert_eq!(std::fs::read(&target).unwrap(), sentinel);
            let leftover: Vec<_> = std::fs::read_dir(dir.path())
                .unwrap()
                .filter_map(|e| e.ok().map(|d| d.file_name()))
                .collect();
            assert_eq!(leftover.len(), 1, "temp files leaked: {leftover:?}");
        }

        // 3. Edit during export (content_epoch bump) -> refused before publish,
        // sentinel preserved!
        if let Ok(ffmpeg) = probe_ffmpeg() {
            let state = make_state();
            let export_id = state.reserve_audio_export().unwrap();
            let state_ref = &state;
            let req = PlaythroughRequest {
                output_path: target.to_string_lossy().into_owned(),
                export_id: Some(export_id.clone()),
                width: Some(640),
                height: Some(360),
                fps: Some(15),
            };
            // Spawn a concurrent task that bumps content_epoch right after export starts.
            let mut export_fut =
                Box::pin(export_playthrough_with_ffmpeg(state_ref, req, None, ffmpeg));
            let res = tokio::select! {
                r = &mut export_fut => r,
                _ = async {
                    tokio::time::sleep(std::time::Duration::from_millis(15)).await;
                    let mut inner = state_ref.lock_inner();
                    inner.content_epoch = inner.content_epoch.wrapping_add(1);
                } => export_fut.await,
            };
            // If the edit landed before publish, sentinel must be untouched and
            // publish guard must report stale/changed project; restore sentinel
            // only if the fast machine finished before 15ms.
            if let Err(err) = res {
                assert_eq!(std::fs::read(&target).unwrap(), sentinel);
                assert!(
                    err.to_string().contains("changed")
                        || err.to_string().contains("edited")
                        || err.to_string().contains("stale")
                        || err.to_string().contains("project"),
                    "unexpected edit-during-export error: {err}"
                );
            } else {
                std::fs::write(&target, sentinel).unwrap();
            }
        }
    }
}
