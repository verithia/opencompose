//! Record Project Playthrough — deterministic timeline preview video + audio
//! exported as MP4 from project start to end.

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
const MAX_RENDERED_TRACKS: usize = 24;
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
    let spec = VideoSpec::from_request(&request)?;
    let output_path = PathBuf::from(request.output_path.trim());
    if output_path.as_os_str().is_empty() {
        return Err("choose an output .mp4 file path".to_string().into());
    }
    ensure_mp4_extension(&output_path)?;
    let ffmpeg = probe_ffmpeg()?;

    let export = state.claim_audio_export(request.export_id.as_deref())?;
    check_export_cancel(Some(&export.token()), "preparation")?;

    let timeline = {
        let inner = state.lock_inner();
        PlaythroughTimeline::capture(&inner)?
    };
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
        let pixels = renderer.render_frame(time_sec, peak_l, peak_r);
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
}

#[derive(Debug, Clone)]
struct PlaythroughTimeline {
    title: String,
    tempo_bpm: f64,
    meter_num: u8,
    meter_den: u8,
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
        let props = ast::ProjectProperties {
            tempo: project.clock.tempo.unwrap_or(120.0),
            time_signature: project.clock.time_signature.unwrap_or(ast::TimeSignature {
                numerator: 4,
                denominator: 4,
            }),
            tempo_map: project.clock.tempo_map.clone(),
            time_sig_map: project.clock.time_sig_map.clone(),
            ..Default::default()
        };
        let clock = ProjectClock::new(&props)?;
        let title = project
            .name
            .clone()
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| "Untitled".to_string());
        let mut tracks = Vec::with_capacity(project.tracks.len().min(MAX_RENDERED_TRACKS));
        for track in project.tracks.iter().take(MAX_RENDERED_TRACKS) {
            let mut clips = Vec::new();
            for placement in &track.placements {
                let (clip_def, default_label) = match &placement.content {
                    PlacedContent::Shared(reference) => {
                        let Some(def) = project.clips.iter().find(|c| c.name == reference.name)
                        else {
                            continue;
                        };
                        (def.as_ref(), reference.name.clone())
                    }
                    PlacedContent::Inline(def) => (def.as_ref(), def.name.clone()),
                };
                let kind = match &clip_def.content {
                    ClipContent::Instrument(_) => ClipVisualKind::Instrument,
                    ClipContent::Sample(_) => ClipVisualKind::Sample,
                    ClipContent::Automation(_) => ClipVisualKind::Automation,
                };
                let Ok(start_q) = clock.quarter_notes_at(&placement.pass.start) else {
                    continue;
                };
                let Ok(end_q) = clock.quarter_notes_at(&placement.pass.end) else {
                    continue;
                };
                let Ok(start_sec) = clock.seconds_at_quarter(start_q.max(0.0)) else {
                    continue;
                };
                let Ok(end_sec) = clock.seconds_at_quarter(end_q.max(start_q)) else {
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
            tracks.push(TimelineTrack {
                name: track.name.clone(),
                muted: track.muted,
                clips,
            });
        }
        Ok(Self {
            title,
            tempo_bpm: props.tempo,
            meter_num: props.time_signature.numerator,
            meter_den: props.time_signature.denominator,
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
        let mut tracks = Vec::with_capacity(project.tracks.len().min(MAX_RENDERED_TRACKS));
        for track in project.tracks.iter().take(MAX_RENDERED_TRACKS) {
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
            tracks.push(TimelineTrack {
                name: track.name.clone(),
                muted: track.mix.mute,
                clips,
            });
        }
        Ok(Self {
            title,
            tempo_bpm: project.properties.tempo,
            meter_num: project.properties.time_signature.numerator,
            meter_den: project.properties.time_signature.denominator,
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

    fn bar_beat_label(&self, sec: f64) -> String {
        let Ok(q) = self.clock.quarter_at_seconds(sec.max(0.0)) else {
            return "1:01".to_string();
        };
        let Ok(bb) = self.clock.bar_beat_at_quarter(q) else {
            return "1:01".to_string();
        };
        format!("{}:{:02}", bb.bar, bb.beat)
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

struct PlaythroughRenderer<'a> {
    width: usize,
    height: usize,
    timeline: &'a PlaythroughTimeline,
    duration_seconds: f64,
    scrolling: bool,
    base_frame: Vec<u8>,
    frame: Vec<u8>,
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
        let mut base_frame = vec![0u8; w * h * 3];
        if !scrolling {
            draw_timeline_background(&mut base_frame, w, h, timeline, 0.0, duration_seconds);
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
        }
    }

    fn render_frame(&mut self, time_sec: f64, peak_l: f32, peak_r: f32) -> &[u8] {
        let (view_start, view_end) = if self.scrolling {
            let max_start = (self.duration_seconds - SCROLL_WINDOW_SECONDS).max(0.0);
            let start = (time_sec - SCROLL_WINDOW_SECONDS * 0.25).clamp(0.0, max_start);
            let end = (start + SCROLL_WINDOW_SECONDS).min(self.duration_seconds);
            draw_timeline_background(
                &mut self.frame,
                self.width,
                self.height,
                self.timeline,
                start,
                end,
            );
            (start, end)
        } else {
            self.frame.copy_from_slice(&self.base_frame);
            (0.0, self.duration_seconds)
        };

        let mut canvas = Canvas {
            pixels: &mut self.frame,
            width: self.width,
            height: self.height,
        };
        let canvas_w = self.width.saturating_sub(TRACK_COL_W);
        let view_span = (view_end - view_start).max(1e-6);

        // Highlight active clips currently crossed by the playhead.
        let track_count = self.timeline.tracks.len().max(1);
        let body_top = HEADER_H + RULER_H;
        let body_h = self.height.saturating_sub(body_top);
        let row_h = (body_h / track_count).clamp(18, 72);
        for (idx, track) in self.timeline.tracks.iter().enumerate() {
            let y0 = body_top + idx * row_h;
            if y0 >= self.height {
                break;
            }
            let y1 = (y0 + row_h).min(self.height);
            for clip in &track.clips {
                if time_sec >= clip.start_sec && time_sec <= clip.end_sec {
                    draw_clip_block(
                        &mut canvas,
                        clip,
                        view_start,
                        view_span,
                        canvas_w,
                        y0,
                        y1,
                        true,
                    );
                }
            }
        }

        // Draw dynamic header readouts: timecode, bar:beat, and live stereo meter.
        let mins = (time_sec / 60.0).floor() as u32;
        let secs = time_sec - f64::from(mins) * 60.0;
        let total_mins = (self.duration_seconds / 60.0).floor() as u32;
        let total_secs = self.duration_seconds - f64::from(total_mins) * 60.0;
        let readout = format!(
            "{mins:02}:{secs:04.1} / {total_mins:02}:{total_secs:04.1}   BAR {}",
            self.timeline.bar_beat_label(time_sec)
        );
        let readout_x = (self.width / 2).saturating_sub(readout.len() * 6);
        canvas.draw_text(readout_x, 19, &readout, 2, TEXT_PRIMARY);

        // Stereo level meters on the right of the header.
        let meter_w = 136usize;
        let meter_x = self.width.saturating_sub(meter_w + 20);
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

fn draw_timeline_background(
    pixels: &mut [u8],
    width: usize,
    height: usize,
    timeline: &PlaythroughTimeline,
    view_start: f64,
    view_end: f64,
) {
    let mut canvas = Canvas {
        pixels,
        width,
        height,
    };
    canvas.fill_rect(0, 0, width, height, BG_DARK);

    // Header strip.
    canvas.fill_rect(0, 0, width, HEADER_H, HEADER_BG);
    canvas.fill_rect(0, HEADER_H - 1, width, 1, BORDER_COLOR);
    let title_short: String = timeline.title.chars().take(28).collect();
    canvas.draw_text(16, 11, &title_short, 2, TEXT_PRIMARY);
    let meta = format!(
        "{:.0} BPM  {}/{}",
        timeline.tempo_bpm, timeline.meter_num, timeline.meter_den
    );
    canvas.draw_text(16, 31, &meta, 1, TEXT_MUTED);

    // Ruler strip.
    canvas.fill_rect(0, HEADER_H, width, RULER_H, RULER_BG);
    canvas.fill_rect(0, HEADER_H + RULER_H - 1, width, 1, BORDER_COLOR);
    canvas.draw_text(16, HEADER_H + 10, "TRACKS", 1, TEXT_MUTED);

    let canvas_w = width.saturating_sub(TRACK_COL_W);
    let view_span = (view_end - view_start).max(1e-6);
    let body_top = HEADER_H + RULER_H;
    let body_h = height.saturating_sub(body_top);

    // Track lane backgrounds & headers.
    let track_count = timeline.tracks.len().max(1);
    let row_h = (body_h / track_count).clamp(18, 72);
    for (idx, track) in timeline.tracks.iter().enumerate() {
        let y0 = body_top + idx * row_h;
        if y0 >= height {
            break;
        }
        let h = row_h.min(height - y0);
        let hdr_col = if idx % 2 == 0 {
            TRACK_HDR_EVEN
        } else {
            TRACK_HDR_ODD
        };
        let lane_col = if idx % 2 == 0 { LANE_EVEN } else { LANE_ODD };
        canvas.fill_rect(0, y0, TRACK_COL_W, h, hdr_col);
        canvas.fill_rect(TRACK_COL_W, y0, canvas_w, h, lane_col);
        canvas.fill_rect(0, y0 + h.saturating_sub(1), width, 1, GRID_LINE);

        let accent = if track.muted {
            [82, 92, 110]
        } else {
            match track.clips.first().map(|c| c.kind) {
                Some(ClipVisualKind::Sample) => [16, 185, 129],
                Some(ClipVisualKind::Automation) => [168, 85, 247],
                _ => [59, 130, 246],
            }
        };
        canvas.fill_rect(0, y0, 4, h, accent);
        let label: String = track.name.chars().take(24).collect();
        let text_y = y0 + h.saturating_sub(7) / 2;
        canvas.draw_text(
            12,
            text_y,
            &label,
            1,
            if track.muted {
                TEXT_MUTED
            } else {
                TEXT_PRIMARY
            },
        );
    }

    // Vertical bar lines and bar numbers.
    let mut last_label_x = 0usize;
    for &(bar, sec) in &timeline.bar_markers {
        if sec < view_start - 1e-6 || sec > view_end + 1e-6 {
            continue;
        }
        let norm = ((sec - view_start) / view_span).clamp(0.0, 1.0);
        let x = TRACK_COL_W + ((norm * canvas_w.saturating_sub(1) as f64).round() as usize);
        canvas.fill_rect(x, HEADER_H + 14, 1, RULER_H - 14, BORDER_COLOR);
        canvas.fill_rect(x, body_top, 1, body_h, GRID_LINE);
        if x >= last_label_x + 36 || bar == 1 {
            canvas.draw_text(x + 4, HEADER_H + 8, &bar.to_string(), 1, TEXT_MUTED);
            last_label_x = x;
        }
    }

    // Clip blocks.
    for (idx, track) in timeline.tracks.iter().enumerate() {
        let y0 = body_top + idx * row_h;
        if y0 >= height {
            break;
        }
        let y1 = (y0 + row_h).min(height);
        for clip in &track.clips {
            draw_clip_block(
                &mut canvas,
                clip,
                view_start,
                view_span,
                canvas_w,
                y0,
                y1,
                false,
            );
        }
    }

    // Track header divider line.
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
    canvas: &mut Canvas<'_>,
    clip: &TimelineClip,
    view_start: f64,
    view_span: f64,
    canvas_w: usize,
    y0: usize,
    y1: usize,
    active: bool,
) {
    let view_end = view_start + view_span;
    if clip.end_sec <= view_start || clip.start_sec >= view_end {
        return;
    }
    let start_norm = ((clip.start_sec - view_start) / view_span).clamp(0.0, 1.0);
    let end_norm = ((clip.end_sec - view_start) / view_span).clamp(0.0, 1.0);
    let x0 = TRACK_COL_W + ((start_norm * canvas_w as f64).floor() as usize);
    let x1 = TRACK_COL_W + ((end_norm * canvas_w as f64).ceil() as usize);
    let w = x1.saturating_sub(x0).max(2);
    let pad = 3usize.min((y1 - y0) / 4);
    let cy = y0 + pad;
    let ch = y1.saturating_sub(y0 + pad * 2).max(4);
    let (fill, accent) = clip_palette(clip.kind, active, clip.muted);
    canvas.fill_rect(x0, cy, w, ch, fill);
    canvas.fill_rect(x0, cy, w, 3.min(ch), accent);
    if w >= 28 && ch >= 14 {
        let max_chars = (w - 8) / 6;
        let text: String = clip.label.chars().take(max_chars).collect();
        canvas.draw_text(x0 + 4, cy + 5, &text, 1, TEXT_PRIMARY);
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

    fn draw_text(&mut self, mut x: usize, y: usize, text: &str, scale: usize, color: [u8; 3]) {
        let advance = 6 * scale;
        for ch in text.chars() {
            if x + 5 * scale >= self.width {
                break;
            }
            let glyph = glyph_5x7(ch.to_ascii_uppercase());
            for (row_idx, bits) in glyph.iter().enumerate() {
                for col_idx in 0..5 {
                    if (bits & (1 << (4 - col_idx))) != 0 {
                        self.fill_rect(
                            x + col_idx * scale,
                            y + row_idx * scale,
                            scale,
                            scale,
                            color,
                        );
                    }
                }
            }
            x += advance;
        }
    }
}

/// Minimal 5x7 uppercase ASCII bitmap font for crisp, dependency-free labels.
fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch {
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x06, 0x08, 0x10, 0x1F],
        '3' => [0x1F, 0x02, 0x04, 0x06, 0x01, 0x11, 0x0E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        'D' => [0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C],
        'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F],
        'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'J' => [0x07, 0x02, 0x02, 0x02, 0x02, 0x12, 0x0C],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'Q' => [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D],
        'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11],
        'X' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
        'Y' => [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
        'Z' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F],
        ':' => [0x00, 0x04, 0x04, 0x00, 0x04, 0x04, 0x00],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x04, 0x04],
        '/' => [0x01, 0x01, 0x02, 0x04, 0x08, 0x10, 0x10],
        '-' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
        '_' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1F],
        ' ' => [0x00; 7],
        _ => [0x00, 0x0E, 0x11, 0x11, 0x0E, 0x00, 0x00],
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
}
