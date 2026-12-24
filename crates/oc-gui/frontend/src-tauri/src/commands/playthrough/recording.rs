//! A private instance of the desktop webview owns the recording transport.
//! Only the clock and layout bounds cross the JS bridge. Pixels stay native.
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use tauri::utils::config::BackgroundThrottlingPolicy;
use tauri::webview::PageLoadEvent;
use tauri::{WebviewUrl, WebviewWindow, WebviewWindowBuilder};

use super::{CancelToken, CapturePlan, ExportError, FrameSource, check_export_cancel};

#[cfg(target_os = "macos")]
mod damage;
#[cfg(target_os = "macos")]
#[path = "recording/macos.rs"]
mod platform;
#[cfg(target_os = "linux")]
#[path = "recording/linux.rs"]
mod platform;
#[cfg(windows)]
#[path = "recording/windows.rs"]
mod platform;

type Snapshot = Result<Vec<u8>, String>;
const TIMEOUT: Duration = Duration::from_secs(30);
const POLL: Duration = Duration::from_millis(20);
#[cfg(windows)]
const MAX_PNG_BYTES: usize = 32 * 1024 * 1024;

pub(super) struct View {
    window: WebviewWindow,
    spec: super::VideoSpec,
    pixels: Vec<u8>,
    #[cfg(target_os = "macos")]
    previous: Option<damage::Surface>,
}

impl Drop for View {
    fn drop(&mut self) {
        // Never send a close request through the editor's unsaved changes flow.
        if let Err(error) = self.window.destroy() {
            log::warn!("Could not destroy playthrough webview: {error}");
        }
    }
}

fn wait<T>(rx: Receiver<T>, deadline: Instant, cancel: &CancelToken) -> Result<T, ExportError> {
    loop {
        check_export_cancel(Some(cancel), "encoding")?;
        if Instant::now() >= deadline {
            return Err("The timeline did not finish preparing a video frame."
                .to_string()
                .into());
        }
        match rx.recv_timeout(POLL) {
            Ok(value) => return Ok(value),
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => {
                return Err("The recording view closed.".to_string().into());
            }
        }
    }
}

fn view_error(error: tauri::Error) -> ExportError {
    ExportError::Failed(format!("Timeline capture failed: {error}"))
}

struct Viewport {
    width: f64,
    height: f64,
    zoom: f64,
}

fn viewport(plan: CapturePlan) -> Viewport {
    // Keep the editor's row geometry independent of the encoded resolution.
    let aspect = f64::from(plan.spec.width) / f64::from(plan.spec.height);
    let layout_width = ((plan.tracks as f64 * 28.0 + 128.0) * aspect)
        .clamp(f64::from(plan.spec.width.max(1280)), 2560.0)
        .min(1600.0 * aspect)
        .round();
    // Scrolling repaints every visible label at the backing scale. Shrink
    // the surface before painting, but keep the smallest 10 px captions
    // above the webview's minimum font size to avoid clipping their rows.
    let width = f64::from(plan.spec.width)
        .min(layout_width)
        .max((layout_width * 0.625).ceil());
    Viewport {
        width,
        height: (width / aspect).round(),
        zoom: width / layout_width,
    }
}

pub(super) fn open(
    app: &tauri::AppHandle,
    plan: CapturePlan,
    cancel: &CancelToken,
) -> Result<View, ExportError> {
    let Viewport {
        width,
        height,
        zoom,
    } = viewport(plan);
    let (tx, rx) = mpsc::channel();
    let options = serde_json::to_string(&plan).map_err(|e| e.to_string())?;
    let view = View {
        window: WebviewWindowBuilder::new(app, "playthrough", WebviewUrl::App("index.html".into()))
            .visible(false)
            .focused(false)
            .decorations(false)
            .skip_taskbar(true)
            .inner_size(width, height)
            .background_throttling(BackgroundThrottlingPolicy::Disabled)
            .initialization_script(format!("window.__ocPlaythrough = {options}"))
            .on_page_load(move |window, load| match load.event() {
                PageLoadEvent::Started if zoom < 1.0 => {
                    if let Err(error) = window.set_zoom(zoom) {
                        let _ = tx.send(Err(view_error(error)));
                    }
                }
                PageLoadEvent::Finished => {
                    let _ = tx.send(Ok(()));
                }
                _ => {}
            })
            .build()
            .map_err(view_error)?,
        spec: plan.spec,
        pixels: Vec::new(),
        #[cfg(target_os = "macos")]
        previous: None,
    };
    wait(rx, Instant::now() + TIMEOUT, cancel)??;
    Ok(view)
}

