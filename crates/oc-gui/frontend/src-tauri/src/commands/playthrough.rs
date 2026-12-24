//! Record Project Playthrough — deterministic timeline preview video + audio
//! exported as MP4 from project start to end.

mod encoding;
mod recording;
#[cfg(test)]
mod tests;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

use encoding::{Encoding, EncodingChoices, VideoEncoder};
use serde::{Deserialize, Serialize};
use tauri::State;

use oc_engine::render_cancel::CancelToken;

use crate::state::AppState;

use super::render::{
    ExportError, ExportOverrides, ExportPhase, ExportScope, PendingOutput, cancel_checkpoint,
    capture_export_snapshot, check_export_cancel, check_publish_guard, engine_progress,
    export_admission_error, progress_reporter, render_offline_snapshot,
};

const DEFAULT_WIDTH: u32 = 1280;
const DEFAULT_HEIGHT: u32 = 720;
const DEFAULT_FPS: u32 = 30;
const SIZES: VideoSizes = VideoSizes {
    min_width: 640,
    max_width: 1920,
    min_height: 360,
    max_height: 1080,
};
const MIN_FPS: u32 = 15;
const MAX_FPS: u32 = 60;
const MAX_PLAYTHROUGH_SECONDS: f64 = 3600.0;
const MAX_FFMPEG_STDERR_BYTES: usize = 8 * 1024;

