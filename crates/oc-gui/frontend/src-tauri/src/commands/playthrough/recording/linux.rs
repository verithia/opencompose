use super::super::VideoSpec;
use super::{Sender, Snapshot};
use webkit2gtk::{SnapshotOptions, SnapshotRegion, WebViewExt, gio};

pub(super) fn capture(
    webview: tauri::webview::PlatformWebview,
    spec: VideoSpec,
    tx: Sender<Snapshot>,
) {
    webview.inner().snapshot(
        SnapshotRegion::Visible,
        SnapshotOptions::NONE,
        None::<&gio::Cancellable>,
        move |result| {
            let frame = result
                .map_err(|e| e.to_string())
                .and_then(|surface| pixels(surface, spec));
            let _ = tx.send(frame);
        },
    );
}

fn pixels(surface: cairo::Surface, spec: VideoSpec) -> Snapshot {
    let source =
        cairo::ImageSurface::try_from(surface).map_err(|_| "Expected a timeline image.")?;
    let bounds = (source.width(), source.height());
    if bounds.0 < 1 || bounds.1 < 1 {
        return Err("Empty timeline image.".into());
    }
    source.set_device_scale(1.0, 1.0);
    let image =
        cairo::ImageSurface::create(cairo::Format::ARgb32, spec.width as i32, spec.height as i32)
            .map_err(|e| e.to_string())?;
    let context = cairo::Context::new(&image).map_err(|e| e.to_string())?;
    context.scale(
        f64::from(spec.width) / f64::from(bounds.0),
        f64::from(spec.height) / f64::from(bounds.1),
    );
    context
        .set_source_surface(&source, 0., 0.)
        .map_err(|e| e.to_string())?;
    context.paint().map_err(|e| e.to_string())?;
    drop(context);
    let data = image.take_data().map_err(|e| e.to_string())?;
    Ok(data.to_vec())
}