impl FrameSource for View {
    fn png_frames(&self) -> bool {
        cfg!(windows)
    }

    fn capture(&mut self, seconds: f64, cancel: &CancelToken) -> Result<&[u8], ExportError> {
        let deadline = Instant::now() + TIMEOUT;
        let regions = cfg!(target_os = "macos");
        let script = format!("window.__ocPresent?.({seconds}, {regions}) ?? 'pending'");
        let _state = loop {
            check_export_cancel(Some(cancel), "encoding")?;
            let (tx, rx) = mpsc::channel();
            self.window
                .eval_with_callback(&script, move |answer| {
                    let _ = tx.send(answer);
                })
                .map_err(view_error)?;
            let reply = wait(rx, deadline, cancel)?;
            match serde_json::from_str::<FrameState>(&reply) {
                Ok(state @ FrameState::Ready) => break state,
                #[cfg(target_os = "macos")]
                Ok(state @ FrameState::Surface(_)) => break state,
                Ok(FrameState::Pending) => std::thread::sleep(POLL),
                Ok(FrameState::Changed) => {
                    return Err("The project changed during video export."
                        .to_string()
                        .into());
                }
                _ => {
                    return Err("Could not prepare the timeline for video export."
                        .to_string()
                        .into());
                }
            }
        };
        #[cfg(target_os = "macos")]
        let current = match _state {
            FrameState::Surface(surface) if surface.fits(self.spec) => Some(surface),
            _ => None,
        };
        #[cfg(target_os = "macos")]
        if let Some(changes) = self
            .previous
            .take()
            .zip(current)
            .and_then(|(old, new)| old.changes(new))
        {
            platform::update(&self.window, &mut self.pixels, changes, deadline, cancel)?;
            self.previous = current;
            return Ok(&self.pixels);
        }
        let (tx, rx) = mpsc::channel();
        let spec = self.spec;
        self.window
            .with_webview(move |webview| platform::capture(webview, spec, tx))
            .map_err(view_error)?;
        let pixels = wait(rx, deadline, cancel)??;
        #[cfg(windows)]
        let valid = pixels.len() <= MAX_PNG_BYTES && pixels.starts_with(b"\x89PNG\r\n\x1a\n");
        #[cfg(not(windows))]
        let valid = pixels.len() == spec.width as usize * spec.height as usize * 4;
        if !valid {
            return Err("The timeline returned an invalid video frame."
                .to_string()
                .into());
        }
        self.pixels = pixels;
        #[cfg(target_os = "macos")]
        {
            self.previous = current;
        }
        Ok(&self.pixels)
    }
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum FrameState {
    #[cfg(target_os = "macos")]
    Surface(damage::Surface),
    Ready,
    Pending,
    Changed,
    Failed,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::playthrough::VideoSpec;

    #[test]
    fn dense_arrangements_keep_their_logical_width_on_a_smaller_surface() {
        let plan = CapturePlan {
            duration: 120.0,
            content_epoch: 1,
            tracks: 36,
            spec: VideoSpec {
                width: 1280,
                height: 720,
                fps: 30,
            },
        };
        let view = viewport(plan);
        assert_eq!((view.width, view.height), (1280.0, 720.0));
        assert!((view.width / view.zoom - 2020.0).abs() < 0.01);
        let short = viewport(CapturePlan { tracks: 3, ..plan });
        assert_eq!(short.zoom, 1.0);
        let crowded = viewport(CapturePlan {
            spec: VideoSpec {
                width: 640,
                height: 360,
                fps: 30,
            },
            tracks: 1000,
            ..plan
        });
        assert_eq!((crowded.width, crowded.height), (1600.0, 900.0));
        assert_eq!(crowded.width / crowded.zoom, 2560.0);
    }
}
