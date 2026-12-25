//! A speculative clip uses the same producer, DSP state and ring as a press.
//! Only a foreground press may attach a consumer to the primed stream.

use super::*;
use oc_engine::render_cancel::CancelToken;
use std::sync::mpsc::{RecvTimeoutError, SyncSender};
use std::time::{Duration, Instant};

static RESERVED: AtomicBool = AtomicBool::new(false);

pub(super) struct Prime {
    first: SyncSender<()>,
    pub(super) lanes: Option<Box<ClipLanes>>,
}

impl Drop for Prime {
    fn drop(&mut self) {
        RESERVED.store(false, Ordering::Release);
    }
}

impl Prime {
    pub(super) fn park(&self, state: &mut RenderState, playback: &StreamingPlayback) {
        // Pause at the producer boundary. No consumer exists yet; the ring
        // starts at frame zero and the producer resumes just past this block.
        // This stream was created with an empty ring. The first consumer
        // has no samples from a preceding generation to discard.
        playback.callback_generation.store(
            playback.seek_generation.load(Ordering::Acquire),
            Ordering::Release,
        );
        state.playing = false;
        state.paused = true;
        playback.active.store(false, Ordering::Release);
        let _ = self.first.try_send(());
    }
}

impl RenderThreadHandle {
    /// Prime a self-contained, bounded clip. The permit stays with the render
    /// thread until promotion or exit, even after an asynchronous shutdown.
    pub(crate) fn prime_clip(
        project: Project,
        lanes: ClipLanes,
        sample_rate: u32,
        end_frame: u64,
        cancel: &CancelToken,
    ) -> Option<Self> {
        if cancel.is_cancelled()
            || end_frame == 0
            || RESERVED
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
                .is_err()
        {
            return None;
        }
        let (first, ready) = std::sync::mpsc::sync_channel(1);
        let thread = Self::spawn_worker(
            sample_rate,
            None,
            None,
            Startup::Clip(Prime {
                first,
                lanes: Some(Box::new(lanes)),
            }),
        );
        thread
            .try_send(RenderCommand::ProjectChanged {
                root: None,
                project: Box::new(project),
                soundfont_path: PathBuf::new(),
                warm: false,
            })
            .ok()?;
        thread
            .try_send(RenderCommand::Play {
                start_frame: 0,
                resume: false,
                end_frame: Some(end_frame),
            })
            .ok()?;
        thread
            .playback
            .output_suspended
            .store(true, Ordering::Release);

        let deadline = Instant::now() + Duration::from_millis(500);
        while !cancel.is_cancelled() && Instant::now() < deadline {
            match ready.recv_timeout(Duration::from_millis(5)) {
                Ok(()) => return Some(thread),
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) if thread.load_error().is_some() => break,
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
        None
    }
}
