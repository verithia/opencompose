use super::super::VideoSpec;
use super::{Sender, Snapshot};
use block2::RcBlock;
use objc2::MainThreadMarker;
use objc2_app_kit::NSImage;
use objc2_core_graphics::{
    CGBitmapContextCreate, CGColorSpace, CGContext, CGImageAlphaInfo, CGImageByteOrderInfo,
};
use objc2_foundation::{NSError, NSNumber, NSPoint, NSRect, NSSize};
use objc2_web_kit::{WKSnapshotConfiguration, WKWebView};

pub(super) fn capture(
    webview: tauri::webview::PlatformWebview,
    spec: VideoSpec,
    tx: Sender<Snapshot>,
) {
    let Some(main) = MainThreadMarker::new() else {
        let _ = tx.send(Err("Timeline capture requires the main thread.".into()));
        return;
    };
    let done = RcBlock::new(move |image: *mut NSImage, error: *mut NSError| {
        // SAFETY: WebKit lends both objects to this main-thread callback.
        // Copy the image data into owned storage before the callback returns.
        let result = unsafe {
            if let Some(error) = error.as_ref() {
                Err(error.to_string())
            } else {
                image
                    .as_ref()
                    .and_then(|image| pixels(image, spec))
                    .ok_or_else(|| "The timeline snapshot was empty.".to_string())
            }
        };
        let _ = tx.send(result);
    });
    // SAFETY: with_webview lends the live WKWebView on the main thread.
    // WebKit copies the completion block, which owns only a reply sender.
    unsafe {
        let view = &*webview.inner().cast::<WKWebView>();
        let config = WKSnapshotConfiguration::new(main);
        // The JS frame callback has already committed layout. Waiting for
        // the display refresh would stall an off-screen recording.
        config.setAfterScreenUpdates(false);
        let backing = view
            .window()
            .map_or(1.0, |window| window.backingScaleFactor());
        let width = f64::from(spec.width) / backing.max(1.0);
        config.setSnapshotWidth(Some(&NSNumber::new_f64(width)));
        view.takeSnapshotWithConfiguration_completionHandler(Some(&config), &done);
    }
}

fn pixels(image: &NSImage, spec: VideoSpec) -> Option<Vec<u8>> {
    let (w, h) = (spec.width as usize, spec.height as usize);
    let mut out = vec![0u8; w * h * 4];
    let colors = CGColorSpace::new_device_rgb()?;
    let flags = CGImageAlphaInfo::PremultipliedFirst.0 | CGImageByteOrderInfo::Order32Little.0;
    // SAFETY: A null destination rect selects the full immutable WebKit image.
    // The checked dimensions bound the allocation. Only the bitmap context
    // accesses its BGRA storage until it is dropped at the end of this scope.
    unsafe {
        let cg = image.CGImageForProposedRect_context_hints(std::ptr::null_mut(), None, None)?;
        let context = CGBitmapContextCreate(
            out.as_mut_ptr().cast(),
            w,
            h,
            8,
            w * 4,
            Some(&colors),
            flags,
        )?;
        let rect = NSRect::new(NSPoint::new(0., 0.), NSSize::new(w as f64, h as f64));
        CGContext::draw_image(Some(&context), rect, Some(&cg));
    }
    Some(out)
}
