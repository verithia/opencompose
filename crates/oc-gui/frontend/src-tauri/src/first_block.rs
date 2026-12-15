//! Press-to-first-block measurement for every path that starts audio.
//!
//! One `FirstBlock` lives on every playback object. The command thread stamps
//! it when it starts audio, the producer counts the frames it renders, and the
//! device sink stamps the first block it hands out. Every field is an atomic,
//! so the audio callback only reads and writes counters: no allocation, no
//! lock, no thread spawn.
//!
//! The numbers answer two questions per path: how long the first block took,
//! and how much audio the producer had to compute before it could leave. A
//! streaming path computes at most the lookahead window; a path that renders a
//! range first shows the whole range in `frames_computed`.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::time::Instant;

use serde::Serialize;

/// The contract every start path is measured against: the first block reaches
/// the device within this many milliseconds of the press.
pub const FIRST_BLOCK_BUDGET_MS: f64 = 50.0;

/// Monotonic origin shared by every measurement in this process.
fn origin() -> Instant {
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    *ORIGIN.get_or_init(Instant::now)
}

/// Nanoseconds since the process origin. Monotonic on every platform we ship.
pub fn now_ns() -> u64 {
    // Zero is reserved for an unarmed trace, including on coarse clocks where
    // the first elapsed reading is exactly zero.
    u64::try_from(origin().elapsed().as_nanos())
        .unwrap_or(u64::MAX - 1)
        .saturating_add(1)
}

fn millis(ns: u64) -> f64 {
    ns as f64 / 1_000_000.0
}

/// What started the audio. The tag is what the harness reports per path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum StartPath {
    Play = 0,
    Resume = 1,
    Seek = 2,
    TrackPreview = 3,
    PresetAudition = 4,
    PatternPreview = 5,
    ClipPreview = 6,
    DrumPad = 7,
    RecordAudio = 8,
    RecordMidi = 9,
    /// A pruned lane is being rebuilt after an unmute.
    LaneUnmute = 10,
    /// A press that had to rebuild the project graph first.
    Rebuild = 11,
    /// A press with no audio requested yet: the stream opening path.
    StreamOpen = 12,
}

impl StartPath {
    /// Wire label for the start path.
    pub fn as_str(self) -> &'static str {
        match self {
            StartPath::Play => "play",
            StartPath::Resume => "resume",
            StartPath::Seek => "seek",
            StartPath::TrackPreview => "track_preview",
            StartPath::PresetAudition => "preset_audition",
            StartPath::PatternPreview => "pattern_preview",
            StartPath::ClipPreview => "clip_preview",
            StartPath::DrumPad => "drum_pad",
            StartPath::RecordAudio => "record_audio",
            StartPath::RecordMidi => "record_midi",
            StartPath::LaneUnmute => "lane_unmute",
            StartPath::Rebuild => "rebuild",
            StartPath::StreamOpen => "stream_open",
        }
    }

    fn from_u8(value: u8) -> Self {
        match value {
            1 => StartPath::Resume,
            2 => StartPath::Seek,
            3 => StartPath::TrackPreview,
            4 => StartPath::PresetAudition,
            5 => StartPath::PatternPreview,
            6 => StartPath::ClipPreview,
            7 => StartPath::DrumPad,
            8 => StartPath::RecordAudio,
            9 => StartPath::RecordMidi,
            10 => StartPath::LaneUnmute,
            11 => StartPath::Rebuild,
            12 => StartPath::StreamOpen,
            _ => StartPath::Play,
        }
    }
}

/// Exact history that cannot be isolated to independent tracks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub(crate) enum HistoryUnavailable {
    SharedRouting = 1,
    ExternalTrackInputs = 2,
    RouteDelay = 3,
    Analysis = 4,
    ClipInputs = 5,
    DeferredSources = 6,
    HostedReducedSource = 7,
}