#[derive(Debug, Clone, Copy, Serialize)]
pub struct VideoSizes {
    pub min_width: u32,
    pub max_width: u32,
    pub min_height: u32,
    pub max_height: u32,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case")]
pub struct PlaythroughCapabilities {
    pub available: bool,
    pub sizes: VideoSizes,
    pub encoder: Option<String>,
    pub encoding: Option<EncodingChoices>,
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
    #[serde(default)]
    pub encoding: Option<Encoding>,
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
    pub encoding: Encoding,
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
        if !(SIZES.min_width..=SIZES.max_width).contains(&width) || !width.is_multiple_of(2) {
            return Err(format!(
                "video width {width} must be an even integer in {}..={}",
                SIZES.min_width, SIZES.max_width
            ));
        }
        if !(SIZES.min_height..=SIZES.max_height).contains(&height) || !height.is_multiple_of(2) {
            return Err(format!(
                "video height {height} must be an even integer in {}..={}",
                SIZES.min_height, SIZES.max_height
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
    video_encoder: VideoEncoder,
}

struct Mp4Encoder {
    binary: FfmpegBinary,
    settings: Encoding,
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
        let Some(video_encoder) = VideoEncoder::detect(&listing) else {
            continue;
        };
        return Ok(FfmpegBinary {
            path: PathBuf::from(candidate),
            video_encoder,
        });
    }
    Err(
        "FFmpeg with AAC and an MP4 video encoder (such as libx264) was not found on PATH. Install FFmpeg to record a project playthrough MP4."
            .to_string(),
    )
}

/// Report whether this system can encode MP4 playthrough videos.
#[tauri::command]
pub fn playthrough_capabilities() -> PlaythroughCapabilities {
    match probe_ffmpeg() {
        Ok(bin) => PlaythroughCapabilities {
            available: true,
            sizes: SIZES,
            encoder: Some(bin.video_encoder.name().to_owned()),
            encoding: Some(bin.video_encoder.choices()),
            reason: None,
        },
        Err(reason) => PlaythroughCapabilities {
            available: false,
            sizes: SIZES,
            encoder: None,
            encoding: None,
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
    let ffmpeg = probe_ffmpeg()?;
    let handle = app.clone();
    export_playthrough_with_ffmpeg(
        state.inner(),
        request,
        Some(app),
        ffmpeg,
        move |plan, cancel| recording::open(&handle, plan, cancel),
    )
    .await
}

#[derive(Clone, Copy, Serialize)]
struct CapturePlan {
    duration: f64,
    content_epoch: u64,
    tracks: usize,
    #[serde(skip)]
    spec: VideoSpec,
}

trait FrameSource {
    // WebView2 exposes only compressed previews. Other platforms hand the
    // encoder raw surface pixels at the requested output size.
    fn png_frames(&self) -> bool {
        false
    }
    fn capture(&mut self, seconds: f64, cancel: &CancelToken) -> Result<&[u8], ExportError>;
}

async fn export_playthrough_with_ffmpeg<C: FrameSource>(
    state: &AppState,
    request: PlaythroughRequest,
    app: Option<tauri::AppHandle>,
    ffmpeg: FfmpegBinary,
    open: impl FnOnce(CapturePlan, &CancelToken) -> Result<C, ExportError> + Send + 'static,
) -> Result<PlaythroughResult, ExportError> {
    let spec = VideoSpec::from_request(&request)?;
    let encoding = ffmpeg.video_encoder.configure(request.encoding)?;
    let encoder = Mp4Encoder {
        binary: ffmpeg,
        settings: encoding,
    };
    let output_path = PathBuf::from(request.output_path.trim());
    if output_path.as_os_str().is_empty() {
        return Err("choose an output .mp4 file path".to_string().into());
    }
    ensure_mp4_extension(&output_path)?;

    let export = state.claim_audio_export(request.export_id.as_deref())?;
    check_export_cancel(Some(&export.token()), "preparation")?;

    let overrides = ExportOverrides::default();
    let mut snapshot =
        capture_export_snapshot(state, Some(0.0), &overrides, ExportScope::Mix, export)?;
    let export_id = snapshot.export.id();
    let generation = snapshot.generation;
    let content_epoch = snapshot.content_epoch;
    let sample_rate = snapshot.sample_rate;
    let track_count = {
        let inner = state.lock_inner();
        check_publish_guard(&inner, content_epoch, generation)?;
        inner.authored.as_ref().map_or_else(
            || inner.project.tracks.len(),
            |doc| doc.project.tracks.len(),
        )
    };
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
                track_count,
                open,
                &target,
                spec,
                &encoder,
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
        encoding,
    })
}

struct StagedPlaythrough {
    pending: PendingOutput,
    duration_seconds: f64,
    video_frames: u64,
}

#[allow(clippy::too_many_arguments)]
fn stage_playthrough<C: FrameSource>(
    snapshot: super::render::OfflineRenderSnapshot,
    track_count: usize,
    open: impl FnOnce(CapturePlan, &CancelToken) -> Result<C, ExportError>,
    output: &Path,
    spec: VideoSpec,
    encoder: &Mp4Encoder,
    progress: &dyn Fn(ExportPhase, f32),
    checkpoint: &dyn Fn(&str) -> Result<(), ExportError>,
    cancel: &CancelToken,
) -> Result<StagedPlaythrough, ExportError> {
    let generation = snapshot.generation;
    let content_epoch = snapshot.content_epoch;
    let sample_rate = snapshot.sample_rate;
    let pending = PendingOutput::stage(output, generation)?;
    checkpoint("start")?;
    progress(ExportPhase::Rendering, 0.0);

    let (audio, cache) = render_offline_snapshot(snapshot)?;
    drop(cache);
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

    checkpoint("encoding")?;
    progress(ExportPhase::Encoding, 0.0);

    let temp_dir = tempfile::tempdir()
        .map_err(|error| format!("failed to create temporary directory: {error}"))?;
    let wav_path = temp_dir.path().join("playthrough-audio.wav");
    write_temp_wav(&wav_path, &audio, sample_rate)?;
    drop(audio);
    check_export_cancel(Some(cancel), "encoding")?;

    // Both inputs are finite. FFmpeg's -shortest may discard the final
    // image when audio ends between two frames.
    let video_frames = (audio_frames as u64 * u64::from(spec.fps)).div_ceil(u64::from(sample_rate));
    let plan = CapturePlan {
        duration: duration_seconds,
        content_epoch,
        tracks: track_count,
        spec,
    };
    let mut view = open(plan, cancel)?;
    encode_playthrough_mp4(
        &mut view,
        duration_seconds,
        video_frames,
        spec,
        encoder,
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
    view: &mut dyn FrameSource,
    duration_seconds: f64,
    video_frames: u64,
    spec: VideoSpec,
    encoder: &Mp4Encoder,
    wav_path: &Path,
    staged_mp4: &Path,
    progress: &dyn Fn(ExportPhase, f32),
    cancel: &CancelToken,
) -> Result<(), ExportError> {
    let mut command = Command::new(&encoder.binary.path);
    command.args(["-y", "-hide_banner", "-loglevel", "error"]);
    if view.png_frames() {
        command.args(["-f", "image2pipe", "-vcodec", "png"]);
    } else {
        command.args([
            "-f",
            "rawvideo",
            "-pixel_format",
            "bgra",
            "-video_size",
            &format!("{}x{}", spec.width, spec.height),
        ]);
    }
    command
        .args(["-framerate", &spec.fps.to_string(), "-i", "pipe:0", "-i"])
        .arg(wav_path);
    encoder
        .binary
        .video_encoder
        .apply(&mut command, encoder.settings);
    if view.png_frames() {
        command.args([
            "-vf",
            &format!(
                "scale={}:{}:flags=lanczos,setsar=1",
                spec.width, spec.height
            ),
        ]);
    }
    command
        .args([
            "-pix_fmt",
            "yuv420p",
            "-movflags",
            "+faststart",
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

    // The encoder accepts one completed webview snapshot at a time. A
    // slow paint blocks this worker, never the app or the export clock.
    for frame_index in 0..video_frames {
        let seconds = frame_time(frame_index, video_frames, duration_seconds, spec.fps);
        let write = check_export_cancel(Some(cancel), "encoding")
            .and_then(|_| view.capture(seconds, cancel))
            .and_then(|frame| {
                stdin.write_all(frame).map_err(|error| {
                    ExportError::Failed(format!("failed streaming video frame to FFmpeg: {error}"))
                })
            });
        if let Err(error) = write {
            drop(stdin);
            let _ = child.kill();
            let _ = child.wait();
            let _ = stderr_handle.join();
            return Err(error);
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
        } else {
            format!("FFmpeg exited with status {status}")
        };
        return Err(format!("MP4 encoding failed: {detail}").into());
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

// Use the sampled clock for every frame except the final hold. Seeking
// to a frame and encoding all preceding frames give the same position.
fn frame_time(index: u64, frames: u64, duration: f64, fps: u32) -> f64 {
    if index != 0 && index + 1 == frames {
        duration
    } else {
        index as f64 / f64::from(fps)
    }
}
