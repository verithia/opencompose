use super::{MAX_PNG_BYTES, Sender, Snapshot};
use webview2_com::{
    CapturePreviewCompletedHandler,
    Microsoft::Web::WebView2::Win32::COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG,
};
use windows::Win32::System::Com::{IStream, STREAM_SEEK_END, STREAM_SEEK_SET};
use windows::Win32::UI::Shell::SHCreateMemStream;

pub(super) fn capture(
    webview: tauri::webview::PlatformWebview,
    _: super::super::VideoSpec,
    tx: Sender<Snapshot>,
) {
    if let Err(error) = start(webview, tx.clone()) {
        let _ = tx.send(Err(error));
    }
}

fn start(webview: tauri::webview::PlatformWebview, tx: Sender<Snapshot>) -> Result<(), String> {
    // SAFETY: Tauri runs this closure on the controller's owning COM thread.
    // The completion handler holds the stream until CapturePreview completes.
    let view = unsafe { webview.controller().CoreWebView2() }.map_err(|e| e.to_string())?;
    // SAFETY: None creates a private empty, growable stream.
    let stream = unsafe { SHCreateMemStream(None) }.ok_or("Cannot create the snapshot buffer.")?;
    let input = stream.clone();
    let callback = CapturePreviewCompletedHandler::create(Box::new(move |result| {
        let _ = tx.send(
            result
                .map_err(|e| e.to_string())
                .and_then(|_| read_png(&input)),
        );
        Ok(())
    }));
    // SAFETY: The stream and callback are valid COM interfaces on this UI thread.
    unsafe {
        view.CapturePreview(
            COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG,
            &stream,
            &callback,
        )
    }
    .map_err(|e| e.to_string())
}

fn read_png(stream: &IStream) -> Snapshot {
    let mut len = 0;
    // SAFETY: Capture has finished and this callback exclusively owns the cursor.
    unsafe {
        stream
            .Seek(0, STREAM_SEEK_END, Some(&mut len))
            .map_err(|e| e.to_string())?;
        stream
            .Seek(0, STREAM_SEEK_SET, None)
            .map_err(|e| e.to_string())?;
    }
    if len == 0 || len > MAX_PNG_BYTES as u64 {
        return Err("Invalid timeline snapshot size.".into());
    }
    let mut bytes = vec![0; len as usize];
    let mut read = 0;
    // SAFETY: len is bounded below u32::MAX and the vector provides len writable bytes.
    unsafe {
        stream
            .Read(bytes.as_mut_ptr().cast(), len as u32, Some(&mut read))
            .ok()
    }
    .map_err(|e| e.to_string())?;
    if u64::from(read) != len {
        return Err("Incomplete timeline snapshot.".into());
    }
    Ok(bytes)
}