impl HistoryUnavailable {
    fn from_tag(tag: u8) -> Option<Self> {
        match tag {
            1 => Some(Self::SharedRouting),
            2 => Some(Self::ExternalTrackInputs),
            3 => Some(Self::RouteDelay),
            4 => Some(Self::Analysis),
            5 => Some(Self::ClipInputs),
            6 => Some(Self::DeferredSources),
            7 => Some(Self::HostedReducedSource),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct SeekHistoryProgress {
    pub start_frame: u64,
    pub current_frame: u64,
    pub target_frame: u64,
    pub exact_lanes: u64,
    pub replay_lanes: u64,
    /// Source-lane frames advanced through DSP, summed across replayed lanes.
    pub lane_frames: u64,
    /// Whole-graph replay is necessary when isolation is unavailable.
    pub history_unavailable: Option<HistoryUnavailable>,
}

#[derive(Default)]
struct SeekHistoryTrace {
    version: AtomicU64,
    seq: AtomicU64,
    start_frame: AtomicU64,
    current_frame: AtomicU64,
    target_frame: AtomicU64,
    exact_lanes: AtomicU64,
    replay_lanes: AtomicU64,
    lane_frames: AtomicU64,
    history_unavailable: AtomicU8,
}

impl SeekHistoryTrace {
    fn publish(&self, seq: u64, progress: SeekHistoryProgress) {
        // The producer is the sole writer. Readers discard a sample taken
        // during publication or belonging to a previous first-block receipt.
        self.version.fetch_add(1, Ordering::SeqCst);
        self.seq.store(seq, Ordering::SeqCst);
        self.start_frame
            .store(progress.start_frame, Ordering::SeqCst);
        self.current_frame
            .store(progress.current_frame, Ordering::SeqCst);
        self.target_frame
            .store(progress.target_frame, Ordering::SeqCst);
        self.exact_lanes
            .store(progress.exact_lanes, Ordering::SeqCst);
        self.replay_lanes
            .store(progress.replay_lanes, Ordering::SeqCst);
        self.lane_frames
            .store(progress.lane_frames, Ordering::SeqCst);
        self.history_unavailable.store(
            progress
                .history_unavailable
                .map_or(0, |reason| reason as u8),
            Ordering::SeqCst,
        );
        self.version.fetch_add(1, Ordering::SeqCst);
    }

    fn clear(&self) {
        self.version.fetch_add(1, Ordering::SeqCst);
        self.seq.store(0, Ordering::SeqCst);
        self.version.fetch_add(1, Ordering::SeqCst);
    }

    fn snapshot(&self, seq: u64) -> Option<SeekHistoryProgress> {
        let version = self.version.load(Ordering::SeqCst);
        if seq == 0 || !version.is_multiple_of(2) || seq != self.seq.load(Ordering::SeqCst) {
            return None;
        }
        let progress = SeekHistoryProgress {
            start_frame: self.start_frame.load(Ordering::SeqCst),
            current_frame: self.current_frame.load(Ordering::SeqCst),
            target_frame: self.target_frame.load(Ordering::SeqCst),
            exact_lanes: self.exact_lanes.load(Ordering::SeqCst),
            replay_lanes: self.replay_lanes.load(Ordering::SeqCst),
            lane_frames: self.lane_frames.load(Ordering::SeqCst),
            history_unavailable: HistoryUnavailable::from_tag(
                self.history_unavailable.load(Ordering::SeqCst),
            ),
        };
        (self.version.load(Ordering::SeqCst) == version).then_some(progress)
    }
}

/// One start's numbers, as a debug snapshot reads them.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct FirstBlockSnapshot {
    pub path: String,
    /// Monotonic id of the start this snapshot describes.
    pub seq: u64,
    /// The first block has reached the device sink.
    pub delivered: bool,
    /// Milliseconds from the press to that block.
    pub latency_ms: Option<f64>,
    /// Milliseconds since the press; grows while a start is still waiting.
    pub since_start_ms: f64,
    /// Device block size of the first delivered block, in frames.
    pub block_frames: u64,
    /// Frames the producer rendered before that block left.
    pub frames_computed: u64,
    /// `frames_computed / block_frames`, the streaming bound in blocks.
    pub blocks_computed: f64,
    /// Frames already queued in the ring when the block left.
    pub queued_frames: u64,
    /// Milliseconds from the press to the lane splice, for `lane_unmute`.
    pub splice_ms: Option<f64>,
    pub(crate) seek_history: Option<SeekHistoryProgress>,
}

/// The press-to-first-block trace for one playback generation.
///
/// The audio callback is the only writer of the delivery fields and the
/// producer is the only writer of the frame counters; both use atomics.
pub struct FirstBlock {
    seq: AtomicU64,
    path: AtomicU8,
    start_ns: AtomicU64,
    delivered_seq: AtomicU64,
    delivered_ns: AtomicU64,
    block_frames: AtomicU64,
    queued_frames: AtomicU64,
    frames_computed: AtomicU64,
    rendered_frames: AtomicU64,
    /// Delivery only counts once the rebuilt lane has been spliced in.
    splice_gated: AtomicBool,
    spliced_ns: AtomicU64,
    /// One debug line per start, written by the transport poll.
    reported: AtomicBool,
    seek_history: SeekHistoryTrace,
}

impl Default for FirstBlock {
    fn default() -> Self {
        Self::new()
    }
}

impl FirstBlock {
    /// Create an empty first-block recorder.
    pub fn new() -> Self {
        Self {
            seq: AtomicU64::new(0),
            path: AtomicU8::new(StartPath::Play as u8),
            start_ns: AtomicU64::new(0),
            delivered_seq: AtomicU64::new(0),
            delivered_ns: AtomicU64::new(0),
            block_frames: AtomicU64::new(0),
            queued_frames: AtomicU64::new(0),
            frames_computed: AtomicU64::new(0),
            rendered_frames: AtomicU64::new(0),
            splice_gated: AtomicBool::new(false),
            spliced_ns: AtomicU64::new(0),
            reported: AtomicBool::new(true),
            seek_history: SeekHistoryTrace::default(),
        }
    }

    /// Stamp a start at an already-measured instant and return its sequence.
    ///
    /// `started_ns` comes from the command that starts audio, so the measured
    /// latency includes everything between the press and the device.
    pub fn begin_at(&self, started_ns: u64, path: StartPath) -> u64 {
        self.start_ns.store(0, Ordering::Release);
        self.path.store(path as u8, Ordering::Relaxed);
        self.rendered_frames.store(0, Ordering::Relaxed);
        self.frames_computed.store(0, Ordering::Relaxed);
        self.block_frames.store(0, Ordering::Relaxed);
        self.queued_frames.store(0, Ordering::Relaxed);
        self.spliced_ns.store(0, Ordering::Relaxed);
        self.splice_gated
            .store(path == StartPath::LaneUnmute, Ordering::Relaxed);
        self.reported.store(false, Ordering::Relaxed);
        self.start_ns.store(started_ns.max(1), Ordering::Relaxed);
        self.seq.fetch_add(1, Ordering::AcqRel) + 1
    }

    /// Count frames the producer rendered for this start.
    pub fn add_rendered(&self, frames: u64) {
        self.rendered_frames.fetch_add(frames, Ordering::Relaxed);
    }

    pub(crate) fn publish_seek_history(&self, seq: u64, progress: Option<SeekHistoryProgress>) {
        if self.seq() != seq {
            return;
        }
        if let Some(progress) = progress {
            self.seek_history.publish(seq, progress);
        } else {
            self.seek_history.clear();
        }
    }

    /// Mark that the rebuilt lane is now part of the mix.
    pub fn mark_spliced(&self) {
        self.spliced_ns.store(now_ns(), Ordering::Release);
    }

    /// Record the first block the device sink received. Called from the audio
    /// callback, so this only touches atomics.
    pub fn observe(&self, frames_read: u64, block_frames: u64, queued_frames: u64) {
        self.observe_for(self.seq(), frames_read, block_frames, queued_frames);
    }

    /// A late device cycle can only publish a receipt for the press it saw.
    pub(crate) fn observe_for(
        &self,
        seq: u64,
        frames_read: u64,
        block_frames: u64,
        queued_frames: u64,
    ) {
        if frames_read == 0
            || self.seq() != seq
            || self.start_ns.load(Ordering::Acquire) == 0
            || self.delivered_seq.load(Ordering::Relaxed) == seq
        {
            return;
        }
        if self.splice_gated.load(Ordering::Relaxed) && self.spliced_ns.load(Ordering::Relaxed) == 0
        {
            return;
        }
        self.frames_computed.store(
            self.rendered_frames.load(Ordering::Relaxed),
            Ordering::Relaxed,
        );
        self.block_frames.store(block_frames, Ordering::Relaxed);
        self.queued_frames.store(queued_frames, Ordering::Relaxed);
        self.delivered_ns.store(now_ns(), Ordering::Relaxed);
        self.delivered_seq.store(seq, Ordering::Release);
    }

    /// Forget any pending start; a stop must not keep claiming the device never
    /// answered.
    pub fn cancel(&self) {
        self.start_ns.store(0, Ordering::Release);
        self.reported.store(true, Ordering::Relaxed);
        self.splice_gated.store(false, Ordering::Relaxed);
        self.spliced_ns.store(0, Ordering::Relaxed);
    }

    /// Sequence number of the latest first block.
    pub fn seq(&self) -> u64 {
        self.seq.load(Ordering::Acquire)
    }

    /// Start path that produced the latest block.
    pub fn path(&self) -> StartPath {
        StartPath::from_u8(self.path.load(Ordering::Relaxed))
    }

    /// Snapshot of the latest first block.
    pub fn snapshot(&self) -> FirstBlockSnapshot {
        let seq = self.seq();
        let start_ns = self.start_ns.load(Ordering::Acquire);
        let delivered = start_ns != 0 && self.delivered_seq.load(Ordering::Acquire) == seq;
        let delivery = |value: &AtomicU64| {
            if delivered {
                value.load(Ordering::Relaxed)
            } else {
                0
            }
        };
        let delivered_ns = delivery(&self.delivered_ns);
        let block_frames = delivery(&self.block_frames);
        let frames_computed = delivery(&self.frames_computed);
        let spliced_ns = self.spliced_ns.load(Ordering::Acquire);
        let now = now_ns();
        let seek_history = self
            .seek_history
            .snapshot(seq)
            .filter(|_| start_ns != 0 && self.seq() == seq);
        FirstBlockSnapshot {
            path: self.path().as_str().to_string(),
            seq,
            delivered: delivered_ns != 0,
            latency_ms: (delivered_ns != 0 && start_ns != 0)
                .then(|| millis(delivered_ns.saturating_sub(start_ns))),
            since_start_ms: if start_ns == 0 {
                0.0
            } else {
                millis(now.saturating_sub(start_ns))
            },
            block_frames,
            frames_computed,
            blocks_computed: if block_frames == 0 {
                0.0
            } else {
                frames_computed as f64 / block_frames as f64
            },
            queued_frames: delivery(&self.queued_frames),
            splice_ms: (spliced_ns != 0 && start_ns != 0)
                .then(|| millis(spliced_ns.saturating_sub(start_ns))),
            seek_history,
        }
    }

    /// One debug line per start, or `None` once it has been reported.
    pub fn take_report(&self) -> Option<String> {
        if self.start_ns.load(Ordering::Acquire) == 0
            || self.delivered_seq.load(Ordering::Acquire) != self.seq()
        {
            return None;
        }
        let snapshot = self.snapshot();
        let latency_ms = snapshot.latency_ms?;
        if self.reported.swap(true, Ordering::AcqRel) {
            return None;
        }
        let splice = snapshot
            .splice_ms
            .map(|ms| format!(" splice_ms={ms:.2}"))
            .unwrap_or_default();
        let history = snapshot.seek_history.map_or_else(String::new, |progress| {
            format!(
                " seek_history={:?} replay_start={} replay_current={} replay_target={} exact_lanes={} replay_lanes={} lane_frames={}",
                progress.history_unavailable,
                progress.start_frame,
                progress.current_frame,
                progress.target_frame,
                progress.exact_lanes,
                progress.replay_lanes,
                progress.lane_frames,
            )
        });
        Some(format!(
            "first_block path={} seq={} latency_ms={:.2} block_frames={} frames_computed={} blocks_computed={:.2} queued_frames={}{}{}",
            snapshot.path,
            snapshot.seq,
            latency_ms,
            snapshot.block_frames,
            snapshot.frames_computed,
            snapshot.blocks_computed,
            snapshot.queued_frames,
            splice,
            history,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_origin_is_valid_but_unarmed_and_cancelled_deliveries_are_ignored() {
        let trace = FirstBlock::new();
        trace.observe(128, 128, 0);
        assert!(!trace.snapshot().delivered);
        trace.begin_at(0, StartPath::Play);
        trace.observe(128, 128, 0);
        let snapshot = trace.snapshot();
        assert!(snapshot.delivered);
        assert!(
            snapshot
                .latency_ms
                .is_some_and(|value| value.is_finite() && value >= 0.0)
        );
        assert!(trace.take_report().is_some());
        assert!(trace.take_report().is_none());
        trace.cancel();
        trace.observe(128, 128, 0);
        assert!(!trace.snapshot().delivered);
        assert!(trace.snapshot().latency_ms.is_none());
        assert!(trace.take_report().is_none());
    }

    #[test]
    fn a_start_records_the_press_the_block_and_the_frames_before_it() {
        let trace = FirstBlock::new();
        assert!(!trace.snapshot().delivered);
        let press = now_ns();
        trace.begin_at(press, StartPath::Play);
        trace.add_rendered(1024);
        assert_eq!(trace.snapshot().path, "play");
        assert!(!trace.snapshot().delivered);
        trace.observe(256, 256, 768);
        let snapshot = trace.snapshot();
        assert!(snapshot.delivered);
        assert!(snapshot.latency_ms.unwrap() >= 0.0);
        assert_eq!(snapshot.block_frames, 256);
        assert_eq!(snapshot.frames_computed, 1024);
        assert_eq!(snapshot.blocks_computed, 4.0);
        assert_eq!(snapshot.queued_frames, 768);
    }

    #[test]
    fn a_splice_gated_start_waits_for_the_lane() {
        let trace = FirstBlock::new();
        trace.begin_at(now_ns(), StartPath::LaneUnmute);
        trace.add_rendered(4096);
        trace.observe(256, 256, 0);
        assert!(!trace.snapshot().delivered, "the lane was not spliced yet");
        trace.mark_spliced();
        trace.observe(256, 256, 0);
        let snapshot = trace.snapshot();
        assert!(snapshot.delivered);
        assert!(snapshot.splice_ms.is_some());
    }

    #[test]
    fn a_silent_callback_block_does_not_deliver() {
        let trace = FirstBlock::new();
        trace.begin_at(now_ns(), StartPath::Play);
        trace.observe(0, 256, 0);
        assert!(!trace.snapshot().delivered);
    }

    #[test]
    fn a_new_start_supersedes_the_previous_one() {
        let trace = FirstBlock::new();
        trace.begin_at(now_ns(), StartPath::Play);
        trace.observe(256, 256, 0);
        assert!(trace.snapshot().delivered);
        let previous = trace.seq();
        trace.begin_at(now_ns(), StartPath::Seek);
        trace.observe_for(previous, 256, 256, 128);
        let snapshot = trace.snapshot();
        assert!(!snapshot.delivered);
        assert_eq!(snapshot.path, "seek");
        assert_eq!(snapshot.frames_computed, 0);
    }
}
